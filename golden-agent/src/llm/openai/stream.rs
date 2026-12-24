use super::translate;
use crate::Error;
use crate::llm::chat::{ChatEvent, PartialToolCall};
use crate::llm::sse;
use std::collections::{BTreeMap, VecDeque};

/// Tool fragments are ordered by index and emitted only after [DONE].
#[derive(Default)]
pub(super) struct Decoder {
    tool_calls: BTreeMap<usize, PartialToolCall>,
}

impl sse::Decoder for Decoder {
    const PREMATURE_EOF: &'static str = "OpenAI stream ended before [DONE]";

    fn invalid_utf8(_: std::str::Utf8Error) -> Error {
        Error::Stream("invalid UTF-8 in OpenAI stream".into())
    }

    fn decode(&mut self, data: &str, pending: &mut VecDeque<ChatEvent>) -> Result<bool, Error> {
        if data == "[DONE]" {
            for (_, partial) in std::mem::take(&mut self.tool_calls) {
                pending.push_back(ChatEvent::ToolCall(partial.into_tool_call()));
            }
            return Ok(true);
        }
        let chunk: StreamData =
            serde_json::from_str(data).map_err(|error| Error::Stream(error.to_string()))?;
        if let Some(usage) = chunk.usage {
            pending.push_back(ChatEvent::Usage(translate::from_wire_usage(usage)));
        }
        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason {
                pending.push_back(ChatEvent::Finish(translate::parse_finish_reason(reason)));
            }
            if let Some(reasoning) = choice.delta.reasoning_content
                && !reasoning.is_empty()
            {
                pending.push_back(ChatEvent::Reasoning(reasoning));
            }

            let content = choice.delta.content.unwrap_or_default();
            if !content.is_empty() {
                pending.push_back(ChatEvent::Text(content));
            }

            for tool_call in choice.delta.tool_calls {
                let partial = self.tool_calls.entry(tool_call.index).or_default();
                merge_metadata(&mut partial.id, tool_call.id, tool_call.index, "id")?;
                if let Some(function) = tool_call.function {
                    merge_metadata(
                        &mut partial.name,
                        function.name,
                        tool_call.index,
                        "function.name",
                    )?;
                    if let Some(arguments) = function.arguments {
                        partial.arguments.push_str(&arguments);
                    }
                }
            }
        }
        Ok(false)
    }
}

/// Unlike arguments, IDs and function names identify the call across deltas.
fn merge_metadata(
    current: &mut String,
    incoming: Option<String>,
    index: usize,
    field: &str,
) -> Result<(), Error> {
    let Some(value) = incoming.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    if current.is_empty() {
        *current = value;
    } else if *current != value {
        return Err(Error::Stream(format!(
            "conflicting {field} for tool call at index {index}"
        )));
    }
    Ok(())
}

#[derive(Debug, serde::Deserialize)]
struct StreamData {
    #[serde(default)]
    choices: Vec<StreamDeltaChoice>,
    usage: Option<super::response::Usage>,
}

#[derive(Debug, serde::Deserialize)]
struct StreamDeltaChoice {
    finish_reason: Option<String>,
    #[serde(default)]
    delta: StreamDeltaContent,
}

#[derive(Debug, Default, serde::Deserialize)]
struct StreamDeltaContent {
    #[serde(default)]
    content: Option<String>,
    /// The reasoning (thinking) delta, sent by DeepSeek and other
    /// OpenAI-compatible reasoning providers.
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<StreamToolCall>,
}

#[derive(Debug, serde::Deserialize)]
struct StreamToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<StreamFunction>,
}

