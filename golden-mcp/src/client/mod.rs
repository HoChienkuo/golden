//! The MCP client: consuming remote tools as kernel [`Tool`](crate::Tool) values.
//!
//! [`Client`](crate::client::Client) correlates requests with responses over a
//! [`Connection`](crate::transport::Connection);
//! [`Client::tools`](crate::client::Client::tools) turns each advertisement into
//! a [`RemoteTool`](crate::client::RemoteTool), which implements the kernel tool
//! contract and can be handed straight to an agent's tool set.
//! [`StdioClient`](crate::client::StdioClient) owns a server running as a child
//! process.
//!
//! The dialect is negotiated once per connection: by default the client probes
//! `server/discover` and falls back to the legacy `2025-06-18` `initialize`
//! handshake when the server does not know that method.
//! [`Mode`](crate::client::Mode) pins one revision instead of probing.
//!
//! A call that answers `input_required` is fulfilled through an
//! [`ElicitationHandler`](crate::client::ElicitationHandler) installed with
//! [`Client::with_elicitation`](crate::client::Client::with_elicitation): the
//! client gathers the answers and retries the call, echoing the server's opaque
//! state. Without a handler no elicitation capability is declared, and a server
//! that asks anyway is a protocol error.
//!
//! Discovery and tool listings are cached for as long as the server's `ttlMs`
//! hint keeps them fresh, so a repeated read costs no round trip. Call results
//! are never cached. [`Client::invalidate_cache`](crate::client::Client::invalidate_cache)
//! discards both listings early.
//!
//! Request-scoped progress notifications are delivered to a
//! [`ProgressHandler`](crate::client::ProgressHandler) installed with
//! [`Client::with_progress`](crate::client::Client::with_progress): each call
//! attempt advertises a `progressToken` and the server may report against it
//! until that attempt completes. Without a handler no token is sent.
//!
//! Subscriptions are opened with [`Client::subscribe`](crate::client::Client::subscribe),
//! which returns a [`Subscription`](crate::client::Subscription) yielding the
//! notifications the server pushes on a `subscriptions/listen` stream.
//!
//! Resources, prompts and completions are reached through
//! [`Client::resources`](crate::client::Client::resources),
//! [`Client::prompts`](crate::client::Client::prompts) and
//! [`Client::complete`](crate::client::Client::complete). A resource can be
//! wrapped as a kernel tool with [`RemoteResource`](crate::client::RemoteResource),
//! so an agent reads it like any other tool.
//!
//! ```ignore
//! use golden_mcp::client::StdioClient;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let server = StdioClient::spawn("my-mcp-server", ["--stdio"])?;
//! let tools = server.client().tools().await?;
//! for tool in &tools {
//!     println!("{}", tool.spec().name);
//! }
//! drop(tools);
//! server.shutdown().await?;
//! # Ok(())
//! # }
//! ```

mod cache;
mod discovery;
mod elicitation;
mod negotiation;
mod progress;
mod remote_tool;
mod request;
mod resources;
pub mod subscription;
#[cfg(test)]
mod tests;
mod tools;

pub use crate::transport::stdio::child::StdioClient;
pub use elicitation::ElicitationHandler;
pub use negotiation::Mode;
pub use progress::ProgressHandler;
pub use remote_tool::RemoteTool;
pub use resources::RemoteResource;
pub use subscription::{Subscription, SubscriptionEvent};

use crate::protocol::types::{DiscoverResult, Implementation, Tool as WireTool};
use crate::transport::Connection;
use crate::transport::exchange::Exchange;
use crate::transport::stdio::StdioExchange;
use cache::Cache;
use negotiation::Resolved;
pub(crate) use progress::Progress;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::sync::OnceCell;

