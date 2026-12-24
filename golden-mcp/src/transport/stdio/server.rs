//! Driving a [`Server`] over a transport.
//!
//! Each request is handled in its own task on a [`JoinSet`], so slow tool calls
//! run concurrently instead of blocking the read loop. Responses go out through
//! the connection's single writer, which keeps them whole. A
//! `notifications/cancelled` aborts the matching task, after which no further
//! message is sent for that request. Read EOF ends the loop; in-flight calls are
//! drained so their responses flush before the write half closes.

use crate::Error;
use crate::protocol::jsonrpc::{Id, Message, Request, Response};
use crate::protocol::legacy::METHOD_PING;
use crate::protocol::notifications::{CancelledParams, METHOD_CANCELLED};
use crate::protocol::subscriptions::METHOD_LISTEN;
use crate::server::legacy::{self, Session};
use crate::server::subscription::ListenOutcome;
use crate::server::{Reporter, Server};
use crate::transport::progress::{PROGRESS_BUFFER, progress_token};
use crate::transport::{Connection, Frame, Sender};
use futures_util::FutureExt;
use serde_json::Value;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

/// Serves `server` over `connection` until the peer closes the read half.
///
/// Returns when EOF is reached and every in-flight call has finished. A write
/// failure surfaces as [`Error::TransportClosed`] from the sending tasks, which
/// simply stops delivering responses; the loop still ends on read EOF.
pub async fn serve<R>(mut connection: Connection<R>, server: Arc<Server>) -> Result<(), Error>
where
    R: AsyncRead + Unpin,
{
    let sender = connection.sender();
    let mut tasks: JoinSet<Id> = JoinSet::new();
    let mut inflight: HashMap<Id, AbortHandle> = HashMap::new();
    // Listen streams live until cancelled or the connection ends; unlike a
    // one-shot call they must not be awaited on EOF, or serve would never return.
    let mut streams: Vec<AbortHandle> = Vec::new();
    let mut session = Session::Open;

    loop {
        tokio::select! {
            incoming = connection.recv() => {
                match incoming {
                    None => break,
                    Some(Frame::Message(Message::Request(request))) => {
                        let id = request.id.clone();

                        // `initialize` transitions the session, so it is answered
                        // inline rather than spawned: later requests must see the
                        // negotiated dialect.
                        if legacy::is_initialize(&request.method) {
                            let (response, next) = legacy::handle_initialize(&server, request);
                            session = next;
                            let _ = sender.send(Message::Response(response)).await;
                            continue;
                        }

                        // Before a dialect is established, only ping and a
                        // stateless-declared request may proceed; a legacy peer
                        // must finish its handshake first.
                        if matches!(session, Session::Open | Session::AwaitingInitialized) {
                            if request.method == METHOD_PING {
                                let _ = sender
                                    .send(Message::Response(legacy::ping_response(id)))
                                    .await;
                                continue;
                            }
                            if session == Session::Open && Session::looks_stateless(&request) {
                                session = Session::Stateless;
                            } else {
                                let _ = sender
                                    .send(Message::Response(legacy::not_initialized(id)))
                                    .await;
                                continue;
                            }
                        }

                        let server = Arc::clone(&server);
                        let sender = sender.clone();
                        let key = id.clone();
                        let dialect = session;
                        let is_listen = request.method == METHOD_LISTEN;
                        let abort = tasks.spawn(async move {
                            let response = AssertUnwindSafe(dispatch(&server, request, dialect, &sender))
                                .catch_unwind().await.unwrap_or_else(|_| Response::error(
                                    id.clone(), crate::protocol::RpcError::internal("request handler panicked")
                                ));
                            let _ = sender.send(Message::Response(response)).await;
                            id
                        });
                        if is_listen {
                            streams.push(abort.clone());
                        }
                        inflight.insert(key, abort);
                    }
                    Some(Frame::Message(Message::Notification(note))) => {
                        if legacy::is_initialized(&note.method) {
                            if session == Session::AwaitingInitialized {
                                session = Session::Legacy;
                            }
                        } else if note.method == METHOD_CANCELLED
                            && let Some(params) = note.params
                            && let Ok(cancelled) =
                                serde_json::from_value::<CancelledParams>(Value::Object(params))
                            && let Some(abort) = inflight.remove(&cancelled.request_id)
                        {
                            abort.abort();
                        }
                    }
                    Some(Frame::Message(Message::Response(_))) => {
                        // A client must not send responses; ignore any that arrive.
                    }
                    Some(frame @ (Frame::ParseError(_) | Frame::InvalidRequest(_))) => {
                        if let Some(response) = frame.into_error_response() {
                            let _ = sender.send(Message::Response(response)).await;
                        }
                    }
                }
            }
            Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok(id) = joined {
                    inflight.remove(&id);
                }
            }
        }
    }

    // Let in-flight calls finish and flush their responses before closing.
    // Listen streams, by contrast, are cancelled: they never finish on their own.
    for handle in streams {
        handle.abort();
    }
    while let Some(joined) = tasks.join_next().await {
        if let Ok(id) = joined {
            inflight.remove(&id);
        }
    }
    Ok(())
}

