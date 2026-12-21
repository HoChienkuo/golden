use crate::Error;
use crate::store::Namespace;

/// The separator used to flatten a [`Namespace`] into a single column value.
const SEP: char = '/';

/// Flattens a namespace into a length-prefixed, `/`-joined string.
///
/// The length prefix makes the encoding unambiguous even when a segment
/// contains the separator, so decoding always recovers the exact segments.
pub(crate) fn encode_namespace(namespace: &[String]) -> String {
    namespace
        .iter()
        .map(|segment| format!("{}:{segment}", segment.len()))
        .collect::<Vec<_>>()
        .join(&SEP.to_string())
}

/// Reverses [`encode_namespace`].
pub(crate) fn decode_namespace(encoded: &str) -> Result<Namespace, Error> {
    let mut remaining = encoded;
    let mut namespace = Vec::new();
    while !remaining.is_empty() {
        let (len, rest) = remaining
            .split_once(':')
            .ok_or_else(|| malformed("missing namespace length".into()))?;
        let len = len
            .parse::<usize>()
            .map_err(|_| malformed(format!("invalid namespace length: {len}")))?;
        let (segment, tail) = rest
            .split_at_checked(len)
            .ok_or_else(|| malformed("invalid namespace segment length".into()))?;
        namespace.push(segment.to_owned());
        if tail.is_empty() {
            break;
        }
        remaining = tail
            .strip_prefix(SEP)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| malformed("invalid namespace separator".into()))?;
    }
    Ok(namespace)
}

#[cfg(any(feature = "persistence-mysql", feature = "persistence-postgres"))]
/// Returns the LIKE pattern matching `prefix` and any deeper namespace.
///
/// `\_`, `\%`, and `\\` are escape sequences under both
/// `ESCAPE '\'` (SQLite) and `ESCAPE '\\'` (MySQL and PostgreSQL), so the same
/// pattern works for every backend.
pub(crate) fn prefix_like(prefix: &[String]) -> String {
    if prefix.is_empty() {
        return "%".to_string();
    }
    // Escape LIKE metacharacters in the encoded prefix, then append a wildcard
    // to match any deeper namespace.
    let encoded = encode_namespace(prefix);
    let escaped = encoded
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("{escaped}%")
}

fn malformed(message: String) -> Error {
    Error::Persistence { message }
}
