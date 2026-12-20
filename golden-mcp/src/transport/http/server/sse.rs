//! Response streaming and cancellation of progress-reporting calls.
use super::json_error;
use crate::protocol::{
    Request, Response, RpcError, http::HEADER_ACCEL_BUFFERING, types::ProgressToken,
};
use crate::{
    server::{Reporter, Server},
    transport::progress::PROGRESS_BUFFER,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response as HttpResponse, Sse, sse::Event},
};
use futures_util::stream;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Streams a call's progress notifications, then its response, then closes.
///
/// The response terminates the stream, as the specification asks. Status is 200:
/// a failure is reported in the JSON-RPC body, which is only known once the call
/// finishes, and SSE headers are already sent by then.
pub(super) fn reported_sse(
    server: &Arc<Server>,
    request: Request,
    token: ProgressToken,
) -> HttpResponse {
    let (tx, rx) = mpsc::channel(PROGRESS_BUFFER);
    let server = Arc::clone(server);
    // The response body owns this set: dropping the SSE stream aborts the call.
    let mut handling = tokio::task::JoinSet::new();
    let id = request.id.clone();
    handling.spawn(async move {
        server
            .handle_reported(request, Some(Reporter::new(token, tx)))
            .await
    });

    // Progress first, then the response as the final event. Unfolding over the
    // receiver keeps the order without buffering the whole call.
    let events = stream::unfold(
        (rx, handling, id),
        |(mut rx, mut handling, id)| async move {
            match rx.recv().await {
                Some(note) => Some((event_of(&note), (rx, handling, id))),
                // The reporter dropped: the call is done, so emit its response.
                None => {
                    let response = handling.join_next().await?.unwrap_or_else(|_| {
                        Response::error(id.clone(), RpcError::internal("request handler failed"))
                    });
                    Some((event_of(&response), (rx, handling, id)))
                }
            }
        },
    );
    (
        StatusCode::OK,
        [(HEADER_ACCEL_BUFFERING, "no")],
        Sse::new(events),
    )
        .into_response()
}

/// Serializes one message as an SSE event, dropping it if it cannot encode.
fn event_of<T: serde::Serialize>(message: &T) -> Result<Event, std::convert::Infallible> {
    Ok(match serde_json::to_string(message) {
        Ok(payload) => Event::default().data(payload),
        // An unserializable message is skipped rather than ending the stream:
        // the response still has to arrive.
        Err(_) => Event::default().comment("unencodable message skipped"),
    })
}

/// Wraps the response in a single-event SSE stream that then closes.
///
/// `X-Accel-Buffering: no` keeps reverse proxies from holding the event back.
/// No keep-alive is set: the stream ends immediately after the response, and
/// keep-alive comments only matter for long-lived streams.
pub(super) fn sse_response(status: StatusCode, response: &Response) -> HttpResponse {
    let payload = match serde_json::to_string(response) {
        Ok(payload) => payload,
        Err(error) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                RpcError::internal(error.to_string()),
            );
        }
    };
    let stream =
        stream::once(
            async move { Ok::<_, std::convert::Infallible>(Event::default().data(payload)) },
        );
    // `Sse` sets `Content-Type: text/event-stream` itself; only the proxy hint is
    // added here, so it cannot be overridden.
    (status, [(HEADER_ACCEL_BUFFERING, "no")], Sse::new(stream)).into_response()
}
