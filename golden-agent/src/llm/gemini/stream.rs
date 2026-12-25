use super::translate;
use crate::Error;
use crate::llm::chat::{ChatEvent, ChatStream, ContentPart, ToolCall};
use crate::llm::http;
use crate::llm::sse;
use crate::llm::sse::Decoder as _;
use futures_util::StreamExt;
use std::collections::VecDeque;

/// Tracks a streamed `streamGenerateContent?alt=sse` response.
///
/// Gemini sends `usageMetadata` on the final chunk and has no explicit end
/// marker. The underlying SSE frame parser releases each chunk as soon as it
/// is decoded, and [`stream`] emits the accumulated usage after the last chunk.
#[derive(Default)]
pub(super) struct Decoder {
    usage: Option<super::response::UsageMetadata>,
}

impl sse::Decoder for Decoder {
    const PREMATURE_EOF: &'static str = "gemini stream ended before a response chunk";

    fn decode(&mut self, data: &str, pending: &mut VecDeque<ChatEvent>) -> Result<bool, Error> {
        let response: super::response::GenerateContentResponse =
            serde_json::from_str(data).map_err(|error| Error::Stream(error.to_string()))?;

        if let Some(usage) = response.usage_metadata {
            self.usage = Some(usage);
        }

        for candidate in response.candidates {
            if let Some(content) = candidate.content {
                for part in content.parts {
                    if let Some(function_call) = part.function_call {
                        let arguments = match function_call.args {
                            serde_json::Value::Null => "{}".to_string(),
                            args => args.to_string(),
                        };
                        let call = ToolCall {
                            id: function_call
                                .id
                                .unwrap_or_else(|| format!("call_{}", function_call.name)),
                            name: function_call.name,
                            arguments,
                        };
                        pending
                            .push_back(ChatEvent::ContentPart(ContentPart::ToolCall(call.clone())));
                        pending.push_back(ChatEvent::ToolCall(call));
                        continue;
                    }

                    if let Some(text) = part.text {
                        let is_thought = part.thought == Some(true);
                        let signature = part.thought_signature;
                        if !text.is_empty() {
                            pending.push_back(if is_thought {
                                ChatEvent::Reasoning(text.clone())
                            } else {
                                ChatEvent::Text(text.clone())
                            });
                        }
                        if let Some(signature) = signature.clone() {
                            pending.push_back(ChatEvent::ReasoningSignature(signature));
                        }
                        let block = if is_thought {
                            ContentPart::Reasoning { text, signature }
                        } else {
                            ContentPart::Text { text }
                        };
                        pending.push_back(ChatEvent::ContentPart(block));
                        continue;
                    }

                    if let Some(signature) = part.thought_signature {
                        pending.push_back(ChatEvent::ReasoningSignature(signature.clone()));
                        pending.push_back(ChatEvent::ContentPart(ContentPart::Reasoning {
                            text: String::new(),
                            signature: Some(signature),
                        }));
                    }
                }
            }
            if let Some(reason) = candidate.finish_reason.as_deref() {
                pending.push_back(ChatEvent::Finish(translate::parse_finish_reason(reason)));
            }
        }

        Ok(false)
    }
}

impl Decoder {
    /// Returns the usage event to emit once the stream ends, if any.
    fn take_usage(&mut self) -> Option<ChatEvent> {
        self.usage
            .take()
            .map(|usage| ChatEvent::Usage(translate::from_wire_usage(&usage)))
    }
}

/// Streams a `streamGenerateContent?alt=sse` response.
///
/// Like [`sse::stream`], the HTTP call is deferred until the first poll. Since
/// [`sse::SseStream`] does not expose the end of the underlying body, this
/// reads the SSE lines itself so the trailing usage event can be emitted after
/// the last chunk.
pub(super) fn stream(request: Result<reqwest::RequestBuilder, Error>) -> ChatStream<'static> {
    Box::pin(async_stream::try_stream! {
        let response = http::send(request?).await?;
        let mut decoder = Decoder::default();
        let mut bytes_stream = response.bytes_stream();
        let mut buffer: Vec<u8> = Vec::new();
        let mut pending: VecDeque<ChatEvent> = VecDeque::new();

        loop {
            // Drain any complete SSE data lines already buffered.
            while let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = buffer.drain(..=newline).collect();
                let text = std::str::from_utf8(&line)
                    .map_err(|error| Error::Stream(error.to_string()))?;
                let Some(data) = text.trim().strip_prefix("data:").map(str::trim) else {
                    continue;
                };
                if data.is_empty() {
                    continue;
                }
                decoder.decode(data, &mut pending)?;
            }
            if let Some(event) = pending.pop_front() {
                yield event;
                continue;
            }

            match bytes_stream.next().await {
                Some(Ok(chunk)) => buffer.extend_from_slice(&chunk),
                Some(Err(error)) => Err(Error::Request(error))?,
                None => break,
            }
        }

        if let Some(usage) = decoder.take_usage() {
            yield usage;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::chat::FinishReason;

    #[test]
    fn decodes_text_thought_and_usage_across_chunks() {
        let mut decoder = Decoder::default();
        let mut pending = VecDeque::new();

        decoder
            .decode(
                r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"think","thought":true,"thoughtSignature":"sig-1"}]}}]}"#,
                &mut pending,
            )
            .unwrap();
        decoder
            .decode(
                r#"{"candidates":[{"content":{"parts":[{"text":"hello"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":5,"totalTokenCount":15,"thoughtsTokenCount":2}}"#,
                &mut pending,
            )
            .unwrap();

        assert_eq!(
            pending.pop_front(),
            Some(ChatEvent::Reasoning("think".into()))
        );
        assert_eq!(
            pending.pop_front(),
            Some(ChatEvent::ReasoningSignature("sig-1".into()))
        );
        assert_eq!(
            pending.pop_front(),
            Some(ChatEvent::ContentPart(ContentPart::Reasoning {
                text: "think".into(),
                signature: Some("sig-1".into())
            }))
        );
        assert_eq!(pending.pop_front(), Some(ChatEvent::Text("hello".into())));
        assert_eq!(
            pending.pop_front(),
            Some(ChatEvent::ContentPart(ContentPart::Text {
                text: "hello".into()
            }))
        );
        assert_eq!(
            pending.pop_front(),
            Some(ChatEvent::Finish(FinishReason::Stop))
        );
        assert!(pending.is_empty());

        let usage = decoder.take_usage().unwrap();
        let ChatEvent::Usage(usage) = usage else {
            panic!("expected usage");
        };
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 5);
        assert_eq!(usage.total_tokens, 15);
        assert_eq!(usage.reasoning_tokens, Some(2));
    }

    #[test]
    fn decodes_function_calls() {
        let mut decoder = Decoder::default();
        let mut pending = VecDeque::new();
        decoder
            .decode(
                r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":{"q":1}}}]},"finishReason":"STOP"}]}"#,
                &mut pending,
            )
            .unwrap();

        let Some(ChatEvent::ContentPart(ContentPart::ToolCall(call))) = pending.pop_front() else {
            panic!("expected tool call block");
        };
        assert_eq!(call.name, "lookup");
        assert_eq!(call.arguments, r#"{"q":1}"#);
        assert!(matches!(pending.pop_front(), Some(ChatEvent::ToolCall(_))));
    }
}
