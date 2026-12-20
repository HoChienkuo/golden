use crate::Error;
use crate::async_trait;
use crate::client::tools::MAX_INPUT_ROUNDS;
use crate::client::{Client, ElicitationHandler, Mode};
use crate::protocol::jsonrpc::{Message, Response};
use crate::protocol::mrtr::{
    ElicitAction, ElicitParams, ElicitResult, InputRequest, InputRequests, InputRequiredResult,
};
use crate::protocol::types::{
    CacheHint, CallToolResult, DiscoverResult, META_CLIENT_CAPABILITIES, METHOD_CALL_TOOL,
    METHOD_DISCOVER, PROTOCOL_VERSION, ServerCapabilities, ToolsCapability,
};
use crate::transport::{Connection, Frame, Role};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, duplex, split};
use tokio::task::JoinHandle;

/// Everything the peer received, in arrival order, as raw JSON.
type Seen = Arc<Mutex<Vec<Value>>>;

/// Which elicitation mode the peer asks in.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Form,
    Url,
}

/// How the peer behaves, so one implementation covers every branch of the
/// client's retry loop.
#[derive(Clone, Copy)]
struct Peer {
    /// How many calls answer `input_required` before one completes.
    rounds: usize,
    /// Whether the deferred answers carry `inputRequests` or only state.
    shedding: bool,
    /// The elicitation mode requested when not shedding.
    ask: Ask,
    /// The opaque state handed out, if any.
    state: Option<&'static str>,
    /// An input kind this crate does not model, instead of elicitation.
    unmodeled: bool,
}

impl Default for Peer {
    fn default() -> Self {
        Self {
            rounds: 1,
            shedding: false,
            ask: Ask::Form,
            state: Some("opaque-blob"),
            unmodeled: false,
        }
    }
}

/// Records a message so tests can inspect the exact wire shape sent.
fn record<T: Serialize>(seen: &Seen, message: &T) {
    seen.lock()
        .unwrap()
        .push(serde_json::to_value(message).unwrap());
}

/// The result the peer answers a call with on attempt `call` (1-based).
fn answer(peer: Peer, call: usize) -> Value {
    if call > peer.rounds {
        return serde_json::to_value(CallToolResult::text("done")).unwrap();
    }
    let state = peer.state.map(str::to_owned);
    if peer.shedding {
        return serde_json::to_value(InputRequiredResult::shedding(
            peer.state.expect("shedding carries state"),
        ))
        .unwrap();
    }
    let mut requests = InputRequests::new();
    let request = if peer.unmodeled {
        InputRequest::Other(json!({
            "method": "sampling/createMessage",
            "params": { "maxTokens": 16 }
        }))
    } else {
        let params = match peer.ask {
            Ask::Form => ElicitParams::form(
                "Which city?",
                json!({ "type": "object", "properties": { "city": { "type": "string" } } }),
            ),
            Ask::Url => ElicitParams::url("Sign in", "https://example.com/login"),
        };
        InputRequest::Elicit { params }
    };
    requests.insert(format!("ask-{call}"), request);
    serde_json::to_value(InputRequiredResult::new(requests, state)).unwrap()
}

/// A stateless peer: real discovery, then a call that defers `rounds` times.
async fn run_peer<R>(mut connection: Connection<R>, seen: Seen, peer: Peer)
where
    R: AsyncRead + Unpin,
{
    let mut calls = 0;
    while let Some(frame) = connection.recv().await {
        let Frame::Message(Message::Request(request)) = frame else {
            continue;
        };
        record(&seen, &request);
        let id = request.id.clone();
        let result = match request.method.as_str() {
            METHOD_DISCOVER => serde_json::to_value(DiscoverResult::new(
                vec![PROTOCOL_VERSION.to_owned()],
                ServerCapabilities {
                    tools: Some(ToolsCapability { list_changed: None }),
                    ..ServerCapabilities::default()
                },
                CacheHint::no_cache(),
            ))
            .unwrap(),
            METHOD_CALL_TOOL => {
                calls += 1;
                answer(peer, calls)
            }
            other => panic!("unexpected method on the MRTR peer: {other}"),
        };
        connection
            .send(Message::Response(Response::result(id, result)))
            .await
            .unwrap();
    }
}

/// Connects a client to the hand-rolled peer over a duplex pair.
fn peered(
    peer: Peer,
    configure: impl FnOnce(Client) -> Client,
) -> (Arc<Client>, JoinHandle<()>, Seen) {
    let (a, b) = duplex(64 * 1024);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let client = Arc::new(configure(Client::new(Connection::client(ar, aw))));
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let handle = tokio::spawn(run_peer(
        Connection::new(br, bw, Role::Server),
        Arc::clone(&seen),
        peer,
    ));
    (client, handle, seen)
}

/// Answers every elicitation with the same submitted city.
struct City(&'static str);

#[async_trait]
impl ElicitationHandler for City {
    async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
        let mut content = Map::new();
        content.insert("city".to_owned(), json!(self.0));
        Ok(ElicitResult::accept(content))
    }
}

