//! Tool listing, invocation, progress and input retries.
use super::cache::expiry;
use super::request::{
    classify_result, decode_complete, no_elicitation_handler, to_map, unrecognized_result_type,
};
use super::{Client, ElicitationHandler, Progress, RemoteTool};
use crate::Error;
#[cfg(feature = "http-client")]
use crate::protocol::headers::header_params;
#[cfg(feature = "http-client")]
use crate::protocol::jsonrpc::HEADER_MISMATCH;
use crate::protocol::jsonrpc::{INVALID_PARAMS, INVALID_REQUEST};
use crate::protocol::mrtr::{
    InputRequest, InputRequests, InputRequiredResult, InputResponse, InputResponseFields,
    InputResponses,
};
use crate::protocol::types::{
    CallToolParams, CallToolResult, ListToolsResult, METHOD_CALL_TOOL, METHOD_LIST_TOOLS,
    PaginatedParams, ProgressToken, ResultType, Tool as WireTool,
};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

/// How many attempts one call makes before giving up on `input_required`.
///
/// A server may re-ask indefinitely, so the bound is local policy rather than
/// anything the specification fixes.
pub(super) const MAX_INPUT_ROUNDS: usize = 8;

/// Retires a progress token when the attempt it guards leaves scope.
///
/// Held across the fallible send and decode, so any early return still marks
/// the token inactive and a report arriving afterwards is dropped.
struct TokenGuard<'a> {
    sink: Option<&'a Progress>,
    token: Option<&'a ProgressToken>,
}

impl<'a> TokenGuard<'a> {
    fn new(sink: Option<&'a Progress>, token: Option<&'a ProgressToken>) -> Self {
        Self { sink, token }
    }
}

impl Drop for TokenGuard<'_> {
    fn drop(&mut self) {
        if let (Some(sink), Some(token)) = (self.sink, self.token) {
            sink.finish(token);
        }
    }
}

impl Client {
    /// Probes the server with `ping` and waits for its empty answer.
    ///
    /// The liveness check belongs to the legacy revision and is answered at any
    /// point of a legacy session, before `initialize` too. A stateless server
    /// has no such method, so there it surfaces as
    /// [`Error::Protocol`] with `METHOD_NOT_FOUND` rather than being silently
    /// accepted.
    pub async fn ping(&self) -> Result<(), Error> {
        let method = crate::protocol::legacy::METHOD_PING;
        self.send_request(method, Map::new()).await?;
        Ok(())
    }

    /// Lists every tool, following `nextCursor` across pages.
    ///
    /// Listings are limited to 1,024 pages and 65,536 advertised tools.
    /// Repeated cursors or exceeding either limit return [`Error::Pagination`].
    ///
    /// Each tool becomes a [`RemoteTool`] sharing this client handle, ready to
    /// add to an agent's tool set.
    ///
    /// The listing is reused while the server's `ttlMs` keeps it fresh, so a
    /// repeated call costs no round trip; [`Client::invalidate_cache`] discards
    /// it early. Handles already handed out stay callable either way.
    ///
    /// Over Streamable HTTP a tool whose `x-mcp-header` annotations violate the
    /// specification is excluded and reported on stderr, so one malformed
    /// definition cannot take the usable tools down with it. Stdio ignores the
    /// annotations entirely.
    pub async fn tools(self: &Arc<Self>) -> Result<Vec<RemoteTool>, Error> {
        if let Some(cached) = self.tools_cache.load() {
            return Ok(self.wrap(&cached));
        }
        let (wire, expires_at) = self.list_tools_wire().await?;
        let tools = self.wrap(&wire);
        if let Some(expires_at) = expires_at {
            self.tools_cache.store(wire, expires_at);
        }
        Ok(tools)
    }

    /// Wraps advertisements as tools calling through this handle.
    fn wrap(self: &Arc<Self>, wire: &[WireTool]) -> Vec<RemoteTool> {
        wire.iter()
            .map(|tool| RemoteTool::new(Arc::clone(self), tool))
            .collect()
    }

