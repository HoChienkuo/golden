//! Context compaction middleware.
//!
//! When the model's context window fills up, older conversation turns are
//! replaced by a single `system` summary message. The replaced rows are hidden
//! with [`Checkpointer::set_context`] rather than deleted, so the full history
//! stays available for auditing and UI display.
//!
//! # How it works
//!
//! A [`Compacting`] middleware is invoked on every model step (`before_model`),
//! checks its [`Trigger`], and — when the trigger fires — folds the oldest
//! turns into a summary produced by a [`Summarizer`]. The summary is appended
//! to `AgentState::messages` as a `Role::System` message and hidden rows are
//! marked `is_context = false`, so the next request (which filters by
//! `is_context`) sees only the summary plus the recent turns.
//!
//! The engine provides the two inputs the middleware needs through
//! [`AgentState::context`]: the previous call's [`CompactionUsage`] and the run's
//! [`CompactionCheckpointer`]. Both are inserted by the engine automatically.
//!
//! # Provider notes
//!
//! The summary is a `Role::System` message. OpenAI-compatible providers
//! (OpenAI, DeepSeek, Ollama, llama.cpp) serialize it mid-conversation as an
//! ordinary `system` message. Anthropic has no mid-conversation system role, so
//! its translator folds every system message into the top-level `system`
//! parameter: the summary joins the top-level prompt there, and a new summary
//! invalidates the prompt cache prefix. Both shapes are correct; only the wire
//! form differs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::middleware::{Middleware, ModelHandler};
use crate::agent::{AgentState, ThreadId};
use crate::checkpointer::{CheckpointMessage, Checkpointer};
use crate::error::Error;
use crate::llm::chat::{ChatRequest, ChatResponse, Message, Role, Usage};

/// The `name` carried by every compaction summary message.
///
/// Used to recognize the summary among ordinary messages when replacing it on
/// a later compaction.
pub const SUMMARY_NAME: &str = "__compaction_summary__";

/// The previous model call's [`Usage`], inserted into [`AgentState::context`]
/// by the engine so a middleware can read [`Usage::prompt_tokens`].
#[derive(Clone, Debug)]
pub struct CompactionUsage(pub Usage);

/// The run's [`Checkpointer`], inserted into [`AgentState::context`] by the
/// engine so a middleware can persist and hide rows.
#[derive(Clone)]
pub struct CompactionCheckpointer(pub Arc<dyn Checkpointer>);

/// When a compaction is triggered.
#[derive(Clone, Debug)]
pub enum Trigger {
    /// Compact only when the model reports a context-overflow error.
    ///
    /// This is the default for [`Compacting::new`]. Use it as a fallback, or
    /// alone when no budget information is available.
    OnError,
    /// Compact when input occupancy reaches this fraction of the context window.
    ///
    /// `Ratio(0.8)` means "compact once 80% of the window is used".
    Ratio(f64),
    /// Compact when the estimated input token count reaches this value.
    Tokens(usize),
    /// Compact when any of the contained triggers fires.
    ///
    /// [`Compacting::default`] uses `Any([Ratio(0.8), OnError])`: the ratio is
    /// the primary trigger and an overflow error is the fallback.
    Any(Vec<Trigger>),
}

impl Trigger {
    fn matches(&self, occupancy: f64, estimated_tokens: u64) -> bool {
        match self {
            Trigger::OnError => false,
            Trigger::Ratio(ratio) => occupancy >= *ratio,
            Trigger::Tokens(limit) => estimated_tokens >= *limit as u64,
            Trigger::Any(triggers) => triggers
                .iter()
                .any(|trigger| trigger.matches(occupancy, estimated_tokens)),
        }
    }
}

/// A contiguous run of messages sharing one `run_id` — one conversation turn.
///
/// Keeping whole turns together prevents a compaction from separating an
/// assistant's `tool_calls` from the `role=tool` message that answers them,
/// which providers reject.
#[derive(Debug, Clone)]
pub struct Turn {
    /// The run that produced these messages, if any.
    pub run_id: Option<String>,
    /// The messages in this turn, in order.
    pub messages: Vec<Message>,
}