/// Records what it was asked and declines.
struct Decline(Arc<Mutex<Vec<ElicitParams>>>);

#[async_trait]
impl ElicitationHandler for Decline {
    async fn elicit(&self, params: &ElicitParams) -> Result<ElicitResult, Error> {
        self.0.lock().unwrap().push(params.clone());
        Ok(ElicitResult::decline())
    }
}

/// The `tools/call` requests the peer saw, in order.
fn calls(seen: &Seen) -> Vec<Value> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|entry| entry["method"] == METHOD_CALL_TOOL)
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_fulfilled_form_completes_the_call() {
    let (client, handle, seen) = peered(Peer::default(), |c| {
        c.with_elicitation(Arc::new(City("Paris")))
    });
    let result = client.call_tool("book_flight", json!({})).await.unwrap();
    assert!(!result.fields.is_error);
    assert_eq!(result.fields.content[0].as_text(), Some("done"));

    let attempts = calls(&seen);
    assert_eq!(attempts.len(), 2);
    // The first attempt carries neither retry field.
    assert!(attempts[0]["params"].get("inputResponses").is_none());
    assert!(attempts[0]["params"].get("requestState").is_none());
    // The retry echoes the state verbatim and answers under the server's key.
    assert_eq!(attempts[1]["params"]["requestState"], "opaque-blob");
    assert_eq!(
        attempts[1]["params"]["inputResponses"]["ask-1"]["action"],
        "accept"
    );
    assert_eq!(
        attempts[1]["params"]["inputResponses"]["ask-1"]["content"]["city"],
        "Paris"
    );
    // A retry must use a different id, and the arguments are repeated.
    assert_ne!(attempts[0]["id"], attempts[1]["id"]);
    assert_eq!(attempts[0]["params"]["name"], "book_flight");
    assert_eq!(attempts[1]["params"]["name"], "book_flight");

    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn each_round_carries_only_that_round_s_answers() {
    let peer = Peer {
        rounds: 3,
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Rome"))));
    client.call_tool("book_flight", json!({})).await.unwrap();

    let attempts = calls(&seen);
    assert_eq!(attempts.len(), 4);
    for (index, attempt) in attempts.iter().enumerate() {
        if index == 0 {
            assert!(attempt["params"]["inputResponses"].is_null());
            continue;
        }
        // Round N answers ask-N only; earlier keys must not accumulate.
        let answers = attempt["params"]["inputResponses"].as_object().unwrap();
        assert_eq!(answers.len(), 1);
        assert!(answers.contains_key(&format!("ask-{index}")));
    }
    let ids: Vec<_> = attempts.iter().map(|entry| entry["id"].clone()).collect();
    for (index, id) in ids.iter().enumerate() {
        assert!(!ids[..index].contains(id), "retry ids must be fresh");
    }

    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn url_mode_is_offered_to_the_handler() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let peer = Peer {
        ask: Ask::Url,
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, |c| {
        c.with_elicitation(Arc::new(Decline(Arc::clone(&asked))))
    });
    client.call_tool("book_flight", json!({})).await.unwrap();

    let params = asked.lock().unwrap().clone();
    assert_eq!(params.len(), 1);
    assert!(matches!(&params[0], ElicitParams::Url { url, .. }
        if url == "https://example.com/login"));
    let attempts = calls(&seen);
    assert_eq!(
        attempts[1]["params"]["inputResponses"]["ask-1"]["action"],
        "decline"
    );
    assert!(
        attempts[1]["params"]["inputResponses"]["ask-1"]
            .get("content")
            .is_none()
    );

    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn load_shedding_retries_without_a_handler() {
    let peer = Peer {
        rounds: 2,
        shedding: true,
        state: Some("later"),
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, |c| c);
    let result = client.call_tool("book_flight", json!({})).await.unwrap();
    assert_eq!(result.fields.content[0].as_text(), Some("done"));

    let attempts = calls(&seen);
    assert_eq!(attempts.len(), 3);
    for attempt in &attempts[1..] {
        assert_eq!(attempt["params"]["requestState"], "later");
        assert!(attempt["params"].get("inputResponses").is_none());
    }

    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn absent_state_is_not_invented_on_the_retry() {
    let peer = Peer {
        state: None,
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Oslo"))));
    client.call_tool("book_flight", json!({})).await.unwrap();
    let attempts = calls(&seen);
    assert!(attempts[1]["params"].get("requestState").is_none());
    assert_eq!(
        attempts[1]["params"]["inputResponses"]["ask-1"]["action"],
        "accept"
    );
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn real_requests_without_a_handler_are_an_error() {
    let (client, handle, seen) = peered(Peer::default(), |c| c);
    let error = client
        .call_tool("book_flight", json!({}))
        .await
        .expect_err("no handler can gather the input");
    assert!(matches!(error, Error::Protocol { .. }));
    assert!(error.to_string().contains("elicitation"));
    // Nothing is retried: the client cannot answer, so it stops at once.
    assert_eq!(calls(&seen).len(), 1);
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn an_unfulfillable_input_kind_is_an_error() {
    let peer = Peer {
        unmodeled: true,
        ..Peer::default()
    };
    let (client, handle, _seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Bern"))));
    let error = client
        .call_tool("book_flight", json!({}))
        .await
        .expect_err("sampling cannot be fulfilled");
    assert!(error.to_string().contains("cannot fulfill"));
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn endless_asking_hits_the_local_round_trip_bound() {
    let peer = Peer {
        rounds: usize::MAX,
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, |c| c.with_elicitation(Arc::new(City("Lima"))));
    let error = client
        .call_tool("book_flight", json!({}))
        .await
        .expect_err("the peer never finishes");
    match error {
        Error::TooManyRoundTrips { limit } => assert_eq!(limit, MAX_INPUT_ROUNDS),
        other => panic!("expected TooManyRoundTrips, got {other:?}"),
    }
    assert_eq!(calls(&seen).len(), MAX_INPUT_ROUNDS);
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn the_capability_is_declared_only_with_a_handler() {
    let (client, handle, seen) = peered(Peer::default(), |c| {
        c.with_elicitation(Arc::new(City("Cairo")))
    });
    client.call_tool("book_flight", json!({})).await.unwrap();
    for entry in seen.lock().unwrap().iter() {
        let capabilities = &entry["params"]["_meta"][META_CLIENT_CAPABILITIES];
        assert!(capabilities["elicitation"].is_object(), "{entry}");
        assert!(capabilities["elicitation"]["form"].is_object());
        assert!(capabilities["elicitation"]["url"].is_object());
    }
    drop(client);
    handle.await.unwrap();

    let peer = Peer {
        shedding: true,
        state: Some("later"),
        ..Peer::default()
    };
    let (client, handle, seen) = peered(peer, |c| c);
    client.call_tool("book_flight", json!({})).await.unwrap();
    for entry in seen.lock().unwrap().iter() {
        let capabilities = &entry["params"]["_meta"][META_CLIENT_CAPABILITIES];
        assert!(capabilities.get("elicitation").is_none(), "{entry}");
    }
    drop(client);
    handle.await.unwrap();
}

#[tokio::test]
async fn an_unrecognized_result_type_stops_the_loop() {
    // The peer answers a call with a result type this crate cannot honor;
    // the client must reject it rather than retry or read it as complete.
    let (a, b) = duplex(64 * 1024);
    let (ar, aw) = split(a);
    let (br, bw) = split(b);
    let client = Arc::new(
        Client::new(Connection::client(ar, aw))
            .with_mode(Mode::Stateless)
            .with_elicitation(Arc::new(City("Doha"))),
    );
    let handle = tokio::spawn(async move {
        let mut connection = Connection::new(br, bw, Role::Server);
        while let Some(Frame::Message(Message::Request(request))) = connection.recv().await {
            let result = json!({ "resultType": "something_new", "content": [] });
            connection
                .send(Message::Response(Response::result(request.id, result)))
                .await
                .unwrap();
        }
    });
    let error = client
        .call_tool("book_flight", json!({}))
        .await
        .expect_err("an unknown resultType is invalid");
    assert!(error.to_string().contains("something_new"));
    drop(client);
    handle.await.unwrap();
}

/// A handler failure aborts the call instead of retrying with a bad answer.
#[tokio::test]
async fn a_handler_failure_aborts_the_call() {
    struct Broken;

    #[async_trait]
    impl ElicitationHandler for Broken {
        async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
            Err(Error::TransportClosed)
        }
    }

    let (client, handle, seen) = peered(Peer::default(), |c| c.with_elicitation(Arc::new(Broken)));
    let error = client
        .call_tool("book_flight", json!({}))
        .await
        .expect_err("the handler failed");
    assert!(matches!(error, Error::TransportClosed));
    assert_eq!(calls(&seen).len(), 1);
    drop(client);
    handle.await.unwrap();
}

/// The action vocabulary survives the round trip unchanged.
#[tokio::test]
async fn a_cancelled_elicitation_is_reported_as_cancel() {
    struct Cancel;

    #[async_trait]
    impl ElicitationHandler for Cancel {
        async fn elicit(&self, _params: &ElicitParams) -> Result<ElicitResult, Error> {
            Ok(ElicitResult::cancel())
        }
    }

    let (client, handle, seen) = peered(Peer::default(), |c| c.with_elicitation(Arc::new(Cancel)));
    client.call_tool("book_flight", json!({})).await.unwrap();
    let attempts = calls(&seen);
    let answer = &attempts[1]["params"]["inputResponses"]["ask-1"];
    assert_eq!(answer["action"], "cancel");
    assert_eq!(
        serde_json::from_value::<ElicitResult>(answer.clone())
            .unwrap()
            .action,
        ElicitAction::Cancel
    );
    drop(client);
    handle.await.unwrap();
}
