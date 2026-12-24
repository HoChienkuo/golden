//! `subscriptions/listen`: the server half of the notification stream.
//!
//! The request surface is stateless — one request, one response — but a listen
//! opens a stream instead: the server acknowledges it with
//! `notifications/subscriptions/acknowledged`, then pushes subscribed change
//! notifications until it closes with a [`ListenResult`].
//!
//! [`Server::listen`] splits the two cases. A request that is invalid (unknown
//! version, malformed parameters) answers with an ordinary [`Response`]. A valid
//! one yields a [`ListenStream`], which emits the acknowledgement first, then
//! one notification per subscribed change, and finally the closing result.
//! Transports drive that stream onto whatever they can carry: multiple frames on
//! stdio, an SSE response over HTTP.

use tokio::sync::broadcast;

use super::Server;
use crate::protocol::jsonrpc::{Id, Request, Response, RpcError};
use crate::protocol::notifications::{ListChangedParams, NotificationParams, ServerNotification};
use crate::protocol::subscriptions::{
    AcknowledgedParams, ListenParams, ListenResult, ListenResultMeta, SubscriptionFilter,
};
use crate::protocol::types::{PROTOCOL_VERSION, ResultType};
use serde_json::Value;

/// What a `subscriptions/listen` request resolves to.
pub(crate) enum ListenOutcome {
    /// The request itself was invalid; answer with this single response.
    Rejected(Response),
    /// The stream is open: acknowledge it, then deliver changes.
    Accepted(ListenStream),
}

/// An open subscription: the acknowledgement plus everything it will carry.
///
/// Held by the transport that accepted it. Emitting the acknowledgement first
/// and the closing result last is the caller's job, since only the transport
/// knows how to put several messages on the wire.
pub(crate) struct ListenStream {
    /// The id of the original `subscriptions/listen` request.
    id: Id,
    /// The notification types the client asked for, which bound what is sent.
    filter: SubscriptionFilter,
    /// The server identity echoed in the closing result's `_meta`.
    server_info: Option<crate::protocol::types::Implementation>,
    /// Wakes when the server announces a tool-list change.
    changes: broadcast::Receiver<()>,
}

impl ListenStream {
    /// The notification types the server agreed to honor.
    ///
    /// Every requested type this crate produces is echoed; types it does not
    /// produce (prompts, resources) are dropped, since a server must not send
    /// what it cannot deliver.
    fn honored(&self) -> SubscriptionFilter {
        SubscriptionFilter {
            tools_list_changed: self.filter.tools_list_changed,
            ..SubscriptionFilter::default()
        }
    }

    /// The acknowledgement that opens the stream, as a notification.
    pub(crate) fn acknowledged(&self) -> crate::protocol::jsonrpc::Notification {
        AcknowledgedParams::new(self.id.clone(), self.honored()).into_notification()
    }

    /// Waits for the next subscribed change, or `None` once the stream ends.
    ///
    /// Only subscribed change types are produced: this crate currently has just
    /// `tools/list_changed`, so a filter that did not ask for it yields `None`
    /// immediately (after the acknowledgement), and the stream closes. A
    /// lagging receiver that missed signals still gets a change: the list it
    /// was told to re-read is current regardless of how many signals passed.
    pub(crate) async fn next_change(&mut self) -> Option<ServerNotification> {
        if self.filter.tools_list_changed != Some(true) {
            return None;
        }
        let changed = match self.changes.recv().await {
            Ok(()) => true,
            // One change is as good as many for a re-listing client.
            Err(broadcast::error::RecvError::Lagged(_)) => true,
            Err(broadcast::error::RecvError::Closed) => false,
        };
        changed.then(|| {
            let params = ListChangedParams {
                params: NotificationParams::default().on_stream(self.id.clone()),
            };
            ServerNotification::ToolsListChanged(params)
        })
    }

    /// The result that closes the stream cleanly, carrying the stream id.
    pub(crate) fn closed(&self) -> Response {
        let result = ListenResult {
            meta: ListenResultMeta {
                subscription_id: self.id.clone(),
                server_info: self.server_info.clone(),
                extra: Default::default(),
            },
            result_type: ResultType::complete(),
            extra: Default::default(),
        };
        match serde_json::to_value(result) {
            Ok(value) => Response::result(self.id.clone(), value),
            Err(error) => Response::error(self.id.clone(), RpcError::internal(error.to_string())),
        }
    }
}

