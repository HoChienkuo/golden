use crate::Error;
use crate::async_trait;
use crate::client::{Client, DEFAULT_TIMEOUT, Mode, ProgressHandler};
use crate::protocol::jsonrpc::{INVALID_PARAMS, Notification};
use crate::protocol::notifications::ServerNotification;
use crate::protocol::types::{CacheHint, METHOD_DISCOVER, METHOD_LIST_TOOLS};
use crate::server::{Server, serve};
use crate::tool::{Tool, ToolError, ToolSpec};
use crate::transport::exchange::Exchange;
use crate::transport::stdio::StdioExchange;
use crate::transport::{Connection, Role};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{duplex, split};
use tokio::task::JoinHandle;

#[tokio::test]
async fn repeated_cursor_stops_listing() {
    use crate::protocol::{Message, Response};
    use crate::transport::Frame;
    let (a, b) = duplex(4096);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let client = Client::new(Connection::client(ar, aw)).with_mode(Mode::Stateless);
    let mut peer = Connection::server(br, bw);
    let reply = async {
        for _ in 0..2 {
            let Some(Frame::Message(Message::Request(req))) = peer.recv().await else {
                panic!("missing request")
            };
            peer.send(Message::Response(Response::result(
                req.id,
                json!({"tools":[],"nextCursor":"same"}),
            )))
            .await
            .unwrap();
        }
    };
    let (result, ()) = tokio::join!(client.list_tools_wire(), reply);
    assert!(
        matches!(result, Err(Error::Pagination("repeated cursor"))),
        "{result:?}"
    );
}

struct Echo;

#[async_trait]
impl Tool for Echo {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("echo", "Echo text.", json!({ "type": "object" }))
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        Ok(args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }
}

struct Boom;

#[async_trait]
impl Tool for Boom {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("boom", "Always fails.", json!({ "type": "object" }))
    }

    async fn call(&self, _args: Value) -> Result<String, ToolError> {
        Err(ToolError::execution("boom", "exploded"))
    }
}

struct Slow;

#[async_trait]
impl Tool for Slow {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("slow", "Never finishes.", json!({ "type": "object" }))
    }

    async fn call(&self, _args: Value) -> Result<String, ToolError> {
        std::future::pending().await
    }
}

struct Named(&'static str);

#[async_trait]
impl Tool for Named {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(self.0, "A named tool.", json!({ "type": "object" }))
    }

    async fn call(&self, _args: Value) -> Result<String, ToolError> {
        Ok(self.0.to_owned())
    }
}

/// Connects a client to a server over a duplex pair, returning the shared
/// client and the server task handle.
fn connected(server: Server) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
    connected_with(server, DEFAULT_TIMEOUT)
}

/// Like [`connected`], but with an explicit request deadline.
fn connected_with(
    server: Server,
    deadline: Duration,
) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
    connected_builder(server, |client| client.with_timeout(deadline))
}

/// Like [`connected`], but pinning the protocol dialect.
fn connected_mode(server: Server, mode: Mode) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
    connected_builder(server, |client| client.with_mode(mode))
}

/// Builds the duplex pair, applying `configure` before the client is shared.
fn connected_builder(
    server: Server,
    configure: impl FnOnce(Client) -> Client,
) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
    let (a, b) = duplex(64 * 1024);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let client = Arc::new(configure(Client::new(Connection::client(ar, aw))));
    let server_conn = Connection::new(br, bw, Role::Server);
    let handle = tokio::spawn(serve(server_conn, Arc::new(server)));
    (client, handle)
}

/// Like [`connected_builder`], but the caller keeps its own `Arc<Server>` to
/// drive `notify_list_changed` from the test.
fn connected_shared(server: Arc<Server>) -> (Arc<Client>, JoinHandle<Result<(), Error>>) {
    let (a, b) = duplex(64 * 1024);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let client = Arc::new(Client::new(Connection::client(ar, aw)));
    let server_conn = Connection::new(br, bw, Role::Server);
    let handle = tokio::spawn(serve(server_conn, server));
    (client, handle)
}

