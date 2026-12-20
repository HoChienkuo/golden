mod decoding;

/// Integration tests exercising the client against this crate's own server over
/// an in-memory duplex stream, so no external process or network is needed.
#[cfg(feature = "server")]
mod integration;

/// Negotiation tests against a hand-written `2025-06-18`-only peer.
///
/// The peer below is deliberately independent of this crate's server: it speaks
/// only the legacy revision and answers `server/discover` with an error, so these
/// tests prove interop with a real older host rather than with our own code.
mod legacy_peer;

/// Multi round-trip tests against a hand-written `2026-07-28` peer that asks for
/// input before finishing a call.
///
/// This crate's own server cannot produce `input_required` yet (the kernel tool
/// contract is one-shot), so the peer below is written independently to prove the
/// client honors the flow as specified rather than as we happen to implement it.
mod mrtr_peer;
