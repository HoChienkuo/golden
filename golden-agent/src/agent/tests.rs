use std::sync::{Arc, Mutex};

use crate::{
    Agent, AgentEvent, AgentState, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream,
    CheckpointMessage, Checkpointer, Context, DynamicPrompt, Error, FallbackModel,
    InMemoryCheckpointer, Message, Role, ThreadId, ToolCall, ToolError, ToolSet, Usage,
};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::json;

struct EchoSystemPrompt;

#[async_trait]
impl ChatModel for EchoSystemPrompt {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let system = &request.messages[0];
        assert_eq!(system.role, Role::System);
        Ok(ChatResponse {
            id: "mock".into(),
            model: "mock".into(),
            message: Message::assistant(system.text()),
            finish_reason: None,
            usage: Some(usage()),
            inference_speed: None,
        })
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let system = &request.messages[0];
        assert_eq!(system.role, Role::System);
        let event = ChatEvent::Text(system.text().into_owned());
        Box::pin(futures_util::stream::iter([
            Ok(event),
            Ok(ChatEvent::Usage(usage())),
        ]))
    }
}

fn usage() -> Usage {
    Usage {
        prompt_tokens: 33_000,
        completion_tokens: 100,
        total_tokens: 33_100,
        reasoning_tokens: None,
    }
}

#[tokio::test]
async fn default_prompt_preserves_an_existing_leading_system_message() {
    let agent = Agent::builder()
        .model(EchoSystemPrompt)
        .request(ChatRequest::new("mock"))
        .build()
        .unwrap();

    let result = agent.invoke(Message::user("hello")).await.unwrap();
    assert_eq!(result.text(), "You are a helpful assistant.");
    assert_eq!(result.usage(), Some(&usage()));

    let result = agent
        .invoke_messages([Message::system("custom"), Message::user("hello")])
        .await
        .unwrap();
    assert_eq!(result.text(), "custom");
}

#[derive(Clone, Default)]
struct RecordingModel {
    calls: Arc<Mutex<Vec<usize>>>,
}

#[async_trait]
impl ChatModel for RecordingModel {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        self.record(request);
        Ok(ChatResponse {
            id: "mock".into(),
            model: "mock".into(),
            message: Message::assistant("done"),
            finish_reason: None,
            usage: Some(usage()),
            inference_speed: None,
        })
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        self.record(request);
        let first = {
            let calls = self.calls.lock().expect("calls mutex poisoned");
            calls.len() == 1
        };
        let events = if first {
            vec![
                Ok(ChatEvent::Text("thinking".into())),
                Ok(ChatEvent::ToolCall(ToolCall {
                    id: "call-1".into(),
                    name: "calculate".into(),
                    arguments: json!({ "result": 36 }).to_string(),
                })),
                Ok(ChatEvent::Usage(usage())),
            ]
        } else {
            vec![Ok(ChatEvent::Text("extra model call".into()))]
        };
        Box::pin(futures_util::stream::iter(events))
    }
}

impl RecordingModel {
    fn record(&self, request: &ChatRequest) {
        let mut calls = self.calls.lock().expect("calls mutex poisoned");
        calls.push(request.messages.len());
    }
}

#[tokio::test]
async fn stream_emits_direct_answer_after_tool_result_then_stops() {
    let model = RecordingModel::default();
    let agent = Agent::builder()
        .model(model.clone())
        .request(ChatRequest::new("mock"))
        .tools(ToolSet::new().with_tool(CalculateTool))
        .build()
        .unwrap();

    let mut stream = agent.stream(Message::user("what is 12 * 3?"));
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        AgentEvent::Text("thinking".into())
    );
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        AgentEvent::ToolCall(ToolCall {
            id: "call-1".into(),
            name: "calculate".into(),
            arguments: json!({ "result": 36 }).to_string(),
        })
    );
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        AgentEvent::ToolResult {
            call: ToolCall {
                id: "call-1".into(),
                name: "calculate".into(),
                arguments: json!({ "result": 36 }).to_string(),
            },
            content: "{\"result\":36}".into(),
            is_error: false,
        }
    );
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        AgentEvent::Text(r#"{"result":36}"#.into())
    );
    assert_eq!(stream.next().await.unwrap().unwrap(), AgentEvent::Done);
    assert!(stream.next().await.is_none());

    let calls = model.calls.lock().expect("calls mutex poisoned");
    assert_eq!(calls.as_slice(), &[2]);
}

struct CalculateTool;

#[async_trait::async_trait]
impl crate::Tool for CalculateTool {
    fn spec(&self) -> crate::ToolSpec {
        crate::ToolSpec::new(
            "calculate",
            "Return a calculated result.",
            json!({
                "type": "object",
                "properties": {
                    "result": { "type": "integer" }
                },
                "required": ["result"]
            }),
        )
        .with_return_direct(true)
    }

    async fn call(&self, args: serde_json::Value) -> Result<String, ToolError> {
        let result = args.get("result").cloned().unwrap_or_default();
        Ok(json!({ "result": result }).to_string())
    }
}

