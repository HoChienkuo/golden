use super::*;
use crate::protocol::Id;
use serde_json::{Value, json};

#[test]
fn media_blocks_use_wire_mime_type() {
    for (kind, mime) in [("image", "image/png"), ("audio", "audio/wav")] {
        let wire = json!({"type":kind,"mimeType":mime,"data":"AA=="});
        let block: ContentBlock = serde_json::from_value(wire.clone()).unwrap();
        assert!(matches!(
            (&block, kind),
            (ContentBlock::Image { .. }, "image") | (ContentBlock::Audio { .. }, "audio")
        ));
        assert_eq!(serde_json::to_value(block).unwrap(), wire);
    }
}

/// A minimal `tools/call` request body, as a peer would send it.
fn call_wire() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        },
        "name": "get_weather",
        "arguments": { "city": "Berlin" }
    })
}

#[test]
fn request_meta_requires_version_and_capabilities() {
    let params: CallToolParams = serde_json::from_value(call_wire()).unwrap();
    assert_eq!(params.meta.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        params.meta.client_capabilities,
        ClientCapabilities::default()
    );

    for missing in [META_PROTOCOL_VERSION, META_CLIENT_CAPABILITIES] {
        let mut wire = call_wire();
        wire["_meta"]
            .as_object_mut()
            .expect("an object")
            .remove(missing);
        assert!(
            serde_json::from_value::<CallToolParams>(wire).is_err(),
            "`{missing}` is required on every request"
        );
    }
}

#[test]
fn request_meta_keeps_unknown_keys_and_the_progress_token() {
    let mut wire = call_wire();
    let meta = wire["_meta"].as_object_mut().expect("an object");
    meta.insert("progressToken".to_owned(), json!("p-1"));
    meta.insert("com.example/trace".to_owned(), json!({ "id": 9 }));

    let params: CallToolParams = serde_json::from_value(wire).unwrap();
    assert_eq!(
        params.meta.progress_token,
        Some(ProgressToken::String("p-1".to_owned()))
    );
    assert_eq!(params.meta.extra["com.example/trace"]["id"], 9);

    let round_tripped = serde_json::to_value(&params).unwrap();
    assert_eq!(round_tripped["_meta"]["com.example/trace"]["id"], 9);
    assert_eq!(round_tripped["_meta"]["progressToken"], "p-1");
}

/// Results flatten through serde's internal content type, where an untagged
/// unit variant would lose its name and degrade to `null`.
#[test]
fn result_type_survives_the_flattened_buffer() {
    for result_type in [ResultType::complete(), ResultType::input_required()] {
        let mut result = CallToolResult::text("ok");
        result.result_type = result_type;

        let wire = serde_json::to_value(&result).unwrap();
        assert!(wire["resultType"].is_string(), "got {wire}");
        assert_eq!(
            serde_json::from_value::<CallToolResult>(wire).unwrap(),
            result
        );
    }
}

#[test]
fn unknown_result_type_is_preserved_not_rejected() {
    let result: CallToolResult = serde_json::from_value(json!({
        "resultType": "something_new",
        "content": []
    }))
    .unwrap();
    assert_eq!(
        result.result_type,
        ResultType::Other("something_new".to_owned())
    );
    let wire = serde_json::to_value(&result).unwrap();
    assert_eq!(wire["resultType"], "something_new");
}

#[test]
fn successful_call_result_omits_is_error() {
    let wire = serde_json::to_value(CallToolResult::text("sunny")).unwrap();
    assert!(wire.get("isError").is_none());
    assert_eq!(wire["resultType"], "complete");
    assert_eq!(wire["content"][0]["type"], "text");

    let failed = serde_json::to_value(CallToolResult::error("city not found")).unwrap();
    assert_eq!(failed["isError"], true);
}

#[test]
fn structured_content_accepts_any_json_value() {
    for value in [json!({ "temp": 21 }), json!([1, 2]), json!(7), json!(null)] {
        let result = CallToolResult::text("ok").with_structured_content(value.clone());
        let wire = serde_json::to_value(&result).unwrap();
        assert_eq!(wire["structuredContent"], value);
        assert_eq!(
            serde_json::from_value::<CallToolResult>(wire).unwrap(),
            result
        );
    }
}

/// A result is an open object; unmodelled fields must not be dropped.
#[test]
fn unknown_result_fields_survive_a_round_trip() {
    let wire = json!({
        "resultType": "complete",
        "content": [],
        "requestState": "opaque-blob",
        "com.example/extra": 7
    });
    let result: CallToolResult = serde_json::from_value(wire).unwrap();
    assert_eq!(result.extra["requestState"], "opaque-blob");
    assert_eq!(result.extra["com.example/extra"], 7);

    let back = serde_json::to_value(&result).unwrap();
    assert_eq!(back["requestState"], "opaque-blob");
    assert_eq!(back["com.example/extra"], 7);
}

#[test]
fn embedded_resource_is_tagged_resource_not_embedded_resource() {
    let wire = json!({
        "type": "resource",
        "resource": { "uri": "file:///a.txt", "text": "hi" }
    });
    let block: ContentBlock = serde_json::from_value(wire.clone()).unwrap();
    assert!(matches!(block, ContentBlock::EmbeddedResource { .. }));
    assert_eq!(serde_json::to_value(&block).unwrap(), wire);
}

#[test]
fn resource_link_and_unknown_blocks_survive_a_round_trip() {
    for wire in [
        json!({ "type": "resource_link", "uri": "file:///a.txt", "name": "a" }),
        json!({ "type": "future_block", "payload": [1, 2, 3] }),
    ] {
        let block: ContentBlock = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&block).unwrap(), wire);
        assert_eq!(block.as_text(), None);
    }
}

