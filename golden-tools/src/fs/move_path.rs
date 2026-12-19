use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutation::{path_for_mutation, require_missing};
use crate::workspace::Workspace;
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "move_path";

/// Renames or moves a workspace file or directory to a new path.
pub struct MovePathTool {
    workspace: Workspace,
}

impl MovePathTool {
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
    /// Workspace-relative source path.
    source: PathBuf,
    /// Workspace-relative destination. Its parent must exist.
    destination: PathBuf,
}

#[async_trait::async_trait]
impl Tool for MovePathTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Move or rename a workspace file or directory. The destination must not exist.",
        )
        .with_annotations(ToolAnnotations::MUTATING)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.mutate(args, move_path).await
    }
}

fn move_path(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let source = path_for_mutation(root, &args.source, NAME)?;
    let destination = path_for_mutation(root, &args.destination, NAME)?;
    let metadata = fs::symlink_metadata(&source).map_err(|err| ToolError::other(NAME, err))?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ToolError::invalid_arguments(
            NAME,
            "source must be a regular file or directory",
        ));
    }
    if destination.starts_with(&source) {
        return Err(ToolError::invalid_arguments(
            NAME,
            "destination must be outside the source",
        ));
    }
    require_missing(&destination, NAME)?;
    fs::rename(source, destination).map_err(|err| ToolError::other(NAME, err))?;
    Ok(json!({ "source": args.source, "destination": args.destination }).to_string())
}