#[tokio::test]
async fn primary_model_is_tried_before_fallback_candidates() {
    struct PrimaryFails;

    #[async_trait]
    impl ChatModel for PrimaryFails {
        async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
            Err(Error::Api {
                status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                body: None,
                message: "unavailable".into(),
            })
        }

        fn chat_stream(&self, _: &ChatRequest) -> ChatStream<'_> {
            Box::pin(futures_util::stream::iter([Err(Error::Api {
                status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                body: None,
                message: "unavailable".into(),
            })]))
        }
    }

    struct Echo;

    #[async_trait]
    impl ChatModel for Echo {
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
            Ok(ChatResponse {
                id: "mock".into(),
                model: request.model.clone(),
                message: Message::assistant(request.model.clone()),
                finish_reason: None,
                usage: Some(usage()),
                inference_speed: None,
            })
        }

        fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
            Box::pin(futures_util::stream::iter([
                Ok(ChatEvent::Text(request.model.clone())),
                Ok(ChatEvent::Usage(usage())),
            ]))
        }
    }

    let switches = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&switches);
    let agent = Agent::builder()
        .model(PrimaryFails)
        .request(ChatRequest::new("primary"))
        .fallback_model(FallbackModel::new().model(Echo, "backup").on_switch(
            move |failed, model| {
                log.lock()
                    .unwrap()
                    .push((failed.to_string(), model.to_string()));
            },
        ))
        .build()
        .unwrap();

    let result = agent.invoke(Message::user("go")).await.unwrap();
    assert_eq!(result.text(), "backup");
    assert_eq!(
        switches.lock().unwrap().as_slice(),
        &[("primary".to_string(), "backup".to_string())]
    );
}

#[tokio::test]
async fn fallback_model_works_on_the_streaming_path() {
    struct AlwaysFails;

    #[async_trait]
    impl ChatModel for AlwaysFails {
        async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
            unreachable!()
        }

        fn chat_stream(&self, _: &ChatRequest) -> ChatStream<'_> {
            Box::pin(futures_util::stream::iter([Err(Error::Api {
                status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                body: None,
                message: "unavailable".into(),
            })]))
        }
    }

    struct Echo;

    #[async_trait]
    impl ChatModel for Echo {
        async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
            unreachable!()
        }

        fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
            Box::pin(futures_util::stream::iter([
                Ok(ChatEvent::Text(request.model.clone())),
                Ok(ChatEvent::Usage(usage())),
            ]))
        }
    }

    let agent = Agent::builder()
        .fallback_model(
            FallbackModel::new()
                .model(AlwaysFails, "primary")
                .model(Echo, "backup"),
        )
        .request(ChatRequest::new("primary"))
        .build()
        .unwrap();

    let mut stream = agent.stream(Message::user("go"));
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }
    assert_eq!(
        events,
        vec![AgentEvent::Text("backup".into()), AgentEvent::Done,]
    );
}

#[tokio::test]
async fn dynamic_prompt_replaces_the_default_without_changing_checkpoint_history() {
    let checkpointer = InMemoryCheckpointer::new();
    let history = [
        Message::user("old question"),
        Message::assistant("old answer"),
    ];
    checkpointer
        .append(
            "thread",
            history
                .iter()
                .map(|message| CheckpointMessage::from_message(message, "thread", "old-run"))
                .collect(),
        )
        .await
        .unwrap();

    let agent = Agent::builder()
        .model(EchoSystemPrompt)
        .request(ChatRequest::new("mock"))
        .checkpointer(checkpointer)
        .middleware(DynamicPrompt::new(|state: &AgentState| {
            let system = &state.messages[0];
            assert_eq!(system.role, Role::System);
            assert_eq!(system.text(), "You are a helpful assistant.");
            format!("dynamic for {}", state.last().unwrap().text())
        }))
        .build()
        .unwrap();
    let mut context = Context::new();
    context.insert(ThreadId("thread".to_owned()));

    let mut stream = agent.stream_with_context(Message::user("stream question"), context.clone());
    assert_eq!(stream.usage(), None);
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        AgentEvent::Text("dynamic for stream question".into()),
    );
    assert_eq!(stream.usage(), None);
    assert_eq!(stream.next().await.unwrap().unwrap(), AgentEvent::Done);
    assert_eq!(stream.usage(), Some(&usage()));
    assert!(stream.next().await.is_none());
    assert_eq!(stream.usage(), Some(&usage()));

    let result = agent
        .invoke_with_context(Message::user("invoke question"), context.clone())
        .await
        .unwrap();
    assert_eq!(result.text(), "dynamic for invoke question");

    let resumed = agent
        .invoke_with_context(Message::user("next question"), context)
        .await
        .unwrap();
    let texts: Vec<_> = resumed.messages().iter().map(Message::text).collect();
    assert_eq!(
        texts,
        [
            "dynamic for next question",
            "old question",
            "old answer",
            "stream question",
            "dynamic for stream question",
            "invoke question",
            "dynamic for invoke question",
            "next question",
            "dynamic for next question",
        ]
    );
}

