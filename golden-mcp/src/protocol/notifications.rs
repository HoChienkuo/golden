//! The notifications MCP peers send without expecting a response.
//!
//! Notifications are opt-in: apart from `notifications/cancelled` and
//! `notifications/progress`, a server only sends what the client asked for on a
//! [`subscriptions/listen`](super::subscriptions) stream.
//!
//! `notifications/message` is deliberately absent: logging was deprecated in
//! protocol version [`PROTOCOL_VERSION`](super::PROTOCOL_VERSION).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::jsonrpc::{Id, Notification};
use super::types::{NotificationMeta, ProgressToken};

/// The notification cancelling an earlier request.
pub const METHOD_CANCELLED: &str = "notifications/cancelled";
/// The notification reporting progress on an in-flight request.
pub const METHOD_PROGRESS: &str = "notifications/progress";
/// The notification announcing that the tool list changed.
pub const METHOD_TOOLS_LIST_CHANGED: &str = "notifications/tools/list_changed";
/// The notification announcing that the prompt list changed.
pub const METHOD_PROMPTS_LIST_CHANGED: &str = "notifications/prompts/list_changed";
/// The notification announcing that the resource list changed.
pub const METHOD_RESOURCES_LIST_CHANGED: &str = "notifications/resources/list_changed";
/// The notification announcing that a subscribed resource changed.
pub const METHOD_RESOURCES_UPDATED: &str = "notifications/resources/updated";
/// The notification confirming a subscription and the types it will carry.
pub const METHOD_SUBSCRIPTIONS_ACKNOWLEDGED: &str = "notifications/subscriptions/acknowledged";

/// The parameters every notification may carry.
///
/// Unlike a request's `_meta`, this one is optional: a notification need not
/// identify a subscription stream.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NotificationParams {
    /// The notification's metadata, when it has any.
    #[serde(default, rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<NotificationMeta>,
}

impl NotificationParams {
    /// Marks these parameters as delivered on the stream opened by `id`.
    pub fn on_stream(mut self, id: Id) -> Self {
        self.meta
            .get_or_insert_with(NotificationMeta::default)
            .subscription_id = Some(id);
        self
    }
}

/// The payload of `notifications/cancelled`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelledParams {
    /// The parameters common to every notification.
    #[serde(flatten)]
    pub params: NotificationParams,
    /// The id of the request being cancelled.
    pub request_id: Id,
    /// Why the request was cancelled, for logging or display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl CancelledParams {
    /// Cancels the request identified by `id`.
    pub fn new(id: Id) -> Self {
        Self {
            params: NotificationParams::default(),
            request_id: id,
            reason: None,
        }
    }

    /// Records why the request was cancelled.
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Encodes this payload as a notification ready to send.
    pub fn into_notification(self) -> Notification {
        notification(METHOD_CANCELLED, &self)
    }
}

/// The payload of `notifications/progress`.
///
/// `progress` and `total` are JSON numbers rather than integers, so a peer may
/// report fractional work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressParams {
    /// The parameters common to every notification.
    #[serde(flatten)]
    pub params: NotificationParams,
    /// The token from the originating request's `_meta`.
    pub progress_token: ProgressToken,
    /// Work done so far. Should increase even when the total is unknown.
    pub progress: f64,
    /// Total work required, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    /// A description of the current step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ProgressParams {
    /// Reports `progress` against the token the caller supplied.
    pub fn new(token: ProgressToken, progress: f64) -> Self {
        Self {
            params: NotificationParams::default(),
            progress_token: token,
            progress,
            total: None,
            message: None,
        }
    }

    /// Sets the total work required.
    pub fn with_total(mut self, total: f64) -> Self {
        self.total = Some(total);
        self
    }

    /// Describes the current step.
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Encodes this payload as a notification ready to send.
    pub fn into_notification(self) -> Notification {
        notification(METHOD_PROGRESS, &self)
    }
}

/// The payload of `notifications/resources/updated`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResourceUpdatedParams {
    /// The parameters common to every notification.
    #[serde(flatten)]
    pub params: NotificationParams,
    /// The resource that changed, possibly below the subscribed URI.
    pub uri: String,
}

impl ResourceUpdatedParams {
    /// Announces that `uri` changed.
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            params: NotificationParams::default(),
            uri: uri.into(),
        }
    }

    /// Encodes this payload as a notification ready to send.
    pub fn into_notification(self) -> Notification {
        notification(METHOD_RESOURCES_UPDATED, &self)
    }
}

/// A notification whose payload carries no fields beyond `_meta`.
///
/// Covers the three `list_changed` notifications, which differ only by method.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListChangedParams {
    /// The parameters common to every notification.
    #[serde(flatten)]
    pub params: NotificationParams,
}

impl ListChangedParams {
    /// Builds a payload with no metadata.
    pub fn new() -> Self {
        Self {
            params: NotificationParams::default(),
        }
    }