/// How long a request waits for its response unless [`Client::with_timeout`] says otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// An MCP client over one connection, speaking either protocol revision.
///
/// Share it as `Arc<Client>` to list tools ([`Client::tools`]) and call them; each
/// returned [`RemoteTool`] holds a clone of the handle. By default the client
/// probes for the stateless revision and falls back to legacy `initialize`
/// negotiation; pin the dialect with [`Client::with_mode`].
pub struct Client {
    exchange: Arc<dyn Exchange>,
    timeout: Duration,
    info: Implementation,
    mode: Mode,
    elicitation: Option<Arc<dyn ElicitationHandler>>,
    /// Where request-scoped progress goes, when a handler is installed.
    progress: Option<Arc<Progress>>,
    resolved: OnceCell<Resolved>,
    /// The last tool listing, while its freshness hint holds.
    tools_cache: Cache<Vec<WireTool>>,
    /// The last discovery answer, while its freshness hint holds.
    discover_cache: Cache<DiscoverResult>,
}

impl Client {
    /// Builds a client over `connection`, spawning its read loop.
    ///
    /// The read half must be `Send + 'static` because the loop runs as a task.
    pub fn new<R>(connection: Connection<R>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        Self::from_exchange(Arc::new(StdioExchange::new(connection)))
    }

    /// Builds a client over an arbitrary transport implementation.
    pub(crate) fn from_exchange(exchange: Arc<dyn Exchange>) -> Self {
        Self {
            exchange,
            timeout: DEFAULT_TIMEOUT,
            info: Implementation::new("golden-mcp", env!("CARGO_PKG_VERSION")),
            mode: Mode::Auto,
            elicitation: None,
            progress: None,
            resolved: OnceCell::new(),
            tools_cache: Cache::new(),
            discover_cache: Cache::new(),
        }
    }

    /// Sets how long each request waits before timing out and cancelling.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the software identity reported in request `_meta` and `initialize`.
    pub fn with_info(mut self, info: Implementation) -> Self {
        self.info = info;
        self
    }

    /// Pins the protocol dialect, skipping [`Mode::Auto`] probing.
    pub fn with_mode(mut self, mode: Mode) -> Self {
        self.mode = mode;
        self
    }

    /// Answers the input a server requests mid-call through `handler`.
    ///
    /// Installing a handler declares the elicitation capability in every
    /// request's `_meta`, which is what permits a server to ask. Without one,
    /// an `input_required` result carrying real requests is a protocol error;
    /// load shedding (state but no requests) is still retried.
    pub fn with_elicitation(mut self, handler: Arc<dyn ElicitationHandler>) -> Self {
        self.elicitation = Some(handler);
        self
    }

    /// Reports progress on calls made through this client to `handler`.
    ///
    /// Calling this method again replaces the previous handler.
    ///
    /// Installing a handler is what opts a call in: each attempt advertises a
    /// `progressToken` in its `_meta`, and the server may then report against
    /// it until that attempt completes. The token is unique to the attempt, so
    /// a retried call (after `input_required`) reports under a fresh token and
    /// the previous one stops being delivered. Without a handler no token is
    /// sent and the server has nothing to report under. The legacy revision
    /// has no `_meta`, so it carries no progress request.
    pub fn with_progress(mut self, handler: Arc<dyn ProgressHandler>) -> Self {
        if let Some(sink) = &self.progress {
            sink.replace_handler(handler);
            return self;
        }
        let sink = Arc::new(Progress::new(handler));
        self.exchange.set_progress(Arc::clone(&sink));
        self.progress = Some(sink);
        self
    }

    /// Discards the cached discovery and tool listings.
    ///
    /// Both are otherwise reused until the server's `ttlMs` hint runs out. Call
    /// this when there is reason to believe the server changed sooner than its
    /// hint promised; the next read fetches again.
    pub fn invalidate_cache(&self) {
        self.tools_cache.clear();
        self.discover_cache.clear();
    }

    /// The transport this client speaks over, for sharing with a [`Subscription`].
    pub(crate) fn exchange(&self) -> Arc<dyn Exchange> {
        Arc::clone(&self.exchange)
    }
}