struct FinishedModel(crate::FinishReason);

impl FinishedModel {
    fn call() -> ToolCall {
        ToolCall {
            id: "id".into(),
            name: "calculate".into(),
            arguments: json!({"result":36}).to_string(),
        }
    }
}

#[async_trait]
impl ChatModel for FinishedModel {
    async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
        Ok(ChatResponse {
            id: "mock".into(),
            model: "mock".into(),
            message: Message::assistant("").tool_calls(vec![Self::call()]),
            finish_reason: Some(self.0.clone()),
            usage: Some(usage()),
            inference_speed: None,
        })
    }

    fn chat_stream(&self, _: &ChatRequest) -> ChatStream<'_> {
        Box::pin(futures_util::stream::iter([
            Ok(ChatEvent::Finish(self.0.clone())),
            Ok(ChatEvent::Usage(usage())),
            Ok(ChatEvent::ToolCall(Self::call())),
        ]))
    }
}

#[tokio::test]
async fn both_paths_reject_filtered_or_truncated_calls_before_execution() {
    use crate::FinishReason;
    for reason in [FinishReason::Length, FinishReason::ContentFilter] {
        let agent = Agent::builder()
            .model(FinishedModel(reason.clone()))
            .request(ChatRequest::new("mock"))
            .tools(ToolSet::new().with_tool(CalculateTool))
            .build()
            .unwrap();
        let mut stream = agent.stream(Message::user("calculate"));
        let errors = [
            agent
                .invoke(Message::user("calculate"))
                .await
                .err()
                .unwrap(),
            stream.next().await.unwrap().unwrap_err(),
        ];
        assert_eq!(stream.usage(), Some(&usage()));
        for error in errors {
            assert!(matches!(
                (&reason, error),
                (FinishReason::Length, Error::OutputTruncated)
                    | (FinishReason::ContentFilter, Error::ContentFiltered)
            ));
        }
        assert!(stream.next().await.is_none());
    }
}

#[test]
fn finish_reason_compatibility() {
    use super::{StepAction, resolve_step};
    use crate::FinishReason::*;
    for reason in [None, Some(Stop), Some(Other("custom".into()))] {
        assert_eq!(
            resolve_step(reason.as_ref(), &[]).unwrap(),
            StepAction::Complete
        );
        assert_eq!(
            resolve_step(reason.as_ref(), &[FinishedModel::call()]).unwrap(),
            StepAction::ExecuteTools
        );
    }
    assert_eq!(
        resolve_step(Some(&ToolCalls), &[FinishedModel::call()]).unwrap(),
        StepAction::ExecuteTools
    );
    assert!(matches!(
        resolve_step(Some(&ToolCalls), &[]),
        Err(Error::InvalidModelResponse(_))
    ));
    assert!(matches!(
        resolve_step(Some(&Other("pause_turn".into())), &[]),
        Err(Error::InvalidModelResponse(_))
    ));
}

#[derive(Clone, Default)]
struct BudgetModel(Arc<Mutex<Vec<ChatRequest>>>);

impl BudgetModel {
    fn respond(&self, request: &ChatRequest) -> Message {
        self.0.lock().unwrap().push(request.clone());
        if request.tools.is_empty() {
            Message::assistant("summary")
        } else {
            Message::assistant("").tool_calls(vec![FinishedModel::call()])
        }
    }
}

#[async_trait]
impl ChatModel for BudgetModel {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        Ok(ChatResponse {
            id: "id".into(),
            model: "mock".into(),
            message: self.respond(request),
            finish_reason: None,
            usage: Some(usage()),
            inference_speed: None,
        })
    }
    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let message = self.respond(request);
        let event = match message.tool_calls.first() {
            Some(call) => ChatEvent::ToolCall(call.clone()),
            None => ChatEvent::Text(message.text().into_owned()),
        };
        Box::pin(futures_util::stream::iter([Ok(event)]))
    }
}

struct CountingTool(Arc<std::sync::atomic::AtomicUsize>);
#[async_trait::async_trait]
impl crate::Tool for CountingTool {
    fn spec(&self) -> crate::ToolSpec {
        CalculateTool.spec().with_return_direct(false)
    }
    async fn call(&self, args: serde_json::Value) -> Result<String, ToolError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        CalculateTool.call(args).await
    }
}

