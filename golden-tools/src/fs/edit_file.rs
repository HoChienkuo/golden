use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutation::{path_for_mutation, write_text};
use crate::workspace::Workspace;
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "edit_file";
/// Upper bound on the replacements one call may carry, so a single oversized
/// response cannot monopolise a mutation slot.
const MAX_EDITS: usize = 32;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Applies ordered text replacements to an existing UTF-8 file.
pub struct EditFileTool {
    workspace: Workspace,
}

impl EditFileTool {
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
    /// Replacements to apply in order, each to the result of the previous one.
    #[schemars(length(min = 1, max = 32))]
    edits: Vec<Edit>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Edit {
    /// Exact text to replace, including enough context for a unique match.
    old_text: String,
    /// Replacement text. Use an empty string to remove the match.
    new_text: String,
    /// Replace every occurrence instead of requiring a unique match, for renames.
    #[serde(default)]
    replace_all: bool,
}

#[async_trait::async_trait]
impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Replace text in an existing UTF-8 file. Input and each edit result must fit in 16 MiB. \
             Put every change to one file in a single call: \
             edits apply in order and the file is rewritten only when all of them match, so a \
             missing one leaves the file untouched. old_text must be copied verbatim from a recent \
             read_file and must match exactly once, unless replace_all renames every occurrence.",
        )
        .with_annotations(ToolAnnotations::MUTATING)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.mutate(args, edit_file).await
    }
}

fn edit_file(root: &Path, args: Arguments) -> Result<String, ToolError> {
    if args.edits.is_empty() || args.edits.len() > MAX_EDITS {
        return Err(ToolError::invalid_arguments(
            NAME,
            format!("edits must contain 1 to {MAX_EDITS} replacements"),
        ));
    }
    let path = path_for_mutation(root, &args.path, NAME)?;
    let metadata = fs::symlink_metadata(&path).map_err(|err| ToolError::other(NAME, err))?;
    if !metadata.is_file() {
        return Err(ToolError::invalid_arguments(
            NAME,
            "path must be a regular file",
        ));
    }
    let total = args.edits.len();
    let mut content = String::new();
    fs::File::open(&path)
        .and_then(|file| {
            file.take(MAX_FILE_BYTES as u64 + 1)
                .read_to_string(&mut content)
        })
        .map_err(|err| ToolError::other(NAME, err))?;
    if content.len() > MAX_FILE_BYTES {
        return Err(ToolError::execution(NAME, "input exceeds 16 MiB"));
    }
    let mut replacements = 0_usize;
    // Every edit is applied to the in-memory copy, so a later miss fails the whole
    // call without having written any of the earlier ones.
    for (index, edit) in args.edits.iter().enumerate() {
        let position = index + 1;
        if edit.old_text.is_empty() {
            return Err(ToolError::invalid_arguments(
                NAME,
                format!("edit {position} of {total}: old_text must not be empty"),
            ));
        }
        let found = content.matches(edit.old_text.as_str()).count();
        if found == 0 {
            return Err(ToolError::execution(
                NAME,
                format!(
                    "edit {position} of {total}: old_text was not found in {}; re-read the file \
                     before retrying, and check that whitespace and indentation match exactly",
                    args.path.display()
                ),
            ));
        }
        if found > 1 && !edit.replace_all {
            return Err(ToolError::execution(
                NAME,
                format!(
                    "edit {position} of {total}: old_text matches {found} times; widen it until it \
                     is unique or set replace_all"
                ),
            ));
        }
        // Matches are non-overlapping, so the removed bytes fit in content.
        let retained = content.len() - found * edit.old_text.len();
        if edit
            .new_text
            .len()
            .checked_mul(found)
            .and_then(|added| retained.checked_add(added))
            .is_none_or(|size| size > MAX_FILE_BYTES)
        {
            return Err(ToolError::execution(
                NAME,
                format!("edit {position} of {total}: result exceeds 16 MiB"),
            ));
        }
        content = content.replace(edit.old_text.as_str(), edit.new_text.as_str());
        replacements += found;
    }
    write_text(&path, &content, Some(metadata), NAME)?;
    Ok(json!({ "path": args.path, "replacements": replacements }).to_string())
}