/// Produces the summary text that replaces a set of older turns.
///
/// A summarizer only turns history into text; it does not decide when to
/// compact, where to store the result, or how the model is called. See
/// [`DeterministicSummarizer`] for the default implementation.
#[async_trait]
pub trait Summarizer: Send + Sync {
    /// Summarizes `turns`, folding in `existing` when a prior summary exists.
    async fn summarize(&self, turns: &[Turn], existing: Option<&str>) -> Result<String, Error>;
}

/// The default summarizer: deterministic, no model call.
///
/// Renders the turns as a structured outline (objective, tool calls, outcomes).
/// It is cheap, testable, and free of hallucination. Replace it with an
/// LLM-backed [`Summarizer`] when prose summaries are preferred.
#[derive(Debug, Default, Clone)]
pub struct DeterministicSummarizer;

#[async_trait]
impl Summarizer for DeterministicSummarizer {
    async fn summarize(&self, turns: &[Turn], existing: Option<&str>) -> Result<String, Error> {
        let mut out = String::new();
        if let Some(previous) = existing {
            out.push_str("## Previous Summary\n");
            out.push_str(previous.trim());
            out.push_str("\n\n");
        }
        out.push_str("## Objective\n");
        out.push_str(&first_user_text(turns));
        out.push_str("\n\n## Tool Calls\n");
        out.push_str(&tool_call_lines(turns));
        out.push_str("\n## Outcomes\n");
        out.push_str(&outcome_lines(turns));
        Ok(out)
    }
}

/// Replaces older turns with a single `system` summary when the context budget
/// is exceeded, or when the model rejects a request for context overflow.
///
/// See the [module documentation](self) for the overall design.
pub struct Compacting {
    trigger: Trigger,
    keep_recent_turns: usize,
    context_window: u64,
    summarizer: Box<dyn Summarizer>,
    last_usage: Mutex<Option<Usage>>,
    has_summary: AtomicBool,
}

impl Compacting {
    /// Compacts only when the model reports a context-overflow error.
    pub fn new() -> Self {
        Self::with_trigger(Trigger::OnError)
    }

    /// Compacts when input occupancy reaches `ratio` (0.0..=1.0).
    pub fn ratio(ratio: f64) -> Self {
        Self::with_trigger(Trigger::Ratio(ratio))
    }

    fn with_trigger(trigger: Trigger) -> Self {
        Self {
            trigger,
            keep_recent_turns: 2,
            context_window: 0,
            summarizer: Box::new(DeterministicSummarizer),
            last_usage: Mutex::new(None),
            has_summary: AtomicBool::new(false),
        }
    }

    /// Sets how many of the most recent turns are always kept verbatim.
    pub fn keep_recent_turns(mut self, turns: usize) -> Self {
        self.keep_recent_turns = turns;
        self
    }

    /// Sets the model's context window in tokens.
    ///
    /// The ratio and token triggers need this; without it they never fire and
    /// only [`Trigger::OnError`] remains useful.
    pub fn context_window(mut self, tokens: u64) -> Self {
        self.context_window = tokens;
        self
    }

    /// Replaces the default [`DeterministicSummarizer`].
    pub fn summarizer(mut self, summarizer: impl Summarizer + 'static) -> Self {
        self.summarizer = Box::new(summarizer);
        self
    }

    /// Whether the given occupancy and estimate satisfy the configured trigger.
    fn triggered(&self, occupancy: f64, estimated: u64) -> bool {
        self.trigger.matches(occupancy, estimated)
    }
}

impl Default for Compacting {
    /// Uses [`Trigger::Any`] with a 0.8 ratio and the overflow fallback.
    fn default() -> Self {
        Self::with_trigger(Trigger::Any(vec![Trigger::Ratio(0.8), Trigger::OnError]))
    }
}

