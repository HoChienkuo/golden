//! Framing for providers that send one JSON payload per SSE data line.
use super::chat::ChatEvent;
use crate::Error;
use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use futures_util::StreamExt;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

/// Limit one wire line (excluding LF), independently of HTTP chunk boundaries.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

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
    // Unconsumed bytes of the current HTTP chunk and the scanned line prefix.
    chunk: Bytes,
    buffer: BytesMut,
    pending: VecDeque<ChatEvent>,
    done: bool,
}

impl<S, D: Decoder> SseStream<S, D> {
    pub(super) fn new(inner: S, decoder: D) -> Self {
        Self {
            inner,
            decoder,
            chunk: Bytes::new(),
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
            if !this.chunk.is_empty() {
                // Examine only new bytes. One extra byte allows LF at the limit.
                let remaining = MAX_LINE_BYTES - this.buffer.len();
                let scan = &this.chunk[..this.chunk.len().min(remaining + 1)];
                let Some(end) = scan.iter().position(|&b| b == b'\n') else {
                    if this.chunk.len() > remaining {
                        this.done = true;
                        this.chunk = Bytes::new();
                        this.buffer = BytesMut::new();
                        return Poll::Ready(Some(Err(Error::Stream(format!(
                            "SSE line exceeds {MAX_LINE_BYTES} bytes"
                        )))));
                    }
                    this.buffer.extend_from_slice(&this.chunk);
                    this.chunk = Bytes::new();
                    continue;
                };
                let segment = this.chunk.split_to(end + 1);
                let line = if this.buffer.is_empty() {
                    segment
                } else {
                    this.buffer.extend_from_slice(&segment[..end]);
                    this.buffer.split().freeze()
                };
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
                Some(Ok(bytes)) => this.chunk = bytes,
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    impl Decoder for Echo {
        const PREMATURE_EOF: &'static str = "missing end marker";

        fn decode(&mut self, data: &str, pending: &mut VecDeque<ChatEvent>) -> Result<bool, Error> {
            pending.push_back(ChatEvent::Text(data.into()));
            Ok(true)
        }
    }

    #[tokio::test]
    async fn rejects_oversized_lines_before_waiting_for_a_newline() {
        for chunks in [
            vec![Bytes::from(vec![b'x'; MAX_LINE_BYTES + 1])],
            vec![
                Bytes::from(vec![b'x'; MAX_LINE_BYTES]),
                Bytes::from_static(b"x\n"),
            ],
        ] {
            let inner = futures_util::stream::iter(chunks.into_iter().map(Ok));
            let mut stream = SseStream::new(inner, Echo);
            assert!(
                matches!(stream.next().await, Some(Err(Error::Stream(message))) if message.contains("SSE line exceeds"))
            );
            assert!(stream.next().await.is_none());
        }
    }

    #[tokio::test]
    async fn limit_applies_to_each_line_even_across_chunks() {
        let prefix = Bytes::from(vec![b':'; MAX_LINE_BYTES]);
        let mut chunk = vec![b'\n'];
        chunk.extend_from_slice(&vec![b':'; MAX_LINE_BYTES]);
        chunk.extend_from_slice(b"\ndata: ok\n");
        let inner = futures_util::stream::iter([Ok(prefix), Ok(Bytes::from(chunk))]);
        let mut stream = SseStream::new(inner, Echo);
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            ChatEvent::Text("ok".into())
        );
        assert!(stream.next().await.is_none());
    }
}
