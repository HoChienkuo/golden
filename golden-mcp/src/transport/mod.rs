//! MCP transports. Stdio uses newline-delimited JSON over an asynchronous
//! byte stream. Streamable HTTP uses a POST per message and accepts JSON or SSE.
//! Both expose the same client and server APIs.

pub mod stdio;

pub use stdio::{Connection, Frame, Role, Sender};

#[cfg(feature = "server")]
pub use stdio::stdio_server;

#[cfg(feature = "client")]
pub(crate) mod exchange;
#[cfg(any(feature = "http-client", feature = "http-server"))]
pub(crate) mod http;

#[cfg(feature = "server")]
mod progress {
    use crate::protocol::{
        Request,
        types::{METHOD_CALL_TOOL, ProgressToken},
    };
    /// Backpressure for a tool reporting faster than its peer can read.
    pub(super) const PROGRESS_BUFFER: usize = 32;
    /// The progress token a `tools/call` asked to be reported under.
    pub(super) fn progress_token(request: &Request) -> Option<ProgressToken> {
        if request.method != METHOD_CALL_TOOL {
            return None;
        }
        let params = request.params.as_ref()?;
        let meta = params.get("_meta")?.as_object()?;
        serde_json::from_value(meta.get("progressToken")?.clone()).ok()
    }
}