#[async_trait]
impl Middleware for Compacting {
    async fn before_model(&self, state: &mut AgentState) -> Result<(), Error> {
        // The engine inserts the previous call's usage into the context.
        if let Some(CompactionUsage(usage)) = state.context.get::<CompactionUsage>() {
            *self.last_usage.lock().unwrap() = Some(usage.clone());
        }

        let estimated = estimate_tokens(&state.messages);
        let occupancy = match self.last_usage.lock().unwrap().as_ref() {
            Some(usage) => usage.prompt_tokens as f64 / self.context_window.max(1) as f64,
            None => estimated as f64 / self.context_window.max(1) as f64,
        };

        if self.triggered(occupancy, estimated) {
            self.compact(state).await?;
        }
        Ok(())
    }

    async fn wrap_model_call(
        &self,
        request: ChatRequest,
        next: &dyn ModelHandler,
    ) -> Result<ChatResponse, Error> {
        match next.handle(request.clone()).await {
            Err(error) if is_context_overflow(&error) && !next.has_streamed() => {
                // The threshold is a lagging prediction; catch the overflow that
                // slips through, compact the request, and retry once.
                let mut retry = request;
                self.force_compact(&mut retry).await?;
                next.handle(retry).await
            }
            other => other,
        }
    }
}

impl Compacting {
    /// Compacts the oldest turns of `state` into a single summary message.
    ///
    /// Hidden rows are marked `is_context = false` in memory and through the
    /// checkpointer; the summary is appended as a `Role::System` message.
    async fn compact(&self, state: &mut AgentState) -> Result<(), Error> {
        let visible: Vec<Message> = state
            .messages
            .iter()
            .filter(|message| message.is_context)
            .cloned()
            .collect();
        let turns = group_turns(&visible);
        if turns.len() <= self.keep_recent_turns {
            return Ok(());
        }

        // The leading system prompt is always protected; never compress it.
        let has_leading_system = turns.first().is_some_and(|turn| {
            turn.messages
                .first()
                .is_some_and(|m| m.role == Role::System)
        });
        let protected = usize::from(has_leading_system);

        let split_point = turns.len() - self.keep_recent_turns;
        if split_point <= protected {
            return Ok(());
        }
        let to_compress = &turns[protected..split_point];
        if to_compress.is_empty() {
            return Ok(());
        }

        // Only rows already persisted (id is Some) can be hidden via set_context.
        let hidden_ids: Vec<String> = to_compress
            .iter()
            .flat_map(|turn| turn.messages.iter())
            .filter_map(|message| message.id.clone())
            .collect();

        // Fold any existing summary into the new one, so only one summary
        // survives in the window.
        let existing = existing_summary(to_compress);
        let summary = self
            .summarizer
            .summarize(to_compress, existing.as_deref())
            .await?;

        let checkpointer = state.context.get::<CompactionCheckpointer>().cloned();
        let thread_id = state.context.get::<ThreadId>().cloned();
        if let (Some(CompactionCheckpointer(checkpointer)), Some(ThreadId(tid))) =
            (checkpointer, thread_id)
        {
            // Detach the existing summary and the compressed rows first, then
            // append the new summary, so at most one summary is visible.
            checkpointer.set_context(&tid, &hidden_ids, false).await?;
            checkpointer
                .append(&tid, vec![summary_checkpoint(&summary)])
                .await?;
        }
        self.apply_summary(state, &hidden_ids, &summary);
        self.has_summary.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Rewrites `state.messages`: hides compressed rows and old summaries, then
    /// appends the new summary after the kept turns.
    fn apply_summary(&self, state: &mut AgentState, hidden_ids: &[String], summary: &str) {
        for message in &mut state.messages {
            let is_hidden = message
                .id
                .as_ref()
                .is_some_and(|id| hidden_ids.iter().any(|hidden| hidden == id));
            let is_old_summary = message.name.as_deref() == Some(SUMMARY_NAME);
            if is_hidden || is_old_summary {
                message.is_context = false;
            }
        }

        // Append the new summary at the end; `build_request` filters by
        // `is_context`, so the model sees the summary before the kept turns.
        let mut summary_message = Message::system(summary).name(SUMMARY_NAME);
        summary_message.is_context = true;
        state.messages.push(summary_message);
    }

    /// Compacts a request in place for the overflow fallback.
    async fn force_compact(&self, request: &mut ChatRequest) -> Result<(), Error> {
        let turns = group_turns(&request.messages);
        if turns.len() <= self.keep_recent_turns {
            return Ok(());
        }
        let has_leading_system = turns.first().is_some_and(|turn| {
            turn.messages
                .first()
                .is_some_and(|m| m.role == Role::System)
        });
        let protected = usize::from(has_leading_system);
        let split_point = turns.len() - self.keep_recent_turns;
        if split_point <= protected {
            return Ok(());
        }
        let (to_compress, keep) = turns.split_at(split_point);
        let to_compress = &to_compress[protected..];
        if to_compress.is_empty() {
            return Ok(());
        }
        let existing = existing_summary(to_compress);
        let summary = self
            .summarizer
            .summarize(to_compress, existing.as_deref())
            .await?;

        let mut rebuilt = Vec::new();
        if request
            .messages
            .first()
            .is_some_and(|message| message.role == Role::System)
        {
            rebuilt.push(request.messages[0].clone());
        }
        rebuilt.push(Message::system(&summary).name(SUMMARY_NAME));
        for turn in keep {
            rebuilt.extend(turn.messages.iter().cloned());
        }
        request.messages = rebuilt;
        Ok(())
    }
}

/// Groups visible messages into turns by consecutive `run_id`.
///
/// A leading `system` message is its own turn and never compressed. Messages
/// with the same `run_id` form one turn; a message without a `run_id` is
/// grouped with the immediately preceding turn.
fn group_turns(messages: &[Message]) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    for message in messages {
        // The leading system prompt is protected: it is its own turn.
        if message.role == Role::System && turns.is_empty() {
            turns.push(Turn {
                run_id: None,
                messages: vec![message.clone()],
            });
            continue;
        }

        match message.run_id.as_ref() {
            Some(run_id) => match turns.last_mut() {
                Some(turn) if turn.run_id.as_deref() == Some(run_id.as_str()) => {
                    turn.messages.push(message.clone());
                }
                _ => turns.push(Turn {
                    run_id: Some(run_id.clone()),
                    messages: vec![message.clone()],
                }),
            },
            // Unattributed message: append to the current turn if there is one.
            None => match turns.last_mut() {
                Some(turn) => turn.messages.push(message.clone()),
                None => turns.push(Turn {
                    run_id: None,
                    messages: vec![message.clone()],
                }),
            },
        }
    }
    turns
}

