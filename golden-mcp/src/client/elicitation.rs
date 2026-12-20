//! Answering a server's request for user input during a tool call.
//!
//! The stateless revision replaces server-initiated requests with the multi
//! round-trip flow: a `tools/call` may answer `resultType: "input_required"`
//! carrying [`InputRequests`](crate::protocol::mrtr::InputRequests). The client
//! gathers the answers and retries the call, echoing the opaque `requestState`
//! verbatim. Nothing is held open between rounds.
//!
//! Elicitation is the only input kind modeled concretely — roots and sampling
//! were deprecated by this revision — so a handler receives
//! [`ElicitParams`] and returns an [`ElicitResult`]. Install one with
//! [`Client::with_elicitation`](super::Client::with_elicitation); without it the
//! client declares no elicitation capability and a server that asks anyway is
//! reported as a protocol error.

use crate::Error;
use crate::async_trait;
use crate::protocol::mrtr::{ElicitParams, ElicitResult};

/// Gathers the user input a server asked for before it can finish a call.
///
/// Implementations decide how to reach the user: render a form, open a URL, or
/// answer from policy. Returning [`ElicitResult::decline`] or
/// [`ElicitResult::cancel`] is a normal answer that the server sees on the retry;
/// returning `Err` aborts the whole call instead.
///
/// ```ignore
/// use std::sync::Arc;
/// use golden_mcp::async_trait;
/// use golden_mcp::client::{Client, ElicitationHandler};
/// use golden_mcp::protocol::mrtr::{ElicitParams, ElicitResult};
/// use golden_mcp::Error;
///
/// struct AutoDecline;
///
/// #[async_trait]
/// impl ElicitationHandler for AutoDecline {
///     async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
///         // A real implementation prompts the user here.
///         Ok(ElicitResult::decline())
///     }
/// }
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let client = Client::http("http://127.0.0.1:8080/mcp")?
///     .with_elicitation(Arc::new(AutoDecline));
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait ElicitationHandler: Send + Sync {
    /// Answers one elicitation, in either form or URL mode.
    async fn elicit(&self, params: &ElicitParams) -> Result<ElicitResult, Error>;
}