#[tokio::test]
async fn final_answer_reserves_only_the_last_step_in_both_paths() {
    use crate::{MaxStepsPolicy, ToolChoice};
    for limit in [1, 2] {
        let model = BudgetModel::default();
        let agent = Agent::builder()
            .model(model.clone())
            .request(ChatRequest::new("mock").tool_choice(ToolChoice::Required))
            .system_prompt("original")
            .tools(ToolSet::new().with_tool(CountingTool(Arc::default())))
            .max_steps(limit)
            .max_steps_policy(MaxStepsPolicy::FinalAnswer)
            .build()
            .unwrap();
        let result = agent.invoke(Message::user("go")).await.unwrap();
        assert_eq!(result.text(), "summary");
        assert_eq!(result.messages()[0].text(), "original");
        let mut stream = agent.stream(Message::user("go"));
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.unwrap());
        }
        assert!(events.ends_with(&[AgentEvent::Text("summary".into()), AgentEvent::Done]));
        let requests = model.0.lock().unwrap();
        assert_eq!(requests.len(), limit * 2);
        for run in requests.chunks(limit) {
            let last = run.last().unwrap();
            assert!(last.tools.is_empty());
            assert_eq!(last.tool_choice, Some(ToolChoice::None));
            assert!(last.messages[0].text().starts_with("original"));
            assert!(last.messages[0].text().ends_with(super::FINAL_INSTRUCTION));
            if limit == 2 {
                assert_eq!(run[0].tools.len(), 1);
                assert_eq!(run[0].tool_choice, Some(ToolChoice::Required));
                assert_eq!(run[0].messages[0].text(), "original");
                assert_eq!(last.messages.last().unwrap().role, Role::Tool);
            }
        }
    }
}

#[tokio::test]
async fn final_answer_blocks_unexpected_calls_while_default_executes_them() {
    for reserve in [false, true] {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut builder = Agent::builder()
            .model(FinishedModel(crate::FinishReason::ToolCalls))
            .request(ChatRequest::new("mock"))
            .max_steps(1)
            .tools(ToolSet::new().with_tool(CountingTool(count.clone())));
        if reserve {
            builder = builder.max_steps_policy(crate::MaxStepsPolicy::FinalAnswer);
        }
        let agent = builder.build().unwrap();
        let error = agent.invoke(Message::user("go")).await.err().unwrap();
        let mut stream = agent.stream(Message::user("go"));
        let stream_error = loop {
            match stream.next().await.unwrap() {
                Ok(_) => assert!(!reserve),
                Err(error) => break error,
            }
        };
        for error in [error, stream_error] {
            if reserve {
                assert!(matches!(error, Error::InvalidModelResponse(_)));
            } else {
                assert!(matches!(error, Error::MaxStepsExceeded { steps: 1 }));
            }
        }
        assert_eq!(
            count.load(std::sync::atomic::Ordering::Relaxed),
            if reserve { 0 } else { 2 }
        );
    }
}

// A scripted tool round followed by a final answer. Capture the actual follow-up
// request so streaming and non-streaming history can be compared directly.
#[derive(Clone)]
struct ToolRound {
    calls: Vec<ToolCall>,
    follow_up: Arc<Mutex<Vec<Message>>>,
}

impl ToolRound {
    fn new(calls: Vec<ToolCall>) -> Self {
        Self {
            calls,
            follow_up: Arc::default(),
        }
    }

    fn respond(&self, request: &ChatRequest) -> (Message, Usage) {
        if request.messages.last().unwrap().role == Role::User {
            return (
                Message::assistant("").tool_calls(self.calls.clone()),
                usage(),
            );
        }
        let mut history = self.follow_up.lock().unwrap();
        assert!(history.is_empty(), "unexpected extra model call");
        *history = request.messages.clone();
        (Message::assistant("done"), Self::final_usage())
    }

    fn final_usage() -> Usage {
        Usage {
            prompt_tokens: 20,
            completion_tokens: 4,
            total_tokens: 24,
            reasoning_tokens: None,
        }
    }
}

#[async_trait]
impl ChatModel for ToolRound {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let (message, usage) = self.respond(request);
        Ok(ChatResponse {
            id: "id".into(),
            model: "mock".into(),
            message,
            finish_reason: None,
            usage: Some(usage),
            inference_speed: None,
        })
    }
    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let (message, usage) = self.respond(request);
        let mut events = if message.tool_calls.is_empty() {
            vec![ChatEvent::Text(message.text().into_owned())]
        } else {
            message
                .tool_calls
                .into_iter()
                .map(ChatEvent::ToolCall)
                .collect()
        };
        events.push(ChatEvent::Usage(usage));
        Box::pin(futures_util::stream::iter(events.into_iter().map(Ok)))
    }
}

#[derive(Default)]
struct OrderedTool(tokio::sync::Notify);

#[async_trait]
impl crate::Tool for OrderedTool {
    fn spec(&self) -> crate::ToolSpec {
        CalculateTool.spec().with_return_direct(false)
    }
    async fn call(&self, args: serde_json::Value) -> Result<String, ToolError> {
        // The first call cannot complete until the second has run.
        if args["result"] == 1 {
            self.0.notified().await;
        } else {
            self.0.notify_one();
        }
        Ok(args["result"].to_string())
    }
}