/// Returns the text of a summary inside `turns`, if one is present.
fn existing_summary(turns: &[Turn]) -> Option<String> {
    turns
        .iter()
        .flat_map(|turn| turn.messages.iter())
        .find(|message| message.name.as_deref() == Some(SUMMARY_NAME))
        .map(|message| message.text().into_owned())
}

/// Estimates prompt size in tokens without a tokenizer.
///
/// Assumes roughly three characters per token, which is conservative for Latin
/// text and still reasonable for CJK.
fn estimate_tokens(messages: &[Message]) -> u64 {
    let chars: usize = messages
        .iter()
        .map(|message| message.text().chars().count())
        .sum();
    (chars as u64 / 3).max(1)
}

/// Whether an error reports that the request exceeded the context window.
fn is_context_overflow(error: &Error) -> bool {
    matches!(error, Error::Api { status, message, .. }
    if *status == 400 && {
        let lower = message.to_lowercase();
        lower.contains("context length")
            || lower.contains("context_length_exceeded")
            || lower.contains("prompt is too long")
            || lower.contains("exceeds the maximum")
            || lower.contains("too many tokens")
    })
}

/// Wraps a summary string as a checkpoint row.
fn summary_checkpoint(summary: &str) -> CheckpointMessage {
    let message = Message::system(summary).name(SUMMARY_NAME);
    CheckpointMessage::from_message(&message, "", "")
}

fn first_user_text(turns: &[Turn]) -> String {
    for turn in turns {
        for message in &turn.messages {
            if message.role == Role::User {
                return message.text().chars().take(2000).collect();
            }
        }
    }
    "(unknown)".to_string()
}

