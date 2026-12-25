use serde_json::Value;

use crate::llm::chat::{
    ChatRequest, ChatResponse, Content as NeutralContent, ContentPart, FinishReason, Message,
    Reasoning, Role, ToolCall, Usage,
};
use crate::tool::FromToolSpec;

use super::request::{
    Blob, Content, FunctionCall, FunctionResponse, GenerateContentRequest, GenerationConfig, Part,
    Role as GeminiRole, ThinkingConfig,
};
use super::response::GenerateContentResponse;
use super::tool::Tool;

/// Translates a neutral [`ChatRequest`] into a `generateContent` request.
pub(crate) fn build_request(request: &ChatRequest) -> GenerateContentRequest {
    let (system_instruction, contents) = translate_messages(request);

    let mut generation_config = GenerationConfig {
        temperature: request.temperature,
        top_p: request.top_p,
        max_output_tokens: request.max_tokens,
        stop_sequences: request.stop.clone(),
        ..GenerationConfig::default()
    };
    apply_response_format(request, &mut generation_config);
    generation_config.thinking_config = translate_reasoning(request.reasoning);

    let tools = (!request.tools.is_empty()).then(|| {
        request
            .tools
            .iter()
            .map(Tool::from_tool_spec)
            .collect::<Vec<_>>()
    });

    let tool_config = request
        .tool_choice
        .as_ref()
        .map(super::tool::to_tool_config);

    GenerateContentRequest {
        contents,
        system_instruction,
        generation_config: (generation_config != GenerationConfig::default())
            .then_some(generation_config),
        tools,
        tool_config,
    }
}

/// Maps the neutral reasoning setting onto Gemini's `thinkingConfig`.
///
/// Gemini expresses thinking as a token budget: `0` disables thinking on
/// models that accept it, while a positive budget caps it and `-1` lets the
/// model decide. Leaving the setting unset sends no config.
fn translate_reasoning(reasoning: Option<Reasoning>) -> Option<ThinkingConfig> {
    let reasoning = reasoning?;
    let budget = match reasoning {
        Reasoning::Disabled => 0,
        Reasoning::Enabled | Reasoning::Effort(_) => -1,
        Reasoning::Budget(tokens) => i32::try_from(tokens).unwrap_or(i32::MAX).max(1),
    };
    Some(ThinkingConfig {
        include_thoughts: Some(reasoning.is_enabled()),
        thinking_budget: Some(budget),
    })
}

/// Maps the requested output format onto `responseMimeType` / `responseSchema`.
fn apply_response_format(request: &ChatRequest, config: &mut GenerationConfig) {
    let Some(format) = &request.response_format else {
        return;
    };
    match format {
        crate::llm::chat::ResponseFormat::Text => {}
        crate::llm::chat::ResponseFormat::JsonObject => {
            config.response_mime_type = Some("application/json".to_string());
        }
        crate::llm::chat::ResponseFormat::JsonSchema { schema, .. } => {
            config.response_mime_type = Some("application/json".to_string());
            config.response_json_schema = Some(schema.clone());
        }
    }
}

/// Splits neutral messages into a top-level system instruction and Gemini
/// turns.
///
/// Gemini's `FunctionResponse.name` must equal the declared function name, not
/// the tool-call id. The neutral tool message only carries the id, so this
/// records each assistant tool call's id-to-name mapping as it walks the
/// history and resolves the names in tool turns from it.
fn translate_messages(request: &ChatRequest) -> (Option<Content>, Vec<Content>) {
    use std::collections::HashMap;

    let mut system_parts: Vec<Part> = Vec::new();
    let mut contents: Vec<Content> = Vec::new();
    let mut call_names: HashMap<String, String> = HashMap::new();

    for message in &request.messages {
        match message.role {
            Role::System => {
                if let Some(text) = message.content.as_text() {
                    system_parts.push(Part::Text {
                        text: text.to_string(),
                    });
                }
            }
            Role::User => contents.push(Content::new(
                GeminiRole::User,
                user_parts(message, &call_names),
            )),
            Role::Assistant => {
                for call in
                    message.tool_calls.iter().chain(
                        message.content.parts().into_iter().flatten().filter_map(
                            |part| match part {
                                ContentPart::ToolCall(call) => Some(call),
                                _ => None,
                            },
                        ),
                    )
                {
                    call_names.insert(call.id.clone(), call.name.clone());
                }
                let parts = assistant_parts(message);
                if !parts.is_empty() {
                    contents.push(Content::new(GeminiRole::Model, parts));
                }
            }
            Role::Tool => {
                contents.push(Content::new(
                    GeminiRole::User,
                    tool_parts(message, &call_names),
                ));
            }
        }
    }

    let system = (!system_parts.is_empty()).then_some(Content {
        role: None,
        parts: system_parts,
    });
    (system, contents)
}

