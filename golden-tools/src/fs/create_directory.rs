use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutation::path_for_mutation;
use crate::workspace::Workspace;
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "create_directory";

/// Creates a directory and its missing parents in the workspace.
pub struct CreateDirectoryTool {
    workspace: Workspace,
}

impl CreateDirectoryTool {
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
    /// Workspace-relative directory path.
    path: PathBuf,
}

#[async_trait::async_trait]
impl Tool for CreateDirectoryTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(
            NAME,
            "Create a workspace directory and any missing parent directories.",
        )
        .with_annotations(ToolAnnotations::CREATING)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.mutate(args, create_directory).await
    }
}

fn create_directory(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let path = path_for_mutation(root, &args.path, NAME)?;
    fs::create_dir_all(path).map_err(|err| ToolError::other(NAME, err))?;
    Ok(json!({ "path": args.path }).to_string())
}