#[tokio::test]
async fn parallel_tool_calls_reaches_the_model_on_both_paths() {
    struct Recording(Arc<Mutex<Vec<Option<bool>>>>);
    #[async_trait]
    impl ChatModel for Recording {
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
            self.0.lock().unwrap().push(request.parallel_tool_calls);
            Ok(ChatResponse {
                id: "mock".into(),
                model: "mock".into(),
                message: Message::assistant("done"),
                finish_reason: None,
                usage: Some(usage()),
                inference_speed: None,
            })
        }
        fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
            self.0.lock().unwrap().push(request.parallel_tool_calls);
            Box::pin(futures_util::stream::iter([
                Ok(ChatEvent::Text("done".into())),
                Ok(ChatEvent::Usage(usage())),
            ]))
        }
    }

    for streaming in [false, true] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let agent = Agent::builder()
            .model(Recording(seen.clone()))
            .request(ChatRequest::new("mock").parallel_tool_calls(false))
            .tools(ToolSet::new().with_tool(CountingTool(Arc::default())))
            .build()
            .unwrap();
        if streaming {
            let mut stream = agent.stream(Message::user("go"));
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        } else {
            agent.invoke(Message::user("go")).await.unwrap();
        }
        assert_eq!(seen.lock().unwrap().as_slice(), &[Some(false)]);
    }
}

#[tokio::test]
async fn parallel_results_stream_live_but_reach_the_model_in_call_order() {
    let calls: Vec<_> = (1..=2)
        .map(|n| ToolCall {
            id: format!("c{n}"),
            arguments: json!({"result":n}).to_string(),
            ..FinishedModel::call()
        })
        .collect();
    let mut expected_history = None;
    for streaming in [false, true] {
        let model = ToolRound::new(calls.clone());
        let agent = Agent::builder()
            .model(model.clone())
            .request(ChatRequest::new("mock"))
            .tools(ToolSet::new().with_tool(OrderedTool::default()))
            .max_concurrent_tool_calls(2)
            .build()
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            if streaming {
                let mut stream = agent.stream(Message::user("go"));
                for call in &calls {
                    assert_eq!(
                        stream.next().await.unwrap().unwrap(),
                        AgentEvent::ToolCall(call.clone())
                    );
                }
                assert_eq!(stream.usage(), Some(&usage()));
                for i in [1, 0] {
                    assert_eq!(
                        stream.next().await.unwrap().unwrap(),
                        AgentEvent::ToolResult {
                            call: calls[i].clone(),
                            content: (i + 1).to_string(),
                            is_error: false,
                        }
                    );
                }
                assert_eq!(
                    stream.next().await.unwrap().unwrap(),
                    AgentEvent::Text("done".into())
                );
                assert_eq!(stream.next().await.unwrap().unwrap(), AgentEvent::Done);
                assert_eq!(stream.usage(), Some(&ToolRound::final_usage()));
                assert!(stream.next().await.is_none());
            } else {
                let result = agent.invoke(Message::user("go")).await.unwrap();
                assert_eq!(result.text(), "done");
                assert_eq!(result.usage(), Some(&ToolRound::final_usage()));
                expected_history = Some(result.messages()[..result.messages().len() - 1].to_vec());
            }
        })
        .await
        .expect("parallel calls stalled");
        let history = model.follow_up.lock().unwrap();
        assert_eq!(history.as_slice(), expected_history.as_deref().unwrap());
        assert_eq!(
            &history[2..],
            &[
                Message::assistant("").tool_calls(calls.clone()),
                Message::tool("c1", "1"),
                Message::tool("c2", "2")
            ]
        );
    }
}

#[tokio::test]
async fn batch_never_starts_more_calls_than_the_limit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Blocked(AtomicUsize);
    #[async_trait]
    impl super::ToolHandler for Blocked {
        async fn handle(&self, _: ToolCall) -> Result<String, Error> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::future::pending().await
        }
    }
    for (limit, expected) in [(0, 1), (1, 1), (2, 2), (8, 4)] {
        let tool = Arc::new(Blocked(AtomicUsize::new(0)));
        let mut batch = Box::pin(super::batch::execute_tool_batch(
            tool.clone(),
            vec![FinishedModel::call(); 4],
            limit,
        ));
        assert!(futures_util::poll!(batch.next()).is_pending());
        assert_eq!(tool.0.load(Ordering::SeqCst), expected);
    }
}

