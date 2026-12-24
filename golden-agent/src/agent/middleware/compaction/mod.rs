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

mod summarizer;
mod trigger;
mod turn;

pub use summarizer::{DeterministicSummarizer, LlmSummarizer, Summarizer};
pub use trigger::Trigger;
pub use turn::Turn;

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

#[cfg(test)]
mod tests;
