//! `subscriptions/listen`: the long-lived channel carrying notifications.
//!
//! Replaces the old HTTP GET endpoint, so stdio and HTTP behave the same way.
//! Every notification type is opt-in — a server must not send a type the client
//! did not ask for in [`SubscriptionFilter`].
//!
//! The stream stays open until the server tears it down. A graceful teardown
//! answers the original request with [`ListenResult`]; an abrupt transport close
//! carries no response at all.

use serde::{Deserialize, Serialize};

use super::jsonrpc::Id;
use super::notifications::NotificationParams;
use super::types::{MetaObject, RequestMeta, ResultType};

/// The method opening a notification stream.
pub const METHOD_LISTEN: &str = "subscriptions/listen";

/// The `_meta` key identifying the stream, required on a [`ListenResult`].
pub const META_SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

/// The notification types a client opts in to on one stream.
///
/// An empty filter subscribes to nothing, which is valid: the stream then only
/// carries the acknowledgement.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionFilter {
    /// Receive `notifications/tools/list_changed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_list_changed: Option<bool>,
    /// Receive `notifications/prompts/list_changed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts_list_changed: Option<bool>,
    /// Receive `notifications/resources/list_changed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources_list_changed: Option<bool>,
    /// Receive `notifications/resources/updated` for these URIs. Replaces the
    /// former `resources/subscribe` request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_subscriptions: Option<Vec<String>>,
}

impl SubscriptionFilter {
    /// Opts in to tool list changes, the only type this crate's server sends.
    pub fn tools() -> Self {
        Self {
            tools_list_changed: Some(true),
            ..Self::default()
        }
    }

    /// Whether this filter asks for nothing at all.
    pub fn is_empty(&self) -> bool {
        !self.tools_list_changed.unwrap_or(false)
            && !self.prompts_list_changed.unwrap_or(false)
            && !self.resources_list_changed.unwrap_or(false)
            && self
                .resource_subscriptions
                .as_ref()
                .is_none_or(|uris| uris.is_empty())
    }
}

/// The parameters of `subscriptions/listen`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListenParams {
    /// The request's protocol metadata. Required.
    #[serde(rename = "_meta")]
    pub meta: RequestMeta,
    /// The notification types the client opts in to.
    pub notifications: SubscriptionFilter,
}

impl ListenParams {
    /// Opens a stream carrying the types in `filter`.
    pub fn new(filter: SubscriptionFilter) -> Self {
        Self {
            meta: RequestMeta::new(),
            notifications: filter,
        }
    }
}

/// The payload of `notifications/subscriptions/acknowledged`.
///
/// Reports the subset the server agreed to honor: a requested type the server
/// does not support is simply left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AcknowledgedParams {
    /// The parameters common to every notification.
    #[serde(flatten)]
    pub params: NotificationParams,
    /// The notification types the server will actually send.
    pub notifications: SubscriptionFilter,
}

impl AcknowledgedParams {
    /// Acknowledges a stream opened by `id`, honoring `honored`.
    ///
    /// This must be the first message carrying that subscription id.
    pub fn new(id: Id, honored: SubscriptionFilter) -> Self {
        Self {
            params: NotificationParams::default().on_stream(id),
            notifications: honored,
        }
    }

    /// Encodes this payload as a notification ready to send.
    pub fn into_notification(self) -> super::jsonrpc::Notification {
        let params = serde_json::to_value(&self)
            .ok()
            .and_then(|value| match value {
                serde_json::Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        super::jsonrpc::Notification::new(
            super::notifications::METHOD_SUBSCRIPTIONS_ACKNOWLEDGED,
            params,
        )
    }
}

/// The `_meta` of a [`ListenResult`], where the stream id is required.
///
/// Unlike [`ResultMeta`](super::types::ResultMeta), this always identifies the
/// stream being closed, so the field is not optional.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListenResultMeta {
    /// The id of the `subscriptions/listen` request that opened this stream.
    #[serde(rename = "io.modelcontextprotocol/subscriptionId")]
    pub subscription_id: Id,
    /// Identifies the server software, for display and logging only.
    #[serde(
        default,
        rename = "io.modelcontextprotocol/serverInfo",
        skip_serializing_if = "Option::is_none"
    )]
    pub server_info: Option<super::types::Implementation>,
    /// Application-defined metadata, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

/// The result answering `subscriptions/listen` when the server closes it cleanly.
///
/// Deliberately not a [`ResultFields`](super::types::ResultFields): that type's
/// `_meta` is optional and would consume the key before this one could require
/// it. Here `_meta` is mandatory and must carry the stream id, so the whole
/// object is modeled directly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListenResult {
    /// Metadata identifying the stream being closed. Required.
    #[serde(rename = "_meta")]
    pub meta: ListenResultMeta,
    /// How to read this result. Always `complete` for a teardown.
    #[serde(default = "ResultType::complete")]
    pub result_type: ResultType,
    /// Fields this crate does not model, preserved verbatim.
    #[serde(flatten)]
    pub extra: MetaObject,
}

