use super::*;
use crate::agent::Agent;
use crate::{ChatModel, InMemoryCheckpointer, ThreadId};

/// Records every request's messages.
struct RecordingModel {
    requests: Mutex<Vec<Vec<Message>>>,
}

impl RecordingModel {
    fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ChatModel for RecordingModel {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        self.requests.lock().unwrap().push(request.messages.clone());
        Ok(ChatResponse {
            id: "mock".into(),
            model: "mock".into(),
            message: Message::assistant("ok"),
            finish_reason: None,
            usage: Some(Usage {
                prompt_tokens: 1,
                completion_tokens: 1,
                total_tokens: 2,
                reasoning_tokens: None,
            }),
            inference_speed: None,
        })
    }

    fn chat_stream(&self, _request: &ChatRequest) -> crate::ChatStream<'_> {
        let message = Message::assistant("ok");
        Box::pin(futures_util::stream::iter(vec![Ok(
            crate::ChatEvent::Text(message.text().into_owned()),
        )]))
    }
}

/// A cloneable [`Checkpointer`] that shares one in-memory store, so a test
/// can hold a handle while the agent owns a copy.
#[derive(Clone)]
struct SharedCheckpointer {
    inner: Arc<InMemoryCheckpointer>,
}

impl SharedCheckpointer {
    fn new() -> Self {
        Self {
            inner: Arc::new(InMemoryCheckpointer::new()),
        }
    }
}

#[async_trait]
impl Checkpointer for SharedCheckpointer {
    async fn load(&self, thread_id: &str) -> Result<Vec<CheckpointMessage>, Error> {
        self.inner.load(thread_id).await
    }

    async fn append(&self, thread_id: &str, messages: Vec<CheckpointMessage>) -> Result<(), Error> {
        self.inner.append(thread_id, messages).await
    }

    async fn set_context(
        &self,
        thread_id: &str,
        ids: &[String],
        is_context: bool,
    ) -> Result<(), Error> {
        self.inner.set_context(thread_id, ids, is_context).await
    }
}

fn config(threshold: f64, keep: usize) -> Compacting {
    // A tiny window so the heuristic estimate crosses the ratio on the
    // first call (no usage has been recorded yet).
    Compacting::ratio(threshold)
        .context_window(10)
        .keep_recent_turns(keep)
}

fn message_at(run: &str, role: Role, text: &str) -> Message {
    Message::new(role, text).with_run_id(run)
}

#[tokio::test]
async fn ratio_trigger_folds_old_turns_into_a_system_summary() {
    let checkpoint = SharedCheckpointer::new();
    let agent = Agent::builder()
        .model(RecordingModel::new())
        .request(ChatRequest::new("mock"))
        .checkpointer(checkpoint.clone())
        .middleware(config(0.5, 1))
        .build()
        .unwrap();

    // Preload a thread with two historical turns.
    let mut context = crate::Context::new();
    context.insert(ThreadId("thread-1".into()));
    checkpoint
        .inner
        .append(
            "thread-1",
            vec![
                CheckpointMessage::from_message(
                    &message_at("run-1", Role::User, "first question"),
                    "thread-1",
                    "run-1",
                ),
                CheckpointMessage::from_message(
                    &message_at("run-1", Role::Assistant, "first answer"),
                    "thread-1",
                    "run-1",
                ),
                CheckpointMessage::from_message(
                    &message_at("run-2", Role::User, "second question"),
                    "thread-1",
                    "run-2",
                ),
                CheckpointMessage::from_message(
                    &message_at("run-2", Role::Assistant, "second answer"),
                    "thread-1",
                    "run-2",
                ),
            ],
        )
        .await
        .unwrap();

    let result = agent
        .invoke_with_context(Message::user("third question"), context)
        .await
        .unwrap();

    let visible: Vec<_> = result.messages().iter().filter(|m| m.is_context).collect();
    let summaries = visible
        .iter()
        .filter(|m| m.name.as_deref() == Some(SUMMARY_NAME))
        .count();
    assert_eq!(summaries, 1, "exactly one summary in the visible window");
    let summary = visible
        .iter()
        .find(|m| m.name.as_deref() == Some(SUMMARY_NAME))
        .unwrap();
    assert_eq!(summary.role, Role::System);
    assert!(summary.text().contains("first question"));

    // Hidden rows remain in memory for auditing.
    assert!(
        result
            .messages()
            .iter()
            .any(|m| !m.is_context && m.text().contains("first answer"))
    );

    // The checkpointer hides the replaced rows.
    let loaded = checkpoint.inner.load("thread-1").await.unwrap();
    // The original first-turn rows are hidden. Match on the message text
    // exactly: the summary itself quotes the question text.
    assert!(
        !loaded.iter().any(
            |m| m.name.as_deref() != Some(SUMMARY_NAME) && m.content.text() == "first question"
        )
    );
    assert!(
        loaded
            .iter()
            .any(|m| m.name.as_deref() == Some(SUMMARY_NAME))
    );
}