#[derive(Debug, serde::Deserialize)]
struct StreamFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::sse::SseStream;
    use bytes::Bytes;
    use futures_util::StreamExt;
    use serde_json::{Value, json};

    fn tool_chunks(
        deltas: impl IntoIterator<Item = Value>,
    ) -> impl futures_core::Stream<Item = Result<Bytes, reqwest::Error>> {
        let chunks = deltas.into_iter().map(|calls| {
            let data = json!({"choices": [{"delta": {"tool_calls": calls}}]});
            Ok(Bytes::from(format!("data: {data}\n\n")))
        });
        futures_util::stream::iter(chunks.chain([Ok(Bytes::from_static(b"data: [DONE]\n\n"))]))
    }

    /// Feeds `chunks` through [`SseStream`] and joins the emitted text.
    async fn collect_text(chunks: Vec<&'static [u8]>) -> String {
        let stream = futures_util::stream::iter(
            chunks
                .into_iter()
                .map(|chunk| Ok::<_, reqwest::Error>(Bytes::from_static(chunk))),
        );
        let mut lines = SseStream::new(stream, Decoder::default());

        let mut text = String::new();
        while let Some(item) = lines.next().await {
            if let ChatEvent::Text(delta) = item.unwrap() {
                text.push_str(&delta);
            }
        }
        text
    }

    #[tokio::test]
    async fn interleaved_calls_keep_metadata_and_append_only_arguments() {
        let chunks = tool_chunks([
            json!([
                {"index":1,"id":"","function":{"name":"","arguments":"["}},
                {"index":0,"id":"a","function":{"name":"weather","arguments":"{"}}
            ]),
            json!([
                {"index":0,"id":"a","function":{"name":"weather","arguments":"}"}},
                {"index":1,"id":"b","function":{"name":"list","arguments":"1"}}
            ]),
            json!([
                {"index":1,"function":{"arguments":"]"}},
                {"index":0,"id":"","function":{"name":""}}
            ]),
        ]);
        let mut stream = SseStream::new(chunks, Decoder::default());
        for (id, name, arguments) in [("a", "weather", "{}"), ("b", "list", "[1]")] {
            let ChatEvent::ToolCall(call) = stream.next().await.unwrap().unwrap() else {
                panic!("expected a tool call");
            };
            assert_eq!(call.id, id);
            assert_eq!(call.name, name);
            assert_eq!(call.arguments, arguments);
        }
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn conflicting_metadata_ends_stream_without_emitting_a_call() {
        for (field, delta) in [
            ("id", json!({"index":0,"id":"b"})),
            (
                "function.name",
                json!({"index":0,"function":{"name":"other"}}),
            ),
        ] {
            let chunks = tool_chunks([
                json!([{"index":0,"id":"a","function":{"name":"weather"}}]),
                json!([delta]),
            ]);
            let mut stream = SseStream::new(chunks, Decoder::default());
            assert!(
                matches!(stream.next().await, Some(Err(Error::Stream(message))) if message.contains(field))
            );
            assert!(stream.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn buffered_calls_require_done_even_after_finish() {
        let data = b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"id\",\"function\":{\"name\":\"calculate\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n";
        for done in [false, true] {
            let mut bytes = data.to_vec();
            if done {
                bytes.extend_from_slice(b"data: [DONE]\n\n");
            }
            let mut stream = SseStream::new(
                futures_util::stream::iter([Ok(Bytes::from(bytes))]),
                Decoder::default(),
            );
            assert_eq!(
                stream.next().await.unwrap().unwrap(),
                ChatEvent::Finish(crate::FinishReason::ToolCalls)
            );
            let next = stream.next().await.unwrap();
            if done {
                assert!(matches!(next,Ok(ChatEvent::ToolCall(call)) if call.name=="calculate"));
            } else {
                assert!(matches!(next, Err(Error::Stream(_))));
            }
            assert!(stream.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn multibyte_character_split_across_chunks_is_not_mangled() {
        // "你好" split mid-character: [0xE4, 0xBD] | [0xA0, 0xE5, 0xA5, 0xBD].
        let text = collect_text(vec![
            b"data: {\"choices\":[{\"delta\":{\"content\":\"\xe4\xbd".as_slice(),
            b"\xa0\xe5\xa5\xbd\"}}]}\n\ndata: [DONE]\n\n",
        ])
        .await;

        assert_eq!(text, "你好");
        assert!(!text.contains('\u{FFFD}'));
    }

    #[tokio::test]
    async fn final_stream_chunk_reports_usage_even_without_choices() {
        let inner = futures_util::stream::iter([Ok(Bytes::from_static(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":33000,\"completion_tokens\":100,\"total_tokens\":33100}}\n\ndata: [DONE]\n\n",
        ))]);
        let mut stream = SseStream::new(inner, Decoder::default());

        let ChatEvent::Usage(usage) = stream.next().await.unwrap().unwrap() else {
            panic!("expected usage");
        };
        assert_eq!(usage.prompt_tokens, 33_000);
        assert_eq!(usage.total_tokens, 33_100);
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn complete_events_are_consumed_and_the_stream_terminates() {
        // Two complete events in a single chunk: the first must be parsed and
        // removed from the buffer, the second must terminate the stream rather
        // than being re-read forever.
        let text = collect_text(vec![
            b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
              data: [DONE]\n\n"
                .as_slice(),
        ])
        .await;

        assert_eq!(text, "hi");
    }

    #[tokio::test]
    async fn ignores_non_data_lines_and_stops_at_done() {
        let text = collect_text(vec![
            b": heartbeat\r\nevent: message\r\ndata: \r\nda",
            b"ta: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r\ndata: [DONE]\r\ndata: invalid\r\n",
        ]).await;
        assert_eq!(text, "ok");
    }

    #[tokio::test]
    async fn malformed_streams_fail_once_and_ignore_later_chunks() {
        for input in [b"data: \xff\n".as_slice(), b"data: invalid\n"] {
            let inner = futures_util::stream::iter([
                Ok(Bytes::from_static(input)),
                Ok(Bytes::from_static(b"data: [DONE]\n")),
            ]);
            let mut stream = SseStream::new(inner, Decoder::default());
            assert!(matches!(stream.next().await, Some(Err(Error::Stream(_)))));
            assert!(stream.next().await.is_none());
        }
    }
}