fn tool_call_lines(turns: &[Turn]) -> String {
    let mut out = String::new();
    for turn in turns {
        for message in &turn.messages {
            for call in &message.tool_calls {
                let args: String = call.arguments.chars().take(200).collect();
                out.push_str(&format!("- {}({args})\n", call.name));
            }
        }
    }
    if out.is_empty() {
        out.push_str("(none)\n");
    }
    out
}

fn outcome_lines(turns: &[Turn]) -> String {
    let mut out = String::new();
    for turn in turns {
        for message in &turn.messages {
            if message.role == Role::Assistant && !message.text().is_empty() {
                let text: String = message.text().chars().take(500).collect();
                out.push_str(&format!("- {text}\n"));
            }
            if message.role == Role::Tool && message.is_tool_error() {
                out.push_str("- (tool error)\n");
            }
        }
    }
    if out.is_empty() {
        out.push_str("(none)\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Agent;
    use crate::{ChatModel, InMemoryCheckpointer, ThreadId};

    /// Records every request's messages.
    struct RecordingModel {
        requests: Mutex<Vec<Vec<Message>>>,
    }

    impl RecordingModel {
        fn new() -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl ChatModel for RecordingModel {
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
            self.requests.lock().unwrap().push(request.messages.clone());
            Ok(ChatResponse {
                id: "mock".into(),
                model: "mock".into(),
                message: Message::assistant("ok"),
                finish_reason: None,
                usage: Some(Usage {
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                    reasoning_tokens: None,
                }),
                inference_speed: None,
            })
        }

        fn chat_stream(&self, _request: &ChatRequest) -> crate::ChatStream<'_> {
            let message = Message::assistant("ok");
            Box::pin(futures_util::stream::iter(vec![Ok(
                crate::ChatEvent::Text(message.text().into_owned()),
            )]))
        }
    }

    /// A cloneable [`Checkpointer`] that shares one in-memory store, so a test
    /// can hold a handle while the agent owns a copy.
    #[derive(Clone)]
    struct SharedCheckpointer {
        inner: Arc<InMemoryCheckpointer>,
    }

    impl SharedCheckpointer {
        fn new() -> Self {
            Self {
                inner: Arc::new(InMemoryCheckpointer::new()),
            }
        }
    }

    #[async_trait]
    impl Checkpointer for SharedCheckpointer {
        async fn load(&self, thread_id: &str) -> Result<Vec<CheckpointMessage>, Error> {
            self.inner.load(thread_id).await
        }

        async fn append(
            &self,
            thread_id: &str,
            messages: Vec<CheckpointMessage>,
        ) -> Result<(), Error> {
            self.inner.append(thread_id, messages).await
        }

        async fn set_context(
            &self,
            thread_id: &str,
            ids: &[String],
            is_context: bool,
        ) -> Result<(), Error> {
            self.inner.set_context(thread_id, ids, is_context).await
        }
    }

    fn config(threshold: f64, keep: usize) -> Compacting {
        // A tiny window so the heuristic estimate crosses the ratio on the
        // first call (no usage has been recorded yet).
        Compacting::ratio(threshold)
            .context_window(10)
            .keep_recent_turns(keep)
    }

    fn message_at(run: &str, role: Role, text: &str) -> Message {
        Message::new(role, text).with_run_id(run)
    }

    #[tokio::test]
    async fn ratio_trigger_folds_old_turns_into_a_system_summary() {
        let checkpoint = SharedCheckpointer::new();
        let agent = Agent::builder()
            .model(RecordingModel::new())
            .request(ChatRequest::new("mock"))
            .checkpointer(checkpoint.clone())
            .middleware(config(0.5, 1))
            .build()
            .unwrap();

        // Preload a thread with two historical turns.
        let mut context = crate::Context::new();
        context.insert(ThreadId("thread-1".into()));
        checkpoint
            .inner
            .append(
                "thread-1",
                vec![
                    CheckpointMessage::from_message(
                        &message_at("run-1", Role::User, "first question"),
                        "thread-1",
                        "run-1",
                    ),
                    CheckpointMessage::from_message(
                        &message_at("run-1", Role::Assistant, "first answer"),
                        "thread-1",
                        "run-1",
                    ),
                    CheckpointMessage::from_message(
                        &message_at("run-2", Role::User, "second question"),
                        "thread-1",
                        "run-2",
                    ),
                    CheckpointMessage::from_message(
                        &message_at("run-2", Role::Assistant, "second answer"),
                        "thread-1",
                        "run-2",
                    ),
                ],
            )
            .await
            .unwrap();

        let result = agent
            .invoke_with_context(Message::user("third question"), context)
            .await
            .unwrap();

        let visible: Vec<_> = result.messages().iter().filter(|m| m.is_context).collect();
        let summaries = visible
            .iter()
            .filter(|m| m.name.as_deref() == Some(SUMMARY_NAME))
            .count();
        assert_eq!(summaries, 1, "exactly one summary in the visible window");
        let summary = visible
            .iter()
            .find(|m| m.name.as_deref() == Some(SUMMARY_NAME))
            .unwrap();
        assert_eq!(summary.role, Role::System);
        assert!(summary.text().contains("first question"));

        // Hidden rows remain in memory for auditing.
        assert!(
            result
                .messages()
                .iter()
                .any(|m| !m.is_context && m.text().contains("first answer"))
        );

        // The checkpointer hides the replaced rows.
        let loaded = checkpoint.inner.load("thread-1").await.unwrap();
        // The original first-turn rows are hidden. Match on the message text
        // exactly: the summary itself quotes the question text.
        assert!(!loaded.iter().any(
            |m| m.name.as_deref() != Some(SUMMARY_NAME) && m.content.text() == "first question"
        ));
        assert!(
            loaded
                .iter()
                .any(|m| m.name.as_deref() == Some(SUMMARY_NAME))
        );
    }

    #[tokio::test]
    async fn compaction_keeps_leading_system_and_recent_turns_verbatim() {
        let checkpoint = SharedCheckpointer::new();
        let agent = Agent::builder()
            .model(RecordingModel::new())
            .request(ChatRequest::new("mock"))
            .checkpointer(checkpoint.clone())
            .middleware(config(0.5, 1))
            .build()
            .unwrap();

        let mut context = crate::Context::new();
        context.insert(ThreadId("thread-2".into()));
        checkpoint
            .inner
            .append(
                "thread-2",
                vec![
                    CheckpointMessage::from_message(
                        &message_at("run-1", Role::User, "old question"),
                        "thread-2",
                        "run-1",
                    ),
                    CheckpointMessage::from_message(
                        &message_at("run-1", Role::Assistant, "old answer"),
                        "thread-2",
                        "run-1",
                    ),
                ],
            )
            .await
            .unwrap();

        let result = agent
            .invoke_with_context(Message::user("kept question"), context)
            .await
            .unwrap();

        let visible: Vec<_> = result.messages().iter().filter(|m| m.is_context).collect();
        // Leading system prompt is never hidden.
        assert_eq!(visible[0].role, Role::System);
        assert_ne!(visible[0].name.as_deref(), Some(SUMMARY_NAME));
        // The most recent user message is kept verbatim.
        assert!(visible.iter().any(|m| m.text().contains("kept question")));
    }

    #[test]
    fn group_turns_keeps_a_run_together() {
        let messages = vec![
            Message::system("sys"),
            message_at("r1", Role::User, "q"),
            message_at("r1", Role::Tool, "tool"),
            message_at("r2", Role::User, "q2"),
        ];
        let turns = group_turns(&messages);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].messages.len(), 1);
        assert_eq!(turns[1].messages.len(), 2);
        assert_eq!(turns[2].messages.len(), 1);
    }

    #[test]
    fn overflow_matching_is_keyword_based() {
        use reqwest::StatusCode;
        let error = Error::Api {
            status: StatusCode::BAD_REQUEST,
            body: None,
            message: "This model's maximum context length is 128000 tokens".into(),
        };
        assert!(is_context_overflow(&error));

        let unrelated = Error::Api {
            status: StatusCode::BAD_REQUEST,
            body: None,
            message: "invalid tool call".into(),
        };
        assert!(!is_context_overflow(&unrelated));
    }
}
