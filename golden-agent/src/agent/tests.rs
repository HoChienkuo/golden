use std::sync::{Arc, Mutex};

use crate::{
    Agent, AgentEvent, AgentState, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream,
    CheckpointMessage, Checkpointer, Context, DynamicPrompt, Error, InMemoryCheckpointer, Message,
    Role, ThreadId, ToolCall, ToolSet, Usage,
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
        let event = ChatEvent::Text(system.text().to_owned());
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
async fn stream_stops_after_a_return_direct_tool() {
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
        }
    );
    assert_eq!(stream.next().await.unwrap().unwrap(), AgentEvent::Done);
    assert!(stream.next().await.is_none());

    let calls = model.calls.lock().expect("calls mutex poisoned");
    assert_eq!(calls.as_slice(), &[2]);
}

struct CalculateTool;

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

    fn call(
        &self,
        args: serde_json::Value,
    ) -> futures_util::future::BoxFuture<'static, Result<String, Error>> {
        let result = args.get("result").cloned().unwrap_or_default();
        Box::pin(async move { Ok(json!({ "result": result }).to_string()) })
    }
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
            None => ChatEvent::Text(message.text().to_owned()),
        };
        Box::pin(futures_util::stream::iter([Ok(event)]))
    }
}

struct CountingTool(Arc<std::sync::atomic::AtomicUsize>);
impl crate::Tool for CountingTool {
    fn spec(&self) -> crate::ToolSpec {
        CalculateTool.spec().with_return_direct(false)
    }
    fn call(
        &self,
        args: serde_json::Value,
    ) -> futures_util::future::BoxFuture<'static, Result<String, Error>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        CalculateTool.call(args)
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
