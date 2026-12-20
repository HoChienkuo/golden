use crate::Error;
use crate::client::Client;
use crate::client::request::decode_complete;
use crate::protocol::jsonrpc::INVALID_PARAMS;
use crate::protocol::types::CallToolResult;
use crate::transport::Connection;
use serde_json::json;

#[test]
fn an_unrecognized_result_type_is_invalid() {
    let value = json!({ "resultType": "something_new", "content": [] });
    let error =
        decode_complete::<CallToolResult>(value).expect_err("unknown resultType is invalid");
    assert!(matches!(error, Error::Protocol { .. }));
    assert!(error.to_string().contains("something_new"));
}

#[test]
fn input_required_is_reported_without_an_elicitation_handler() {
    let value = json!({ "resultType": "input_required", "requestState": "blob" });
    let error =
        decode_complete::<CallToolResult>(value).expect_err("input_required is not fulfilled");
    assert!(error.to_string().contains("elicitation"));
}

#[test]
fn an_absent_result_type_reads_as_complete() {
    let value = json!({ "content": [{ "type": "text", "text": "hi" }] });
    let result = decode_complete::<CallToolResult>(value).expect("a complete call result");
    assert!(!result.fields.is_error);
    assert_eq!(result.fields.content[0].as_text(), Some("hi"));
}

#[tokio::test]
async fn non_object_arguments_are_rejected_before_sending() {
    let (a, _b) = tokio::io::duplex(1024);
    let (ar, aw) = tokio::io::split(a);
    let client = Client::new(Connection::client(ar, aw));
    let error = client
        .call_tool("echo", json!([1, 2, 3]))
        .await
        .expect_err("an array is not a valid argument object");
    assert!(matches!(
        error,
        Error::Protocol {
            code: INVALID_PARAMS,
            ..
        }
    ));
}