    /// Encodes this payload as a `notifications/tools/list_changed`.
    pub fn into_tools_notification(self) -> Notification {
        notification(METHOD_TOOLS_LIST_CHANGED, &self)
    }

    /// Encodes this payload as a `notifications/prompts/list_changed`.
    pub fn into_prompts_notification(self) -> Notification {
        notification(METHOD_PROMPTS_LIST_CHANGED, &self)
    }

    /// Encodes this payload as a `notifications/resources/list_changed`.
    pub fn into_resources_notification(self) -> Notification {
        notification(METHOD_RESOURCES_LIST_CHANGED, &self)
    }
}

impl Default for ListChangedParams {
    fn default() -> Self {
        Self::new()
    }
}

/// A notification this crate understands, or one it does not.
///
/// Decoding never fails on an unfamiliar method: [`Other`](Self::Other) keeps
/// the original so a peer's extensions survive instead of being rejected.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerNotification {
    /// A request was cancelled, or a subscription stream was closed.
    Cancelled(CancelledParams),
    /// Progress on an in-flight request.
    Progress(ProgressParams),
    /// The tool list changed.
    ToolsListChanged(ListChangedParams),
    /// The prompt list changed.
    PromptsListChanged(ListChangedParams),
    /// The resource list changed.
    ResourcesListChanged(ListChangedParams),
    /// A subscribed resource changed.
    ResourceUpdated(ResourceUpdatedParams),
    /// A subscription was established.
    SubscriptionsAcknowledged(super::subscriptions::AcknowledgedParams),
    /// A notification this crate does not model, kept verbatim.
    Other(Notification),
}

impl ServerNotification {
    /// Reads a notification, keeping unfamiliar methods as [`Other`](Self::Other).
    pub fn from_notification(notification: Notification) -> Self {
        let method = notification.method.as_str();
        let decoded = match method {
            METHOD_CANCELLED => decode(&notification).map(Self::Cancelled),
            METHOD_PROGRESS => decode(&notification).map(Self::Progress),
            METHOD_TOOLS_LIST_CHANGED => decode(&notification).map(Self::ToolsListChanged),
            METHOD_PROMPTS_LIST_CHANGED => decode(&notification).map(Self::PromptsListChanged),
            METHOD_RESOURCES_LIST_CHANGED => decode(&notification).map(Self::ResourcesListChanged),
            METHOD_RESOURCES_UPDATED => decode(&notification).map(Self::ResourceUpdated),
            METHOD_SUBSCRIPTIONS_ACKNOWLEDGED => {
                decode(&notification).map(Self::SubscriptionsAcknowledged)
            }
            _ => None,
        };
        decoded.unwrap_or(Self::Other(notification))
    }

    /// The notification's method name.
    pub fn method(&self) -> &str {
        match self {
            Self::Cancelled(_) => METHOD_CANCELLED,
            Self::Progress(_) => METHOD_PROGRESS,
            Self::ToolsListChanged(_) => METHOD_TOOLS_LIST_CHANGED,
            Self::PromptsListChanged(_) => METHOD_PROMPTS_LIST_CHANGED,
            Self::ResourcesListChanged(_) => METHOD_RESOURCES_LIST_CHANGED,
            Self::ResourceUpdated(_) => METHOD_RESOURCES_UPDATED,
            Self::SubscriptionsAcknowledged(_) => METHOD_SUBSCRIPTIONS_ACKNOWLEDGED,
            Self::Other(notification) => &notification.method,
        }
    }

    /// The subscription stream this notification arrived on, if any.
    pub fn subscription_id(&self) -> Option<&Id> {
        let meta = match self {
            Self::Cancelled(p) => p.params.meta.as_ref(),
            Self::Progress(p) => p.params.meta.as_ref(),
            Self::ToolsListChanged(p)
            | Self::PromptsListChanged(p)
            | Self::ResourcesListChanged(p) => p.params.meta.as_ref(),
            Self::ResourceUpdated(p) => p.params.meta.as_ref(),
            Self::SubscriptionsAcknowledged(p) => p.params.meta.as_ref(),
            Self::Other(_) => None,
        };
        meta.and_then(|meta| meta.subscription_id.as_ref())
    }

    /// Re-encodes this notification back into its wire form.
    pub fn into_notification(self) -> Notification {
        match self {
            Self::Cancelled(p) => p.into_notification(),
            Self::Progress(p) => p.into_notification(),
            Self::ToolsListChanged(p) => p.into_tools_notification(),
            Self::PromptsListChanged(p) => p.into_prompts_notification(),
            Self::ResourcesListChanged(p) => p.into_resources_notification(),
            Self::ResourceUpdated(p) => p.into_notification(),
            Self::SubscriptionsAcknowledged(p) => p.into_notification(),
            Self::Other(notification) => notification,
        }
    }
}

/// Decodes a notification's params, treating absent params as an empty object.
fn decode<T: serde::de::DeserializeOwned>(notification: &Notification) -> Option<T> {
    let params = notification.params.clone().unwrap_or_default();
    serde_json::from_value(Value::Object(params)).ok()
}