    /// Fetches every page, keeping the usable advertisements and their freshness.
    ///
    /// Each page is independently cacheable and its clock starts when it arrives,
    /// so the assembled listing is fresh only while *every* page still is: the
    /// earliest deadline wins, and one immediately-stale page makes the whole
    /// listing uncacheable. Re-fetching from the first page also keeps the
    /// snapshot consistent, which resuming mid-list would not.
    pub(super) async fn list_tools_wire(&self) -> Result<(Vec<WireTool>, Option<Instant>), Error> {
        let legacy = self.resolved().await?.legacy;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut expires_at: Option<Instant> = None;
        const MAX_PAGES: usize = 1024;
        const MAX_TOOLS: usize = 65_536;
        let mut seen = HashSet::new();
        let mut remaining = MAX_TOOLS;
        let mut cacheable = true;
        loop {
            let params = if legacy {
                let mut map = Map::new();
                if let Some(cursor) = &cursor {
                    map.insert("cursor".to_owned(), Value::String(cursor.clone()));
                }
                map
            } else {
                let mut params = PaginatedParams::new();
                params.meta = self.meta();
                params.cursor = cursor.clone();
                to_map(params)?
            };
            let value = self.send_request(METHOD_LIST_TOOLS, params).await?;
            let result: ListToolsResult = decode_complete(value)?;
            match expiry(result.fields.ttl_ms) {
                Some(page) => {
                    expires_at = Some(expires_at.map_or(page, |earlier| earlier.min(page)));
                }
                None => cacheable = false,
            }
            remaining = remaining
                .checked_sub(result.fields.tools.len())
                .ok_or(Error::Pagination("too many tools"))?;
            for wire in result.fields.tools {
                if self.advertises(&wire) {
                    tools.push(wire);
                }
            }
            match result.fields.next_cursor {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(Error::Pagination("repeated cursor"));
                    }
                    if seen.len() >= MAX_PAGES {
                        return Err(Error::Pagination("too many pages"));
                    }
                    cursor = Some(next);
                }
                None => break,
            }
        }
        Ok((tools, cacheable.then_some(expires_at).flatten()))
    }

    /// Calls a tool, returning its result with any in-band failure flag intact.
    ///
    /// Transport and protocol failures are [`Error`]; a tool that failed while
    /// running comes back as `Ok` with `is_error` set, so the caller decides how
    /// to surface it.
    ///
    /// An `input_required` answer is fulfilled through the handler installed by
    /// [`Client::with_elicitation`] and the call retried, up to a local bound of
    /// attempts ([`Error::TooManyRoundTrips`]). The legacy revision has no such
    /// flow, so there it stays an error.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<CallToolResult, Error> {
        let arguments = match arguments {
            Value::Object(map) => Some(map),
            Value::Null => None,
            _ => {
                return Err(Error::Protocol {
                    code: INVALID_PARAMS,
                    message: "tool arguments must be a JSON object".to_owned(),
                    data: None,
                });
            }
        };
        if self.resolved().await?.legacy {
            let mut map = Map::new();
            map.insert("name".to_owned(), Value::String(name.to_owned()));
            if let Some(arguments) = arguments {
                map.insert("arguments".to_owned(), Value::Object(arguments));
            }
            let value = self.send_request(METHOD_CALL_TOOL, map).await?;
            return decode_complete(value);
        }

        // Each attempt is a fresh request: the exchange allocates a new id, which
        // is what the specification requires of a retry. Only the answers and the
        // server's opaque state carry over, and only into the next attempt.
        let mut retry = InputResponseFields::default();
        #[cfg(feature = "http-client")]
        let mut refreshed = false;
        for _ in 0..MAX_INPUT_ROUNDS {
            let mut params = match &arguments {
                Some(map) => CallToolParams::new(name, map.clone()),
                None => CallToolParams::without_arguments(name),
            };
            params.meta = self.meta();
            params.retry = retry.clone();
            // Each attempt opts in under a fresh token; the guard retires it on
            // every exit path, including early errors, so a late report is dropped.
            let token = match &self.progress {
                Some(sink) => {
                    let token = sink.begin();
                    params.meta.progress_token = Some(token.clone());
                    Some(token)
                }
                None => None,
            };
            let _retire = TokenGuard::new(self.progress.as_deref(), token.as_ref());
            let value = match self.send_request(METHOD_CALL_TOOL, to_map(params)?).await {
                Ok(value) => value,
                // A header mismatch means the mirrored arguments disagreed with
                // the body, usually because the schema changed since listing.
                // Re-read it and retry once; a second mismatch is a real failure.
                #[cfg(feature = "http-client")]
                Err(Error::Protocol { code, .. })
                    if code == HEADER_MISMATCH && !refreshed && self.exchange.mirrors_headers() =>
                {
                    self.refresh_schemas().await?;
                    refreshed = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            match classify_result(&value)? {
                ResultType::Complete(_) => return Ok(serde_json::from_value(value)?),
                ResultType::Other(name) => return Err(unrecognized_result_type(name)),
                ResultType::InputRequired(_) => {
                    let required: InputRequiredResult = serde_json::from_value(value)?;
                    let responses = match &required.input_requests {
                        Some(requests) => {
                            let handler = self
                                .elicitation
                                .as_ref()
                                .ok_or_else(no_elicitation_handler)?;
                            Some(fulfill(handler.as_ref(), requests).await?)
                        }
                        // Load shedding: the server asks for nothing, only that
                        // the call be retried later carrying its state.
                        None => None,
                    };
                    retry = InputResponseFields {
                        input_responses: responses,
                        request_state: required.request_state,
                    };
                }
            }
        }
        Err(Error::TooManyRoundTrips {
            limit: MAX_INPUT_ROUNDS,
        })
    }

    /// Re-reads the tool schemas after a header mismatch, so a retry can mirror
    /// the current annotations.
    ///
    /// The specification asks a client to re-list when a server rejects mirrored
    /// headers: the schema may have changed since the listing this client cached.
    /// That cached listing is what the mismatch disproves, so it is replaced by
    /// the fresh one rather than left to expire — otherwise the next [`Client::tools`]
    /// would hand back the very schemas the server just rejected. The caller's
    /// tool handles stay valid throughout.
    #[cfg(feature = "http-client")]
    async fn refresh_schemas(&self) -> Result<(), Error> {
        let (wire, expires_at) = self.list_tools_wire().await?;
        match expires_at {
            Some(expires_at) => self.tools_cache.store(wire, expires_at),
            None => self.tools_cache.clear(),
        }
        Ok(())
    }

    /// Whether an advertisement is usable on this transport, caching its schema.
    ///
    /// Streamable HTTP must exclude a tool whose `x-mcp-header` annotations are
    /// invalid; every other transport accepts it and needs no schema.
    fn advertises(&self, wire: &crate::protocol::types::Tool) -> bool {
        if !self.exchange.mirrors_headers() {
            return true;
        }
        #[cfg(feature = "http-client")]
        if let Err(reason) = header_params(&wire.input_schema) {
            eprintln!("[mcp client] rejecting tool `{}`: {reason}", wire.name);
            return false;
        }
        self.exchange
            .remember_schema(&wire.name, &wire.input_schema);
        true
    }
}

/// Answers every request the server asked for, keyed by its own identifiers.
async fn fulfill(
    handler: &dyn ElicitationHandler,
    requests: &InputRequests,
) -> Result<InputResponses, Error> {
    let mut responses = InputResponses::new();
    for (key, request) in requests {
        let response = match request {
            InputRequest::Elicit { params } => InputResponse::Elicit(handler.elicit(params).await?),
            // Roots and sampling were deprecated; anything else is unfulfillable.
            InputRequest::Other(_) => {
                return Err(Error::Protocol {
                    code: INVALID_REQUEST,
                    message: "server requested an input kind this client cannot fulfill".to_owned(),
                    data: None,
                });
            }
        };
        responses.insert(key.clone(), response);
    }
    Ok(responses)
}
