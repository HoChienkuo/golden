//! The `x-mcp-header` schema extension: which tool arguments mirror into headers.
//!
//! A server may mark a parameter in its `inputSchema` with `x-mcp-header`, naming
//! the suffix of an `Mcp-Param-{Name}` header. Intermediaries can then route or
//! rate-limit on argument values without parsing the body. Designating parameters
//! is optional for servers, but Streamable HTTP clients must honor the annotation
//! and must reject a tool definition that violates its constraints.
//!
//! Both halves read the same extraction so they cannot disagree about which
//! headers a call owes: the client mirrors them, the server validates them against
//! the body. Only the *annotation* rules live here; value encoding belongs to
//! [`super::http`].
//!
//! Reachability is deliberately narrow. An annotation counts only when every step
//! from the schema root is a `properties` key — never through `items`, composition
//! or conditional keywords, or `$ref`. An annotation anywhere else makes the whole
//! tool invalid rather than being ignored: a client could not know where to read
//! the value from, so silently dropping it would hide a broken definition.

use serde_json::Value;

/// The schema property designating a mirrored header, whose value names the suffix.
pub const MCP_HEADER_EXTENSION: &str = "x-mcp-header";

/// The largest integer a mirrored parameter may carry: JavaScript's `2^53 - 1`.
///
/// Mirrored integers must survive a JSON round trip through an intermediary that
/// uses doubles, so the specification bounds them to the exactly-representable
/// range. The negative bound is the mirror image.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// One parameter the schema designates for mirroring into `Mcp-Param-{name}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderParam {
    /// The `x-mcp-header` value, used verbatim as the header name suffix.
    pub name: String,
    /// The chain of `properties` keys leading from the schema root to the value.
    pub path: Vec<String>,
}

impl HeaderParam {
    /// Reads the annotated value out of a call's arguments.
    ///
    /// `None` when any step is missing, and when the value is `null`: both cases
    /// mean the header is omitted rather than sent empty.
    pub fn value_in<'a>(&self, arguments: &'a Value) -> Option<&'a Value> {
        let mut current = arguments;
        for key in &self.path {
            current = current.get(key)?;
        }
        (!current.is_null()).then_some(current)
    }

    /// Renders a value as a header string, per the specification's conversion.
    ///
    /// Strings pass through, integers become decimal, booleans lowercase. A
    /// `number` or a composite has no defined representation and yields `None`;
    /// a conforming schema never annotates one, but a peer's arguments might still
    /// carry it.
    pub fn render(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Bool(flag) => Some(flag.to_string()),
            Value::Number(number) => number.as_i64().map(|int| int.to_string()),
            _ => None,
        }
    }
}

/// Extracts the designated parameters, or explains why the definition is invalid.
///
/// A client must exclude a tool whose schema fails here from `tools/list`; one
/// malformed definition must not take the valid ones down with it.
pub fn header_params(schema: &Value) -> Result<Vec<HeaderParam>, String> {
    // Checked before extraction: an unreachable annotation invalidates the tool
    // even when a reachable one would otherwise have been usable.
    if let Some(location) = unreachable_annotation(schema, &mut Vec::new()) {
        return Err(format!(
            "{MCP_HEADER_EXTENSION} at `{location}` is not statically reachable \
             through properties alone"
        ));
    }
    let mut found = Vec::new();
    walk(schema, &mut Vec::new(), &mut found)?;
    // Uniqueness is case-insensitive because HTTP field names are, so `Region`
    // and `region` would collide on the wire even though the schema distinguishes
    // them. Checked after the walk so a structural violation is reported first.
    for (index, param) in found.iter().enumerate() {
        if found[..index]
            .iter()
            .any(|earlier| earlier.name.eq_ignore_ascii_case(&param.name))
        {
            return Err(format!(
                "duplicate {} value `{}` (case-insensitive)",
                MCP_HEADER_EXTENSION, param.name
            ));
        }
    }
    Ok(found)
}

/// Walks the statically reachable properties, collecting annotated ones.
fn walk(
    schema: &Value,
    path: &mut Vec<String>,
    found: &mut Vec<HeaderParam>,
) -> Result<(), String> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    for (key, property) in properties {
        path.push(key.clone());
        if let Some(annotation) = property.get(MCP_HEADER_EXTENSION) {
            validate(annotation, property, path)?;
            found.push(HeaderParam {
                name: annotation.as_str().unwrap_or_default().to_owned(),
                path: path.clone(),
            });
        }
        // Nested objects are reachable as long as every step is a `properties`
        // key, so descend only through `properties` and never through `items`.
        walk(property, path, found)?;
        path.pop();
    }
    Ok(())
}

