use super::translate;
use crate::Error;
use crate::llm::chat::{ChatEvent, ContentPart, PartialToolCall};
use crate::llm::sse;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, VecDeque};

/// Track interleaved content blocks and cumulative usage until message_stop.
#[derive(Default)]
pub(super) struct Decoder {
    blocks: BTreeMap<usize, PartialContentBlock>,
    usage: Map<String, Value>,
}

/// A content block being assembled from Anthropic SSE deltas.
enum PartialContentBlock {
    Text(String),
    Reasoning {
        text: String,
        signature: Option<String>,
    },
    OpaqueReasoning(String),
    ToolCall(PartialToolCall),
}

impl PartialContentBlock {
    fn into_content_part(self) -> ContentPart {
        match self {
            Self::Text(text) => ContentPart::Text { text },
            Self::Reasoning { text, signature } => ContentPart::Reasoning { text, signature },
            Self::OpaqueReasoning(data) => ContentPart::OpaqueReasoning { data },
            Self::ToolCall(call) => ContentPart::ToolCall(call.into_tool_call()),
        }
    }
}

impl sse::Decoder for Decoder {
    const PREMATURE_EOF: &'static str = "anthropic stream ended before message_stop";

    fn decode(&mut self, data: &str, pending: &mut VecDeque<ChatEvent>) -> Result<bool, Error> {
        let value: Value =
            serde_json::from_str(data).map_err(|error| Error::Stream(error.to_string()))?;
        match value.get("type").and_then(Value::as_str) {
            Some("content_block_start") => self.start_block(&value, pending),
            Some("content_block_delta") => self.push_delta(&value, pending),
            Some("content_block_stop") => self.stop_block(&value, pending),
            Some("message_start") => self.update_usage(value.pointer("/message/usage")),
            Some("message_delta") => {
                self.update_usage(value.get("usage"));
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    pending.push_back(ChatEvent::Finish(translate::parse_finish_reason(reason)));
                }
            }
            Some("message_stop") => {
                if self.usage.contains_key("input_tokens") {
                    let usage =
                        serde_json::from_value(Value::Object(std::mem::take(&mut self.usage)))
                            .map_err(|error| Error::Stream(error.to_string()))?;
                    pending.push_back(ChatEvent::Usage(translate::from_wire_usage(usage)));
                }
                return Ok(true);
            }
            Some("error") => {
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("anthropic stream error");
                return Err(Error::Stream(message.to_string()));
            }
            _ => {}
        }

        Ok(false)
    }
}

