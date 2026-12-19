use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::mutation::{path_for_mutation, write_text};
use crate::workspace::Workspace;
use crate::{Tool, ToolAnnotations, ToolError, ToolSpec};

const NAME: &str = "write_file";

/// Creates a UTF-8 file or explicitly replaces an existing regular file.
pub struct WriteFileTool {
    workspace: Workspace,
}

impl WriteFileTool {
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
    /// Complete file contents.
    content: String,
    /// Allow replacing an existing regular file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

#[async_trait::async_trait]
impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<Arguments>(NAME, "Write a UTF-8 file. The parent directory must exist.")
            .with_annotations(ToolAnnotations::CREATING)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        self.workspace.mutate(args, write_file).await
    }
}

fn write_file(root: &Path, args: Arguments) -> Result<String, ToolError> {
    let path = path_for_mutation(root, &args.path, NAME)?;
    let existing = match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && args.overwrite => Some(metadata),
        Ok(_) => {
            return Err(ToolError::invalid_arguments(
                NAME,
                "path exists and cannot be overwritten",
            ));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(ToolError::other(NAME, err)),
    };

    write_text(&path, &args.content, existing, NAME)?;
    Ok(json!({ "path": args.path, "bytes_written": args.content.len() }).to_string())
}