#[test]
fn text_block_round_trips_with_annotations() {
    let block = ContentBlock::Text {
        text: "sunny".to_owned(),
        annotations: Some(Annotations {
            audience: Some(vec![Role::Assistant]),
            priority: Some(0.5),
            last_modified: None,
        }),
        meta: None,
    };
    let wire = serde_json::to_value(&block).unwrap();
    assert_eq!(wire["annotations"]["audience"], json!(["assistant"]));
    assert_eq!(wire["annotations"]["priority"], 0.5);
    assert!(wire["annotations"].get("lastModified").is_none());
    assert_eq!(block.as_text(), Some("sunny"));
    assert_eq!(serde_json::from_value::<ContentBlock>(wire).unwrap(), block);
}

#[test]
fn discover_result_carries_versions_capabilities_and_cache_hint() {
    let mut result = DiscoverResult::new(
        vec![PROTOCOL_VERSION.to_owned()],
        ServerCapabilities {
            tools: Some(ToolsCapability::default()),
            ..ServerCapabilities::default()
        },
        CacheHint {
            ttl_ms: 60_000,
            cache_scope: CacheScope::Public,
        },
    );
    result.fields.instructions = Some("Weather tools.".to_owned());
    let wire = serde_json::to_value(&result).unwrap();
    assert_eq!(wire["supportedVersions"], json!([PROTOCOL_VERSION]));
    assert_eq!(wire["ttlMs"], 60_000);
    assert_eq!(wire["cacheScope"], "public");
    assert_eq!(wire["capabilities"]["tools"], json!({}));
    assert_eq!(
        serde_json::from_value::<DiscoverResult>(wire).unwrap(),
        result
    );
}

#[test]
fn list_tools_result_round_trips_with_a_cursor() {
    let mut result = ListToolsResult::new(
        vec![Tool {
            name: "get_weather".to_owned(),
            title: None,
            description: Some("Look up the weather.".to_owned()),
            input_schema: json!({ "type": "object" }),
            output_schema: None,
            annotations: None,
            meta: None,
        }],
        CacheHint::no_cache(),
    );
    result.fields.next_cursor = Some("page-2".to_owned());
    let wire = serde_json::to_value(&result).unwrap();
    assert_eq!(wire["nextCursor"], "page-2");
    assert_eq!(wire["ttlMs"], 0);
    assert_eq!(wire["cacheScope"], "private");
    assert!(wire["tools"][0].get("outputSchema").is_none());
    assert_eq!(
        serde_json::from_value::<ListToolsResult>(wire).unwrap(),
        result
    );
}

#[test]
fn legacy_results_without_cache_hints_or_result_type_still_parse() {
    // Pre-2026-07-28 servers send neither cache hints nor resultType.
    let list = json!({ "tools": [], "nextCursor": "7" });
    let parsed: ListToolsResult = serde_json::from_value(list).unwrap();
    assert_eq!(parsed.fields.ttl_ms, 0);
    assert_eq!(parsed.fields.cache_scope, CacheScope::Private);
    assert_eq!(parsed.fields.next_cursor.as_deref(), Some("7"));
    assert_eq!(parsed.result_type, ResultType::complete());

    let call = json!({ "content": [{ "type": "text", "text": "ok" }] });
    let parsed: CallToolResult = serde_json::from_value(call).unwrap();
    assert_eq!(parsed.result_type, ResultType::complete());
    assert!(!parsed.fields.is_error);
    assert_eq!(parsed.fields.content[0].as_text(), Some("ok"));
}

#[test]
fn a_negative_ttl_is_read_as_stale_rather_than_rejected() {
    // A server must not send one, but ignoring it keeps the listing usable.
    let list = json!({ "tools": [], "ttlMs": -1 });
    let parsed: ListToolsResult = serde_json::from_value(list).unwrap();
    assert_eq!(parsed.fields.ttl_ms, 0);

    let discover = json!({
        "supportedVersions": [PROTOCOL_VERSION],
        "capabilities": {},
        "ttlMs": -500,
    });
    let parsed: DiscoverResult = serde_json::from_value(discover).unwrap();
    assert_eq!(parsed.fields.ttl_ms, 0);
}

#[test]
fn paginated_params_omit_the_cursor_on_the_first_page() {
    let wire = serde_json::to_value(PaginatedParams::new()).unwrap();
    assert!(wire.get("cursor").is_none());
    let next = serde_json::to_value(PaginatedParams::new().with_cursor("page-2")).unwrap();
    assert_eq!(next["cursor"], "page-2");
}

#[test]
fn tool_without_arguments_omits_the_arguments_field() {
    let params = CallToolParams::without_arguments("ping");
    let wire = serde_json::to_value(&params).unwrap();
    assert!(wire.get("arguments").is_none());
    assert_eq!(
        serde_json::from_value::<CallToolParams>(wire).unwrap(),
        params
    );
}

#[test]
fn the_meta_key_constants_match_the_serialized_names() {
    let meta = RequestMeta::new().with_client_info(Implementation::new("probe", "1"));
    let wire = serde_json::to_value(&meta).unwrap();
    assert!(wire.get(META_PROTOCOL_VERSION).is_some());
    assert!(wire.get(META_CLIENT_CAPABILITIES).is_some());
    assert!(wire.get(META_CLIENT_INFO).is_some());

    let result = ResultMeta {
        server_info: Some(Implementation::new("server", "1")),
        extra: MetaObject::new(),
    };
    let wire = serde_json::to_value(&result).unwrap();
    assert!(wire.get(META_SERVER_INFO).is_some());

    let notification = NotificationMeta {
        subscription_id: Some(Id::Number(3)),
        extra: MetaObject::new(),
    };
    let wire = serde_json::to_value(&notification).unwrap();
    assert_eq!(wire[META_SUBSCRIPTION_ID], 3);
}
