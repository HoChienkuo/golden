use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{ToolError, workspace::resolve};

#[cfg(any(feature = "pdf", feature = "office"))]
mod text;
#[cfg(any(feature = "pdf", feature = "office"))]
pub use text::ReadDocumentTool;
#[cfg(any(feature = "csv", feature = "office"))]
mod spreadsheet;
#[cfg(any(feature = "csv", feature = "office"))]
pub use spreadsheet::ReadSpreadsheetTool;

fn file(root: &Path, path: &Path, tool: &'static str) -> Result<(PathBuf, String), ToolError> {
    let path = resolve(root, path, tool)?;
    if !path.is_file() {
        return Err(ToolError::invalid_arguments(
            tool,
            "expected a regular file",
        ));
    }
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    Ok((path, ext))
}

struct Output {
    tool: &'static str,
    start: usize,
    end: usize,
    items: Vec<Value>,
    bytes: usize,
    next: Option<usize>,
}

impl Output {
    fn new(
        tool: &'static str,
        start: Option<usize>,
        end: Option<usize>,
    ) -> Result<Self, ToolError> {
        let start = start.unwrap_or(1);
        let end = end.unwrap_or(usize::MAX);
        if start == 0 || end < start {
            return Err(ToolError::invalid_arguments(
                tool,
                "expected 1 <= start <= end",
            ));
        }
        Ok(Self {
            tool,
            start,
            end,
            items: vec![],
            bytes: 0,
            next: None,
        })
    }

    fn push(&mut self, number: usize, content: Value) -> Result<bool, ToolError> {
        let item = json!({"number":number,"content":content});
        let size = item.to_string().len() + 1;
        if self.items.len() >= 200 || self.bytes + size > 64 * 1024 {
            if self.items.is_empty() {
                return Err(ToolError::execution(
                    self.tool,
                    format!("item {number} exceeds 64 KiB"),
                ));
            }
            self.next = Some(number);
            return Ok(false);
        }
        self.bytes += size;
        self.items.push(item);
        Ok(true)
    }

    fn finish(self, unit: &str) -> Value {
        json!({"unit":unit,"items":self.items,"truncated":self.next.is_some(),"next_start":self.next})
    }
}
