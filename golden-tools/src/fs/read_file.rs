use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::workspace::{Workspace, resolve};
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "read_file";
const MAX_LINES: usize = 400;
const MAX_BYTES: usize = 64 * 1024;
/// Ceiling on the bytes scanned past the returned window to measure the file, so
/// a read cannot turn into a full pass over a multi-gigabyte file.
const MAX_COUNT_BYTES: u64 = 4 * 1024 * 1024;

/// Reads a bounded range of lines from a UTF-8 workspace file.
pub struct ReadFileTool {
    workspace: Workspace,
}

impl ReadFileTool {
    /// Creates the tool with an existing directory as its workspace root.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        Ok(Self {
            workspace: Workspace::new(root.as_ref(), NAME)?,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Arguments {
    /// Workspace-relative file path.
    path: PathBuf,
    /// First line to read. Defaults to 1.
    #[schemars(range(min = 1))]
    start_line: Option<usize>,
    /// Last line to read, inclusive. Defaults to the end of the file.
    #[schemars(range(min = 1))]
    end_line: Option<usize>,
}

#[async_trait::async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Read a range of lines from a UTF-8 file in the workspace. Returns up to 400 lines and \
             64 KiB. total_lines is the file's line count, or null if the remaining scan exceeds \
             4 MiB or fails. When truncated is true, pass next_start as start_line to resume \
             at the first unread line, even if total_lines is null.",
        )
        .with_annotations(ToolAnnotations::READ_ONLY)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.run(args, read_file).await
    }
}

fn read_file(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let start = args.start_line.unwrap_or(1);
    let end = args.end_line.unwrap_or(usize::MAX);
    if start == 0 || end < start {
        return Err(ToolError::invalid_arguments(
            NAME,
            "line numbers must satisfy 1 <= start_line <= end_line",
        ));
    }
    let path = resolve(root, &args.path, NAME)?;
    if !path.is_file() {
        return Err(ToolError::invalid_arguments(
            NAME,
            "path must be a regular file",
        ));
    }
    let mut reader = BufReader::new(File::open(path).map_err(|err| ToolError::other(NAME, err))?);
    let mut content = String::new();
    let mut buffer = Vec::new();
    let mut last_line = None;
    let mut truncated = false;
    // Lines taken whole from disk, whether or not they fall inside the window.
    let mut consumed = 0_usize;
    // First line that belongs in the window but was not returned.
    let mut next_start = None;
    let mut total_lines = None;
    for number in 1..=end {
        if number - 1 == start.saturating_add(MAX_LINES - 1) {
            truncated = !reader
                .fill_buf()
                .map_err(|err| ToolError::other(NAME, err))?
                .is_empty();
            next_start = truncated.then_some(number);
            break;
        }

        buffer.clear();
        let length = reader
            .by_ref()
            .take((MAX_BYTES + 1) as u64)
            .read_until(b'\n', &mut buffer)
            .map_err(|err| ToolError::other(NAME, err))?;
        if length == 0 {
            total_lines = Some(consumed);
            break;
        }
        if length > MAX_BYTES {
            if number < start {
                if !buffer.ends_with(b"\n") {
                    reader
                        .skip_until(b'\n')
                        .map_err(|err| ToolError::other(NAME, err))?;
                }
                consumed += 1;
                continue;
            }
            if content.is_empty() {
                return Err(ToolError::execution(
                    NAME,
                    format!("line {number} exceeds {MAX_BYTES} bytes"),
                ));
            }
            truncated = true;
            // The tail scan counts a partial line only if it has bytes left.
            if buffer.ends_with(b"\n")
                || reader
                    .fill_buf()
                    .map_err(|err| ToolError::other(NAME, err))?
                    .is_empty()
            {
                consumed += 1;
            }
            next_start = Some(number);
            break;
        }
        if number < start {
            consumed += 1;
            continue;
        }
        if content.len() + length > MAX_BYTES {
            consumed += 1;
            truncated = true;
            next_start = Some(number);
            break;
        }
        if buffer.contains(&0) {
            return Err(ToolError::execution(NAME, "file contains binary data"));
        }
        content.push_str(std::str::from_utf8(&buffer).map_err(|err| ToolError::other(NAME, err))?);
        consumed += 1;
        last_line = Some(number);
    }

    let total_lines = total_lines.or_else(|| count_lines(&mut reader, consumed, MAX_COUNT_BYTES));

    Ok(json!({
        "path": args.path,
        "start_line": start,
        "end_line": last_line,
        "content": content,
        "truncated": truncated,
        "next_start": next_start,
        "total_lines": total_lines
    })
    .to_string())
}

/// Counts the lines that follow the `consumed` ones by scanning the unread tail,
/// and gives up (returning `None`) past `budget` bytes or on a read failure, so
/// reporting a file length never costs more than a bounded pass over it.
fn count_lines(reader: &mut BufReader<File>, consumed: usize, budget: u64) -> Option<usize> {
    let mut chunk = [0_u8; 16 * 1024];
    let mut lines = consumed;
    let mut read_bytes = 0_u64;
    let mut unfinished = false;
    loop {
        let read = reader.read(&mut chunk).ok()?;
        if read == 0 {
            return Some(lines + usize::from(unfinished));
        }
        read_bytes += read as u64;
        if read_bytes > budget {
            return None;
        }
        for byte in &chunk[..read] {
            unfinished = *byte != b'\n';
            lines += usize::from(*byte == b'\n');
        }
    }
}
