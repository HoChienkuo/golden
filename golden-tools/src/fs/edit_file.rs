use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutation::{path_for_mutation, write_text};
use crate::workspace::Workspace;
use crate::{Tool, ToolError, ToolSpec};

const NAME: &str = "edit_file";

/// Replaces a unique occurrence of text in an existing UTF-8 file.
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
    /// Exact text to replace, including enough context for a unique match.
    #[schemars(length(min = 1))]
    old_text: String,
    /// Replacement text. Use an empty string to remove the match.
    new_text: String,
}

#[async_trait::async_trait]
impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Replace exactly one occurrence of text in an existing UTF-8 file.",
        )
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.mutate(args, edit_file).await
    }
}

fn edit_file(root: &Path, args: Arguments) -> Result<String, ToolError> {
    if args.old_text.is_empty() {
        return Err(ToolError::invalid_arguments(
            NAME,
            "old_text must not be empty",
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
    let mut content = fs::read_to_string(&path).map_err(|err| ToolError::other(NAME, err))?;
    let Some(start) = content.find(&args.old_text) else {
        return Err(ToolError::execution(NAME, "old_text was not found"));
    };
    let end = start + args.old_text.len();
    if content.rfind(&args.old_text) != Some(start) {
        return Err(ToolError::execution(
            NAME,
            "old_text matches more than once",
        ));
    }
    content.replace_range(start..end, &args.new_text);
    write_text(&path, &content, Some(metadata), NAME)?;
    Ok(json!({ "path": args.path, "replacements": 1 }).to_string())
}