/// Finds an annotation that is not reachable through `properties` keys alone.
///
/// Returns where it was found, as a display path. Every non-`properties` child is
/// searched, so `items`, `oneOf`/`anyOf`/`allOf`/`not`, `if`/`then`/`else`, `$defs`
/// and any other keyword are all covered without enumerating them.
fn unreachable_annotation(schema: &Value, path: &mut Vec<String>) -> Option<String> {
    let properties = schema.get("properties").and_then(Value::as_object);
    // A `properties` key is a step down the reachable chain; every other keyword
    // leaves it, so anything annotated beneath one is unreachable.
    if let Some(object) = schema.as_object() {
        for (keyword, child) in object {
            if keyword == "properties" {
                continue;
            }
            path.push(keyword.clone());
            let found = scan_anywhere(child, path);
            path.pop();
            if found.is_some() {
                return found;
            }
        }
    }
    for (key, property) in properties.into_iter().flatten() {
        path.push(key.clone());
        let found = unreachable_annotation(property, path);
        path.pop();
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Searches every descendant of a non-`properties` subtree for an annotation.
fn scan_anywhere(value: &Value, path: &mut Vec<String>) -> Option<String> {
    match value {
        Value::Object(object) => {
            if object.contains_key(MCP_HEADER_EXTENSION) {
                return Some(path.join("."));
            }
            for (key, child) in object {
                path.push(key.clone());
                let found = scan_anywhere(child, path);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            None
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push(index.to_string());
                let found = scan_anywhere(item, path);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            None
        }
        _ => None,
    }
}

/// Checks one annotation against every constraint the specification places on it.
fn validate(annotation: &Value, property: &Value, path: &[String]) -> Result<(), String> {
    let location = path.join(".");
    let Some(name) = annotation.as_str() else {
        return Err(format!(
            "{MCP_HEADER_EXTENSION} at `{location}` must be a string"
        ));
    };
    if name.is_empty() {
        return Err(format!(
            "{MCP_HEADER_EXTENSION} at `{location}` must not be empty"
        ));
    }
    if !name.bytes().all(is_token_byte) {
        return Err(format!(
            "{MCP_HEADER_EXTENSION} value `{name}` at `{location}` is not an HTTP token"
        ));
    }
    match property.get("type").and_then(Value::as_str) {
        // `number` is excluded explicitly: a float has no stable header form.
        Some("string" | "integer" | "boolean") => Ok(()),
        Some(other) => Err(format!(
            "{MCP_HEADER_EXTENSION} at `{location}` requires a string, integer or \
             boolean parameter, not `{other}`"
        )),
        None => Err(format!(
            "{MCP_HEADER_EXTENSION} at `{location}` requires a declared primitive type"
        )),
    }
}

/// Whether a byte is an RFC 9110 `tchar`, the alphabet of HTTP field names.
///
/// This also excludes CR, LF and every other control character, so a value passing
/// here cannot inject header syntax.
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Whether an integer argument is exactly representable as a JavaScript number.
pub fn is_safe_integer(value: i64) -> bool {
    (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(properties: Value) -> Value {
        json!({ "type": "object", "properties": properties })
    }

    #[test]
    fn an_annotated_string_is_extracted_with_its_path() {
        let schema = schema(json!({
            "region": { "type": "string", "x-mcp-header": "Region" },
            "query": { "type": "string" }
        }));
        let params = header_params(&schema).unwrap();
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "Region");
        assert_eq!(params[0].path, vec!["region"]);
    }

    #[test]
    fn nested_properties_are_reachable_through_properties_only() {
        let schema = schema(json!({
            "outer": {
                "type": "object",
                "properties": {
                    "inner": { "type": "integer", "x-mcp-header": "Inner" }
                }
            }
        }));
        let params = header_params(&schema).unwrap();
        assert_eq!(params[0].path, vec!["outer", "inner"]);
    }

    #[test]
    fn a_schema_without_annotations_yields_nothing() {
        assert!(
            header_params(&json!({ "type": "object" }))
                .unwrap()
                .is_empty()
        );
        assert!(
            header_params(&schema(json!({ "a": { "type": "string" } })))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn empty_non_string_and_non_token_names_are_invalid() {
        for annotation in [json!(""), json!(7), json!("has space"), json!("a\r\nb")] {
            let schema = schema(json!({
                "p": { "type": "string", "x-mcp-header": annotation }
            }));
            assert!(header_params(&schema).is_err(), "{annotation}");
        }
    }

    #[test]
    fn every_tchar_is_accepted() {
        let name = "aZ09!#$%&'*+-.^_`|~";
        let schema = schema(json!({ "p": { "type": "string", "x-mcp-header": name } }));
        assert_eq!(header_params(&schema).unwrap()[0].name, name);
    }

    #[test]
    fn duplicates_are_detected_case_insensitively() {
        let schema = schema(json!({
            "a": { "type": "string", "x-mcp-header": "Region" },
            "b": { "type": "string", "x-mcp-header": "region" }
        }));
        let error = header_params(&schema).expect_err("the names collide on the wire");
        assert!(error.contains("case-insensitive"), "{error}");
    }

    #[test]
    fn number_and_composite_types_are_rejected() {
        for kind in ["number", "object", "array", "null"] {
            let schema = schema(json!({
                "p": { "type": kind, "x-mcp-header": "P" }
            }));
            assert!(header_params(&schema).is_err(), "{kind}");
        }
        // No declared type at all is equally unusable.
        let schema = schema(json!({ "p": { "x-mcp-header": "P" } }));
        assert!(header_params(&schema).is_err());
    }

    #[test]
    fn string_integer_and_boolean_are_all_allowed() {
        for kind in ["string", "integer", "boolean"] {
            let schema = schema(json!({ "p": { "type": kind, "x-mcp-header": "P" } }));
            assert_eq!(header_params(&schema).unwrap().len(), 1, "{kind}");
        }
    }

    #[test]
    fn an_annotation_under_items_invalidates_the_tool() {
        let schema = schema(json!({
            "list": {
                "type": "array",
                "items": { "type": "string", "x-mcp-header": "Item" }
            }
        }));
        let error = header_params(&schema).expect_err("items is not a properties step");
        assert!(error.contains("statically reachable"), "{error}");
    }

    #[test]
    fn an_annotation_on_a_composite_branch_invalidates_the_tool() {
        for branch in ["oneOf", "anyOf", "allOf"] {
            let schema = schema(json!({
                "choice": { branch: [{ "type": "string", "x-mcp-header": "Choice" }] }
            }));
            assert!(header_params(&schema).is_err(), "{branch}");
        }
        for keyword in ["not", "if", "then", "else"] {
            let schema = schema(json!({
                "choice": { keyword: { "type": "string", "x-mcp-header": "Choice" } }
            }));
            assert!(header_params(&schema).is_err(), "{keyword}");
        }
    }

    #[test]
    fn an_unreachable_annotation_invalidates_even_alongside_a_valid_one() {
        let schema = schema(json!({
            "good": { "type": "string", "x-mcp-header": "Good" },
            "bad": {
                "type": "array",
                "items": { "type": "string", "x-mcp-header": "Bad" }
            }
        }));
        assert!(header_params(&schema).is_err());
    }

    #[test]
    fn an_annotation_in_defs_is_unreachable() {
        let schema = json!({
            "type": "object",
            "properties": { "a": { "$ref": "#/$defs/A" } },
            "$defs": { "A": { "type": "string", "x-mcp-header": "A" } }
        });
        assert!(header_params(&schema).is_err());
    }

    #[test]
    fn additional_properties_is_not_a_properties_step() {
        let schema = schema(json!({
            "map": {
                "type": "object",
                "additionalProperties": { "type": "string", "x-mcp-header": "V" }
            }
        }));
        assert!(header_params(&schema).is_err());
    }

    #[test]
    fn a_missing_or_null_value_omits_the_header() {
        let param = HeaderParam {
            name: "Region".to_owned(),
            path: vec!["outer".to_owned(), "region".to_owned()],
        };
        assert_eq!(
            param.value_in(&json!({ "outer": { "region": "us-west1" } })),
            Some(&json!("us-west1"))
        );
        assert!(param.value_in(&json!({ "outer": {} })).is_none());
        assert!(param.value_in(&json!({})).is_none());
        assert!(
            param
                .value_in(&json!({ "outer": { "region": null } }))
                .is_none()
        );
    }

    #[test]
    fn values_render_by_the_specified_type_conversion() {
        assert_eq!(HeaderParam::render(&json!("us-west1")).unwrap(), "us-west1");
        assert_eq!(HeaderParam::render(&json!(42)).unwrap(), "42");
        assert_eq!(HeaderParam::render(&json!(-7)).unwrap(), "-7");
        assert_eq!(HeaderParam::render(&json!(true)).unwrap(), "true");
        assert_eq!(HeaderParam::render(&json!(false)).unwrap(), "false");
        // A float and a composite have no defined header representation.
        assert!(HeaderParam::render(&json!(4.2)).is_none());
        assert!(HeaderParam::render(&json!({ "a": 1 })).is_none());
    }

    #[test]
    fn the_safe_integer_range_is_symmetric() {
        assert!(is_safe_integer(MAX_SAFE_INTEGER));
        assert!(is_safe_integer(-MAX_SAFE_INTEGER));
        assert!(!is_safe_integer(MAX_SAFE_INTEGER + 1));
        assert!(!is_safe_integer(-MAX_SAFE_INTEGER - 1));
    }
}
