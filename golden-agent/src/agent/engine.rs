//! Shared ReAct loop for complete responses and incremental model output.
use super::{
    Agent, AgentEvent, AgentResult, AgentState, Context, Error, FINAL_INSTRUCTION, MaxStepsPolicy,
    RunId, StepAction, ThreadId, ToolSet,
    batch::{BatchResults, execute_tool_batch},
    middleware,
};
use crate::checkpointer::CheckpointMessage;
use crate::llm::chat::{
    ChatEvent, ChatModel, ChatRequest, ChatResponse, Content, ContentPart, FinishReason, Message,
    Role, ToolCall, Usage,
};
use futures_core::Stream;
use futures_util::StreamExt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::mpsc;

pub(super) enum Mode {
    Invoke,
    Stream,
}

pub(super) enum Update {
    Event(AgentEvent),
    Usage(Option<Usage>),
    Finished(AgentResult),
}

/// Collects the final message while forwarding visible deltas immediately.
#[derive(Default)]
struct StreamedResponse {
    text: String,
    reasoning: String,
    signature: Option<String>,
    parts: Vec<ContentPart>,
    calls: Vec<ToolCall>,
    finish: Option<FinishReason>,
    usage: Option<Usage>,
}

impl StreamedResponse {
    fn push(&mut self, event: ChatEvent) -> Result<Option<AgentEvent>, Error> {
        match event {
            ChatEvent::Reasoning(delta) => {
                self.reasoning.push_str(&delta);
                return Ok(Some(AgentEvent::Reasoning(delta)));
            }
            ChatEvent::Text(delta) => {
                self.text.push_str(&delta);
                return Ok(Some(AgentEvent::Text(delta)));
            }
            ChatEvent::ReasoningSignature(signature) => self.signature = Some(signature),
            ChatEvent::ContentPart(part) => self.parts.push(part),
            ChatEvent::ToolCall(call) => self.calls.push(call),
            ChatEvent::Usage(usage) => self.usage = Some(usage),
            ChatEvent::Finish(reason) => {
                if self
                    .finish
                    .as_ref()
                    .is_some_and(|previous| previous != &reason)
                {
                    return Err(Error::InvalidModelResponse(
                        "conflicting finish reasons".into(),
                    ));
                }
                self.finish = Some(reason);
            }
        }
        Ok(None)
    }

    fn finish(self) -> (Message, Option<FinishReason>, Option<Usage>) {
        // Completed parts already include tool calls and provider-specific reasoning.
        let message = if self.parts.is_empty() {
            let mut message = Message::assistant(self.text).tool_calls(self.calls);
            message.reasoning = (!self.reasoning.is_empty()).then_some(self.reasoning);
            message.reasoning_signature = self.signature;
            message
        } else {
            Message::parts(Role::Assistant, self.parts)
        };
        (message, self.finish, self.usage)
    }
}

/// Forwards deltas while the middleware chain awaits the complete response.
struct ModelCall {
    model: Arc<dyn ChatModel>,
    events: Option<mpsc::Sender<AgentEvent>>,
    emitted_text: AtomicBool,
    emitted_reasoning: AtomicBool,
}

#[async_trait::async_trait]
impl middleware::ModelHandler for ModelCall {
    fn has_streamed(&self) -> bool {
        self.emitted_text.load(Ordering::Relaxed) || self.emitted_reasoning.load(Ordering::Relaxed)
    }

    async fn handle(&self, request: ChatRequest) -> Result<ChatResponse, Error> {
        let Some(events) = &self.events else {
            return self.model.chat(&request).await;
        };
        let mut response = StreamedResponse::default();
        let mut stream = self.model.chat_stream(&request);
        while let Some(event) = stream.next().await {
            if let Some(delta) = response.push(event?)? {
                let emitted = match &delta {
                    AgentEvent::Text(_) => &self.emitted_text,
                    AgentEvent::Reasoning(_) => &self.emitted_reasoning,
                    _ => unreachable!("only text and reasoning are forwarded as deltas"),
                };
                events
                    .send(delta)
                    .await
                    .expect("receiver lives for the model call");
                emitted.store(true, Ordering::Relaxed);
            }
        }
        let (message, finish_reason, usage) = response.finish();
        Ok(ChatResponse {
            id: String::new(),
            model: request.model,
            message,
            finish_reason,
            usage,
            inference_speed: None,
        })
    }
}