#[tokio::test]
async fn compaction_keeps_leading_system_and_recent_turns_verbatim() {
    let checkpoint = SharedCheckpointer::new();
    let agent = Agent::builder()
        .model(RecordingModel::new())
        .request(ChatRequest::new("mock"))
        .checkpointer(checkpoint.clone())
        .middleware(config(0.5, 1))
        .build()
        .unwrap();

    let mut context = crate::Context::new();
    context.insert(ThreadId("thread-2".into()));
    checkpoint
        .inner
        .append(
            "thread-2",
            vec![
                CheckpointMessage::from_message(
                    &message_at("run-1", Role::User, "old question"),
                    "thread-2",
                    "run-1",
                ),
                CheckpointMessage::from_message(
                    &message_at("run-1", Role::Assistant, "old answer"),
                    "thread-2",
                    "run-1",
                ),
            ],
        )
        .await
        .unwrap();

    let result = agent
        .invoke_with_context(Message::user("kept question"), context)
        .await
        .unwrap();

    let visible: Vec<_> = result.messages().iter().filter(|m| m.is_context).collect();
    // Leading system prompt is never hidden.
    assert_eq!(visible[0].role, Role::System);
    assert_ne!(visible[0].name.as_deref(), Some(SUMMARY_NAME));
    // The most recent user message is kept verbatim.
    assert!(visible.iter().any(|m| m.text().contains("kept question")));
}

#[tokio::test]
async fn llm_summarizer_calls_the_model_with_the_transcript() {
    // A model that answers with a fixed summary and records the request.
    struct SummaryModel {
        requests: Mutex<Vec<Vec<Message>>>,
    }
    #[async_trait]
    impl ChatModel for SummaryModel {
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
            self.requests.lock().unwrap().push(request.messages.clone());
            Ok(ChatResponse {
                id: "mock".into(),
                model: "mock".into(),
                message: Message::assistant("the model's summary"),
                finish_reason: None,
                usage: None,
                inference_speed: None,
            })
        }
        fn chat_stream(&self, _request: &ChatRequest) -> crate::ChatStream<'_> {
            Box::pin(futures_util::stream::empty())
        }
    }

    let concrete = Arc::new(SummaryModel {
        requests: Mutex::new(Vec::new()),
    });
    let model: Arc<dyn ChatModel> = concrete.clone();
    let summarizer = LlmSummarizer::shared(model, ChatRequest::new("mock"));

    let turns = vec![Turn {
        run_id: Some("r1".into()),
        messages: vec![
            message_at("r1", Role::User, "what is love"),
            message_at("r1", Role::Assistant, "baby don't hurt me"),
        ],
    }];
    let summary = summarizer.summarize(&turns, None).await.unwrap();
    assert_eq!(summary, "the model's summary");

    // The model received the instructions (system) and the transcript (user).
    let requests = concrete.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0][0].role, Role::System);
    let transcript = requests[0][1].text();
    assert!(transcript.contains("what is love"));
    assert!(transcript.contains("baby don't hurt me"));
}

#[tokio::test]
async fn llm_summarizer_folds_in_the_existing_summary() {
    struct EchoModel;
    #[async_trait]
    impl ChatModel for EchoModel {
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
            let last = request.messages.last().unwrap().text().into_owned();
            Ok(ChatResponse {
                id: "mock".into(),
                model: "mock".into(),
                message: Message::assistant(last),
                finish_reason: None,
                usage: None,
                inference_speed: None,
            })
        }
        fn chat_stream(&self, _request: &ChatRequest) -> crate::ChatStream<'_> {
            Box::pin(futures_util::stream::empty())
        }
    }

    let summarizer = LlmSummarizer::new(EchoModel, ChatRequest::new("mock"));
    let turns = vec![Turn {
        run_id: Some("r2".into()),
        messages: vec![message_at("r2", Role::User, "new question")],
    }];
    let summary = summarizer
        .summarize(&turns, Some("old summary text"))
        .await
        .unwrap();
    assert!(summary.contains("old summary text"));
    assert!(summary.contains("new question"));
}

#[test]
fn group_turns_keeps_a_run_together() {
    let messages = vec![
        Message::system("sys"),
        message_at("r1", Role::User, "q"),
        message_at("r1", Role::Tool, "tool"),
        message_at("r2", Role::User, "q2"),
    ];
    let turns = group_turns(&messages);
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0].messages.len(), 1);
    assert_eq!(turns[1].messages.len(), 2);
    assert_eq!(turns[2].messages.len(), 1);
}

#[test]
fn overflow_matching_is_keyword_based() {
    use reqwest::StatusCode;
    let error = Error::Api {
        status: StatusCode::BAD_REQUEST,
        body: None,
        message: "This model's maximum context length is 128000 tokens".into(),
    };
    assert!(is_context_overflow(&error));

    let unrelated = Error::Api {
        status: StatusCode::BAD_REQUEST,
        body: None,
        message: "invalid tool call".into(),
    };
    assert!(!is_context_overflow(&unrelated));
}