impl Decoder {
    /// Updates the latest cumulative counters without discarding absent fields.
    fn update_usage(&mut self, usage: Option<&Value>) {
        if let Some(fields) = usage.and_then(Value::as_object) {
            self.usage.extend(
                fields
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
    }

    /// Starts accumulating an ordered response content block.
    fn start_block(&mut self, value: &Value, pending: &mut VecDeque<ChatEvent>) {
        let Some(block) = value.get("content_block") else {
            return;
        };
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let partial = match block.get("type").and_then(Value::as_str) {
            Some("text") => PartialContentBlock::Text(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ),
            Some("thinking") => PartialContentBlock::Reasoning {
                text: block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                signature: block
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|signature| !signature.is_empty())
                    .map(str::to_string),
            },
            Some("redacted_thinking") => PartialContentBlock::OpaqueReasoning(
                block
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ),
            Some("tool_use") => PartialContentBlock::ToolCall(PartialToolCall {
                id: block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                name: block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: String::new(),
            }),
            _ => return,
        };
        match &partial {
            PartialContentBlock::Text(text) if !text.is_empty() => {
                pending.push_back(ChatEvent::Text(text.clone()));
            }
            PartialContentBlock::Reasoning { text, .. } if !text.is_empty() => {
                pending.push_back(ChatEvent::Reasoning(text.clone()));
            }
            _ => {}
        }
        self.blocks.insert(index, partial);
    }

    /// Pushes a text/thinking delta or appends to the open tool-use block's
    /// arguments.
    fn push_delta(&mut self, value: &Value, pending: &mut VecDeque<ChatEvent>) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let delta = value.get("delta");

        match delta
            .and_then(|delta| delta.get("type"))
            .and_then(Value::as_str)
        {
            Some("text_delta") => {
                let text = delta
                    .and_then(|delta| delta.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(PartialContentBlock::Text(block)) = self.blocks.get_mut(&index) {
                    block.push_str(text);
                }
                if !text.is_empty() {
                    pending.push_back(ChatEvent::Text(text.to_string()));
                }
            }
            Some("thinking_delta") => {
                let thinking = delta
                    .and_then(|delta| delta.get("thinking"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(PartialContentBlock::Reasoning { text, .. }) =
                    self.blocks.get_mut(&index)
                {
                    text.push_str(thinking);
                }
                if !thinking.is_empty() {
                    pending.push_back(ChatEvent::Reasoning(thinking.to_string()));
                }
            }
            Some("signature_delta") => {
                let signature = delta
                    .and_then(|delta| delta.get("signature"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !signature.is_empty() {
                    if let Some(PartialContentBlock::Reasoning {
                        signature: block_signature,
                        ..
                    }) = self.blocks.get_mut(&index)
                    {
                        *block_signature = Some(signature.to_string());
                    }
                    pending.push_back(ChatEvent::ReasoningSignature(signature.to_string()));
                }
            }
            Some("input_json_delta") => {
                let partial = delta
                    .and_then(|delta| delta.get("partial_json"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(PartialContentBlock::ToolCall(block)) = self.blocks.get_mut(&index) {
                    block.arguments.push_str(partial);
                }
            }
            _ => {}
        }
    }

    /// Completes a response block while preserving its original position.
    fn stop_block(&mut self, value: &Value, pending: &mut VecDeque<ChatEvent>) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        if let Some(block) = self.blocks.remove(&index) {
            let part = block.into_content_part();
            pending.push_back(ChatEvent::ContentPart(part.clone()));
            if let ContentPart::ToolCall(call) = part {
                pending.push_back(ChatEvent::ToolCall(call));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::sse::SseStream;
    use bytes::Bytes;
    use futures_util::StreamExt;

    #[test]
    fn initial_content_streams_immediately_and_appears_once_in_completed_blocks() {
        use crate::llm::sse::Decoder as _;
        use serde_json::json;

        for kind in ["text", "thinking"] {
            let event = |text: &str| match kind {
                "text" => ChatEvent::Text(text.into()),
                _ => ChatEvent::Reasoning(text.into()),
            };
            for (initial, delta) in [("你", "好"), ("你好", ""), ("", "你好")] {
                let mut decoder = Decoder::default();
                let mut pending = VecDeque::new();
                let start = json!({
                    "type": "content_block_start", "index": 0,
                    "content_block": {"type": kind, (kind): initial}
                });
                decoder.decode(&start.to_string(), &mut pending).unwrap();
                assert_eq!(
                    pending.pop_front(),
                    (!initial.is_empty()).then(|| event(initial))
                );
                if !delta.is_empty() {
                    let update = json!({
                        "type": "content_block_delta", "index": 0,
                        "delta": {"type": format!("{kind}_delta"), (kind): delta}
                    });
                    decoder.decode(&update.to_string(), &mut pending).unwrap();
                    assert_eq!(pending.pop_front(), Some(event(delta)));
                }
                decoder
                    .decode(r#"{"type":"content_block_stop","index":0}"#, &mut pending)
                    .unwrap();
                let part = match kind {
                    "text" => ContentPart::Text {
                        text: "你好".into(),
                    },
                    _ => ContentPart::Reasoning {
                        text: "你好".into(),
                        signature: None,
                    },
                };
                assert_eq!(pending.pop_front(), Some(ChatEvent::ContentPart(part)));
                assert!(pending.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn multibyte_character_split_across_chunks_is_not_mangled() {
        let inner = futures_util::stream::iter([
            Ok::<_, reqwest::Error>(Bytes::from_static(
                b"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"\xe4\xbd",
            )),
            Ok(Bytes::from_static(
                b"\xa0\"}}\ndata: {\"type\":\"content_block_stop\",\"index\":0}\ndata: {\"type\":\"message_stop\"}\n",
            )),
        ]);
        let mut stream = SseStream::new(inner, Decoder::default());

        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let ChatEvent::Text(delta) = event.unwrap() {
                text.push_str(&delta);
            }
        }

        assert_eq!(text, "你");
        assert!(!text.contains('\u{FFFD}'));
    }

    #[tokio::test]
    async fn final_usage_merges_cumulative_counters_and_counts_cached_input() {
        let inner = futures_util::stream::iter([Ok(Bytes::from_static(
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":3000,\"cache_read_input_tokens\":20000,\"cache_creation_input_tokens\":10000,\"output_tokens\":1}}}\n\
              data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":60}}\n\
              data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":100}}\n\
              data: {\"type\":\"message_stop\"}\n",
        ))]);
        let mut stream = SseStream::new(inner, Decoder::default());

        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            ChatEvent::Finish(crate::FinishReason::Length)
        );
        let ChatEvent::Usage(usage) = stream.next().await.unwrap().unwrap() else {
            panic!("expected usage");
        };
        assert_eq!(usage.prompt_tokens, 33_000);
        assert_eq!(usage.completion_tokens, 100);
        assert_eq!(usage.total_tokens, 33_100);
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn premature_eof_is_reported_as_an_error() {
        let inner = futures_util::stream::empty::<Result<Bytes, reqwest::Error>>();
        let mut stream = SseStream::new(inner, Decoder::default());

        assert!(matches!(stream.next().await, Some(Err(Error::Stream(_)))));
    }

    #[tokio::test]
    async fn omitted_thinking_stream_preserves_its_complete_block() {
        let lines = [
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_123"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
            r#"data: {"type":"message_stop"}"#,
        ];
        let inner =
            futures_util::stream::iter(lines.map(|line| Ok(Bytes::from(format!("{line}\n")))));
        let mut stream = SseStream::new(inner, Decoder::default());
        assert_eq!(
            stream.next().await.transpose().unwrap(),
            Some(ChatEvent::ReasoningSignature("sig_123".to_string()))
        );
        assert_eq!(
            stream.next().await.transpose().unwrap(),
            Some(ChatEvent::ContentPart(ContentPart::Reasoning {
                text: String::new(),
                signature: Some("sig_123".to_string()),
            }))
        );
    }

    #[tokio::test]
    async fn provider_error_terminates_the_stream() {
        let inner = futures_util::stream::iter([Ok(Bytes::from_static(
            b"data: {\"type\":\"error\",\"error\":{\"message\":\"busy\"}}\ndata: invalid\n",
        ))]);
        let mut stream = SseStream::new(inner, Decoder::default());
        assert!(
            matches!(stream.next().await, Some(Err(Error::Stream(message))) if message == "busy")
        );
        assert!(stream.next().await.is_none());
    }
}
