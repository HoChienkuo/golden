use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::StreamExt;

use crate::error::Error;
use crate::llm::chat::{ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream};

/// A model composed of ordered candidates, used when one is unavailable.
///
/// Each candidate pairs a [`ChatModel`] with the model name sent in
/// [`ChatRequest::model`]. Candidates are tried in order; a failure that
/// another provider might not hit — a transport error, `429`, `5xx`, or a
/// `401`, `403`, or `404` — moves on to the next candidate. Anything else
/// (`400`, invalid requests, invalid responses, content filters, truncation)
/// is returned immediately because switching providers would not change the
/// outcome.
///
/// Candidates are tried in their configured order on every call; a success
/// does not reorder them. Sampling options that only one provider understands
/// are cleared after a switch, so the next provider starts from its own
/// defaults.
///
/// # Primary plus fallbacks
///
/// The first candidate is the primary model. When an agent has both a primary
/// (`AgentBuilder::model`) and fallbacks (`AgentBuilder::fallback_model`), the
/// primary is inserted at the front, ahead of the fallback candidates.
///
/// # Streaming
///
/// A streaming call only switches before the first text or reasoning delta is
/// observed. Once output has been forwarded, a failure is returned instead of
/// switching, so the user never sees two partial answers from different
/// models.
///
/// Build one with [`FallbackModel::new`] and [`FallbackModel::model`], or use
/// [`AgentBuilder::fallback_model`](crate::AgentBuilder::fallback_model):
///
/// ```
/// use golden_agent::{DeepSeekLlm, FallbackModel};
///
/// let fallback = FallbackModel::new()
///     .model(DeepSeekLlm::new("deepseek-key"), "deepseek-flash")
///     .model(DeepSeekLlm::new("deepseek-key"), "deepseek-v4-pro");
/// # let _ = fallback;
/// ```
pub struct FallbackModel {
    /// Candidates in preference order.
    entries: Arc<Mutex<Vec<FallbackEntry>>>,
    on_switch: Arc<Mutex<Vec<SwitchListener>>>,
}

/// A listener notified with the model names `(failed, model)` on each switch.
type SwitchListener = Arc<dyn Fn(&str, &str) + Send + Sync>;

impl Clone for FallbackModel {
    /// Clones share the same candidate list and listeners.
    fn clone(&self) -> Self {
        Self {
            entries: Arc::clone(&self.entries),
            on_switch: Arc::clone(&self.on_switch),
        }
    }
}

struct FallbackEntry {
    model: Arc<dyn ChatModel>,
    model_name: String,
}

impl FallbackEntry {
    /// Builds the request for this candidate, clearing provider-specific
    /// options after a switch.
    fn request(&self, request: &ChatRequest, switched: bool) -> ChatRequest {
        let mut candidate = request.clone();
        candidate.model.clone_from(&self.model_name);
        if switched {
            // A previous provider may have rejected these as unsupported or
            // invalid; keep only the fields every provider accepts.
            candidate.temperature = None;
            candidate.top_p = None;
            candidate.stop = None;
            candidate.response_format = None;
            candidate.reasoning = None;
            candidate.inference_speed = None;
            candidate.tool_choice = None;
            candidate.parallel_tool_calls = None;
        }
        candidate
    }
}

impl FallbackModel {
    /// Creates an empty fallback model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a candidate model with the model name it should be sent.
    pub fn model(self, model: impl ChatModel + 'static, model_name: impl Into<String>) -> Self {
        self.entries
            .lock()
            .expect("fallback entries mutex poisoned")
            .push(FallbackEntry {
                model: Arc::new(model),
                model_name: model_name.into(),
            });
        self
    }

    /// Appends a candidate model from a shared handle.
    ///
    /// Cloning the handle lets several agents share one provider client.
    pub fn shared_model(self, model: Arc<dyn ChatModel>, model_name: impl Into<String>) -> Self {
        self.entries
            .lock()
            .expect("fallback entries mutex poisoned")
            .push(FallbackEntry {
                model,
                model_name: model_name.into(),
            });
        self
    }

    /// Adds a listener called whenever a call switches to another model.
    ///
    /// The listener receives the model name that failed and the name of the
    /// candidate that took over. Use it to log or surface fallbacks.
    pub fn on_switch(self, listener: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        self.on_switch
            .lock()
            .expect("fallback listeners mutex poisoned")
            .push(Arc::new(listener));
        self
    }