#[tokio::test]
async fn tools_follows_the_cursor_across_pages() {
    let server = Server::new(vec![
        Arc::new(Named("alpha")) as Arc<dyn Tool>,
        Arc::new(Named("beta")),
        Arc::new(Named("gamma")),
    ])
    .unwrap()
    .with_page_size(1);
    let (client, handle) = connected(server);
    let tools = client.tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
    assert_eq!(names, vec!["alpha", "beta", "gamma"]);
    drop(client);
    drop(tools);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn call_tool_returns_text_and_in_band_errors() {
    let (client, handle) =
        connected(Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>, Arc::new(Boom)]).unwrap());

    let ok = client
        .call_tool("echo", json!({ "text": "hi mcp" }))
        .await
        .unwrap();
    assert!(!ok.fields.is_error);
    assert_eq!(ok.fields.content[0].as_text(), Some("hi mcp"));

    let failed = client.call_tool("boom", json!({})).await.unwrap();
    assert!(failed.fields.is_error);

    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn an_unknown_tool_name_is_a_protocol_error() {
    let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
    let error = client
        .call_tool("nope", json!({}))
        .await
        .expect_err("unknown tool");
    assert!(matches!(
        error,
        Error::Protocol {
            code: INVALID_PARAMS,
            ..
        }
    ));
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_request_times_out_and_is_cancelled() {
    let (client, handle) = connected_with(
        Server::new(vec![Arc::new(Slow)]).unwrap(),
        Duration::from_millis(50),
    );
    let error = client
        .call_tool("slow", json!({}))
        .await
        .expect_err("times out");
    assert!(matches!(error, Error::Timeout));
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn pinned_stateless_mode_skips_negotiation() {
    let (client, handle) =
        connected_mode(Server::new(vec![Arc::new(Echo)]).unwrap(), Mode::Stateless);
    let result = client.discover().await.unwrap();
    assert_eq!(
        result.fields.supported_versions,
        vec![crate::protocol::PROTOCOL_VERSION]
    );
    let ok = client
        .call_tool("echo", json!({ "text": "stateless" }))
        .await
        .unwrap();
    assert_eq!(ok.fields.content[0].as_text(), Some("stateless"));
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn pinned_legacy_mode_lists_calls_and_synthesizes_discover() {
    let (client, handle) = connected_mode(
        Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>, Arc::new(Boom)])
            .unwrap()
            .with_instructions("be concise"),
        Mode::Legacy,
    );

    // `server/discover` does not exist in this revision, so the answer is
    // rebuilt from the cached handshake.
    let discovered = client.discover().await.unwrap();
    assert_eq!(
        discovered.fields.supported_versions,
        vec![crate::protocol::LEGACY_PROTOCOL_VERSION]
    );
    assert!(discovered.fields.capabilities.tools.is_some());
    assert_eq!(
        discovered.fields.instructions.as_deref(),
        Some("be concise")
    );

    let tools = client.tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.spec().name.to_string()).collect();
    assert_eq!(names, vec!["boom", "echo"]);

    let ok = client
        .call_tool("echo", json!({ "text": "legacy" }))
        .await
        .unwrap();
    assert!(!ok.fields.is_error);
    assert_eq!(ok.fields.content[0].as_text(), Some("legacy"));

    let failed = client.call_tool("boom", json!({})).await.unwrap();
    assert!(failed.fields.is_error);

    drop(client);
    drop(tools);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn auto_mode_resolves_stateless_against_our_server() {
    let (client, handle) = connected(Server::new(vec![Arc::new(Echo)]).unwrap());
    let result = client.discover().await.unwrap();
    assert!(result.fields.capabilities.tools.is_some());
    assert_eq!(
        result.fields.supported_versions,
        vec![crate::protocol::PROTOCOL_VERSION]
    );
    let tools = client.tools().await.unwrap();
    assert_eq!(tools.len(), 1);
    drop(client);
    drop(tools);
    handle.await.unwrap().unwrap();
}

/// Counts the methods a client actually puts on the wire.
///
/// Freshness is about round trips avoided, so the assertion has to be on
/// requests sent rather than on the values handed back.
struct Counting {
    inner: Arc<dyn Exchange>,
    seen: Sent,
}

/// The methods a client sent, in order.
type Sent = Arc<std::sync::Mutex<Vec<String>>>;

#[async_trait]
impl Exchange for Counting {
    async fn request(
        &self,
        method: &str,
        params: Map<String, Value>,
        deadline: Duration,
    ) -> Result<Value, Error> {
        self.seen.lock().unwrap().push(method.to_owned());
        self.inner.request(method, params, deadline).await
    }

    async fn notify(&self, notification: Notification) -> Result<(), Error> {
        self.inner.notify(notification).await
    }
}

/// Connects a client whose every request is recorded, over the same duplex
/// pair the other integration tests use.
fn counted(
    server: Server,
    configure: impl FnOnce(Client) -> Client,
) -> (Arc<Client>, Sent, JoinHandle<Result<(), Error>>) {
    let (a, b) = duplex(64 * 1024);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let exchange = Arc::new(Counting {
        inner: Arc::new(StdioExchange::new(Connection::client(ar, aw))),
        seen: Arc::clone(&seen),
    });
    let client = Arc::new(configure(Client::from_exchange(exchange)));
    let handle = tokio::spawn(serve(
        Connection::new(br, bw, Role::Server),
        Arc::new(server),
    ));
    (client, seen, handle)
}

/// How many times `method` was sent.
fn count(seen: &Sent, method: &str) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|sent| *sent == method)
        .count()
}