#[tokio::test]
async fn tool_failures_are_reported_to_the_model_or_abort_both_paths() {
    use futures_util::TryStreamExt;
    for abort in [false, true] {
        for streaming in [false, true] {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let model = ToolRound::new(vec![
                ToolCall {
                    name: "missing".into(),
                    ..FinishedModel::call()
                },
                ToolCall {
                    id: "second".into(),
                    ..FinishedModel::call()
                },
            ]);
            let agent = Agent::builder()
                .model(model.clone())
                .request(ChatRequest::new("mock"))
                .tools(ToolSet::new().with_tool(CountingTool(count.clone())))
                .abort_on_tool_error(abort)
                .build()
                .unwrap();
            let outcome = if streaming {
                agent
                    .stream(Message::user("go"))
                    .try_collect::<Vec<_>>()
                    .await
                    .map(|events| {
                        assert_eq!(events.last(), Some(&AgentEvent::Done));
                        let failures: Vec<_> = events
                            .iter()
                            .filter_map(|event| match event {
                                AgentEvent::ToolResult { is_error, .. } => Some(*is_error),
                                _ => None,
                            })
                            .collect();
                        assert_eq!(
                            failures,
                            vec![true, false],
                            "the stream flags the failed call"
                        );
                    })
            } else {
                agent
                    .invoke(Message::user("go"))
                    .await
                    .map(|result| assert_eq!(result.text(), "done"))
            };
            assert_eq!(
                count.load(std::sync::atomic::Ordering::Relaxed),
                usize::from(!abort)
            );
            let history = model.follow_up.lock().unwrap();
            if abort {
                assert!(
                    matches!(outcome,Err(Error::Tool(ToolError::Unknown{name})) if name=="missing")
                );
                assert!(history.is_empty());
            } else {
                outcome.unwrap();
                let error = Error::from(ToolError::unknown("missing"));
                let failure = &history[history.len() - 2];
                assert_eq!(
                    *failure,
                    Message::tool_error("id", format!("Error: {error}"))
                );
                assert!(failure.is_tool_error());
            }
        }
    }
}

#[tokio::test]
async fn middleware_can_replace_a_tool_result_without_executing_the_tool() {
    struct Intercept;
    #[async_trait]
    impl super::Middleware for Intercept {
        async fn wrap_tool_call(
            &self,
            call: ToolCall,
            _: &dyn super::ToolHandler,
        ) -> Result<String, Error> {
            assert_eq!(call.name, "calculate");
            Ok("cached".into())
        }
    }
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let model = ToolRound::new(vec![FinishedModel::call()]);
    let agent = Agent::builder()
        .model(model.clone())
        .request(ChatRequest::new("mock"))
        .tools(ToolSet::new().with_tool(CountingTool(count.clone())))
        .middleware(Intercept)
        .build()
        .unwrap();
    agent.invoke(Message::user("go")).await.unwrap();
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        model.follow_up.lock().unwrap().last(),
        Some(&Message::tool("id", "cached"))
    );
}

