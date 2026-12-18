//! Built-in tools for Golden agents, layered on the kernel tool contract.
//!
//! Each tool family is an optional feature so consumers only compile what
//! they expose to the model:
//!
//! - `fs`: sandboxed filesystem tools (glob-anchored to a workspace root)
//! - `terminal`: a shell command tool bound to the workspace root
//! - `fetch`: an HTTP GET tool with HTML-to-markdown conversion

#[cfg(any(feature = "fs", feature = "terminal", feature = "fetch"))]
mod workspace;

#[cfg(feature = "fs")]
mod copy_path;
#[cfg(feature = "fs")]
mod create_directory;
#[cfg(feature = "fs")]
mod delete_path;
#[cfg(feature = "fs")]
mod edit_file;
#[cfg(feature = "fetch")]
mod fetch;
#[cfg(feature = "fs")]
mod find_path;
#[cfg(feature = "fs")]
mod grep;
#[cfg(feature = "fs")]
mod list_directory;
#[cfg(feature = "fs")]
mod move_path;
#[cfg(feature = "fs")]
mod mutation;
#[cfg(feature = "fs")]
mod read_file;
#[cfg(feature = "terminal")]
mod terminal;
#[cfg(feature = "fs")]
mod write_file;

#[cfg(feature = "fetch")]
pub use reqwest;

#[cfg(feature = "fetch")]
pub use fetch::FetchTool;
#[cfg(feature = "terminal")]
pub use terminal::{Shell, TerminalTool};
#[cfg(feature = "fs")]
pub use {
    copy_path::CopyPathTool, create_directory::CreateDirectoryTool, delete_path::DeletePathTool,
    edit_file::EditFileTool, find_path::FindPathTool, grep::GrepTool,
    list_directory::ListDirectoryTool, move_path::MovePathTool, read_file::ReadFileTool,
    write_file::WriteFileTool,
};

/// The kernel tool contract these tools implement.
pub use golden_kernel::tool;
pub use golden_kernel::tool::{Tool, ToolError, ToolSpec};

#[cfg(test)]
mod tests;
