//! Streamable HTTP wire conventions shared by both halves.
//!
//! The 2026-07-28 revision mirrors selected JSON-RPC body fields into HTTP
//! headers so intermediaries can route without parsing the body, and requires
//! servers to reject any disagreement between the two. The header names and the
//! Base64 sentinel encoding live here so the client and server cannot drift.
//!
//! Header names are stored lowercase because HTTP field names are
//! case-insensitive and both `axum` and `reqwest` normalize to lowercase.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The protocol version of this request; must equal the body's `_meta` version.
pub const HEADER_PROTOCOL_VERSION: &str = "mcp-protocol-version";
/// The JSON-RPC `method`, mirrored for every request.
pub const HEADER_METHOD: &str = "mcp-method";
/// The `params.name` (or `params.uri`) of the call, mirrored when present.
pub const HEADER_NAME: &str = "mcp-name";
/// The prefix of a mirrored tool parameter header, `Mcp-Param-{Name}`.
pub const HEADER_PARAM_PREFIX: &str = "mcp-param-";
/// Disables reverse-proxy buffering so SSE events arrive immediately.
pub const HEADER_ACCEL_BUFFERING: &str = "x-accel-buffering";

/// A single JSON object response.
pub const CONTENT_TYPE_JSON: &str = "application/json";
/// An SSE response stream scoped to one request.
pub const CONTENT_TYPE_SSE: &str = "text/event-stream";
/// What a conforming client sends in `Accept`: both response shapes.
pub const ACCEPT_BOTH: &str = "application/json, text/event-stream";

/// Marks a header value as Base64-encoded UTF-8. Case-sensitive, per the spec.
const SENTINEL_PREFIX: &str = "=?base64?";
/// The closing marker of the Base64 sentinel format.
const SENTINEL_SUFFIX: &str = "?=";

/// Encodes a value for use as an HTTP header value.
///
/// Plain visible ASCII passes through unchanged. Anything else — non-ASCII,
/// control characters, whitespace, or a value that already looks like the
/// sentinel — is Base64-encoded as `=?base64?{encoded}?=` so it cannot be
/// mistaken for a literal or inject header syntax.
pub fn encode_header_value(value: &str) -> String {
    if is_plain_safe(value) {
        return value.to_owned();
    }
    format!(
        "{SENTINEL_PREFIX}{}{SENTINEL_SUFFIX}",
        STANDARD.encode(value.as_bytes())
    )
}

/// Decodes a header value, reversing [`encode_header_value`].
///
/// Returns `None` when the sentinel is present but the payload is not valid
/// Base64 or not valid UTF-8, which a server must reject rather than guess at.
pub fn decode_header_value(value: &str) -> Option<String> {
    let Some(encoded) = value
        .strip_prefix(SENTINEL_PREFIX)
        .and_then(|rest| rest.strip_suffix(SENTINEL_SUFFIX))
    else {
        return Some(value.to_owned());
    };
    let bytes = STANDARD.decode(encoded).ok()?;
    String::from_utf8(bytes).ok()
}

/// Whether a value can travel as a plain header value without encoding.
///
/// Only visible ASCII (0x21–0x7E) is accepted here. The specification also
/// permits interior spaces and tabs, but encoding those is always legal, so
/// rejecting them keeps the rule simple and identical on both ends.
fn is_plain_safe(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| (0x21..=0x7E).contains(&byte))
        && !(value.starts_with(SENTINEL_PREFIX) && value.ends_with(SENTINEL_SUFFIX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_ascii_passes_through() {
        assert_eq!(encode_header_value("get_weather"), "get_weather");
        assert_eq!(decode_header_value("get_weather").unwrap(), "get_weather");
    }

    #[test]
    fn non_ascii_uses_the_sentinel() {
        let encoded = encode_header_value("Hello, 世界");
        assert_eq!(encoded, "=?base64?SGVsbG8sIOS4lueVjA==?=");
        assert_eq!(decode_header_value(&encoded).unwrap(), "Hello, 世界");
    }

    #[test]
    fn whitespace_and_control_characters_are_encoded() {
        for value in [" padded ", "line1\nline2", "a\tb", ""] {
            let encoded = encode_header_value(value);
            assert!(
                encoded.starts_with(SENTINEL_PREFIX),
                "{value:?} -> {encoded}"
            );
            assert_eq!(decode_header_value(&encoded).unwrap(), value);
        }
    }

    #[test]
    fn a_literal_sentinel_is_itself_encoded_to_avoid_ambiguity() {
        let literal = "=?base64?literal?=";
        let encoded = encode_header_value(literal);
        assert_ne!(encoded, literal);
        assert_eq!(decode_header_value(&encoded).unwrap(), literal);
    }

    #[test]
    fn a_corrupt_sentinel_payload_is_rejected() {
        assert!(decode_header_value("=?base64?not!valid?=").is_none());
        // Valid Base64 of invalid UTF-8 must also be rejected.
        assert!(decode_header_value("=?base64?//8=?=").is_none());
    }
}
