use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::workspace::{Workspace, relative_path, resolve, walk};
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "grep";
const MAX_RESULTS: usize = 100;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_LINE_CHARS: usize = 500;
const MAX_CONTEXT: usize = 10;
/// Ceiling on the returned text, so asking for context cannot make one call
/// dwarf the payload of the other tools.
const MAX_TEXT_BYTES: usize = 64 * 1024;

/// Searches workspace text files by regular expression.
pub struct GrepTool {
    workspace: Workspace,
}

impl GrepTool {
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
    /// Regular expression to match against each line.
    pattern: String,
    /// Workspace-relative file or directory. Defaults to the root.
    #[serde(default)]
    path: PathBuf,
    /// Lines to return before and after each match, capped at 10. Defaults to 0.
    #[serde(default)]
    #[schemars(range(max = 10))]
    context: Option<usize>,
}

#[derive(Serialize)]
struct Match {
    path: String,
    line: usize,
    text: String,
    /// Lines preceding `text` in file order that an earlier match did not return.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    before: Vec<String>,
    /// Lines following `text` in file order that an earlier match did not return.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    after: Vec<String>,
    /// Whether any line of this match was shortened to the per-line limit.
    clipped: bool,
}

#[async_trait::async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Search UTF-8 text files for a regex, with 1-based line numbers. Prefer context over a \
             follow-up read_file to see the code around a hit. Skips hidden, ignored, binary, and \
             large files. Returns at most 100 matches or 64 KiB of text; truncated reports the cap \
             and an empty matches array means the search found nothing.",
        )
        .with_annotations(ToolAnnotations::READ_ONLY)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.run(args, grep).await
    }
}

fn grep(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let path = resolve(root, &args.path, NAME)?;
    if !path.is_file() && !path.is_dir() {
        return Err(ToolError::invalid_arguments(
            NAME,
            "search path must be a file or directory",
        ));
    }
    if args.pattern.is_empty() || args.pattern.len() > 4096 {
        return Err(ToolError::invalid_arguments(
            NAME,
            "pattern must contain 1 to 4096 bytes",
        ));
    }
    let regex = Regex::new(&args.pattern).map_err(|err| ToolError::invalid_arguments(NAME, err))?;
    let context = args.context.unwrap_or(0).min(MAX_CONTEXT);

    let mut matches: Vec<Match> = Vec::new();
    let mut text_bytes = 0_usize;
    let mut skipped_files = 0;
    for entry in walk(&path) {
        let entry = entry.map_err(|err| ToolError::other(NAME, err))?;
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(text) = read_text(entry.path())? else {
            skipped_files += 1;
            continue;
        };
        let file = relative_path(root, entry.path());
        // Neighbouring lines require random access, so index the file only on request.
        let lines: Vec<&str> = if context == 0 {
            Vec::new()
        } else {
            text.lines().collect()
        };
        // One past the last line already handed back for this file, so overlapping
        // context windows do not repeat the same text.
        let mut returned_through = 0_usize;
        for (index, line) in text.lines().enumerate() {
            let Some(found) = regex.find(line) else {
                continue;
            };
            if matches.len() == MAX_RESULTS {
                return Ok(finish(matches, skipped_files, true));
            }
            let (text, clipped) = clip(line, Some((found.start(), found.end())));
            let mut item = Match {
                path: file.clone(),
                line: index + 1,
                text,
                before: Vec::new(),
                after: Vec::new(),
                clipped,
            };
            if context > 0 {
                let from = index
                    .saturating_sub(context)
                    .max(returned_through)
                    .min(index);
                let through = (index + 1 + context).min(lines.len());
                let (before, before_clipped) = clip_context(&lines[from..index]);
                let (after, after_clipped) = clip_context(&lines[index + 1..through]);
                returned_through = through.max(index + 1);
                item.clipped |= before_clipped || after_clipped;
                item.before = before;
                item.after = after;
            }
            text_bytes += item.text.len()
                + item.before.iter().map(String::len).sum::<usize>()
                + item.after.iter().map(String::len).sum::<usize>();
            matches.push(item);
            if text_bytes > MAX_TEXT_BYTES {
                return Ok(finish(matches, skipped_files, true));
            }
        }
    }
    Ok(finish(matches, skipped_files, false))
}

/// Shortens every line of a context window and reports whether any was shortened.
fn clip_context(lines: &[&str]) -> (Vec<String>, bool) {
    let mut clipped = false;
    let texts = lines
        .iter()
        .map(|line| {
            let (text, shortened) = clip(line, None);
            clipped |= shortened;
            text
        })
        .collect();
    (texts, clipped)
}

/// Shortens one line to [`MAX_LINE_CHARS`], reporting whether it was shortened.
/// A matched line keeps its hit visible by sliding the window towards it, while a
/// context line (`None`) is simply cut after the budget.
fn clip(line: &str, matched: Option<(usize, usize)>) -> (String, bool) {
    let start = match (line.char_indices().nth(MAX_LINE_CHARS), matched) {
        (Some((budget, _)), Some((matched_start, matched_end))) if matched_end > budget => line
            [..matched_start]
            .char_indices()
            .rev()
            .nth(MAX_LINE_CHARS / 4 - 1)
            .map_or(0, |(index, _)| index),
        _ => 0,
    };
    let excerpt = &line[start..];
    let end = excerpt
        .char_indices()
        .nth(MAX_LINE_CHARS)
        .map(|(index, _)| index);
    (
        excerpt[..end.unwrap_or(excerpt.len())].to_owned(),
        start > 0 || end.is_some(),
    )
}

/// Builds the payload, adding a hint for an empty result so the model does not
/// read "no hits" as "the search failed", and one for a capped result so it
/// narrows the query instead of assuming it saw everything.
fn finish(matches: Vec<Match>, skipped_files: usize, truncated: bool) -> String {
    let empty = matches.is_empty();
    let mut result = json!({
        "matches": matches,
        "skipped_files": skipped_files,
        "truncated": truncated,
    });
    if empty {
        result["note"] = json!(
            "No lines matched: the search succeeded with zero hits. Try a shorter or differently \
             escaped pattern, or a wider path. skipped_files counts skipped files that were binary, \
             not UTF-8, or larger than 1 MiB; hidden and ignored paths are never searched."
        );
    } else if truncated {
        result["note"] = json!(
            "More matches exist than this response can carry. Narrow the pattern or the path \
             before searching again."
        );
    }
    result.to_string()
}

fn read_text(path: &Path) -> Result<Option<String>, ToolError> {
    let file = File::open(path).map_err(|err| ToolError::other(NAME, err))?;
    if file
        .metadata()
        .map_err(|err| ToolError::other(NAME, err))?
        .len()
        > MAX_FILE_BYTES
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| ToolError::other(NAME, err))?;
    if bytes.len() as u64 > MAX_FILE_BYTES || bytes.contains(&0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}