#[tokio::test]
async fn a_fresh_listing_is_reused_without_another_request() {
    let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
        .unwrap()
        .with_cache_hint(CacheHint {
            ttl_ms: 60_000,
            cache_scope: crate::protocol::types::CacheScope::Public,
        });
    let (client, seen, handle) = counted(server, |c| c);
    let first = client.tools().await.unwrap();
    let second = client.tools().await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second[0].spec().name, "echo");
    assert_eq!(
        count(&seen, METHOD_LIST_TOOLS),
        1,
        "the second listing came from the cache"
    );
    // A cached listing must still produce callable handles.
    assert_eq!(second[0].call(json!({ "text": "hi" })).await.unwrap(), "hi");
    drop(first);
    drop(second);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_zero_ttl_listing_is_fetched_every_time() {
    // The default hint is `no_cache`, so nothing may be reused.
    let (client, seen, handle) = counted(Server::new(vec![Arc::new(Echo)]).unwrap(), |c| c);
    client.tools().await.unwrap();
    client.tools().await.unwrap();
    assert_eq!(count(&seen, METHOD_LIST_TOOLS), 2);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn invalidating_forces_a_refetch() {
    let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
        .unwrap()
        .with_cache_hint(CacheHint {
            ttl_ms: 60_000,
            cache_scope: crate::protocol::types::CacheScope::Private,
        });
    let (client, seen, handle) = counted(server, |c| c);
    client.tools().await.unwrap();
    client.discover().await.unwrap();
    client.invalidate_cache();
    client.tools().await.unwrap();
    client.discover().await.unwrap();
    assert_eq!(count(&seen, METHOD_LIST_TOOLS), 2);
    // The first discovery reuses the fresh probe until invalidation.
    assert_eq!(count(&seen, METHOD_DISCOVER), 2);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn auto_discovery_uses_the_probe_once_even_without_a_ttl() {
    let (client, seen, handle) = counted(Server::new(vec![]).unwrap(), |c| c);
    for n in 1..=2 {
        client.discover().await.unwrap();
        assert_eq!(count(&seen, METHOD_DISCOVER), n);
    }
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_fresh_discovery_is_reused_without_another_request() {
    let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
        .unwrap()
        .with_cache_hint(CacheHint {
            ttl_ms: 60_000,
            cache_scope: crate::protocol::types::CacheScope::Public,
        });
    let (client, seen, handle) = counted(server, |c| c.with_mode(Mode::Stateless));
    let first = client.discover().await.unwrap();
    let second = client.discover().await.unwrap();
    assert_eq!(
        first.fields.supported_versions,
        second.fields.supported_versions
    );
    assert_eq!(count(&seen, METHOD_DISCOVER), 1);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn one_stale_page_makes_the_whole_listing_uncacheable() {
    // Every page carries this server's single hint, so a zero TTL on any of
    // them must defeat caching for the assembled list, not just that page.
    let server = Server::new(vec![
        Arc::new(Named("alpha")) as Arc<dyn Tool>,
        Arc::new(Named("beta")),
    ])
    .unwrap()
    .with_page_size(1);
    let (client, seen, handle) = counted(server, |c| c);
    let tools = client.tools().await.unwrap();
    assert_eq!(tools.len(), 2, "both pages were still fetched");
    client.tools().await.unwrap();
    assert_eq!(
        count(&seen, METHOD_LIST_TOOLS),
        4,
        "two pages per listing, neither listing cached"
    );
    drop(tools);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_cached_listing_survives_as_callable_handles_after_invalidation() {
    let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>])
        .unwrap()
        .with_cache_hint(CacheHint {
            ttl_ms: 60_000,
            cache_scope: crate::protocol::types::CacheScope::Public,
        });
    let (client, _seen, handle) = counted(server, |c| c);
    let held = client.tools().await.unwrap();
    client.invalidate_cache();
    // Handles already handed out keep working: the cache bounds freshness of
    // listings, never the validity of a tool the caller already holds.
    assert_eq!(
        held[0].call(json!({ "text": "still here" })).await.unwrap(),
        "still here"
    );
    drop(held);
    drop(client);
    handle.await.unwrap().unwrap();
}

/// Records the progress updates the client delivers, in arrival order.
struct Recorder(std::sync::Mutex<Vec<(f64, Option<String>)>>);

#[async_trait]
impl ProgressHandler for Recorder {
    async fn progress(&self, update: &crate::protocol::notifications::ProgressParams) {
        self.0
            .lock()
            .unwrap()
            .push((update.progress, update.message.clone()));
    }
}

/// Reports three ordered steps, then answers.
struct Steps;

#[async_trait]
impl Tool for Steps {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("steps", "Reports progress.", json!({ "type": "object" }))
    }

    async fn call(&self, _args: Value) -> Result<String, ToolError> {
        for done in 1..=3 {
            crate::server::report_progress(done as f64, Some(3.0), Some("step")).await;
        }
        Ok("done".to_owned())
    }
}

#[tokio::test]
async fn progress_reaches_the_handler_over_stdio() {
    let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
    let previous = Arc::new(Recorder(Default::default()));
    let server = Server::new(vec![Arc::new(Steps) as Arc<dyn Tool>]).unwrap();
    let (client, handle) = connected_builder(server, |client| {
        client
            .with_progress(previous.clone())
            .with_progress(recorder.clone())
    });

    client.call_tool("steps", json!({})).await.unwrap();

    assert!(previous.0.lock().unwrap().is_empty());
    let seen = recorder.0.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            (1.0, Some("step".to_owned())),
            (2.0, Some("step".to_owned())),
            (3.0, Some("step".to_owned())),
        ]
    );
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn no_handler_means_no_progress_is_reported() {
    // `Steps` reports unconditionally; without a handler installed the
    // client sends no token, so the server has nothing to report under and
    // the call still completes.
    let server = Server::new(vec![Arc::new(Steps) as Arc<dyn Tool>]).unwrap();
    let (client, handle) = connected(server);
    let result = client.call_tool("steps", json!({})).await.unwrap();
    assert_eq!(result.fields.content.len(), 1);
    assert!(!result.fields.is_error);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn ping_is_answered_at_any_point_of_a_legacy_session() {
    let server = Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>]).unwrap();
    let (client, handle) = connected_mode(server, Mode::Legacy);
    // The handshake is not forced by this call: `ping` is legal before
    // `initialize`, so the probe reaches the server untouched.
    client.ping().await.unwrap();
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn ping_is_answered_on_a_stateless_connection_too() {
    // `serve` answers `ping` in every session state, so a legacy probe is
    // harmless even when the connection already speaks the stateless revision.
    let server = Server::new(vec![]).unwrap();
    let (client, handle) = connected_mode(server, Mode::Stateless);
    client.ping().await.unwrap();
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_subscription_acknowledges_then_receives_a_tool_list_change() {
    use crate::client::SubscriptionEvent;
    use crate::protocol::subscriptions::SubscriptionFilter;

    let server = Arc::new(Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>]).unwrap());
    let (client, handle) = connected_shared(Arc::clone(&server));

    let mut subscription = client.subscribe(SubscriptionFilter::tools()).await.unwrap();

    // The acknowledgement is the first event on the stream.
    match subscription.next().await.unwrap() {
        SubscriptionEvent::Notification(ServerNotification::SubscriptionsAcknowledged(params)) => {
            assert_eq!(params.notifications.tools_list_changed, Some(true));
        }
        other => panic!("expected an acknowledgement, got {other:?}"),
    }

    // A change becomes a tools/list_changed notification on the stream.
    server.notify_list_changed();
    match subscription.next().await.unwrap() {
        SubscriptionEvent::Notification(ServerNotification::ToolsListChanged(params)) => {
            assert_eq!(
                params.params.meta.unwrap().subscription_id,
                Some(subscription.id().clone())
            );
        }
        other => panic!("expected a tool list change, got {other:?}"),
    }

    drop(subscription);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_tool_list_change_invalidates_the_cached_listing() {
    use crate::protocol::subscriptions::SubscriptionFilter;

    let server = Arc::new(Server::new(vec![Arc::new(Echo) as Arc<dyn Tool>]).unwrap());
    let (client, handle) = connected_shared(Arc::clone(&server));
    // Prime the cache.
    let listed = client.tools().await.unwrap();
    drop(listed);

    let mut subscription = client.subscribe(SubscriptionFilter::tools()).await.unwrap();
    let _ack = subscription.next().await.unwrap();
    server.notify_list_changed();
    let _change = subscription.next().await.unwrap();

    // Observing the change cleared the cache, so this re-reads rather than
    // returning the stale listing.
    let again = client.tools().await.unwrap();
    assert_eq!(again.len(), 1);

    // Dropping the tool handles matters: each holds an `Arc<Client>`.
    drop(again);
    drop(subscription);
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_subscription_is_refused_in_the_legacy_revision() {
    use crate::protocol::subscriptions::SubscriptionFilter;

    let server = Server::new(vec![]).unwrap();
    let (client, handle) = connected_mode(server, Mode::Legacy);
    let error = client
        .subscribe(SubscriptionFilter::tools())
        .await
        .expect_err("subscriptions/listen is stateless-only");
    assert!(matches!(error, Error::Protocol { .. }), "{error:?}");
    drop(client);
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn resources_prompts_and_completion_round_trip_over_stdio() {
    use crate::protocol::types::{
        ArgumentInfo, CompleteParams, CompletionInfo, Prompt, PromptArgument, PromptMessage,
        Reference, Resource, ResourceContents, ResourceTemplate, Role,
    };
    use crate::server::resources::{CompletionProvider, PromptProvider, ResourceProvider};
    use serde_json::Map;

    struct Docs;
    #[async_trait]
    impl ResourceProvider for Docs {
        fn resources(&self) -> Vec<Resource> {
            vec![Resource::new("file:///readme.md", "readme")]
        }
        fn resource_templates(&self) -> Vec<ResourceTemplate> {
            vec![ResourceTemplate::new("file:///{name}", "file")]
        }
        async fn read(&self, uri: &str) -> Option<Vec<ResourceContents>> {
            (uri == "file:///readme.md").then(|| vec![ResourceContents::text(uri, "# docs")])
        }
    }

    struct Greet;
    #[async_trait]
    impl PromptProvider for Greet {
        fn prompts(&self) -> Vec<Prompt> {
            let mut prompt = Prompt::new("greet");
            prompt.arguments = Some(vec![PromptArgument::new("name")]);
            vec![prompt]
        }
        async fn get_prompt(
            &self,
            name: &str,
            arguments: &Map<String, Value>,
        ) -> Option<Vec<PromptMessage>> {
            (name == "greet").then(|| {
                vec![PromptMessage::text(
                    Role::User,
                    format!(
                        "hello {}",
                        arguments
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("world")
                    ),
                )]
            })
        }
    }

    struct Names;
    #[async_trait]
    impl CompletionProvider for Names {
        async fn complete(&self, params: &CompleteParams) -> CompletionInfo {
            CompletionInfo::new(vec![params.argument.value.clone()])
        }
    }

    let server = Server::new(vec![])
        .unwrap()
        .with_resources(Arc::new(Docs))
        .with_prompts(Arc::new(Greet))
        .with_completions(Arc::new(Names));
    let (client, handle) = connected(server);

    let resources = client.resources().await.unwrap();
    assert_eq!(resources[0].uri, "file:///readme.md");
    assert_eq!(
        client
            .read_resource("file:///readme.md")
            .await
            .unwrap()
            .fields
            .contents[0],
        ResourceContents::text("file:///readme.md", "# docs"),
    );
    assert_eq!(
        client.resource_templates().await.unwrap()[0].uri_template,
        "file:///{name}"
    );

    let prompts = client.prompts().await.unwrap();
    assert_eq!(prompts[0].name, "greet");
    let mut args = serde_json::Map::new();
    args.insert("name".to_owned(), json!("Ada"));
    let prompt = client.get_prompt("greet", args).await.unwrap();
    assert_eq!(
        prompt.fields.messages[0].content.as_text(),
        Some("hello Ada")
    );

    let completion = client
        .complete(CompleteParams::new(
            Reference::prompt("greet"),
            ArgumentInfo::new("name", "Ad"),
        ))
        .await
        .unwrap();
    assert_eq!(completion.values, vec!["Ad"]);

    // A resource can be wrapped as a kernel tool for an agent.
    let tool = crate::client::RemoteResource::new(Arc::clone(&client), &resources[0]);
    assert_eq!(tool.uri(), "file:///readme.md");
    // Dropping the tool handle matters: it holds an `Arc<Client>`.
    drop(tool);

    drop(client);
    handle.await.unwrap().unwrap();
}