/// Builds the parts of a user turn.
fn user_parts(
    message: &Message,
    call_names: &std::collections::HashMap<String, String>,
) -> Vec<Part> {
    match &message.content {
        NeutralContent::Text(text) => vec![Part::Text { text: text.clone() }],
        NeutralContent::Parts(parts) => parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(Part::Text { text: text.clone() }),
                ContentPart::ImageUrl { url } => Some(data_url_part(url)),
                ContentPart::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } => Some(Part::FunctionResponse {
                    function_response: make_function_response(tool_call_id, content, call_names),
                }),
                ContentPart::Reasoning { .. }
                | ContentPart::OpaqueReasoning { .. }
                | ContentPart::ToolCall(_) => None,
            })
            .collect(),
    }
}

/// Converts a `data:` or remote URL into an inline-data part where possible.
///
/// Gemini's inline data takes base64 payloads, while a remote URL would need
/// the file API; a plain `http(s)` URL is passed through as text so it is not
/// silently dropped.
fn data_url_part(url: &str) -> Part {
    if let Some(rest) = url.strip_prefix("data:")
        && let Some((meta, data)) = rest.split_once(',')
        && let Some(mime_type) = meta.strip_suffix(";base64")
    {
        return Part::InlineData {
            inline_data: Blob {
                mime_type: mime_type.to_string(),
                data: data.to_string(),
            },
        };
    }
    Part::Text {
        text: url.to_string(),
    }
}

/// Builds the parts of an assistant (`model`) turn.
fn assistant_parts(message: &Message) -> Vec<Part> {
    if let NeutralContent::Parts(parts) = &message.content {
        let parts: Vec<_> = parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(Part::Text { text: text.clone() }),
                ContentPart::Reasoning { text, signature } => Some(Part::Thought {
                    text: text.clone(),
                    thought: true,
                    thought_signature: signature.clone(),
                }),
                ContentPart::ToolCall(call) => Some(Part::FunctionCall {
                    function_call: to_function_call(call),
                }),
                ContentPart::ImageUrl { .. }
                | ContentPart::OpaqueReasoning { .. }
                | ContentPart::ToolResult { .. } => None,
            })
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }

    let mut parts = Vec::new();
    if let Some(reasoning) = &message.reasoning {
        parts.push(Part::Thought {
            text: reasoning.clone(),
            thought: true,
            thought_signature: message.reasoning_signature.clone(),
        });
    }
    if !message.content.text().is_empty() {
        parts.push(Part::Text {
            text: message.content.text().to_string(),
        });
    }
    parts.extend(message.tool_calls.iter().map(|call| Part::FunctionCall {
        function_call: to_function_call(call),
    }));
    parts
}

/// Converts a neutral tool call into a Gemini `FunctionCall`, preserving its id
/// so a replayed call keeps matching the later `FunctionResponse`.
fn to_function_call(call: &ToolCall) -> FunctionCall {
    FunctionCall {
        id: Some(call.id.clone()).filter(|id| !id.is_empty()),
        name: call.name.clone(),
        args: parse_args(&call.arguments),
    }
}