/// Answers one request, forwarding any progress the tool reports first.
///
/// Progress is only possible for a `tools/call` whose `_meta` carried a token;
/// every other request is answered directly. The notifications are written as
/// they arrive and the response only afterwards, which is the order the protocol
/// requires: progress must stop once the request completes.
///
/// A `subscriptions/listen` is a stream rather than a single answer: the
/// acknowledgement and every change go out as notifications, and the returned
/// response is the closing `ListenResult`. The task keeps running until the
/// peer cancels it (via `notifications/cancelled`) or the connection ends.
async fn dispatch(
    server: &Arc<Server>,
    request: Request,
    dialect: Session,
    sender: &Sender,
) -> Response {
    if dialect == Session::Legacy {
        return legacy::handle_legacy(server, request).await;
    }
    if request.method == METHOD_LISTEN {
        return dispatch_listen(server, request, sender).await;
    }
    let Some(token) = progress_token(&request) else {
        return server.handle(request).await;
    };

    // Bounded so a tool reporting faster than the peer reads applies backpressure
    // rather than growing an unbounded queue.
    let (tx, mut rx) = mpsc::channel(PROGRESS_BUFFER);
    let reporter = Reporter::new(token, tx);
    let handling = server.handle_reported(request, Some(reporter));
    tokio::pin!(handling);

    loop {
        tokio::select! {
            // Bias toward draining: a notification already queued belongs before
            // the response, and `select!` would otherwise pick at random.
            biased;
            note = rx.recv() => match note {
                Some(note) => { let _ = sender.send(Message::Notification(note)).await; }
                // The reporter is dropped when the call ends, closing the channel.
                None => return handling.await,
            },
            response = &mut handling => {
                // Flush whatever the call reported just before finishing.
                while let Ok(note) = rx.try_recv() {
                    let _ = sender.send(Message::Notification(note)).await;
                }
                return response;
            }
        }
    }
}

/// Drives a `subscriptions/listen` stream: acknowledge, push changes, close.
///
async fn dispatch_listen(server: &Arc<Server>, request: Request, sender: &Sender) -> Response {
    match server.listen(request) {
        ListenOutcome::Rejected(response) => response,
        ListenOutcome::Accepted(mut stream) => {
            // The acknowledgement must be the stream's first message.
            let _ = sender
                .send(Message::Notification(stream.acknowledged()))
                .await;
            while let Some(change) = stream.next_change().await {
                if sender
                    .send(Message::Notification(change.into_notification()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            stream.closed()
        }
    }
}

impl Server {
    /// Consumes this server, serving it over `connection` until EOF.
    ///
    /// A convenience wrapper around [`serve`] for the common case of one server
    /// per connection.
    pub async fn run<R>(self, connection: Connection<R>) -> Result<(), Error>
    where
        R: AsyncRead + Unpin,
    {
        serve(connection, Arc::new(self)).await
    }
}

#[cfg(test)]
mod tests;
