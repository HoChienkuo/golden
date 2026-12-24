//! Translation between the kernel's tool contract and the MCP wire types.
//!
//! Free functions rather than trait impls on the kernel types, so the bridge
//! stays here and neither crate grows a dependency on the other's vocabulary.

use serde_json::Value;

use super::jsonrpc::{INTERNAL_ERROR, INVALID_PARAMS};
use super::types::{CallToolResult, ContentBlock, Tool, ToolAnnotations};
use crate::tool::{ToolAnnotations as Policy, ToolError, ToolSpec};

/// Builds the MCP advertisement of a neutral tool spec.
///
/// [`return_direct`](ToolSpec::return_direct) is deliberately dropped: it drives
/// the local agent loop and has no meaning to a remote host. The kernel's
/// [`ToolSpec`] has no display title or output schema, so those advertisement
/// fields stay `None` rather than being invented from the description.
pub fn tool_from_spec(spec: &ToolSpec) -> Tool {
    Tool {
        name: spec.name.to_string(),
        title: None,
        description: Some(spec.description.to_string()),
        input_schema: spec.input_schema.clone(),
        output_schema: None,
        annotations: Some(hints_from_annotations(&spec.annotations)),
        meta: None,
    }
}

/// Rebuilds a neutral spec from an MCP advertisement.
///
/// `return_direct` is always `false`: whether a result ends the run is the
/// application's decision, never a remote server's. The advertisement's `title`
/// and `output_schema` have no field to land in, so they are left out.
pub fn spec_from_tool(tool: &Tool) -> ToolSpec {
    ToolSpec::new(
        tool.name.clone(),
        tool.description.clone().unwrap_or_default(),
        tool.input_schema.clone(),
    )
    .with_annotations(annotations_from_hints(tool.annotations.as_ref()))
}

/// Renders the kernel's policy flags as MCP hints.
///
/// Every flag is sent explicitly, including the ones matching MCP's defaults,
/// so a reader never has to guess which defaults this implementation assumed.
pub fn hints_from_annotations(annotations: &Policy) -> ToolAnnotations {
    ToolAnnotations {
        title: None,
        read_only_hint: Some(annotations.read_only),
        destructive_hint: Some(annotations.destructive),
        idempotent_hint: Some(annotations.idempotent),
        open_world_hint: Some(annotations.open_world),
    }
}

/// Reads MCP hints into the kernel's policy flags, applying MCP's defaults for
/// whatever the server left out.
///
/// The defaults are the worst case — able to change and destroy state in an
/// open world — matching [`Policy::CONSERVATIVE`].
pub fn annotations_from_hints(hints: Option<&ToolAnnotations>) -> Policy {
    let conservative = Policy::CONSERVATIVE;
    match hints {
        None => conservative,
        Some(hints) => Policy {
            read_only: hints.read_only_hint.unwrap_or(conservative.read_only),
            destructive: hints.destructive_hint.unwrap_or(conservative.destructive),
            idempotent: hints.idempotent_hint.unwrap_or(conservative.idempotent),
            open_world: hints.open_world_hint.unwrap_or(conservative.open_world),
        },
    }
}

/// Where a tool failure belongs on the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolFailure {
    /// A protocol-level JSON-RPC error: the request itself was wrong.
    Protocol {
        /// The JSON-RPC error code.
        code: i64,
        /// A concise description of the failure.
        message: String,
    },
    /// An in-band result with `isError` set, so the model sees the failure and
    /// can correct itself.
    InBand {
        /// The model-readable failure text.
        message: String,
    },
}

/// Decides where a [`ToolError`] belongs on the wire.
///
/// An unknown tool name is a protocol error (`-32602`): the caller asked for
/// something that does not exist. Invalid *arguments* are not — they are
/// reported in-band so the model can fix them and retry, which is the whole
/// point of returning tool errors inside the result.
pub fn classify_tool_error(error: &ToolError) -> ToolFailure {
    match error {
        ToolError::Unknown { name } => ToolFailure::Protocol {
            code: INVALID_PARAMS,
            message: format!("unknown tool: {name}"),
        },
        ToolError::InvalidArguments { .. }
        | ToolError::Execution { .. }
        | ToolError::Other { .. } => ToolFailure::InBand {
            message: error.to_string(),
        },
        // A duplicate registration is a server-side configuration fault, not
        // something the caller can correct.
        ToolError::Duplicate { .. } => ToolFailure::Protocol {
            code: INTERNAL_ERROR,
            message: error.to_string(),
        },
        // `ToolError` is non-exhaustive; treat anything new as an internal fault
        // rather than silently reporting success.
        _ => ToolFailure::Protocol {
            code: INTERNAL_ERROR,
            message: error.to_string(),
        },
    }
}