#[tokio::test]
async fn resumed_thread_replays_a_streamed_tool_turn_once_without_reexecuting_it() {
    use futures_util::TryStreamExt;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let agent = Agent::builder()
        .model(BudgetModel::default())
        .request(ChatRequest::new("mock"))
        .tools(ToolSet::new().with_tool(CountingTool(calls.clone())))
        .max_steps(2)
        .max_steps_policy(crate::MaxStepsPolicy::FinalAnswer)
        .checkpointer(InMemoryCheckpointer::new())
        .build()
        .unwrap();
    let mut context = Context::new();
    context.insert(ThreadId("first".into()));
    agent
        .stream_with_context(Message::user("one"), context.clone())
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let second = agent
        .invoke_with_context(Message::user("two"), context)
        .await
        .unwrap();
    let turn = |question: &str| {
        [
            Message::user(question),
            Message::assistant("").tool_calls(vec![FinishedModel::call()]),
            Message::tool("id", r#"{"result":36}"#),
            Message::assistant("summary"),
        ]
    };
    let assert_turn = |messages: &[Message], question: &str| {
        assert_eq!(messages.len(), 4);
        for (actual, expected) in messages.iter().zip(turn(question)) {
            assert_eq!(actual.role, expected.role);
            assert_eq!(actual.content, expected.content);
            assert_eq!(actual.tool_calls, expected.tool_calls);
            assert_eq!(actual.tool_call_id, expected.tool_call_id);
        }
    };
    let restored = &second.messages()[1..5];
    let run = restored[0].run_id.as_ref().unwrap();
    assert!(restored.iter().all(|m| m.run_id.as_ref() == Some(run)));
    assert_turn(restored, "one");
    assert_turn(&second.messages()[5..], "two");
    let mut other = Context::new();
    other.insert(ThreadId("second".into()));
    let third = agent
        .invoke_with_context(Message::user("three"), other)
        .await
        .unwrap();
    assert_turn(&third.messages()[1..], "three");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn malformed_json_never_reaches_the_tool_but_empty_arguments_are_allowed() {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tools = ToolSet::new().with_tool(CountingTool(count.clone()));
    let handler = super::middleware::tool_chain(tools, &[]);
    let mut call = FinishedModel::call();
    call.arguments = "{".into();
    assert!(
        matches!(handler.handle(call.clone()).await,Err(Error::Tool(ToolError::InvalidArguments{name,..})) if name=="calculate")
    );
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
    call.arguments = "  ".into();
    assert_eq!(handler.handle(call).await.unwrap(), r#"{"result":null}"#);
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn editing_a_set_preserves_existing_snapshots_and_rejects_duplicates() {
    let mut tools = ToolSet::new();
    tools.try_insert(CalculateTool).unwrap();
    let saved = tools.clone();
    assert!(
        matches!(tools.try_insert(CountingTool(Arc::default())), Err(ToolError::Duplicate { name }) if name == "calculate")
    );
    let previous = tools.insert(CountingTool(Arc::default())).unwrap();
    assert!(previous.spec().return_direct);
    assert!(Arc::ptr_eq(&previous, &saved.get("calculate").unwrap()));
    assert_eq!(
        tools.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        ["calculate"]
    );
    assert!(!tools.remove("calculate").unwrap().spec().return_direct);
    assert!(tools.remove("calculate").is_none());
    tools.insert(CalculateTool);
    tools.clear();
    assert!(tools.is_empty());
    assert!(saved.contains("calculate"));
}

#[test]
fn registry_updates_are_shared_and_fixed_tools_are_local() {
    let registry = crate::ToolRegistry::new();
    let shared = registry.clone();
    let agent = Agent::builder()
        .model(EchoSystemPrompt)
        .request(ChatRequest::new("mock"))
        .tool_registry(shared.clone())
        .tools(ToolSet::new().with_tool(CalculateTool))
        .build()
        .unwrap();
    registry.try_insert(CountingTool(Arc::default())).unwrap();
    assert!(matches!(
        shared.try_insert(CalculateTool),
        Err(ToolError::Duplicate { .. })
    ));
    let old = shared.snapshot();
    assert!(!old.get("calculate").unwrap().spec().return_direct);
    assert!(
        agent
            .tools_snapshot()
            .get("calculate")
            .unwrap()
            .spec()
            .return_direct
    );
    let previous = registry.replace(ToolSet::new().with_tool(CalculateTool));
    assert!(!previous.get("calculate").unwrap().spec().return_direct);
    assert!(shared.remove("calculate").unwrap().spec().return_direct);
    assert!(registry.snapshot().is_empty());
    assert!(old.contains("calculate"));
    assert!(agent.tools().contains("calculate"));
}

#[tokio::test]
async fn both_paths_pin_dispatch_and_return_direct_until_the_next_step() {
    struct ReplaceAfterInference(crate::ToolRegistry);

    #[async_trait]
    impl crate::Middleware for ReplaceAfterInference {
        async fn after_model(&self, _: &mut AgentState) -> Result<(), Error> {
            // First step replaces the tool, second step removes it before dispatch.
            if self
                .0
                .snapshot()
                .get("calculate")
                .unwrap()
                .spec()
                .return_direct
            {
                self.0.clear();
            } else {
                self.0.insert(CalculateTool);
            }
            Ok(())
        }
    }

    for streaming in [false, true] {
        let registry = crate::ToolRegistry::new();
        let model = BudgetModel::default();
        let agent = Agent::builder()
            .model(model.clone())
            .request(ChatRequest::new("mock"))
            .tool_registry(registry.clone())
            .middleware(ReplaceAfterInference(registry.clone()))
            .max_steps(2)
            .abort_on_tool_error(true)
            .build()
            .unwrap();
        let count = Arc::default();
        registry.insert(CountingTool(Arc::clone(&count)));
        if streaming {
            let mut stream = agent.stream(Message::user("calculate"));
            let mut results = Vec::new();
            while let Some(event) = stream.next().await {
                if let AgentEvent::ToolResult {
                    content, is_error, ..
                } = event.unwrap()
                {
                    assert!(!is_error);
                    results.push(content);
                }
            }
            assert_eq!(results, [r#"{"result":36}"#, r#"{"result":36}"#]);
        } else {
            assert_eq!(
                agent
                    .invoke(Message::user("calculate"))
                    .await
                    .unwrap()
                    .text(),
                r#"{"result":36}"#
            );
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1);
        let requests = model.0.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(!requests[0].tools[0].return_direct);
        assert!(requests[1].tools[0].return_direct);
        assert!(agent.tools_snapshot().is_empty());
    }
}

#[tokio::test]
async fn queued_calls_use_the_same_snapshot_after_registry_clear() {
    let registry = crate::ToolRegistry::new();
    let count = Arc::default();
    registry.insert(CountingTool(Arc::clone(&count)));
    let calls = vec![
        FinishedModel::call(),
        ToolCall {
            id: "second".into(),
            ..FinishedModel::call()
        },
    ];
    let agent = Agent::builder()
        .model(ToolRound::new(calls))
        .request(ChatRequest::new("mock"))
        .max_concurrent_tool_calls(1)
        .abort_on_tool_error(true)
        .tool_registry(registry.clone())
        .build()
        .unwrap();
    let mut stream = agent.stream(Message::user("go"));
    let mut completed = 0;
    while let Some(event) = stream.next().await {
        if let AgentEvent::ToolResult { is_error, .. } = event.unwrap() {
            assert!(!is_error);
            completed += 1;
            if completed == 1 {
                assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1);
                registry.clear();
            }
        }
    }
    assert_eq!(completed, 2);
    assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert!(agent.tools_snapshot().is_empty());
}

#[derive(Clone, Default)]
struct Batches(Arc<Mutex<Vec<Vec<Message>>>>);

#[async_trait]
impl Checkpointer for Batches {
    async fn load(&self, _: &str) -> Result<Vec<CheckpointMessage>, Error> {
        Ok(Vec::new())
    }

    async fn append(&self, _: &str, messages: Vec<CheckpointMessage>) -> Result<(), Error> {
        self.0
            .lock()
            .unwrap()
            .push(messages.into_iter().map(Message::from).collect());
        Ok(())
    }

    async fn set_context(&self, _: &str, _: &[String], _: bool) -> Result<(), Error> {
        unreachable!()
    }
}

#[tokio::test]
async fn both_paths_checkpoint_each_completed_model_step_once() {
    for streaming in [false, true] {
        let batches = Batches::default();
        let agent = Agent::builder()
            .model(ToolRound::new(vec![FinishedModel::call()]))
            .request(ChatRequest::new("mock"))
            .tools(ToolSet::new().with_tool(CountingTool(Arc::default())))
            .checkpointer(batches.clone())
            .build()
            .unwrap();
        let mut context = Context::new();
        context.insert(ThreadId("thread".into()));
        if streaming {
            let mut stream = agent.stream_with_context(Message::user("go"), context);
            while let Some(event) = stream.next().await {
                if event.unwrap() == AgentEvent::Done {
                    assert_eq!(batches.0.lock().unwrap().len(), 2);
                }
            }
        } else {
            agent
                .invoke_with_context(Message::user("go"), context)
                .await
                .unwrap();
        }
        let batches = batches.0.lock().unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!(
            batches[0].iter().map(|m| m.role).collect::<Vec<_>>(),
            [Role::User, Role::Assistant, Role::Tool]
        );
        assert_eq!(batches[0][2].tool_call_id.as_deref(), Some("id"));
        assert_eq!(batches[1].len(), 1);
        assert_eq!(batches[1][0].role, Role::Assistant);
        assert_eq!(batches[1][0].text(), "done");
    }
}

#[tokio::test]
async fn return_direct_persists_the_entire_step_in_one_append() {
    for streaming in [false, true] {
        let batches = Batches::default();
        let call = FinishedModel::call();
        let agent = Agent::builder()
            .model(ToolRound::new(vec![call.clone()]))
            .request(ChatRequest::new("mock"))
            .tools(ToolSet::new().with_tool(CalculateTool))
            .checkpointer(batches.clone())
            .build()
            .unwrap();
        let mut context = Context::new();
        context.insert(ThreadId("thread".into()));
        let input = Message::user("go");
        if streaming {
            let mut stream = agent.stream_with_context(input.clone(), context);
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        } else {
            agent
                .invoke_with_context(input.clone(), context)
                .await
                .unwrap();
        }
        let batches = batches.0.lock().unwrap();
        assert_eq!(batches.len(), 1);
        let messages = &batches[0];
        assert_eq!(
            messages.iter().map(|m| m.role).collect::<Vec<_>>(),
            [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
        );
        assert_eq!(messages[0].text(), "go");
        assert_eq!(messages[1].tool_calls, [call]);
        assert_eq!(messages[2].tool_call_id.as_deref(), Some("id"));
        assert_eq!(messages[2].text(), r#"{"result":36}"#);
        assert_eq!(messages[3].text(), messages[2].text());
    }
}

#[tokio::test]
async fn direct_answer_preserves_quoted_text_and_escapes() {
    const TEXT: &str = r#""hello\nworld""#;
    struct Quoted;
    #[async_trait]
    impl crate::Tool for Quoted {
        fn spec(&self) -> crate::ToolSpec {
            CalculateTool.spec()
        }
        async fn call(&self, _: serde_json::Value) -> Result<String, ToolError> {
            Ok(TEXT.into())
        }
    }

    for streaming in [false, true] {
        let batches = Batches::default();
        let agent = Agent::builder()
            .model(ToolRound::new(vec![FinishedModel::call()]))
            .request(ChatRequest::new("mock"))
            .tools(ToolSet::new().with_tool(Quoted))
            .checkpointer(batches.clone())
            .build()
            .unwrap();
        let mut context = Context::new();
        context.insert(ThreadId("quoted".into()));
        if streaming {
            let mut stream = agent.stream_with_context(Message::user("go"), context);
            while let Some(event) = stream.next().await {
                if let AgentEvent::ToolResult { content, .. } = event.unwrap() {
                    assert_eq!(content, TEXT);
                }
            }
        } else {
            let result = agent
                .invoke_with_context(Message::user("go"), context)
                .await
                .unwrap();
            assert_eq!(result.text(), TEXT);
        }
        let stored = batches.0.lock().unwrap();
        assert_eq!(stored[0].last().unwrap().text(), TEXT);
    }
}
