//! Built-in tools for Golden agents, layered on the kernel tool contract.
//!
//! Each tool family is an optional feature so consumers only compile what
//! they expose to the model:
//!
//! - `fs`: sandboxed filesystem tools (glob-anchored to a workspace root)
//! - `terminal`: a shell command tool bound to the workspace root
//! - `fetch`: an HTTP GET tool with HTML-to-markdown conversion
//! - `document`: all document readers, also selectable via `pdf`, `office`, or `csv`

#[cfg(any(feature = "pdf", feature = "office", feature = "csv"))]
mod document;
#[cfg(any(feature = "pdf", feature = "office", feature = "csv"))]
pub use document::*;

#[cfg(any(feature = "fs", feature = "terminal"))]
mod workspace;

#[cfg(feature = "fetch")]
mod fetch;
#[cfg(feature = "terminal")]
mod terminal;

#[cfg(feature = "fetch")]
pub use reqwest;

#[cfg(feature = "fetch")]
pub use fetch::FetchTool;
#[cfg(feature = "fs")]
pub use fs::*;
#[cfg(feature = "terminal")]
pub use terminal::{Shell, TerminalTool};

#[doc(hidden)]
pub use golden_kernel::__private;
/// The kernel tool contract these tools implement.
pub use golden_kernel::tool;
pub use golden_kernel::tool::{Tool, ToolAnnotations, ToolError, ToolSpec, parse_arguments};
pub use golden_macros::tool;
extern crate self as golden_tools;

#[cfg(feature = "fs")]
mod fs;
