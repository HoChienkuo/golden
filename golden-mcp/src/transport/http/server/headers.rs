//! Validate mirrored HTTP headers against the request body and tool schema.
use crate::protocol::{
    Request, RpcError,
    headers::{HeaderParam, header_params, is_safe_integer},
    http::{
        HEADER_METHOD, HEADER_NAME, HEADER_PARAM_PREFIX, HEADER_PROTOCOL_VERSION,
        decode_header_value,
    },
    jsonrpc::HEADER_MISMATCH,
    types::{META_CLIENT_CAPABILITIES, META_PROTOCOL_VERSION, METHOD_CALL_TOOL, PROTOCOL_VERSION},
};
use crate::server::Server;
use axum::http::HeaderMap;
use serde_json::Value;

/// Enforces the header/body agreement the specification requires.
///
/// Order matters: a version that disagrees with the body is a header mismatch,
/// while a version that agrees but is unsupported is an unsupported-version
/// error listing what this server does speak.
pub(super) fn validate_headers(
    headers: &HeaderMap,
    request: &Request,
    server: &Server,
) -> Result<(), RpcError> {
    // Validate required fields before committing the HTTP status for SSE.
    let params = request
        .params
        .as_ref()
        .ok_or_else(|| RpcError::invalid_params("missing params"))?;
    let meta = params
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or_else(|| RpcError::invalid_params("missing or invalid _meta"))?;
    let body_version = meta
        .get(META_PROTOCOL_VERSION)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("missing or invalid protocolVersion"))?;
    if !meta
        .get(META_CLIENT_CAPABILITIES)
        .is_some_and(Value::is_object)
    {
        return Err(RpcError::invalid_params(
            "missing or invalid clientCapabilities",
        ));
    }
    let version = required_header(headers, HEADER_PROTOCOL_VERSION)?;
    if version != body_version {
        return Err(RpcError::new(
            HEADER_MISMATCH,
            format!(
                "Header mismatch: {HEADER_PROTOCOL_VERSION} header value '{version}' \
                 does not match body value '{body_version}'"
            ),
        ));
    }
    if version != PROTOCOL_VERSION {
        return Err(RpcError::unsupported_version(
            version,
            vec![PROTOCOL_VERSION.to_owned()],
        ));
    }

    let method = required_header(headers, HEADER_METHOD)?;
    if method != request.method {
        return Err(RpcError::new(
            HEADER_MISMATCH,
            format!(
                "Header mismatch: {HEADER_METHOD} header value '{method}' \
                 does not match body value '{}'",
                request.method
            ),
        ));
    }

    // Only the methods this server implements carry a mirrored name.
    if request.method == METHOD_CALL_TOOL {
        let body_name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("missing or invalid tool name"))?;
        let header_name = required_header(headers, HEADER_NAME)?;
        let decoded = decode_header_value(header_name).ok_or_else(|| {
            RpcError::new(
                HEADER_MISMATCH,
                format!("{HEADER_NAME} header is not valid Base64 sentinel encoding"),
            )
        })?;
        if decoded != body_name {
            return Err(RpcError::new(
                HEADER_MISMATCH,
                format!(
                    "Header mismatch: {HEADER_NAME} header value '{decoded}' \
                     does not match body value '{body_name}'"
                ),
            ));
        }
        validate_param_headers(headers, request, server)?;
    }
    Ok(())
}

/// Enforces the `Mcp-Param-*` agreement for a call's designated arguments.
///
/// A header the tool designates must be present exactly when the argument carries
/// a value, and must agree with it after decoding. An unrecognized `Mcp-Param-*`
/// header is forwarded and ignored, as HTTP semantics require of an intermediary;
/// only a *recognized* one is validated.
fn validate_param_headers(
    headers: &HeaderMap,
    request: &Request,
    server: &Server,
) -> Result<(), RpcError> {
    let params = request.params.as_ref();
    let Some(name) = params
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
    else {
        return Ok(());
    };
    let Some(schema) = server.input_schema(name) else {
        // An unknown tool is the handler's error to report, not a header problem.
        return Ok(());
    };
    // A schema this server itself advertises should always be valid; if it is not,
    // no header can be demanded from it, so nothing is enforced.
    let Ok(designated) = header_params(&schema) else {
        return Ok(());
    };
    let empty = Value::Object(serde_json::Map::new());
    let arguments = params
        .and_then(|params| params.get("arguments"))
        .unwrap_or(&empty);

    for param in designated {
        let header = format!("{HEADER_PARAM_PREFIX}{}", param.name);
        let body_value = param.value_in(arguments);
        let found = headers.get(header.as_str());
        match (found, body_value) {
            (None, None) => continue,
            (None, Some(_)) => {
                return Err(RpcError::new(
                    HEADER_MISMATCH,
                    format!("required header `{header}` is missing"),
                ));
            }
            (Some(_), None) => {
                return Err(RpcError::new(
                    HEADER_MISMATCH,
                    format!(
                        "Header mismatch: {header} is present but the argument is \
                         absent or null"
                    ),
                ));
            }
            (Some(raw), Some(expected)) => {
                let raw = raw.to_str().map_err(|_| {
                    RpcError::new(
                        HEADER_MISMATCH,
                        format!("header `{header}` is not valid ASCII"),
                    )
                })?;
                let decoded = decode_header_value(raw).ok_or_else(|| {
                    RpcError::new(
                        HEADER_MISMATCH,
                        format!("{header} header is not valid Base64 sentinel encoding"),
                    )
                })?;
                if !agrees(&decoded, expected) {
                    return Err(RpcError::new(
                        HEADER_MISMATCH,
                        format!(
                            "Header mismatch: {header} header value '{decoded}' \
                             does not match body value '{expected}'"
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Whether a decoded header value agrees with the argument it mirrors.
///
/// Integers compare numerically, so `42.0` in the body matches a `42` header; the
/// specification asks for this because JSON numbers carry no int/float distinction.
fn agrees(decoded: &str, expected: &Value) -> bool {
    if let Some(int) = expected.as_i64() {
        return is_safe_integer(int)
            && decoded.parse::<i64>().is_ok_and(|mirrored| mirrored == int);
    }
    if let Some(float) = expected.as_f64()
        && let Ok(mirrored) = decoded.parse::<f64>()
    {
        return mirrored == float;
    }
    HeaderParam::render(expected).is_some_and(|rendered| rendered == decoded)
}

/// Reads a required header as a string, reporting a mismatch when absent.
fn required_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, RpcError> {
    headers
        .get(name)
        .ok_or_else(|| {
            RpcError::new(
                HEADER_MISMATCH,
                format!("required header `{name}` is missing"),
            )
        })?
        .to_str()
        .map_err(|_| {
            RpcError::new(
                HEADER_MISMATCH,
                format!("header `{name}` is not valid ASCII"),
            )
        })
}