/// Reduces a call result to the text a model reads.
///
/// Structured content wins when present, serialized as JSON, because it is the
/// machine-readable form the tool committed to. Otherwise the text blocks are
/// joined; non-text blocks contribute a placeholder so their presence is not
/// silently lost.
pub fn call_result_text(result: &CallToolResult) -> String {
    if let Some(structured) = &result.fields.structured_content {
        return structured.to_string();
    }

    result
        .fields
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text, .. } => text.clone(),
            ContentBlock::Image { mime_type, .. } => format!("[image: {mime_type}]"),
            ContentBlock::Audio { mime_type, .. } => format!("[audio: {mime_type}]"),
            ContentBlock::ResourceLink { resource } => format!(
                "[resource_link: {}]",
                resource
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ),
            ContentBlock::EmbeddedResource { resource } => format!(
                "[resource: {}]",
                resource
                    .get("resource")
                    .and_then(|inner| inner.get("uri"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            ),
            ContentBlock::Other(value) => format!(
                "[{}]",
                value
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("content")
            ),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spec_round_trips_through_the_wire_without_return_direct() {
        let spec = ToolSpec::new(
            "get_weather",
            "Look up the weather.",
            json!({"type": "object"}),
        )
        .with_return_direct(true)
        .with_annotations(Policy::READ_ONLY);

        let wire = tool_from_spec(&spec);
        let json = serde_json::to_value(&wire).unwrap();
        assert!(json.get("returnDirect").is_none());
        assert!(json.get("return_direct").is_none());

        let back = spec_from_tool(&wire);
        assert_eq!(back.name, spec.name);
        assert_eq!(back.description, spec.description);
        assert_eq!(back.input_schema, spec.input_schema);
        assert_eq!(back.annotations, spec.annotations);
        assert!(!back.return_direct, "the agent loop policy stays local");
    }

    #[test]
    fn every_policy_preset_survives_the_hint_mapping() {
        for policy in [
            Policy::CONSERVATIVE,
            Policy::READ_ONLY,
            Policy::CREATING,
            Policy::MUTATING,
            Policy::REMOTE_READ,
        ] {
            let hints = hints_from_annotations(&policy);
            assert_eq!(annotations_from_hints(Some(&hints)), policy);
        }
    }

    #[test]
    fn absent_hints_default_to_the_worst_case() {
        assert_eq!(annotations_from_hints(None), Policy::CONSERVATIVE);
        assert_eq!(
            annotations_from_hints(Some(&ToolAnnotations {
                title: Some("Weather".to_owned()),
                read_only_hint: None,
                destructive_hint: None,
                idempotent_hint: None,
                open_world_hint: None,
            })),
            Policy::CONSERVATIVE
        );
    }

    #[test]
    fn partial_hints_keep_the_conservative_default_per_flag() {
        let hints = ToolAnnotations {
            title: None,
            read_only_hint: Some(true),
            destructive_hint: None,
            idempotent_hint: None,
            open_world_hint: Some(false),
        };
        let policy = annotations_from_hints(Some(&hints));
        assert!(policy.read_only);
        assert!(!policy.open_world);
        assert!(policy.destructive, "an unstated hint stays worst-case");
        assert!(!policy.idempotent);
    }

    #[test]
    fn unknown_tool_is_a_protocol_error_but_bad_arguments_are_in_band() {
        assert_eq!(
            classify_tool_error(&ToolError::unknown("nope")),
            ToolFailure::Protocol {
                code: INVALID_PARAMS,
                message: "unknown tool: nope".to_owned(),
            }
        );

        // The model must be able to see this and retry with corrected arguments.
        let invalid = ToolError::invalid_arguments("counter", "count must be a number");
        assert!(matches!(
            classify_tool_error(&invalid),
            ToolFailure::InBand { .. }
        ));
        assert!(matches!(
            classify_tool_error(&ToolError::execution("counter", "boom")),
            ToolFailure::InBand { .. }
        ));
    }

    #[test]
    fn duplicate_registration_is_an_internal_fault() {
        assert_eq!(
            classify_tool_error(&ToolError::duplicate("counter")),
            ToolFailure::Protocol {
                code: INTERNAL_ERROR,
                message: "duplicate tool name: counter".to_owned(),
            }
        );
    }

    #[test]
    fn structured_content_wins_over_text_blocks() {
        let result =
            CallToolResult::text("it is sunny").with_structured_content(json!({ "temp": 21 }));
        assert_eq!(call_result_text(&result), r#"{"temp":21}"#);
    }

    #[test]
    fn text_blocks_are_joined_and_other_blocks_leave_a_placeholder() {
        let mut result = CallToolResult::text("");
        result.fields.content = vec![
            ContentBlock::text("first"),
            ContentBlock::Image {
                data: "AAAA".to_owned(),
                mime_type: "image/png".to_owned(),
                annotations: None,
                meta: None,
            },
            ContentBlock::text("last"),
        ];
        assert_eq!(call_result_text(&result), "first\n[image: image/png]\nlast");
    }

    #[test]
    fn empty_content_reduces_to_empty_text() {
        let mut result = CallToolResult::text("");
        result.fields.content = Vec::new();
        assert_eq!(call_result_text(&result), "");
    }

    #[test]
    fn resource_blocks_reduce_to_their_uri() {
        let mut result = CallToolResult::text("");
        result.fields.content = vec![
            ContentBlock::ResourceLink {
                resource: json!({ "uri": "file:///a.txt", "name": "a" }),
            },
            ContentBlock::EmbeddedResource {
                resource: json!({ "resource": { "uri": "file:///b.txt", "text": "b" } }),
            },
        ];
        assert_eq!(
            call_result_text(&result),
            "[resource_link: file:///a.txt]\n[resource: file:///b.txt]"
        );
    }
}