/// Encodes a payload as a notification, dropping params that serialize to nothing.
fn notification<T: Serialize>(method: &str, params: &T) -> Notification {
    let params = serde_json::to_value(params)
        .ok()
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .filter(|map: &Map<String, Value>| !map.is_empty());
    Notification {
        jsonrpc: super::jsonrpc::Version,
        method: method.to_owned(),
        params,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::jsonrpc::JSONRPC_VERSION;
    use serde_json::json;

    #[test]
    fn cancelled_round_trips_with_a_reason() {
        let params = CancelledParams::new(Id::Number(7)).with_reason("user stopped");
        let notification = params.clone().into_notification();
        assert_eq!(notification.method, METHOD_CANCELLED);

        let wire = serde_json::to_value(&notification).unwrap();
        assert_eq!(wire["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(wire["params"]["requestId"], 7);
        assert_eq!(wire["params"]["reason"], "user stopped");
        assert!(wire.get("id").is_none(), "a notification carries no id");

        match ServerNotification::from_notification(notification) {
            ServerNotification::Cancelled(decoded) => assert_eq!(decoded, params),
            other => panic!("expected a cancellation, got {other:?}"),
        }
    }

    #[test]
    fn progress_keeps_fractional_work_and_the_token() {
        let params = ProgressParams::new(ProgressToken::String("p-1".to_owned()), 0.5)
            .with_total(2.0)
            .with_message("halfway");
        let notification = params.clone().into_notification();
        let wire = serde_json::to_value(&notification).unwrap();
        assert_eq!(wire["params"]["progressToken"], "p-1");
        assert_eq!(wire["params"]["progress"], 0.5);
        assert_eq!(wire["params"]["total"], 2.0);

        match ServerNotification::from_notification(notification) {
            ServerNotification::Progress(decoded) => assert_eq!(decoded, params),
            other => panic!("expected progress, got {other:?}"),
        }
    }

    #[test]
    fn a_numeric_progress_token_survives() {
        let params = ProgressParams::new(ProgressToken::Number(3), 1.0);
        let notification = params.clone().into_notification();
        match ServerNotification::from_notification(notification) {
            ServerNotification::Progress(decoded) => assert_eq!(decoded, params),
            other => panic!("expected progress, got {other:?}"),
        }
    }

    #[test]
    fn list_changed_notifications_differ_only_by_method() {
        let tools = ListChangedParams::new().into_tools_notification();
        assert_eq!(tools.method, METHOD_TOOLS_LIST_CHANGED);
        assert!(tools.params.is_none(), "no params are needed");

        // Absent params must still decode, since `_meta` is optional.
        match ServerNotification::from_notification(tools) {
            ServerNotification::ToolsListChanged(params) => assert!(params.params.meta.is_none()),
            other => panic!("expected a tool list change, got {other:?}"),
        }

        let resources = ListChangedParams::new().into_resources_notification();
        assert!(matches!(
            ServerNotification::from_notification(resources),
            ServerNotification::ResourcesListChanged(_)
        ));
    }

    #[test]
    fn a_subscription_id_is_readable_from_any_payload() {
        let params = ListChangedParams {
            params: NotificationParams::default().on_stream(Id::Number(11)),
        };
        let notification = params.into_tools_notification();
        let wire = serde_json::to_value(&notification).unwrap();
        assert_eq!(
            wire["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
            11
        );

        let decoded = ServerNotification::from_notification(notification);
        assert_eq!(decoded.subscription_id(), Some(&Id::Number(11)));
        assert_eq!(decoded.method(), METHOD_TOOLS_LIST_CHANGED);
    }

    #[test]
    fn an_unknown_method_is_preserved_not_rejected() {
        let notification = Notification::new(
            "com.example/custom",
            json!({ "anything": [1, 2] })
                .as_object()
                .expect("an object literal")
                .clone(),
        );
        let decoded = ServerNotification::from_notification(notification.clone());
        assert_eq!(decoded, ServerNotification::Other(notification));
        assert_eq!(decoded.method(), "com.example/custom");
        assert_eq!(decoded.subscription_id(), None);
    }

    #[test]
    fn a_malformed_known_payload_falls_back_to_other() {
        // `requestId` is required, so this cannot decode as a cancellation.
        let notification = Notification::new(
            METHOD_CANCELLED,
            json!({ "reason": "no id" })
                .as_object()
                .expect("an object literal")
                .clone(),
        );
        assert!(matches!(
            ServerNotification::from_notification(notification),
            ServerNotification::Other(_)
        ));
    }

    #[test]
    fn resource_updated_carries_its_uri() {
        let params = ResourceUpdatedParams::new("file:///a.txt");
        let notification = params.clone().into_notification();
        match ServerNotification::from_notification(notification) {
            ServerNotification::ResourceUpdated(decoded) => assert_eq!(decoded, params),
            other => panic!("expected a resource update, got {other:?}"),
        }
    }
}
