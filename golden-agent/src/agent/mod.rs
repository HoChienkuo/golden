//! A ReAct-style agent that drives a chat model and its tools in a loop.

mod batch;
mod builder;
mod context;
mod engine;
mod metadata;
mod middleware;
mod result;
mod state;
mod tools;

#[cfg(test)]
mod tests;

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use engine::{Mode, Update};
use futures_core::Stream;
use futures_util::StreamExt;

use crate::checkpointer::Checkpointer;
use crate::error::Error;
use crate::llm::chat::{ChatModel, ChatRequest, FinishReason, Message, ToolCall, Usage};
use crate::store::Store;

pub use builder::AgentBuilder;
pub use context::Context;
pub use metadata::{RunId, ThreadId};
pub use middleware::{
    Compacting, CompactionCheckpointer, CompactionUsage, DeterministicSummarizer, DynamicPrompt,
    LlmSummarizer, Middleware, ModelHandler, Retry, SUMMARY_NAME, Summarizer, ToolHandler, Trigger,
    Turn,
};
pub use result::AgentResult;
pub use state::AgentState;
pub use tools::{ToolRegistry, ToolSet};

/// How the agent spends its last permitted model call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MaxStepsPolicy {
    /// Allow tools on every step and report a limit error if another step is needed.
    #[default]
    Error,
    /// Reserve the last step for a tool-free answer, even when the limit is one.
    FinalAnswer,
}

const FINAL_INSTRUCTION: &str = "This is the final step. Do not call tools. Answer the user using the available information. Report completed work and any unfinished items.";

impl MaxStepsPolicy {
    fn resolve(
        self,
        reason: Option<&FinishReason>,
        calls: &[ToolCall],
    ) -> Result<StepAction, Error> {
        let action = resolve_step(reason, calls)?;
        if self == Self::FinalAnswer && action == StepAction::ExecuteTools {
            return Err(Error::InvalidModelResponse(
                "model requested tools during the final answer".into(),
            ));
        }
        Ok(action)
    }
}

/// Runtime configuration for an [`Agent`].
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// The maximum number of model/tool cycles before the run fails.
    pub max_steps: usize,
    /// Whether a failing tool aborts the run instead of being fed back.
    ///
    /// When `true`, the first observed error stops scheduling queued calls.
    /// Side effects of calls already in flight cannot be rolled back.
    /// The step that aborted is not written to the checkpointer: the persisted
    /// history stays at the last completed step, so a resumed thread replays
    /// the failed step instead of a partial one.
    /// When `false` (the default), a tool error becomes a tool message so the
    /// model can react to it.
    pub abort_on_tool_error: bool,
    /// How many tool calls from one model response may run at the same time.
    ///
    /// `1` (the default) runs them sequentially; higher values execute
    /// independent calls concurrently while results still feed back to the
    /// model in the order the model requested them. A value of `0` behaves as
    /// `1`.
    ///
    /// The default is sequential because only the *results* keep the request
    /// order: with a higher limit the calls themselves finish in whatever order,
    /// so two writes that depend on each other can run in reverse.
    pub max_concurrent_tool_calls: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 10,
            abort_on_tool_error: false,
            max_concurrent_tool_calls: 1,
        }
    }
}

/// An event from a streaming agent run.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// A chunk of the model's reasoning (thinking) output.
    ///
    /// Reasoning supplied by middleware after the model finishes can arrive
    /// after text that was already streamed.
    Reasoning(String),
    /// A chunk of assistant text. A `return_direct` tool's nonempty answer
    /// is also emitted here after the tool results.
    Text(String),
    /// A tool call the model requested.
    ToolCall(ToolCall),
    /// A tool finished; `content` holds its result.
    ToolResult {
        /// The tool call that was executed.
        call: ToolCall,
        /// The tool's result.
        content: String,
        /// Whether the call failed and was fed back instead of aborting the run.
        is_error: bool,
    },
    /// The run finished.
    Done,
}

/// A stream of [`AgentEvent`]s produced by [`Agent::stream`].
pub struct AgentStream<'a> {
    inner: Pin<Box<dyn Stream<Item = Result<Update, Error>> + Send + 'a>>,
    usage: Option<Usage>,
}

impl AgentStream<'_> {
    /// Usage of the latest completed model call while polling this stream.
    ///
    /// Returns `None` before a call completes or if the latest completed call
    /// did not report usage.
    pub fn usage(&self) -> Option<&Usage> {
        self.usage.as_ref()
    }
}

