//! Framing for providers that send one JSON payload per SSE data line.
use super::chat::ChatEvent;
use crate::Error;
use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use futures_util::StreamExt;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

/// A provider defines the payload format and its explicit end marker.
pub(super) trait Decoder {
    const PREMATURE_EOF: &'static str;

    fn invalid_utf8(error: std::str::Utf8Error) -> Error {
        Error::Stream(error.to_string())
    }

    /// Queue events in wire order and return true upon reaching the end marker.
    fn decode(&mut self, data: &str, pending: &mut VecDeque<ChatEvent>) -> Result<bool, Error>;
}

/// Retains incomplete UTF-8 lines across chunks and drains events before reading more.
pub(super) struct SseStream<S, D> {
    inner: S,
    decoder: D,
    buffer: BytesMut,
    pending: VecDeque<ChatEvent>,
    done: bool,
}

impl<S, D: Decoder> SseStream<S, D> {
    pub(super) fn new(inner: S, decoder: D) -> Self {
        Self {
            inner,
            decoder,
            buffer: BytesMut::new(),
            pending: VecDeque::new(),
            done: false,
        }
    }

    fn line(&mut self, bytes: &[u8]) -> Result<bool, Error> {
        let line = std::str::from_utf8(bytes).map_err(D::invalid_utf8)?;
        let Some(data) = line
            .trim()
            .strip_prefix("data:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        self.decoder.decode(data, &mut self.pending)
    }
}

impl<S, D> Stream for SseStream<S, D>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
    D: Decoder + Unpin,
{
    type Item = Result<ChatEvent, Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(event) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }
            if this.done {
                return Poll::Ready(None);
            }
            if let Some(end) = this.buffer.iter().position(|&b| b == b'\n') {
                let line = this.buffer.split_to(end + 1);
                match this.line(&line) {
                    Ok(done) => this.done = done,
                    Err(error) => {
                        this.pending.clear();
                        this.done = true;
                        return Poll::Ready(Some(Err(error)));
                    }
                }
                continue;
            }
            match futures_util::ready!(this.inner.poll_next_unpin(cx)) {
                Some(Ok(bytes)) => this.buffer.extend_from_slice(&bytes),
                Some(Err(error)) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(Error::Request(error))));
                }
                None => {
                    this.done = true;
                    return Poll::Ready(Some(Err(Error::Stream(D::PREMATURE_EOF.into()))));
                }
            }
        }
    }
}

/// Defer the HTTP call and any request construction error until the first poll.
pub(super) fn stream(
    request: Result<reqwest::RequestBuilder, Error>,
    decoder: impl Decoder + Unpin + Send + 'static,
) -> super::chat::ChatStream<'static> {
    Box::pin(async_stream::try_stream! {
        let response = super::http::send(request?).await?;
        let mut events = SseStream::new(response.bytes_stream(), decoder);
        while let Some(event) = events.next().await {
            yield event?;
        }
    })
}