impl Agent {
    pub(super) fn run(
        &self,
        mode: Mode,
        context: Context,
        mut pending: Vec<Message>,
    ) -> impl Stream<Item = Result<Update, Error>> + Send + '_ {
        async_stream::try_stream! {
            let mut state = self.start_run(context, &pending).await?;
            for middleware in &self.middlewares {
                middleware.before_agent(&mut state).await?;
            }

            let streaming = matches!(mode, Mode::Stream);
            let (events, mut receiver) = if streaming {
                let (tx, rx) = mpsc::channel(1);
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };
            let terminal = Arc::new(ModelCall {
                model: self.model.clone(),
                events,
                emitted_text: AtomicBool::new(false),
                emitted_reasoning: AtomicBool::new(false),
            });
            let model = middleware::model_chain(terminal.clone(), &self.middlewares);
            let mut steps = 0;
            let usage = loop {
                if steps >= self.config.max_steps {
                    Err(Error::MaxStepsExceeded { steps })?;
                }
                for middleware in &self.middlewares {
                    middleware.before_model(&mut state).await?;
                }
                let (request, policy, tools) = self.build_request(&state, steps);
                let response = if let Some(receiver) = &mut receiver {
                    terminal.emitted_text.store(false, Ordering::Relaxed);
                    terminal.emitted_reasoning.store(false, Ordering::Relaxed);
                    let mut call = model.handle(request);
                    // Poll both in this task so dropping the stream cancels the call.
                    let result = loop {
                        let delta = tokio::select! {
                            Some(delta) = receiver.recv() => delta,
                            result = &mut call => break result,
                        };
                        yield Update::Event(delta);
                    };
                    while let Ok(delta) = receiver.try_recv() {
                        yield Update::Event(delta);
                    }
                    let response = result?;
                    // Middleware can supply either field even if the other streamed live.
                    if !terminal.emitted_reasoning.load(Ordering::Relaxed) && !response.reasoning().is_empty() {
                        yield Update::Event(AgentEvent::Reasoning(response.reasoning().to_owned()));
                    }
                    if !terminal.emitted_text.load(Ordering::Relaxed) {
                        let text = response.text();
                        if !text.is_empty() {
                            yield Update::Event(AgentEvent::Text(text.into_owned()));
                        }
                    }
                    response
                } else {
                    model.handle(request).await?
                };
                let (message, reason, usage) = (response.message, response.finish_reason, response.usage);

                let action = policy.resolve(reason.as_ref(), &message.tool_calls);
                if streaming && action.is_err() {
                    yield Update::Usage(usage.clone());
                }
                let action = action?;
                let calls = message.tool_calls.clone();
                record_message(&mut state, &mut pending, message);
                // Expose this call's usage so a middleware can decide on the next
                // step whether to compact.
                if let Some(usage) = usage.clone() {
                    state
                        .context
                        .insert(super::middleware::CompactionUsage(usage));
                }
                for middleware in self.middlewares.iter().rev() {
                    middleware.after_model(&mut state).await?;
                }
                if streaming {
                    yield Update::Usage(usage.clone());
                }

                let mut complete = action == StepAction::Complete;
                if !complete {
                    if streaming {
                        for call in &calls {
                            yield Update::Event(AgentEvent::ToolCall(call.clone()));
                        }
                    }
                    let mut results = BatchResults::new(calls.len());
                    let batch = execute_tool_batch(
                        middleware::tool_chain(tools.clone(), &self.middlewares),
                        calls,
                        self.config.max_concurrent_tool_calls,
                    );
                    futures_util::pin_mut!(batch);
                    while let Some(outcome) = batch.next().await {
                        let result = results.record(outcome, self.config.abort_on_tool_error)?;
                        if streaming {
                            yield Update::Event(result.event());
                        }
                    }

                    let (messages, direct) = results.into_messages(&tools);
                    for message in messages {
                        record_message(&mut state, &mut pending, message);
                    }
                    if let Some(answer) = direct {
                        if streaming && !answer.is_empty() {
                            yield Update::Event(AgentEvent::Text(answer.clone()));
                        }
                        record_message(&mut state, &mut pending, Message::assistant(answer));
                        complete = true;
                    }
                }

                self.persist_step(&state, &mut pending).await?;
                if complete {
                    break usage;
                }
                steps += 1;
            };
            for middleware in self.middlewares.iter().rev() {
                middleware.after_agent(&mut state).await?;
            }
            yield Update::Finished(AgentResult::new(state, usage));
        }
    }

    async fn start_run(
        &self,
        mut context: Context,
        input: &[Message],
    ) -> Result<AgentState, Error> {
        if context.get::<RunId>().is_none() {
            context.insert(RunId(generate_id()));
        }
        // Expose the checkpointer to middlewares that persist compaction state.
        if let Some(cp) = &self.checkpointer {
            context.insert(super::middleware::CompactionCheckpointer(Arc::clone(cp)));
        }

        let mut messages = Vec::new();
        if let Some(cp) = &self.checkpointer
            && let Some(tid) = context.get::<ThreadId>()
        {
            messages.extend(cp.load(&tid.0).await?.into_iter().map(Message::from));
        }

        if let Some(prompt) = &self.system_prompt {
            apply_system_prompt(&mut messages, prompt);
        }
        messages.extend_from_slice(input);
        if !messages
            .first()
            .is_some_and(|message| message.role == Role::System)
        {
            messages.insert(0, Message::system(DEFAULT_SYSTEM_PROMPT));
        }

        Ok(AgentState { messages, context })
    }

    /// Builds the request for one step from the base request.
    fn build_request(
        &self,
        state: &AgentState,
        steps: usize,
    ) -> (ChatRequest, MaxStepsPolicy, ToolSet) {
        let mut request = self.request.clone();
        // Messages hidden by compaction (is_context = false) stay in memory and
        // in the checkpointer for auditing, but are not sent to the model.
        request.messages = state
            .messages
            .iter()
            .filter(|message| message.is_context)
            .cloned()
            .collect();
        if self.max_steps_policy == MaxStepsPolicy::FinalAnswer
            && steps + 1 == self.config.max_steps
        {
            request.tools.clear();
            request.tool_choice = Some(crate::ToolChoice::None);
            // Only amend the outgoing request, never the checkpoint or dynamic prompt.
            if let Some(Message {
                role: Role::System,
                content: Content::Text(text),
                ..
            }) = request.messages.first_mut()
            {
                text.push_str("\n\n");
                text.push_str(FINAL_INSTRUCTION);
            } else {
                request
                    .messages
                    .insert(0, Message::system(FINAL_INSTRUCTION));
            }
            (request, MaxStepsPolicy::FinalAnswer, ToolSet::new())
        } else {
            // Use this same snapshot for dispatch and return_direct after inference.
            let tools = self.tools_snapshot();
            request.tools = tools.specs();
            (request, MaxStepsPolicy::Error, tools)
        }
    }

    /// Persists the new conversation messages accumulated for this step.
    async fn persist_step(
        &self,
        state: &AgentState,
        pending: &mut Vec<Message>,
    ) -> Result<(), Error> {
        if !pending.is_empty()
            && let Some(cp) = &self.checkpointer
            && let Some(tid) = state.context.get::<ThreadId>()
        {
            let run_id = state
                .context
                .get::<RunId>()
                .cloned()
                .unwrap_or_else(|| RunId(generate_id()));
            let stored = pending
                .iter()
                .map(|message| CheckpointMessage::from_message(message, &tid.0, &run_id.0))
                .collect();
            cp.append(&tid.0, stored).await?;
        }
        pending.clear();
        Ok(())
    }
}
const DEFAULT_SYSTEM_PROMPT: &str = "You are a helpful assistant.";

/// Installs the configured system prompt as the first message of `messages`.
///
/// The system prompt always leads the conversation, so it is placed at index 0
/// rather than appended after the history loaded from a
/// [`Checkpointer`](crate::Checkpointer). A leading system message that is
/// already present is replaced in place, so a second run on the same thread
/// does not accumulate a duplicate system message.
fn apply_system_prompt(messages: &mut Vec<Message>, prompt: &str) {
    match messages.first_mut() {
        Some(first) if first.role == Role::System => {
            first.content = Content::Text(prompt.to_string())
        }
        _ => messages.insert(0, Message::system(prompt)),
    }
}

/// Generates a run id. Currently a uuid v7; may be swapped for a shorter id.
fn generate_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Adds a runtime-produced message to the conversation and the pending checkpoint.
fn record_message(state: &mut AgentState, pending: &mut Vec<Message>, message: Message) {
    pending.push(message.clone());
    state.messages.push(message);
}