impl Server {
    /// Handles a `subscriptions/listen` request: open a stream or reject it.
    ///
    /// The stateless handler ([`Server::handle`]) must not be given a listen
    /// request: it answers one response, while a listen is a stream. This is the
    /// entry point that distinguishes them, returning either a rejection
    /// response or an open [`ListenStream`] to drive.
    pub(crate) fn listen(&self, request: Request) -> ListenOutcome {
        let id = request.id.clone();
        let params: ListenParams = match request
            .params
            .as_ref()
            .map(|map| serde_json::from_value::<ListenParams>(Value::Object(map.clone())))
        {
            Some(Ok(params)) => params,
            Some(Err(error)) => {
                return ListenOutcome::Rejected(Response::error(
                    id,
                    RpcError::invalid_params(error.to_string()),
                ));
            }
            None => {
                return ListenOutcome::Rejected(Response::error(
                    id,
                    RpcError::invalid_params("missing params"),
                ));
            }
        };
        if params.meta.protocol_version != PROTOCOL_VERSION {
            return ListenOutcome::Rejected(Response::error(
                id,
                RpcError::unsupported_version(
                    params.meta.protocol_version.clone(),
                    vec![PROTOCOL_VERSION.to_owned()],
                ),
            ));
        }
        ListenOutcome::Accepted(ListenStream {
            id,
            filter: params.notifications,
            server_info: Some(self.info().clone()),
            changes: self.changes(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::async_trait;
    use crate::protocol::jsonrpc::{Outcome, Request};
    use crate::protocol::notifications::{
        METHOD_SUBSCRIPTIONS_ACKNOWLEDGED, METHOD_TOOLS_LIST_CHANGED,
    };
    use crate::server::Server;
    use crate::tool::{Tool, ToolError, ToolSpec};
    use serde_json::{Map, Value, json};
    use std::sync::Arc;

    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("echo", "Echo.", json!({ "type": "object" }))
        }

        async fn call(&self, _args: Value) -> Result<String, ToolError> {
            Ok(String::new())
        }
    }

    fn server() -> Server {
        Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>]).unwrap()
    }

    fn listen_request(id: i64, filter: SubscriptionFilter) -> Request {
        let params = ListenParams::new(filter);
        let map: Map<String, Value> = serde_json::to_value(params)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        Request::new(
            Id::Number(id),
            crate::protocol::subscriptions::METHOD_LISTEN,
            map,
        )
    }

    #[tokio::test]
    async fn a_listen_opens_a_stream_and_acknowledges_it_first() {
        let server = server();
        let ListenOutcome::Accepted(stream) =
            server.listen(listen_request(1, SubscriptionFilter::tools()))
        else {
            panic!("a valid listen must open a stream");
        };
        let ack = stream.acknowledged();
        assert_eq!(ack.method, METHOD_SUBSCRIPTIONS_ACKNOWLEDGED);
        let decoded = ServerNotification::from_notification(ack);
        assert_eq!(decoded.subscription_id(), Some(&Id::Number(1)));
        match decoded {
            ServerNotification::SubscriptionsAcknowledged(params) => {
                assert_eq!(params.notifications.tools_list_changed, Some(true));
            }
            other => panic!("expected an acknowledgement, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_change_notifies_a_subscribed_stream_with_the_stream_id() {
        let server = Arc::new(server());
        let ListenOutcome::Accepted(mut stream) =
            server.listen(listen_request(7, SubscriptionFilter::tools()))
        else {
            panic!("a valid listen must open a stream");
        };
        server.notify_list_changed();
        let note = stream.next_change().await.expect("one change");
        assert_eq!(note.method(), METHOD_TOOLS_LIST_CHANGED);
        assert_eq!(note.subscription_id(), Some(&Id::Number(7)));
    }

    #[tokio::test]
    async fn a_filter_without_tools_changes_closes_after_the_acknowledgement() {
        let server = Arc::new(server());
        // An empty filter asks for nothing; the stream carries only the ack.
        let ListenOutcome::Accepted(mut stream) =
            server.listen(listen_request(2, SubscriptionFilter::default()))
        else {
            panic!("a valid listen must open a stream");
        };
        server.notify_list_changed();
        assert!(stream.next_change().await.is_none());
    }

    #[tokio::test]
    async fn the_closing_result_carries_the_stream_id_and_complete_type() {
        let server = server();
        let ListenOutcome::Accepted(stream) =
            server.listen(listen_request(9, SubscriptionFilter::tools()))
        else {
            panic!("a valid listen must open a stream");
        };
        let response = stream.closed();
        let Outcome::Result(value) = response.outcome else {
            panic!("the closing result must be a result");
        };
        assert_eq!(value["resultType"], "complete");
        assert_eq!(value["_meta"]["io.modelcontextprotocol/subscriptionId"], 9);
    }

    #[tokio::test]
    async fn an_unsupported_version_rejects_the_stream() {
        let server = server();
        let mut params = ListenParams::new(SubscriptionFilter::tools());
        params.meta.protocol_version = "2025-06-18".to_owned();
        let map = serde_json::to_value(params)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        let request = Request::new(
            Id::Number(1),
            crate::protocol::subscriptions::METHOD_LISTEN,
            map,
        );
        match server.listen(request) {
            ListenOutcome::Rejected(response) => {
                assert!(matches!(response.outcome, Outcome::Error(_)));
            }
            ListenOutcome::Accepted(_) => panic!("an old version must be rejected"),
        }
    }
}
