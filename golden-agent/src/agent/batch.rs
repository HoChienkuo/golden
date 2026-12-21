//! Bounded tool execution. Yield before scheduling more work so callers can abort.
use super::{AgentEvent, ToolHandler, ToolSet};
use crate::{Error, Message, ToolCall};
use futures_core::Stream;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::sync::Arc;

/// One tool call's outcome, tagged with its position in the model's batch.
pub(super) struct ToolOutcome {
    /// Position of the call within the assistant message's `tool_calls`.
    index: usize,
    /// The call that produced this outcome.
    call: ToolCall,
    /// The tool's result, or the error it failed with.
    result: Result<String, Error>,
}

/// Runs a batch of tool calls concurrently — up to `concurrency` in flight —
/// yielding each outcome as soon as its call finishes.
///
/// Outcomes arrive in completion order; [`ToolOutcome::index`] lets callers
/// restore the model's request order afterwards.
pub(super) fn execute_tool_batch(
    tool: Arc<dyn ToolHandler>,
    calls: Vec<ToolCall>,
    concurrency: usize,
) -> impl Stream<Item = ToolOutcome> {
    async_stream::stream! {
        let mut queue = calls.into_iter().enumerate();
        let mut pending = FuturesUnordered::new();

        for (index, call) in queue.by_ref().take(concurrency.max(1)) {
            pending.push(run_tool_call(Arc::clone(&tool), index, call));
        }

        // Only start another call when the consumer asks for the next outcome.
        while let Some(outcome) = pending.next().await {
            yield outcome;
            if let Some((index, call)) = queue.next() {
                pending.push(run_tool_call(Arc::clone(&tool), index, call));
            }
        }
    }
}

/// Runs one tool call, pairing its outcome with its batch position.
async fn run_tool_call(tool: Arc<dyn ToolHandler>, index: usize, call: ToolCall) -> ToolOutcome {
    let result = tool.handle(call.clone()).await;
    ToolOutcome {
        index,
        call,
        result,
    }
}

/// Stores results by request position while exposing each completion immediately.
pub(super) struct BatchResults(Vec<Option<ToolResult>>);

pub(super) struct ToolResult {
    call: ToolCall,
    content: String,
    is_error: bool,
}

impl ToolResult {
    pub(super) fn event(&self) -> AgentEvent {
        AgentEvent::ToolResult {
            call: self.call.clone(),
            content: self.content.clone(),
            is_error: self.is_error,
        }
    }
}

impl BatchResults {
    pub(super) fn new(len: usize) -> Self {
        Self((0..len).map(|_| None).collect())
    }

    /// Propagate failures before the next poll can start a queued call.
    pub(super) fn record(
        &mut self,
        outcome: ToolOutcome,
        abort: bool,
    ) -> Result<&ToolResult, Error> {
        let (content, is_error) = match outcome.result {
            Ok(content) => (content, false),
            Err(error) if abort => return Err(error),
            Err(error) => (format!("Error: {error}"), true),
        };
        Ok(self.0[outcome.index].insert(ToolResult {
            call: outcome.call,
            content,
            is_error,
        }))
    }

    /// Select the first successful direct answer in model order, regardless of timing.
    pub(super) fn into_messages(self, tools: &ToolSet) -> (Vec<Message>, Option<String>) {
        let mut direct = None;
        let mut messages = Vec::with_capacity(self.0.len());
        for ToolResult {
            call,
            content,
            is_error,
        } in self.0.into_iter().flatten()
        {
            if is_error {
                messages.push(Message::tool_error(call.id, content));
            } else {
                if direct.is_none() && returns_direct(tools, &call.name) {
                    direct = Some(direct_answer(&content));
                }
                messages.push(Message::tool(call.id, content));
            }
        }
        (messages, direct)
    }
}

/// Whether the named tool is declared `return_direct`.
fn returns_direct(tools: &ToolSet, name: &str) -> bool {
    tools
        .get(name)
        .is_some_and(|tool| tool.spec().return_direct)
}

/// The user-facing final answer built from a `return_direct` tool result.
///
/// Tool results are JSON-encoded for the model, so a plain string answer is
/// unwrapped here; anything else (numbers, objects) stays as it is.
fn direct_answer(content: &str) -> String {
    serde_json::from_str::<String>(content).unwrap_or_else(|_| content.to_string())
}
