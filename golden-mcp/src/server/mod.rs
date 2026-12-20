//! The MCP server: exposing tools to a host over a transport.
//!
//! [`Server`](crate::server::Server) is the stateless request handler — one
//! request in, one response out, with no session between them.
//! [`serve`](crate::server::serve) drives it over a
//! [`Connection`](crate::transport::Connection), running calls concurrently and
//! honoring cancellation.
//!
//! Only the tool surface is implemented here: `server/discover`, `tools/list`
//! and `tools/call`. Subscription streams and the multi round-trip
//! `input_required` flow are not produced yet; unknown methods are reported as
//! not found.
//!
//! A tool may report progress on a call whose request carried a `progressToken`
//! by awaiting [`report_progress`]; the transports carry
//! those notifications before the response.
//!
//! ```ignore
//! use std::sync::Arc;
//! use golden_mcp::server::{Server, serve};
//! use golden_mcp::transport::stdio_server;
//!
//! # async fn run() -> Result<(), golden_mcp::Error> {
//! let server = Arc::new(Server::from_registered()?);
//! serve(stdio_server(), server).await
//! # }
//! ```

mod handler;
pub(crate) mod legacy;
mod progress;

#[cfg(feature = "http-server")]
pub use crate::transport::http::server as http;
pub use crate::transport::stdio::server::serve;
pub(crate) use progress::Reporter;
pub use progress::report_progress;

use crate::{
    protocol::types::{CacheHint, Implementation},
    tool::{Tool, ToolError, registered_tools},
};
use std::{collections::BTreeMap, sync::Arc};
/// How many tools a page carries unless [`Server::with_page_size`] says otherwise.
const DEFAULT_PAGE_SIZE: usize = 50;

/// A stateless MCP server exposing a fixed set of tools.
///
/// Tools are stored sorted by name, which makes `tools/list` deterministic and
/// `tools/call` lookup cheap. Build one from an injected `Vec<Arc<dyn Tool>>`
/// with [`Server::new`], or from the `#[tool]` registry with
/// [`Server::from_registered`].
pub struct Server {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    info: Implementation,
    instructions: Option<String>,
    page_size: usize,
    cache: CacheHint,
}

impl Server {
    /// Builds a server over `tools`, rejecting duplicate names.
    ///
    /// The tools are sorted by name once here, so listing never depends on the
    /// order they were supplied in.
    pub fn new(tools: Vec<Arc<dyn Tool>>) -> Result<Self, ToolError> {
        let mut map = BTreeMap::new();
        for tool in tools {
            let name = tool.spec().name.to_string();
            if map.insert(name.clone(), tool).is_some() {
                return Err(ToolError::duplicate(name));
            }
        }
        Ok(Self {
            tools: map,
            info: Implementation::new("golden-mcp", env!("CARGO_PKG_VERSION")),
            instructions: None,
            page_size: DEFAULT_PAGE_SIZE,
            cache: CacheHint::no_cache(),
        })
    }

    /// Builds a server from every statically registered `#[tool]`.
    ///
    /// Fails with [`ToolError::Duplicate`] if two registered tools share a name.
    pub fn from_registered() -> Result<Self, ToolError> {
        let tools = registered_tools()?
            .into_iter()
            .map(|definition| Arc::new(definition) as Arc<dyn Tool>)
            .collect();
        Self::new(tools)
    }

    /// Sets the software identity reported in result `_meta`.
    pub fn with_info(mut self, info: Implementation) -> Self {
        self.info = info;
        self
    }

    /// Sets natural-language guidance returned by `server/discover`.
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Sets how many tools each `tools/list` page carries (at least one).
    pub fn with_page_size(mut self, page_size: usize) -> Self {
        self.page_size = page_size.max(1);
        self
    }

    /// Sets the cache hint attached to discovery and listing results.
    pub fn with_cache_hint(mut self, cache: CacheHint) -> Self {
        self.cache = cache;
        self
    }
}