impl ListenResult {
    /// Closes the stream opened by `id`.
    pub fn closed(id: Id) -> Self {
        Self {
            meta: ListenResultMeta {
                subscription_id: id,
                server_info: None,
                extra: MetaObject::new(),
            },
            result_type: ResultType::complete(),
            extra: MetaObject::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::notifications::{METHOD_SUBSCRIPTIONS_ACKNOWLEDGED, ServerNotification};
    use serde_json::json;

    #[test]
    fn listen_params_declare_the_version_and_the_filter() {
        let params = ListenParams::new(SubscriptionFilter::tools());
        let wire = serde_json::to_value(&params).unwrap();
        assert_eq!(
            wire["_meta"]["io.modelcontextprotocol/protocolVersion"],
            super::super::types::PROTOCOL_VERSION
        );
        assert_eq!(wire["notifications"]["toolsListChanged"], true);
        assert!(wire["notifications"].get("promptsListChanged").is_none());
        assert_eq!(
            serde_json::from_value::<ListenParams>(wire).unwrap(),
            params
        );
    }

    #[test]
    fn an_empty_filter_asks_for_nothing() {
        assert!(SubscriptionFilter::default().is_empty());
        assert!(!SubscriptionFilter::tools().is_empty());
        // An explicitly empty URI list is still nothing.
        assert!(
            SubscriptionFilter {
                resource_subscriptions: Some(Vec::new()),
                ..SubscriptionFilter::default()
            }
            .is_empty()
        );
        // A false flag is not a subscription either.
        assert!(
            SubscriptionFilter {
                tools_list_changed: Some(false),
                ..SubscriptionFilter::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn a_uri_subscription_is_not_empty() {
        let filter = SubscriptionFilter {
            resource_subscriptions: Some(vec!["file:///a.txt".to_owned()]),
            ..SubscriptionFilter::default()
        };
        assert!(!filter.is_empty());
        let wire = serde_json::to_value(&filter).unwrap();
        assert_eq!(wire["resourceSubscriptions"], json!(["file:///a.txt"]));
    }

    #[test]
    fn the_acknowledgement_is_the_first_message_on_its_stream() {
        let params = AcknowledgedParams::new(Id::Number(4), SubscriptionFilter::tools());
        let notification = params.clone().into_notification();
        assert_eq!(notification.method, METHOD_SUBSCRIPTIONS_ACKNOWLEDGED);

        let wire = serde_json::to_value(&notification).unwrap();
        assert_eq!(
            wire["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
            4
        );

        let decoded = ServerNotification::from_notification(notification);
        assert_eq!(decoded.subscription_id(), Some(&Id::Number(4)));
        match decoded {
            ServerNotification::SubscriptionsAcknowledged(inner) => assert_eq!(inner, params),
            other => panic!("expected an acknowledgement, got {other:?}"),
        }
    }

    #[test]
    fn an_acknowledgement_may_honor_less_than_was_requested() {
        let requested = SubscriptionFilter {
            tools_list_changed: Some(true),
            prompts_list_changed: Some(true),
            ..SubscriptionFilter::default()
        };
        // The server has no prompts, so it drops that type.
        let honored = SubscriptionFilter::tools();
        let notification =
            AcknowledgedParams::new(Id::Number(1), honored.clone()).into_notification();
        let wire = serde_json::to_value(&notification).unwrap();
        assert!(requested.prompts_list_changed.is_some());
        assert!(
            wire["params"]["notifications"]
                .get("promptsListChanged")
                .is_none()
        );
        assert_eq!(wire["params"]["notifications"]["toolsListChanged"], true);
    }

    #[test]
    fn closing_a_stream_requires_the_subscription_id() {
        let result = ListenResult::closed(Id::String("s-1".to_owned()));
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["resultType"], "complete");
        assert_eq!(
            wire["_meta"]["io.modelcontextprotocol/subscriptionId"],
            "s-1"
        );
        assert_eq!(
            serde_json::from_value::<ListenResult>(wire.clone()).unwrap(),
            result
        );

        // Without the id the result is malformed, unlike other results' `_meta`.
        let mut missing = wire;
        missing["_meta"]
            .as_object_mut()
            .expect("an object")
            .remove(META_SUBSCRIPTION_ID);
        assert!(serde_json::from_value::<ListenResult>(missing).is_err());
    }

    #[test]
    fn a_string_subscription_id_round_trips_through_notifications() {
        let id = Id::String("stream-a".to_owned());
        let notification =
            AcknowledgedParams::new(id.clone(), SubscriptionFilter::tools()).into_notification();
        let decoded = ServerNotification::from_notification(notification);
        assert_eq!(decoded.subscription_id(), Some(&id));
    }
}