/// Parses JSON-encoded tool arguments into an object, defaulting to an empty
/// object so the `args` struct field stays valid.
fn parse_args(arguments: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(arguments) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => Some(Value::Object(Default::default())),
    }
}

/// Builds a `FunctionResponse` for a tool result.
///
/// Gemini matches responses to calls by `name`, so the name is resolved from the
/// matching assistant `FunctionCall`; the tool-call id is carried in `id`.
fn make_function_response(
    tool_call_id: &str,
    content: &str,
    call_names: &std::collections::HashMap<String, String>,
) -> FunctionResponse {
    let name = call_names
        .get(tool_call_id)
        .cloned()
        .unwrap_or_else(|| tool_call_id.to_string());
    FunctionResponse {
        id: Some(tool_call_id.to_string()).filter(|id| !id.is_empty()),
        name,
        response: snake_to_camel(content),
    }
}

/// Builds the parts of a tool-result turn.
fn tool_parts(
    message: &Message,
    call_names: &std::collections::HashMap<String, String>,
) -> Vec<Part> {
    if let NeutralContent::Parts(parts) = &message.content {
        let parts: Vec<_> = parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::ToolResult {
                    tool_call_id,
                    content,
                    ..
                } => Some(Part::FunctionResponse {
                    function_response: make_function_response(tool_call_id, content, call_names),
                }),
                _ => None,
            })
            .collect();
        if !parts.is_empty() {
            return parts;
        }
    }

    let tool_call_id = message.tool_call_id.clone().unwrap_or_default();
    vec![Part::FunctionResponse {
        function_response: make_function_response(
            &tool_call_id,
            &message.content.text(),
            call_names,
        ),
    }]
}

/// Wraps a tool result string into the `{"output": ...}` object Gemini expects.
///
/// Gemini requires `functionResponse.response` to be a JSON object. A result
/// that is already a JSON object is used directly; anything else is wrapped so
/// the model still sees the raw output.
fn snake_to_camel(content: &str) -> Value {
    match serde_json::from_str::<Value>(content) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => serde_json::json!({ "output": content }),
    }
}

/// Translates a `generateContent` response into a neutral [`ChatResponse`].
pub(crate) fn into_chat_response(response: GenerateContentResponse) -> ChatResponse {
    let id = response.response_id.clone().unwrap_or_default();
    let model = response.model_version.clone().unwrap_or_default();
    let usage = response.usage_metadata.as_ref().map(from_wire_usage);

    let candidate = response.candidates.into_iter().next();
    let finish_reason = candidate
        .as_ref()
        .and_then(|candidate| candidate.finish_reason.as_deref())
        .map(parse_finish_reason);

    let parts: Vec<ContentPart> = candidate
        .and_then(|candidate| candidate.content)
        .map(|content| {
            content
                .parts
                .into_iter()
                .filter_map(from_wire_part)
                .collect()
        })
        .unwrap_or_default();

    ChatResponse {
        id,
        model,
        message: Message::parts(Role::Assistant, parts),
        finish_reason,
        usage,
        inference_speed: None,
    }
}

/// Converts one response part into a neutral content part.
fn from_wire_part(part: super::response::Part) -> Option<ContentPart> {
    if let Some(call) = part.function_call {
        let arguments = match call.args {
            Value::Null => "{}".to_string(),
            args => args.to_string(),
        };
        return Some(ContentPart::ToolCall(ToolCall {
            id: call.id.unwrap_or_else(|| format!("call_{}", call.name)),
            name: call.name,
            arguments,
        }));
    }
    if let Some(text) = part.text {
        if part.thought == Some(true) {
            return Some(ContentPart::Reasoning {
                text,
                signature: part.thought_signature,
            });
        }
        return Some(ContentPart::Text { text });
    }
    if let Some(signature) = part.thought_signature {
        return Some(ContentPart::Reasoning {
            text: String::new(),
            signature: Some(signature),
        });
    }
    None
}

