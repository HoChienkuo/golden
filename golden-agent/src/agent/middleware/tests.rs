use super::{Middleware, ModelHandler, Retry};
use crate::{Agent, AgentState, ChatModel, ChatRequest, ChatResponse, ChatStream, Error, Message};
use async_trait::async_trait;
use futures_util::TryStreamExt;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct FailingModel {
    status: u16,
    failures: usize,
    attempts: Arc<AtomicUsize>,
}

impl FailingModel {
    fn attempt(&self) -> Result<(), Error> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) < self.failures {
            return Err(Error::Api {
                status: reqwest::StatusCode::from_u16(self.status).unwrap(),
                body: None,
                message: "test".into(),
            });
        }
        Ok(())
    }
}

#[async_trait]
impl ChatModel for FailingModel {
    async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
        self.attempt()?;
        Ok(ChatResponse {
            id: "id".into(),
            model: "mock".into(),
            message: Message::assistant("ok"),
            finish_reason: None,
            usage: None,
            inference_speed: None,
        })
    }
    fn chat_stream(&self, _: &ChatRequest) -> ChatStream<'_> {
        Box::pin(futures_util::stream::iter([self
            .attempt()
            .map(|()| crate::ChatEvent::Text("ok".into()))]))
    }
}

#[tokio::test]
async fn retry_limits_transient_failures_and_skips_client_errors() {
    for (status, failures, expected) in [
        (429, 1, 2),
        (503, 2, 3),
        (500, 4, 3),
        (400, 1, 1),
        (401, 1, 1),
    ] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let agent = Agent::builder()
            .model(FailingModel {
                status,
                failures,
                attempts: attempts.clone(),
            })
            .request(ChatRequest::new("mock"))
            .middleware(Retry::new().max_retries(2).backoff(Duration::ZERO))
            .build()
            .unwrap();
        let result = agent.invoke(Message::user("go")).await;
        assert_eq!(attempts.load(Ordering::SeqCst), expected, "HTTP {status}");
        if expected > failures {
            assert_eq!(result.unwrap().text(), "ok");
        } else {
            assert!(matches!(result,Err(Error::Api{status:code,..}) if code.as_u16()==status));
        }
    }
}

#[tokio::test]
async fn streaming_retries_before_output() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let agent = Agent::builder()
        .model(FailingModel {
            status: 503,
            failures: 1,
            attempts: attempts.clone(),
        })
        .request(ChatRequest::new("mock"))
        .middleware(Retry::new().backoff(Duration::ZERO))
        .build()
        .unwrap();
    let mut stream = agent.stream(Message::user("go"));
    assert!(
        matches!(stream.try_next().await.unwrap(), Some(crate::AgentEvent::Text(text)) if text == "ok")
    );
    assert!(matches!(
        stream.try_next().await.unwrap(),
        Some(crate::AgentEvent::Done)
    ));
    assert!(stream.try_next().await.unwrap().is_none());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

type HookLog = Arc<Mutex<Vec<(&'static str, &'static str)>>>;
struct Trace(&'static str, HookLog);
impl Trace {
    fn record(&self, hook: &'static str) {
        self.1.lock().unwrap().push((self.0, hook));
    }
}
#[async_trait]
impl Middleware for Trace {
    async fn before_agent(&self, _: &mut AgentState) -> Result<(), Error> {
        self.record("start");
        Ok(())
    }
    async fn before_model(&self, _: &mut AgentState) -> Result<(), Error> {
        self.record("before");
        Ok(())
    }
    async fn wrap_model_call(
        &self,
        request: ChatRequest,
        next: &dyn ModelHandler,
    ) -> Result<ChatResponse, Error> {
        self.record("enter");
        let result = next.handle(request).await;
        self.record("exit");
        result
    }
    async fn after_model(&self, _: &mut AgentState) -> Result<(), Error> {
        self.record("after");
        Ok(())
    }
    async fn after_agent(&self, _: &mut AgentState) -> Result<(), Error> {
        self.record("end");
        Ok(())
    }
}

#[tokio::test]
async fn hooks_unwind_in_reverse_order_on_both_paths() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent::builder()
        .model(FailingModel {
            status: 500,
            failures: 0,
            attempts: Arc::default(),
        })
        .request(ChatRequest::new("mock"))
        .middleware(Trace("a", log.clone()))
        .middleware(Trace("b", log.clone()))
        .build()
        .unwrap();
    for streaming in [false, true] {
        let mut expected = vec![
            ("a", "start"),
            ("b", "start"),
            ("a", "before"),
            ("b", "before"),
        ];
        if streaming {
            agent
                .stream(Message::user("go"))
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
        } else {
            agent.invoke(Message::user("go")).await.unwrap();
        }
        expected.extend([("a", "enter"), ("b", "enter"), ("b", "exit"), ("a", "exit")]);
        expected.extend([("b", "after"), ("a", "after"), ("b", "end"), ("a", "end")]);
        assert_eq!(std::mem::take(&mut *log.lock().unwrap()), expected);
    }
}

