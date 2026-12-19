use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutation::path_for_mutation;
use crate::workspace::Workspace;
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "delete_path";

/// Deletes a workspace file or directory.
pub struct DeletePathTool {
    workspace: Workspace,
}

impl DeletePathTool {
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
    /// Workspace-relative path to delete.
    path: PathBuf,
    /// Delete a directory and its contents. Defaults to false.
    #[serde(default)]
    recursive: bool,
}

#[async_trait::async_trait]
impl Tool for DeletePathTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Delete a workspace file or directory. Non-empty directories require recursive: true.",
        )
        .with_annotations(ToolAnnotations::MUTATING)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.mutate(args, delete_path).await
    }
}

fn delete_path(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let path = path_for_mutation(root, &args.path, NAME)?;
    let metadata = fs::symlink_metadata(&path).map_err(|err| ToolError::other(NAME, err))?;
    let result = if metadata.is_file() {
        fs::remove_file(path)
    } else if metadata.is_dir() && args.recursive {
        fs::remove_dir_all(path)
    } else if metadata.is_dir() {
        fs::remove_dir(path)
    } else {
        return Err(ToolError::invalid_arguments(
            NAME,
            "path must be a regular file or directory",
        ));
    };
    result.map_err(|err| ToolError::other(NAME, err))?;
    Ok(json!({ "path": args.path, "deleted": true }).to_string())
}
