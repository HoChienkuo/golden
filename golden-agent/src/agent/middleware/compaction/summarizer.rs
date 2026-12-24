use std::sync::Arc;

use async_trait::async_trait;

use super::turn::Turn;
use crate::error::Error;
use crate::llm::chat::{ChatModel, ChatRequest, Message, Role};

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

/// An LLM-backed summarizer that calls a chat model to write the summary.
///
/// Unlike [`DeterministicSummarizer`], this produces a prose summary. It is
/// still bounded by the same contract: it receives the compressed turns and an
/// optional prior summary, and returns one summary string.
///
/// A dedicated, cheaper model may be supplied; the request's model and sampling
/// options are reused each call, while its messages are replaced.
pub struct LlmSummarizer {
    model: Arc<dyn ChatModel>,
    request: ChatRequest,
    instructions: String,
}

impl LlmSummarizer {
    /// Creates a summarizer that asks `model` to summarize.
    ///
    /// `request` supplies the model name and sampling options; its messages and
    /// tools are ignored.
    pub fn new(model: impl ChatModel + 'static, request: ChatRequest) -> Self {
        Self {
            model: Arc::new(model),
            request,
            instructions: DEFAULT_SUMMARY_INSTRUCTIONS.to_string(),
        }
    }

    /// Creates a summarizer from a shared model handle.
    pub fn shared(model: Arc<dyn ChatModel>, request: ChatRequest) -> Self {
        Self {
            model,
            request,
            instructions: DEFAULT_SUMMARY_INSTRUCTIONS.to_string(),
        }
    }

    /// Replaces the system instructions sent to the model.
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = instructions.into();
        self
    }
}

const DEFAULT_SUMMARY_INSTRUCTIONS: &str = "You summarize earlier conversation history for an AI agent. \
Keep the user's objective, confirmed facts, tool calls and outcomes, and any open items. \
Write a compact plain-text summary; do not invent details that are not in the transcript.";

#[async_trait]
impl Summarizer for LlmSummarizer {
    async fn summarize(&self, turns: &[Turn], existing: Option<&str>) -> Result<String, Error> {
        let mut request = self.request.clone();
        request.tools.clear();
        request.tool_choice = None;
        request.messages.clear();
        request
            .messages
            .push(Message::system(self.instructions.clone()));
        let mut prompt = String::new();
        if let Some(previous) = existing {
            prompt.push_str("# Previous summary\n");
            prompt.push_str(previous.trim());
            prompt.push_str("\n\nExtend the summary with the new turns below.\n\n");
        }
        prompt.push_str("# Conversation to summarize\n");
        prompt.push_str(&transcript(turns));
        request.messages.push(Message::user(prompt));

        let response = self.model.chat(&request).await?;
        let text = response.text().trim().to_string();
        if text.is_empty() {
            return Err(Error::InvalidModelResponse(
                "summarizer returned no text".into(),
            ));
        }
        Ok(text)
    }
}

/// Renders the compressed turns as a plain-text transcript for the model.
fn transcript(turns: &[Turn]) -> String {
    let mut out = String::new();
    for turn in turns {
        for message in &turn.messages {
            match message.role {
                Role::User => {
                    out.push_str(&format!("User: {}\n", message.text()));
                }
                Role::Assistant => {
                    let text = message.text();
                    if !text.is_empty() {
                        out.push_str(&format!("Assistant: {text}\n"));
                    }
                    for call in &message.tool_calls {
                        out.push_str(&format!(
                            "Assistant tool call: {}({})\n",
                            call.name, call.arguments
                        ));
                    }
                }
                Role::Tool => {
                    let mode = if message.is_tool_error() {
                        "error"
                    } else {
                        "result"
                    };
                    out.push_str(&format!("Tool {mode}: {}\n", message.text()));
                }
                Role::System => {}
            }
        }
    }
    out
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
