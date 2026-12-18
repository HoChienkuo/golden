mod encoding;
mod shell;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
pub use shell::Shell;
use tokio::io::AsyncReadExt;

use super::workspace::{Workspace, error, validate_relative};
use crate::{Error, Tool, ToolSpec};

const NAME: &str = "terminal";
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_TIMEOUT_MS: u64 = 300_000;
const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// Runs a shell command with the workspace directory as its working directory.
pub struct TerminalTool {
    workspace: Workspace,
    shell: Shell,
}

impl TerminalTool {
    /// Overrides automatic shell selection for this tool.
    pub fn with_shell(mut self, shell: Shell) -> Self {
        self.shell = shell;
        self
    }

    /// Returns the selected interpreter.
    pub fn shell(&self) -> Shell {
        self.shell
    }

    /// Creates the tool with an existing directory as its workspace root.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self {
            shell: Shell::detect(),
            workspace: Workspace::new(root.as_ref(), NAME)?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    command: String,
    #[serde(default)]
    cwd: PathBuf,
    timeout_ms: Option<u64>,
}

impl Tool for TerminalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            NAME,
            format!(
                "Run a command in the workspace on {} using {} syntax. Pass commands directly without a shell wrapper. Returns merged stdout and stderr and exit status. The shell is killed on timeout.",
                std::env::consts::OS,
                self.shell.name()
            ),
            json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to run." },
                    "cwd": { "type": "string", "description": "Workspace-relative working directory. Defaults to the workspace root." },
                    "timeout_ms": { "type": "integer", "minimum": 1, "description": "Maximum runtime in milliseconds. Defaults to 30000." }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        )
    }

    fn call(&self, args: Value) -> BoxFuture<'static, Result<String, Error>> {
        let shell = self.shell;
        let root = self.workspace.root();
        let tool = self.workspace.tool();
        Box::pin(async move {
            if !args.is_object() {
                return Err(error(tool, "arguments must be a JSON object"));
            }
            let args = serde_json::from_value(args).map_err(|err| error(tool, err))?;
            run(root.as_ref(), args, shell).await
        })
    }
}

async fn run(root: &Path, args: Arguments, shell: Shell) -> Result<String, Error> {
    if args.command.trim().is_empty() {
        return Err(error(NAME, "command must not be empty"));
    }
    let timeout_ms = args.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if timeout_ms == 0 {
        return Err(error(NAME, "timeout_ms must be positive"));
    }
    if timeout_ms > MAX_TIMEOUT_MS {
        return Err(error(
            NAME,
            format!("timeout_ms must be at most {MAX_TIMEOUT_MS}"),
        ));
    }

    validate_relative(&args.cwd, NAME).map_err(|err| error(NAME, err))?;
    let cwd = root.join(&args.cwd);
    if !cwd.is_dir() {
        return Err(error(NAME, "cwd must be a directory inside the workspace"));
    }

    let mut child = shell
        .command(&args.command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| error(NAME, err))?;

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let execution = async { tokio::try_join!(capture(stdout), capture(stderr), child.wait()) };
    let (stdout_bytes, stderr_bytes, status) =
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), execution).await {
            Ok(result) => result.map_err(|err| error(NAME, err))?,
            Err(_) => {
                child.kill().await.map_err(|err| error(NAME, err))?;
                return Err(error(
                    NAME,
                    format!("command timed out after {timeout_ms} ms and was killed"),
                ));
            }
        };
    let (output, truncated) = merge_output(&stdout_bytes, &stderr_bytes);
    Ok(json!({
        "command": args.command,
        "shell": shell.name(),
        "success": status.success(),
        "exit_code": status.code(),
        "output": output,
        "truncated": truncated
    })
    .to_string())
}

// Drain past the limit to avoid blocking writers or breaking their pipes.
async fn capture(mut pipe: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut pipe)
        .take(MAX_OUTPUT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    Ok(bytes)
}

/// Merges stdout and stderr, then truncates the combined text to
/// [`MAX_OUTPUT_BYTES`] at a character boundary. The byte limit is measured on
/// the merged text so that it also bounds non-UTF-8 output.
fn merge_output(stdout: &[u8], stderr: &[u8]) -> (String, bool) {
    let mut output = String::new();
    for bytes in [stdout, stderr] {
        if bytes.is_empty() {
            continue;
        }
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }

        output.push_str(&encoding::decode(bytes));
    }
    let truncated = output.len() > MAX_OUTPUT_BYTES
        || stdout.len() > MAX_OUTPUT_BYTES
        || stderr.len() > MAX_OUTPUT_BYTES;
    if truncated {
        output.truncate(output.floor_char_boundary(MAX_OUTPUT_BYTES));
        output.push_str("\n[output truncated]");
    }
    (output, truncated)
}
#[cfg(test)]
mod tests;