    /// Returns the current candidate model names in preference order.
    pub fn candidates(&self) -> Vec<String> {
        self.entries
            .lock()
            .expect("fallback entries mutex poisoned")
            .iter()
            .map(|entry| entry.model_name.clone())
            .collect()
    }

    /// Reports a switch from the entry that failed to the entry taking over.
    fn report(&self, failed: &str, candidate: &str) {
        let listeners = self
            .on_switch
            .lock()
            .expect("fallback listeners mutex poisoned")
            .clone();
        for listener in listeners {
            listener(failed, candidate);
        }
    }

    /// Returns the number of candidates.
    fn len(&self) -> usize {
        self.entries
            .lock()
            .expect("fallback entries mutex poisoned")
            .len()
    }

    /// Inserts the primary model at the front, ahead of the fallbacks.
    ///
    /// Called by [`AgentBuilder::build`](crate::AgentBuilder::build) so an
    /// agent can set both a primary model and fallbacks. `model_name` is the
    /// name carried by the agent's request, used when reporting a switch.
    pub(crate) fn with_primary(&self, model: Arc<dyn ChatModel>, model_name: impl Into<String>) {
        self.entries
            .lock()
            .expect("fallback entries mutex poisoned")
            .insert(
                0,
                FallbackEntry {
                    model,
                    model_name: model_name.into(),
                },
            );
    }

    /// Returns the candidate at `index`, cloned for the duration of a call.
    fn entry(&self, index: usize) -> FallbackEntry {
        let entries = self
            .entries
            .lock()
            .expect("fallback entries mutex poisoned");
        FallbackEntry {
            model: Arc::clone(&entries[index].model),
            model_name: entries[index].model_name.clone(),
        }
    }
}

