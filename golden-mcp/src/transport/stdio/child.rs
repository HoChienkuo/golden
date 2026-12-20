//! The stdio transport: an MCP server running as a child process.
//!
//! Protocol traffic is the child's stdin/stdout only. Its stderr is forwarded to
//! this process's stderr for diagnostics and is **never** parsed as protocol, as
//! the specification requires.
//!
//! ```ignore
//! let server = StdioClient::spawn("my-mcp-server", ["--stdio"])?;
//! let tools = server.client().tools().await?;
//! // ... hand `tools` to an agent, then drop them before shutting down.
//! drop(tools);
//! server.shutdown().await;
//! ```

use std::ffi::OsStr;
use std::io;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use crate::client::Client;
use crate::transport::Connection;

/// How long [`StdioClient::shutdown`] waits for the child to exit on its own.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

impl Client {
    /// Spawns `program` as an MCP stdio server and connects a client to it.
    ///
    /// The child's stdin and stdout carry protocol frames; its stderr is
    /// forwarded to this process's stderr as diagnostics. The child is killed if
    /// the returned handle is dropped without [`StdioClient::shutdown`].
    ///
    /// Must be called from within a Tokio runtime.
    pub fn spawn_stdio<I, S>(program: impl AsRef<OsStr>, args: I) -> io::Result<StdioClient>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        StdioClient::spawn(program, args)
    }
}

/// A client together with the child process serving it.
///
/// Keeping the child here means the process cannot outlive its owner by accident.
/// For a graceful exit, drop every [`RemoteTool`](crate::client::RemoteTool) and the
/// [`Client`] handle first: they hold `Arc<Client>` clones, and the last one
/// closing the write half is what sends the child stdin EOF.
pub struct StdioClient {
    client: Arc<Client>,
    child: Child,
}

impl StdioClient {
    /// Spawns `program` with `args` and connects a client over its pipes.
    ///
    /// Must be called from within a Tokio runtime: the connection's writer and
    /// the stderr forwarder run as spawned tasks.
    pub fn spawn<I, S>(program: impl AsRef<OsStr>, args: I) -> io::Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Self::spawn_with(program, args, |client| client)
    }

    /// Spawns `program` with `args`, configuring the client before it is shared.
    ///
    /// [`Client`]'s builders consume `self`, so they must run before the handle
    /// is wrapped in an `Arc`; this is the hook for them. Use it to pin the
    /// protocol dialect or set a timeout:
    ///
    /// ```ignore
    /// use golden_mcp::client::{Mode, StdioClient};
    ///
    /// let server = StdioClient::spawn_with("my-mcp-server", ["--stdio"], |c| {
    ///     c.with_mode(Mode::Legacy)
    /// })?;
    /// ```
    ///
    /// Must be called from within a Tokio runtime: the connection's writer and
    /// the stderr forwarder run as spawned tasks.
    pub fn spawn_with<I, S>(
        program: impl AsRef<OsStr>,
        args: I,
        configure: impl FnOnce(Client) -> Client,
    ) -> io::Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;

        let stdin = child.stdin.take().expect("stdin was piped");
        let stdout = child.stdout.take().expect("stdout was piped");
        let stderr = child.stderr.take().expect("stderr was piped");

        // Diagnostics only: stderr must never be interpreted as protocol.
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("[mcp server] {line}");
            }
        });

        let client = Arc::new(configure(Client::new(Connection::client(stdout, stdin))));
        Ok(Self { client, child })
    }

    /// The shared client handle, for listing and calling remote tools.
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Closes the connection and waits for the child to exit.
    ///
    /// Drops this handle's client reference, then gives the child
    /// a short grace period to notice stdin EOF before killing it. If other
    /// `Arc<Client>` clones are still alive the write half stays open, so the
    /// child will not see EOF and is killed once the grace period expires.
    pub async fn shutdown(mut self) -> io::Result<()> {
        drop(self.client);
        match timeout(SHUTDOWN_GRACE, self.child.wait()).await {
            Ok(status) => {
                status?;
            }
            Err(_) => self.child.kill().await?,
        }
        Ok(())
    }
}
