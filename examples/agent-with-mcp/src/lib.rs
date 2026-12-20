//! Shared code for the `agent-with-mcp` example binaries.
//!
//! The weather tools live here so the stdio and HTTP server binaries expose an
//! identical tool surface without duplicating the definitions.

pub mod tools;