impl Default for FallbackModel {
    fn default() -> Self {
        Self {
            entries: Arc::new(Mutex::new(Vec::new())),
            on_switch: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl ChatModel for FallbackModel {
    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
        let len = self.len();
        if len == 0 {
            return Err(no_candidates());
        }
        let mut last = None;
        for index in 0..len {
            let entry = self.entry(index);
            let switched = index > 0;
            if switched {
                self.report(&self.entry(index - 1).model_name, &entry.model_name);
            }
            match entry.model.chat(&entry.request(request, switched)).await {
                Ok(response) => return Ok(response),
                Err(error) if is_fallback_eligible(&error) => last = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(no_candidates))
    }

    fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
        let request = request.clone();
        Box::pin(async_stream::stream! {
            if self.len() == 0 {
                yield Err(no_candidates());
                return;
            }
            let mut last = None;
            let mut index = 0;
            while index < self.len() {
                let entry = self.entry(index);
                let switched = index > 0;
                if switched {
                    let failed = self.entry(index - 1).model_name;
                    self.report(&failed, &entry.model_name);
                }
                let mut stream = entry.model.chat_stream(&entry.request(&request, switched));
                let mut emitted = false;
                let mut failed = false;
                while let Some(event) = stream.next().await {
                    match event {
                        Ok(event) => {
                            if matches!(event, ChatEvent::Text(_) | ChatEvent::Reasoning(_)) {
                                emitted = true;
                            }
                            yield Ok(event);
                        }
                        Err(error) if is_fallback_eligible(&error) && !emitted => {
                            last = Some(error);
                            failed = true;
                            break;
                        }
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    }
                }
                if !failed {
                    return;
                }
                index += 1;
            }
            yield Err(last.unwrap_or_else(no_candidates));
        })
    }
}

/// Whether a failed call is worth trying on another model.
///
/// Matches [`Retry`](crate::Retry)'s transient failures plus statuses where
/// another provider may have the model or a working credential.
fn is_fallback_eligible(error: &Error) -> bool {
    match error {
        // Transport failures are transient, except for requests that could not
        // be built or responses that could not be decoded.
        Error::Request(error) => !error.is_builder() && !error.is_decode(),
        Error::Api { status, .. } => {
            *status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || status.is_server_error()
                || *status == reqwest::StatusCode::UNAUTHORIZED
                || *status == reqwest::StatusCode::FORBIDDEN
                || *status == reqwest::StatusCode::NOT_FOUND
        }
        _ => false,
    }
}

/// The error returned when a fallback model has no candidates.
fn no_candidates() -> Error {
    Error::MissingSetting {
        name: "fallback model",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::chat::{Message, Usage};

    /// A mock model that returns queued outcomes, then `Ok`, and records every
    /// request it received.
    struct Scripted {
        outcomes: Mutex<Vec<Result<(), Error>>>,
        requests: Arc<Mutex<Vec<ChatRequest>>>,
        /// When set, every call fails with a 503 instead of draining `outcomes`.
        always_fails: bool,
        /// An optional stream prefix emitted before a queued failure, so a test
        /// can assert that a call failing mid-stream does not switch models.
        stream_prefix: Vec<ChatEvent>,
    }

    impl Scripted {
        fn new(outcomes: Vec<Result<(), Error>>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes),
                requests: Arc::new(Mutex::new(Vec::new())),
                always_fails: false,
                stream_prefix: Vec::new(),
            }
        }

        /// Fails every call, so a call must fall through to the next candidate.
        fn always_fails() -> Self {
            Self {
                outcomes: Mutex::new(Vec::new()),
                requests: Arc::new(Mutex::new(Vec::new())),
                always_fails: true,
                stream_prefix: Vec::new(),
            }
        }

        /// Emits `partial` text before failing the streamed call.
        fn partial_then_fail() -> Self {
            Self {
                outcomes: Mutex::new(vec![Err(api_error(503))]),
                requests: Arc::new(Mutex::new(Vec::new())),
                always_fails: false,
                stream_prefix: vec![ChatEvent::Text("partial".into())],
            }
        }

        fn requests(&self) -> Arc<Mutex<Vec<ChatRequest>>> {
            Arc::clone(&self.requests)
        }

        fn next_outcome(&self, request: &ChatRequest) -> Result<(), Error> {
            self.requests
                .lock()
                .expect("requests mutex poisoned")
                .push(request.clone());
            if self.always_fails {
                return Err(api_error(503));
            }
            let mut outcomes = self.outcomes.lock().expect("outcomes mutex poisoned");
            if outcomes.is_empty() {
                Ok(())
            } else {
                outcomes.remove(0)
            }
        }
    }

    #[async_trait]
    impl ChatModel for Scripted {
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, Error> {
            self.next_outcome(request)?;
            Ok(ChatResponse {
                id: "id".into(),
                model: request.model.clone(),
                message: Message::assistant("ok"),
                finish_reason: None,
                usage: None,
                inference_speed: None,
            })
        }

        fn chat_stream(&self, request: &ChatRequest) -> ChatStream<'_> {
            let outcome = self.next_outcome(request);
            let prefix = self.stream_prefix.clone();
            Box::pin(async_stream::stream! {
                for event in prefix {
                    yield Ok(event);
                }
                match outcome {
                    Ok(()) => {
                        yield Ok(ChatEvent::Text("ok".into()));
                        yield Ok(ChatEvent::Usage(Usage::default()));
                    }
                    Err(error) => yield Err(error),
                }
            })
        }
    }

    fn api_error(status: u16) -> Error {
        Error::Api {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            body: None,
            message: "test".into(),
        }
    }

    fn calls(requests: &Arc<Mutex<Vec<ChatRequest>>>) -> usize {
        requests.lock().unwrap().len()
    }