#[tokio::test]
async fn streaming_forwards_partial_output_without_retrying() {
    struct PartialModel(Arc<AtomicUsize>, Arc<tokio::sync::Notify>);

    #[async_trait]
    impl ChatModel for PartialModel {
        async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
            unreachable!()
        }
        fn chat_stream(&self, _: &ChatRequest) -> ChatStream<'_> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async_stream::stream! {
                yield Ok(crate::ChatEvent::Text("partial".into()));
                self.1.notified().await;
                yield Err(Error::Api {
                    status: reqwest::StatusCode::SERVICE_UNAVAILABLE,
                    body: None,
                    message: "interrupted".into(),
                });
            })
        }
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let resume = Arc::new(tokio::sync::Notify::new());
    let agent = Agent::builder()
        .model(PartialModel(attempts.clone(), resume.clone()))
        .request(ChatRequest::new("mock"))
        .middleware(Retry::new().backoff(Duration::ZERO))
        .middleware(Trace("inner", Arc::default()))
        .build()
        .unwrap();
    let mut stream = agent.stream(Message::user("go"));
    let first = tokio::time::timeout(Duration::from_secs(1), stream.try_next())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(first, Some(crate::AgentEvent::Text(text)) if text == "partial"));
    resume.notify_one();
    assert!(matches!(stream.try_next().await, Err(Error::Api {status, ..}) if status == 503));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn streaming_fills_only_missing_fields_from_middleware() {
    use crate::{AgentEvent, ChatEvent};

    struct Deltas(Vec<ChatEvent>);

    #[async_trait]
    impl ChatModel for Deltas {
        async fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, Error> {
            unreachable!()
        }

        fn chat_stream(&self, _: &ChatRequest) -> ChatStream<'_> {
            Box::pin(futures_util::stream::iter(self.0.iter().cloned().map(Ok)))
        }
    }

    struct CompleteResponse;

    #[async_trait]
    impl Middleware for CompleteResponse {
        async fn wrap_model_call(
            &self,
            request: ChatRequest,
            next: &dyn ModelHandler,
        ) -> Result<ChatResponse, Error> {
            let mut response = next.handle(request).await?;
            assert!(next.has_streamed());
            response.message = Message::assistant("fallback").reasoning("extra");
            Ok(response)
        }
    }

    let text = ChatEvent::Text("live".into());
    let reasoning = ChatEvent::Reasoning("thinking".into());
    for (deltas, expected) in [
        (
            vec![reasoning.clone()],
            vec![
                AgentEvent::Reasoning("thinking".into()),
                AgentEvent::Text("fallback".into()),
                AgentEvent::Done,
            ],
        ),
        (
            vec![text.clone()],
            vec![
                AgentEvent::Text("live".into()),
                AgentEvent::Reasoning("extra".into()),
                AgentEvent::Done,
            ],
        ),
        (
            vec![reasoning, text],
            vec![
                AgentEvent::Reasoning("thinking".into()),
                AgentEvent::Text("live".into()),
                AgentEvent::Done,
            ],
        ),
    ] {
        let agent = Agent::builder()
            .model(Deltas(deltas))
            .request(ChatRequest::new("mock"))
            .middleware(CompleteResponse)
            .build()
            .unwrap();
        let events = agent
            .stream(Message::user("go"))
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(events, expected);
    }
}