/// Maps Gemini's `finishReason` strings onto neutral finish reasons.
pub(super) fn parse_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "STOP" => FinishReason::Stop,
        "MAX_TOKENS" => FinishReason::Length,
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION"
        | "LANGUAGE" => FinishReason::ContentFilter,
        other => FinishReason::Other(other.to_string()),
    }
}

/// Maps Gemini's `usageMetadata` onto the neutral [`Usage`].
pub(super) fn from_wire_usage(usage: &super::response::UsageMetadata) -> Usage {
    let prompt_tokens = usage.prompt_token_count.unwrap_or(0);
    let completion_tokens = usage.candidates_token_count.unwrap_or(0);
    let total_tokens = usage
        .total_token_count
        .unwrap_or(prompt_tokens.saturating_add(completion_tokens));
    Usage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        reasoning_tokens: usage.thoughts_token_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::chat::{ContentPart, ReasoningEffort, ResponseFormat, ToolChoice};

    fn body(request: &ChatRequest) -> Value {
        serde_json::to_value(build_request(request)).unwrap()
    }

    fn tool_spec() -> crate::tool::ToolSpec {
        crate::tool::ToolSpec::new(
            "lookup",
            "Look up a value.",
            serde_json::json!({"type": "object", "properties": {}}),
        )
    }

    #[test]
    fn system_message_becomes_system_instruction() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::system("be brief"))
            .add_message(Message::user("hi"));
        let wire = body(&request);
        assert!(wire["contents"].as_array().unwrap().len() == 1);
        assert_eq!(wire["systemInstruction"]["parts"][0]["text"], "be brief");
        assert_eq!(wire["systemInstruction"].get("role"), None);
        assert_eq!(wire["contents"][0]["role"], "user");
        assert_eq!(wire["contents"][0]["parts"][0]["text"], "hi");
    }

    #[test]
    fn assistant_role_is_renamed_to_model() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("hi"))
            .add_message(Message::assistant("hello"));
        let wire = body(&request);
        assert_eq!(wire["contents"][1]["role"], "model");
        assert_eq!(wire["contents"][1]["parts"][0]["text"], "hello");
    }

    #[test]
    fn tools_are_wrapped_in_one_tool_with_function_declarations() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("hi"))
            .tools([tool_spec()]);
        let wire = body(&request);
        let declarations = &wire["tools"][0]["functionDeclarations"];
        assert_eq!(declarations[0]["name"], "lookup");
        assert_eq!(declarations[0]["description"], "Look up a value.");
        assert_eq!(declarations[0]["parametersJsonSchema"]["type"], "object");
    }

    #[test]
    fn tool_choice_maps_to_tool_config() {
        let cases = [
            (ToolChoice::Auto, "AUTO", None),
            (ToolChoice::Required, "ANY", None),
            (ToolChoice::None, "NONE", None),
            (ToolChoice::Tool("lookup".into()), "ANY", Some("lookup")),
        ];
        for (choice, mode, allowed) in cases {
            let request = ChatRequest::new("gemini-4-carbon")
                .add_message(Message::user("hi"))
                .tools([tool_spec()])
                .tool_choice(choice);
            let wire = body(&request);
            let config = &wire["toolConfig"]["functionCallingConfig"];
            assert_eq!(config["mode"], mode);
            if let Some(name) = allowed {
                assert_eq!(config["allowedFunctionNames"][0], name);
            } else {
                assert!(config.get("allowedFunctionNames").is_none());
            }
        }
    }

    #[test]
    fn reasoning_maps_to_thinking_config() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("hi"))
            .reasoning(Reasoning::Disabled);
        let wire = body(&request);
        assert_eq!(
            wire["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );

        let request = request.reasoning(Reasoning::Enabled);
        let wire = body(&request);
        assert_eq!(
            wire["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            -1
        );
        assert_eq!(
            wire["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );

        let request = request.reasoning(Reasoning::Budget(2_048));
        let wire = body(&request);
        assert_eq!(
            wire["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            2_048
        );
    }

    #[test]
    fn reasoning_unset_sends_no_thinking_config() {
        let request = ChatRequest::new("gemini-4-carbon").add_message(Message::user("hi"));
        assert!(
            body(&request)["generationConfig"]
                .get("thinkingConfig")
                .is_none()
        );
    }

    #[test]
    fn json_schema_response_format_sets_mime_type_and_schema() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("hi"))
            .response_format(ResponseFormat::JsonSchema {
                name: "answer".into(),
                schema: serde_json::json!({"type": "object"}),
                strict: true,
            });
        let wire = body(&request);
        assert_eq!(
            wire["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(
            wire["generationConfig"]["responseJsonSchema"]["type"],
            "object"
        );

        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("hi"))
            .response_format(ResponseFormat::JsonObject);
        assert_eq!(
            body(&request)["generationConfig"]["responseMimeType"],
            "application/json"
        );
    }

    #[test]
    fn tool_result_is_wrapped_as_function_response() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("start"))
            .add_message(Message::assistant("").tool_calls([ToolCall {
                id: "call-1".into(),
                name: "lookup".into(),
                arguments: "{}".into(),
            }]))
            .add_message(Message::tool("call-1", "42"));
        let wire = body(&request);
        let tool_turn = &wire["contents"][2];
        assert_eq!(tool_turn["role"], "user");
        // Gemini matches a FunctionResponse to its call by name, with the call
        // id carried separately in `id`.
        assert_eq!(tool_turn["parts"][0]["functionResponse"]["name"], "lookup");
        assert_eq!(tool_turn["parts"][0]["functionResponse"]["id"], "call-1");
        assert_eq!(
            tool_turn["parts"][0]["functionResponse"]["response"]["output"],
            "42"
        );
    }

    #[test]
    fn response_parts_round_trip_thoughts_and_calls() {
        let wire: GenerateContentResponse = serde_json::from_value(serde_json::json!({
            "candidates": [{
                "content": {"role": "model", "parts": [
                    {"text": "thinking...", "thought": true, "thoughtSignature": "sig-1"},
                    {"text": "answer"},
                    {"functionCall": {"name": "lookup", "args": {"q": 1}}}
                ]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 10,
                "candidatesTokenCount": 5,
                "totalTokenCount": 20,
                "thoughtsTokenCount": 5
            },
            "modelVersion": "gemini-4-carbon",
            "responseId": "resp-1"
        }))
        .unwrap();

        let response = into_chat_response(wire);
        assert_eq!(response.id, "resp-1");
        assert_eq!(response.model, "gemini-4-carbon");
        assert_eq!(response.finish_reason, Some(FinishReason::Stop));
        let usage = response.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 5);
        assert_eq!(usage.total_tokens, 20);
        assert_eq!(usage.reasoning_tokens, Some(5));

        let parts = response.message.content.parts().unwrap();
        assert_eq!(
            parts[0],
            ContentPart::Reasoning {
                text: "thinking...".into(),
                signature: Some("sig-1".into())
            }
        );
        assert_eq!(
            parts[1],
            ContentPart::Text {
                text: "answer".into()
            }
        );
        assert!(matches!(&parts[2], ContentPart::ToolCall(call) if call.name == "lookup"));
    }

    #[test]
    fn finish_reasons_are_mapped() {
        assert_eq!(parse_finish_reason("STOP"), FinishReason::Stop);
        assert_eq!(parse_finish_reason("MAX_TOKENS"), FinishReason::Length);
        assert_eq!(parse_finish_reason("SAFETY"), FinishReason::ContentFilter);
        assert_eq!(
            parse_finish_reason("RECITATION"),
            FinishReason::ContentFilter
        );
        assert_eq!(
            parse_finish_reason("OTHER"),
            FinishReason::Other("OTHER".into())
        );
    }

    #[test]
    fn effort_is_accepted_for_reasoning() {
        let request = ChatRequest::new("gemini-4-carbon")
            .add_message(Message::user("hi"))
            .reasoning(Reasoning::Effort(ReasoningEffort::High));
        let wire = body(&request);
        assert_eq!(
            wire["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            -1
        );
    }
}