impl Stream for AgentStream<'_> {
    type Item = Result<AgentEvent, Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            match std::task::ready!(this.inner.as_mut().poll_next(cx)) {
                Some(Ok(Update::Usage(usage))) => this.usage = usage,
                Some(Ok(Update::Event(event))) => return Poll::Ready(Some(Ok(event))),
                Some(Ok(Update::Finished(_))) => return Poll::Ready(Some(Ok(AgentEvent::Done))),
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
                None => return Poll::Ready(None),
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StepAction {
    Complete,
    ExecuteTools,
}

// Compatible endpoints can omit the reason or report "stop" alongside valid calls.
fn resolve_step(reason: Option<&FinishReason>, calls: &[ToolCall]) -> Result<StepAction, Error> {
    match reason {
        Some(FinishReason::Length) => Err(Error::OutputTruncated),
        Some(FinishReason::ContentFilter) => Err(Error::ContentFiltered),
        Some(FinishReason::ToolCalls) if calls.is_empty() => Err(Error::InvalidModelResponse(
            "tool_calls without any calls".into(),
        )),
        Some(FinishReason::Other(reason)) if reason == "pause_turn" => Err(
            Error::InvalidModelResponse("pause_turn requires continuation".into()),
        ),
        _ if calls.is_empty() => Ok(StepAction::Complete),
        _ => Ok(StepAction::ExecuteTools),
    }
}

/// A ReAct-style agent.
///
/// It calls the model, runs the tools the model requests, feeds the results
/// back, and repeats until the model stops calling tools, a tool declared
/// `return_direct` supplies the final answer, or `max_steps` is reached.
pub struct Agent {
    model: Arc<dyn ChatModel>,
    request: ChatRequest,
    tools: ToolSet,
    tool_registry: Option<ToolRegistry>,
    system_prompt: Option<String>,
    middlewares: Vec<Arc<dyn Middleware>>,
    config: AgentConfig,
    max_steps_policy: MaxStepsPolicy,
    checkpointer: Option<Arc<dyn Checkpointer>>,
    store: Option<Arc<dyn Store>>,
}

impl Agent {
    /// Starts building an agent.
    pub fn builder() -> AgentBuilder {
        AgentBuilder::default()
    }

    /// Runs the agent on a single input message with an empty context.
    pub async fn invoke(&self, input: impl Into<Message>) -> Result<AgentResult, Error> {
        self.invoke_with_context(input, Context::new()).await
    }

    /// Runs the agent on a single input message with the given run context.
    pub async fn invoke_with_context(
        &self,
        input: impl Into<Message>,
        context: Context,
    ) -> Result<AgentResult, Error> {
        self.invoke_messages_with_context([input.into()], context)
            .await
    }

    /// Runs the agent on an existing conversation with an empty context.
    pub async fn invoke_messages(
        &self,
        messages: impl IntoIterator<Item = Message>,
    ) -> Result<AgentResult, Error> {
        self.invoke_messages_with_context(messages, Context::new())
            .await
    }

    /// Runs the agent on an existing conversation with the given run context.
    ///
    /// The conversation starts with a system message. See
    /// [`AgentBuilder::system_prompt`] for how it is selected.
    /// The supplied `context` becomes [`AgentState::context`].
    pub async fn invoke_messages_with_context(
        &self,
        messages: impl IntoIterator<Item = Message>,
        context: Context,
    ) -> Result<AgentResult, Error> {
        let run = self.run(Mode::Invoke, context, messages.into_iter().collect());
        futures_util::pin_mut!(run);
        while let Some(update) = run.next().await {
            if let Update::Finished(result) = update? {
                return Ok(result);
            }
        }
        unreachable!("a successful run always yields its final result")
    }

    /// Streams a run on a single input message with an empty context.
    pub fn stream(&self, input: impl Into<Message>) -> AgentStream<'_> {
        self.stream_with_context(input, Context::new())
    }

    /// Streams a run on a single input message with the given run context.
    pub fn stream_with_context(
        &self,
        input: impl Into<Message>,
        context: Context,
    ) -> AgentStream<'_> {
        self.stream_messages_with_context([input.into()], context)
    }

    /// Streams a run on an existing conversation with an empty context.
    pub fn stream_messages(&self, messages: impl IntoIterator<Item = Message>) -> AgentStream<'_> {
        self.stream_messages_with_context(messages, Context::new())
    }

    /// Streams a run on an existing conversation with the given run context.
    ///
    /// Middleware runs as in [`invoke`](Agent::invoke). Text and reasoning
    /// stream before [`Middleware::wrap_model_call`] sees the final response.
    pub fn stream_messages_with_context(
        &self,
        messages: impl IntoIterator<Item = Message>,
        context: Context,
    ) -> AgentStream<'_> {
        AgentStream {
            inner: Box::pin(self.run(Mode::Stream, context, messages.into_iter().collect())),
            usage: None,
        }
    }

    /// Returns fixed tools, including any store tools. For dynamic tools too,
    /// use [`Self::tools_snapshot`].
    pub fn tools(&self) -> &ToolSet {
        &self.tools
    }

    /// Returns the tools a new step would see. Fixed tools win name collisions.
    pub fn tools_snapshot(&self) -> ToolSet {
        match &self.tool_registry {
            Some(registry) => registry.snapshot().with_static(&self.tools),
            None => self.tools.clone(),
        }
    }

    /// Returns the long-term store, if configured.
    pub fn store(&self) -> Option<&Arc<dyn Store>> {
        self.store.as_ref()
    }
}
