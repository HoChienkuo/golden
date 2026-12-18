use std::path::PathBuf;
use std::path::{Component, Path};
use std::sync::Arc;
#[cfg(feature = "fs")]
use std::sync::Mutex;

#[cfg(feature = "fs")]
use ignore::{Walk, WalkBuilder};
#[cfg(feature = "fs")]
use serde::de::DeserializeOwned;
#[cfg(feature = "fs")]
use serde_json::Value;

use crate::ToolError;

#[cfg(feature = "fs")]
static MUTATIONS: Mutex<()> = Mutex::new(());

pub(super) struct Workspace {
    root: Arc<Path>,
    #[cfg(feature = "fs")]
    tool: &'static str,
}

impl Workspace {
    pub(super) fn new(root: &Path, tool: &'static str) -> Result<Self, ToolError> {
        let root = root
            .canonicalize()
            .map_err(|err| ToolError::other(tool, err))?;
        if !root.is_dir() {
            return Err(ToolError::execution(
                tool,
                "workspace root must be a directory",
            ));
        }
        Ok(Self {
            root: root.into(),
            #[cfg(feature = "fs")]
            tool,
        })
    }

    #[cfg(feature = "terminal")]
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(feature = "fs")]
    pub(super) async fn run<A: DeserializeOwned + Send + 'static>(
        &self,
        args: Value,
        operation: fn(&Path, A) -> Result<String, ToolError>,
    ) -> Result<String, ToolError> {
        self.run_operation(args, operation).await
    }

    #[cfg(feature = "fs")]
    pub(super) async fn mutate<A: DeserializeOwned + Send + 'static>(
        &self,
        args: Value,
        operation: fn(&Path, A) -> Result<String, ToolError>,
    ) -> Result<String, ToolError> {
        let tool = self.tool;
        self.run_operation(args, move |root, args| {
            let _guard = MUTATIONS
                .lock()
                .map_err(|err| ToolError::execution(tool, err))?;
            operation(root, args)
        })
        .await
    }

    #[cfg(feature = "fs")]
    async fn run_operation<A: DeserializeOwned + Send + 'static>(
        &self,
        args: Value,
        operation: impl FnOnce(&Path, A) -> Result<String, ToolError> + Send + 'static,
    ) -> Result<String, ToolError> {
        let root = Arc::clone(&self.root);
        let tool = self.tool;
        let args = crate::tool::parse_arguments(tool, args)?;
        tokio::task::spawn_blocking(move || operation(&root, args))
            .await
            .map_err(|err| ToolError::other(tool, err))?
    }
}

pub(super) fn resolve(root: &Path, path: &Path, tool: &'static str) -> Result<PathBuf, ToolError> {
    validate_relative(path, tool)?;
    let resolved = root
        .join(path)
        .canonicalize()
        .map_err(|err| ToolError::other(tool, err))?;
    if !resolved.starts_with(root) {
        return Err(ToolError::invalid_arguments(
            tool,
            "path resolves outside the workspace",
        ));
    }
    Ok(resolved)
}

pub(super) fn validate_relative(path: &Path, tool: &'static str) -> Result<(), ToolError> {
    if path
        .components()
        .any(|component| !matches!(component, Component::CurDir | Component::Normal(_)))
    {
        return Err(ToolError::invalid_arguments(
            tool,
            "path must be relative to the workspace without '..'",
        ));
    }
    Ok(())
}

#[cfg(feature = "fs")]
pub(super) fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("path is inside the workspace")
        .to_string_lossy()
        .into_owned()
}

#[cfg(feature = "fs")]
pub(super) fn walk(path: &Path) -> Walk {
    WalkBuilder::new(path)
        .require_git(false)
        .git_global(false)
        .follow_links(false)
        .sort_by_file_path(Path::cmp)
        .build()
}
