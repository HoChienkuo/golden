use super::*;
use crate::Tool;

async fn run_command(tool: &TerminalTool, command: &str) -> Value {
    let result = tool.call(json!({"command":command})).await.unwrap();
    serde_json::from_str(&result).unwrap()
}

#[test]
fn fallback_and_override() {
    assert_eq!(
        Shell::select(|_| false),
        if cfg!(windows) { Shell::Cmd } else { Shell::Sh }
    );
    let dir = tempfile::tempdir().unwrap();
    let tool = TerminalTool::new(dir.path())
        .unwrap()
        .with_shell(Shell::Bash);
    assert_eq!(tool.shell(), Shell::Bash);
    assert!(tool.spec().description.contains("bash"));
}

#[tokio::test]
async fn cwd_and_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("中文 目录");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("sample file.txt"), "hello").unwrap();
    let tool = TerminalTool::new(dir.path()).unwrap();
    let command = match tool.shell() {
        Shell::Cmd => r#"type "sample file.txt""#,
        Shell::Pwsh | Shell::PowerShell => r#"Get-Content "sample file.txt" | Write-Output"#,
        _ => r#"cat "sample file.txt" | cat"#,
    };
    let value: Value = serde_json::from_str(
        &tool
            .call(json!({"command":command,"cwd":"中文 目录"}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(value["output"].as_str().unwrap().trim(), "hello", "{value}");
    assert_eq!(value["success"], true);
    assert_eq!(value["shell"], tool.shell().name());
    assert_eq!(value["truncated"], false);
}

#[tokio::test]
async fn exit_and_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let tool = TerminalTool::new(dir.path()).unwrap();
    let command = match tool.shell() {
        Shell::Pwsh | Shell::PowerShell => "[Console]::Error.WriteLine('中文'); exit 3",
        Shell::Cmd => "echo failed 1>&2 & exit 3",
        _ => "echo 中文 >&2; exit 3",
    };
    let v = run_command(&tool, command).await;
    assert_eq!(v["exit_code"], 3, "{v}");
    assert_eq!(v["success"], false);
    assert!(
        v["output"]
            .as_str()
            .unwrap()
            .contains(if tool.shell() == Shell::Cmd {
                "failed"
            } else {
                "中文"
            })
    );
}

#[cfg(windows)]
#[tokio::test]
async fn cmd_quoted_path_and_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a b.txt"), "hello\r\n").unwrap();
    let tool = TerminalTool::new(dir.path())
        .unwrap()
        .with_shell(Shell::Cmd);
    let v = run_command(&tool, r#"type "a b.txt" | findstr hello"#).await;
    assert_eq!(v["exit_code"], 0, "{v}");
    assert_eq!(v["output"].as_str().unwrap().trim(), "hello");
}

#[cfg(windows)]
#[test]
fn legacy_chinese_output() {
    assert_eq!(
        encoding::decode_page(b"\xd6\xd0\xce\xc4", 936).unwrap(),
        "中文"
    );
}

#[tokio::test]
async fn drain_and_truncate() {
    let dir = tempfile::tempdir().unwrap();
    let tool = TerminalTool::new(dir.path()).unwrap();
    std::fs::write(dir.path().join("large.txt"), "x".repeat(500_000)).unwrap();
    let v = run_command(
        &tool,
        match tool.shell() {
            Shell::Cmd => "type large.txt",
            Shell::PowerShell | Shell::Pwsh => "Get-Content -Raw large.txt",
            _ => "cat large.txt",
        },
    )
    .await;
    assert_eq!(v["success"], true);
    assert_eq!(v["truncated"], true);
    assert!(v["output"].as_str().unwrap().len() < MAX_OUTPUT_BYTES + 128);
    let (s, truncated) = merge_output("中".repeat(MAX_OUTPUT_BYTES / 3 + 1).as_bytes(), b"");
    assert!(truncated && !s.contains('�'));
}

#[tokio::test]
async fn timeout_and_invalid_args() {
    let dir = tempfile::tempdir().unwrap();
    let tool = TerminalTool::new(dir.path()).unwrap();
    let cmd = match tool.shell() {
        Shell::Cmd => "for /L %i in (1,1,10000000) do @echo hi",
        Shell::PowerShell | Shell::Pwsh => "Start-Sleep -Seconds 5",
        _ => "exec sleep 5",
    };
    let err = tool
        .call(json!({"command":cmd,"timeout_ms":200}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    for args in [
        json!({"command":"echo hi","cwd":"../outside"}),
        json!({"command":""}),
        json!({"command":"echo hi","timeout_ms":MAX_TIMEOUT_MS+1}),
    ] {
        assert!(tool.call(args).await.is_err());
    }
}

#[cfg(windows)]
#[tokio::test]
async fn powershell_native_failure_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    for shell in [Shell::PowerShell, Shell::Pwsh] {
        if !std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|dir| dir.join(format!("{}.exe", shell.name())).is_file())
        {
            continue;
        }
        let tool = TerminalTool::new(dir.path()).unwrap().with_shell(shell);
        let failed = run_command(&tool, "cmd.exe /c exit 17").await;
        assert_eq!(failed["exit_code"], 17, "{shell:?}: {failed}");
        let recovered = run_command(&tool, r#"cmd.exe /c exit 17; Write-Output "中文 测试""#).await;
        assert_eq!(recovered["success"], true, "{shell:?}: {recovered}");
        assert_eq!(recovered["output"].as_str().unwrap().trim(), "中文 测试");
    }
}

#[test]
fn built_in_schema_preserves_argument_constraints() {
    let workspace = tempfile::tempdir().unwrap();
    let schema = TerminalTool::new(workspace.path())
        .unwrap()
        .spec()
        .input_schema;
    assert_eq!(schema["required"], json!(["command"]));
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema.get("$schema").is_none());
    assert!(schema.get("title").is_none());
    let fields = &schema["properties"];
    assert!(fields["cwd"].get("default").is_none());
    assert_eq!(fields["timeout_ms"]["type"], "integer");
    assert_eq!(fields["timeout_ms"]["minimum"], 1);
    assert!(fields["timeout_ms"]["description"].is_string());
    assert!(fields["timeout_ms"].get("format").is_none());
}

#[tokio::test]
async fn rejects_invalid_working_directories() {
    let dir = tempfile::tempdir().unwrap();
    let tool = TerminalTool::new(dir.path()).unwrap();
    std::fs::write(dir.path().join("file"), "").unwrap();
    for cwd in ["..", "file"] {
        assert!(matches!(
            tool.call(json!({"command":"echo ok","cwd":cwd})).await,
            Err(ToolError::InvalidArguments { .. })
        ));
    }
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(matches!(
            tool.call(json!({"command":"echo ok","cwd":"link"})).await,
            Err(ToolError::InvalidArguments { .. })
        ));
    }
}