    fn model_names(requests: &Arc<Mutex<Vec<ChatRequest>>>) -> Vec<String> {
        requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.model.clone())
            .collect()
    }

    #[tokio::test]
    async fn chat_switches_models_in_configured_order() {
        let first = Scripted::always_fails();
        let second = Scripted::new(vec![]);
        let (first_requests, second_requests) = (first.requests(), second.requests());
        let model = FallbackModel::new()
            .model(first, "first")
            .model(second, "second");

        let request = ChatRequest::new("ignored").add_message(Message::user("hi"));
        assert_eq!(model.chat(&request).await.unwrap().text(), "ok");
        assert_eq!(calls(&first_requests), 1);
        assert_eq!(calls(&second_requests), 1);
        assert_eq!(model.candidates(), vec!["first", "second"]);

        // Every call starts from the configured first candidate again.
        assert_eq!(model.chat(&request).await.unwrap().text(), "ok");
        assert_eq!(calls(&first_requests), 2);
        assert_eq!(calls(&second_requests), 2);
    }

    #[tokio::test]
    async fn chat_sends_each_candidate_its_own_model_name() {
        let first = Scripted::new(vec![Err(api_error(503))]);
        let second = Scripted::new(vec![]);
        let (first_requests, second_requests) = (first.requests(), second.requests());
        let model = FallbackModel::new()
            .model(first, "first")
            .model(second, "second");

        model.chat(&ChatRequest::new("ignored")).await.unwrap();
        assert_eq!(model_names(&first_requests), ["first"]);
        assert_eq!(model_names(&second_requests), ["second"]);
    }

    #[tokio::test]
    async fn chat_does_not_switch_for_client_or_request_errors() {
        for status in [400, 402] {
            let first = Scripted::new(vec![Err(api_error(status))]);
            let second = Scripted::new(vec![]);
            let (first_requests, second_requests) = (first.requests(), second.requests());
            let model = FallbackModel::new()
                .model(first, "first")
                .model(second, "second");

            let request = ChatRequest::new("ignored").add_message(Message::user("hi"));
            assert!(model.chat(&request).await.is_err());
            assert_eq!(calls(&first_requests), 1);
            assert_eq!(calls(&second_requests), 0);
        }
    }

    #[tokio::test]
    async fn chat_reports_the_last_failure() {
        let model = FallbackModel::new()
            .model(Scripted::new(vec![Err(api_error(500))]), "first")
            .model(Scripted::new(vec![Err(api_error(429))]), "second");

        let request = ChatRequest::new("ignored");
        assert!(
            matches!(model.chat(&request).await, Err(Error::Api { status, .. }) if status == 429)
        );
    }

    #[tokio::test]
    async fn chat_clears_provider_specific_options_after_a_switch() {
        let first = Scripted::new(vec![Err(api_error(503))]);
        let second = Scripted::new(vec![]);
        let second_requests = second.requests();
        let model = FallbackModel::new()
            .model(first, "first")
            .model(second, "second");

        let request = ChatRequest::new("ignored").temperature(0.5);
        model.chat(&request).await.unwrap();
        assert_eq!(second_requests.lock().unwrap()[0].temperature, None);
    }

    #[tokio::test]
    async fn streaming_switches_before_output() {
        let first = Scripted::new(vec![Err(api_error(503))]);
        let first_requests = first.requests();
        let model = FallbackModel::new()
            .model(first, "first")
            .model(Scripted::new(vec![]), "second");

        let request = ChatRequest::new("ignored");
        let events: Vec<_> = model
            .chat_stream(&request)
            .collect::<Vec<Result<ChatEvent, Error>>>()
            .await;
        assert!(matches!(events.first(), Some(Ok(ChatEvent::Text(text))) if text == "ok"));
        assert_eq!(calls(&first_requests), 1);
    }

    #[tokio::test]
    async fn streaming_does_not_switch_after_output() {
        let second = Scripted::new(vec![]);
        let second_requests = second.requests();
        let model = FallbackModel::new()
            .model(Scripted::partial_then_fail(), "first")
            .model(second, "second");

        let request = ChatRequest::new("ignored");
        let events: Vec<_> = model
            .chat_stream(&request)
            .collect::<Vec<Result<ChatEvent, Error>>>()
            .await;
        assert!(matches!(events.first(), Some(Ok(ChatEvent::Text(_)))));
        assert!(matches!(events.last(), Some(Err(Error::Api { status, .. })) if *status == 503));
        assert_eq!(calls(&second_requests), 0);
    }

    #[tokio::test]
    async fn on_switch_reports_each_switch() {
        let switches = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&switches);
        let model = FallbackModel::new()
            .model(Scripted::new(vec![Err(api_error(503))]), "first")
            .model(Scripted::new(vec![Err(api_error(429))]), "second")
            .model(Scripted::new(vec![]), "third")
            .on_switch(move |failed, model| {
                log.lock()
                    .unwrap()
                    .push((failed.to_string(), model.to_string()));
            });

        let request = ChatRequest::new("ignored");
        model.chat(&request).await.unwrap();
        assert_eq!(
            switches.lock().unwrap().as_slice(),
            &[
                ("first".to_string(), "second".to_string()),
                ("second".to_string(), "third".to_string()),
            ]
        );
    }
}
