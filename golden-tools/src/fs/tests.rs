use std::{fs, path::PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::Tool;

struct TestWorkspace(PathBuf);

impl TestWorkspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("golden-tools-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn call(tool: impl Tool, args: Value) -> Value {
    serde_json::from_str(&tool.call(args).await.unwrap()).unwrap()
}

#[test]
fn workspace_tools_declare_what_they_do_to_the_workspace() {
    let workspace = TestWorkspace::new();
    let root = &workspace.0;

    for spec in [
        ReadFileTool::new(root).unwrap().spec(),
        GrepTool::new(root).unwrap().spec(),
        FindPathTool::new(root).unwrap().spec(),
        ListDirectoryTool::new(root).unwrap().spec(),
    ] {
        let flags = spec.annotations;
        assert!(
            flags.read_only && !flags.destructive && flags.idempotent,
            "{} must be a repeatable read",
            spec.name
        );
        assert!(
            !flags.open_world,
            "{} stays inside the workspace",
            spec.name
        );
    }

    for spec in [
        WriteFileTool::new(root).unwrap().spec(),
        CreateDirectoryTool::new(root).unwrap().spec(),
        CopyPathTool::new(root).unwrap().spec(),
    ] {
        let flags = spec.annotations;
        assert!(
            !flags.read_only && !flags.destructive,
            "{} cannot overwrite what already exists",
            spec.name
        );
    }

    for spec in [
        EditFileTool::new(root).unwrap().spec(),
        DeletePathTool::new(root).unwrap().spec(),
        MovePathTool::new(root).unwrap().spec(),
    ] {
        let flags = spec.annotations;
        assert!(
            !flags.read_only && flags.destructive && !flags.open_world,
            "{} can lose existing workspace content",
            spec.name
        );
    }
}

#[tokio::test]
async fn find_and_grep_skip_ignored_files() {
    let workspace = TestWorkspace::new();
    fs::write(workspace.0.join(".gitignore"), "ignored.rs\n").unwrap();
    fs::write(workspace.0.join("ignored.rs"), "fn example() {}\n").unwrap();
    fs::write(workspace.0.join("main.rs"), "\nfn example() {}\n").unwrap();
    let found = call(
        FindPathTool::new(&workspace.0).unwrap(),
        json!({ "pattern": "**/*.rs" }),
    )
    .await;
    assert_eq!(found["paths"], json!(["main.rs"]));

    let grep = GrepTool::new(&workspace.0).unwrap();
    let args = json!({ "pattern": "^fn\\s+example" });
    let matches = call(&grep, args.clone()).await;
    assert_eq!(matches["matches"].as_array().unwrap().len(), 1);
    assert_eq!(matches["matches"][0]["path"], "main.rs");
    assert_eq!(matches["matches"][0]["line"], 2);

    let matches = call(grep, json!({ "pattern": "example", "path": "main.rs" })).await;
    assert_eq!(matches["matches"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn grep_context_returns_surrounding_lines_without_repeating_them() {
    let workspace = TestWorkspace::new();
    fs::write(
        workspace.0.join("main.rs"),
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
    )
    .unwrap();
    let grep = GrepTool::new(&workspace.0).unwrap();

    let plain = call(&grep, json!({ "pattern": "four|six" })).await;
    let plain = plain["matches"].as_array().unwrap();
    assert_eq!(plain.len(), 2);
    assert!(plain[0].get("before").is_none());
    assert!(plain[0].get("after").is_none());

    let with_context = call(&grep, json!({ "pattern": "four|six", "context": 1 })).await;
    let with_context = with_context["matches"].as_array().unwrap();
    assert_eq!(with_context[0]["line"], 4);
    assert_eq!(with_context[0]["text"], "four");
    assert_eq!(with_context[0]["before"], json!(["three"]));
    assert_eq!(with_context[0]["after"], json!(["five"]));
    // The line before the second match was already handed back as context.
    assert_eq!(with_context[1]["line"], 6);
    assert_eq!(with_context[1].get("before"), None);
    assert_eq!(with_context[1]["after"], json!(["seven"]));

    fs::write(
        workspace.0.join("many.txt"),
        (1..=30)
            .map(|number| format!("line {number}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let capped = call(
        grep,
        json!({ "pattern": "line 20", "path": "many.txt", "context": 50 }),
    )
    .await;
    let capped = &capped["matches"][0];
    assert_eq!(capped["before"].as_array().unwrap().len(), 10);
    assert_eq!(capped["after"].as_array().unwrap().len(), 10);
    assert_eq!(capped["before"][0], "line 10");
    assert_eq!(capped["after"][9], "line 30");
}

#[tokio::test]
async fn grep_distinguishes_no_matches_from_a_failed_search() {
    let workspace = TestWorkspace::new();
    fs::write(workspace.0.join("main.rs"), "fn main() {}\n").unwrap();
    let result = call(
        GrepTool::new(&workspace.0).unwrap(),
        json!({ "pattern": "missing" }),
    )
    .await;
    assert_eq!(result["matches"].as_array().unwrap().len(), 0);
    assert_eq!(result["truncated"], false);
    assert!(
        result["note"]
            .as_str()
            .unwrap()
            .starts_with("No lines matched")
    );
}

#[tokio::test]
async fn grep_caps_results_and_text_volume_then_asks_for_a_narrower_query() {
    let workspace = TestWorkspace::new();
    fs::write(
        workspace.0.join("many.txt"),
        (1..=120)
            .map(|number| format!("hit {number}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let grep = GrepTool::new(&workspace.0).unwrap();
    let result = call(&grep, json!({ "pattern": "hit" })).await;
    assert_eq!(result["matches"].as_array().unwrap().len(), 100);
    assert_eq!(result["truncated"], true);
    assert!(
        result["note"]
            .as_str()
            .unwrap()
            .starts_with("More matches exist")
    );

    // Wide context lines exhaust the text budget long before the result cap.
    fs::write(
        workspace.0.join("wide.txt"),
        (1..=200)
            .map(|number| {
                format!(
                    "{}{}\n",
                    if number % 10 == 0 { "hit " } else { "" },
                    "x".repeat(400)
                )
            })
            .collect::<String>(),
    )
    .unwrap();
    let result = call(
        grep,
        json!({ "pattern": "^hit", "path": "wide.txt", "context": 10 }),
    )
    .await;
    assert!(result["matches"].as_array().unwrap().len() < 100);
    let bytes: usize = result["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let context_bytes: usize = ["before", "after"]
                .iter()
                .filter_map(|key| item[*key].as_array())
                .flatten()
                .map(|line| line.as_str().unwrap().len())
                .sum();
            item["text"].as_str().unwrap().len() + context_bytes
        })
        .sum();
    assert!(bytes <= 64 * 1024);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["matches"][0]["clipped"], false);
    // The first hit sits on line 10, so only nine lines can precede it.
    assert_eq!(result["matches"][0]["before"].as_array().unwrap().len(), 9);
    assert_eq!(result["matches"][0]["after"].as_array().unwrap().len(), 10);
}

#[tokio::test]
async fn read_file_respects_line_ranges_and_workspace_paths() {
    let workspace = TestWorkspace::new();
    fs::write(workspace.0.join("sample.txt"), "first\r\n第二行\nthird").unwrap();
    let tool = ReadFileTool::new(&workspace.0).unwrap();
    let result = call(
        &tool,
        json!({ "path": "sample.txt", "start_line": 2, "end_line": 2 }),
    )
    .await;
    assert_eq!(result["content"], "第二行\n");
    assert_eq!(result["end_line"], 2);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["total_lines"], 3);
    assert!(tool.call(json!({ "path": "../sample.txt" })).await.is_err());

    // 400 lines fit in one window now, so a file that used to need two reads
    // reports no resume point.
    fs::write(workspace.0.join("sample.txt"), "line\n".repeat(400)).unwrap();
    let result = call(&tool, json!({ "path": "sample.txt" })).await;
    assert_eq!(result["end_line"], 400);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["next_start"], Value::Null);
    assert_eq!(result["total_lines"], 400);

    fs::write(workspace.0.join("sample.txt"), "line\n".repeat(401)).unwrap();
    let result = call(&tool, json!({ "path": "sample.txt" })).await;
    assert_eq!(result["end_line"], 400);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["next_start"], 401);
    assert_eq!(result["total_lines"], 401);

    // A range that stops short of the file still reports its length, without
    // claiming there is a window left to read.
    fs::write(workspace.0.join("short.txt"), "a\nb\nc\nd\ne\n").unwrap();
    let result = call(
        &tool,
        json!({ "path": "short.txt", "start_line": 2, "end_line": 3 }),
    )
    .await;
    assert_eq!(result["content"], "b\nc\n");
    assert_eq!(result["next_start"], Value::Null);
    assert_eq!(result["total_lines"], 5);

    // A window past the end returns nothing yet still measures the file.
    let result = call(tool, json!({ "path": "short.txt", "start_line": 50 })).await;
    assert_eq!(result["content"], "");
    assert_eq!(result["end_line"], Value::Null);
    assert_eq!(result["truncated"], false);
    assert_eq!(result["total_lines"], 5);
}

#[tokio::test]
async fn read_file_resumes_when_the_total_line_count_is_unknown() {
    let workspace = TestWorkspace::new();
    let tool = ReadFileTool::new(&workspace.0).unwrap();
    let mut text = "line\n".repeat(400);
    text.push_str("resume here\n");
    text.push_str(&("x".repeat(1023) + "\n").repeat(4096));
    fs::write(workspace.0.join("large.txt"), text).unwrap();

    let first = call(&tool, json!({ "path": "large.txt" })).await;
    assert_eq!(first.get("total_lines"), Some(&Value::Null));
    assert_eq!(first["truncated"], true);
    assert_eq!(first["next_start"], 401);

    let next = call(
        &tool,
        json!({ "path": "large.txt", "start_line": first["next_start"], "end_line": 401 }),
    )
    .await;
    assert_eq!(next["content"], "resume here\n");
    assert_eq!(next["total_lines"], 4497);
}

#[tokio::test]
async fn oversized_line_counts_once_even_at_the_read_boundary() {
    let workspace = TestWorkspace::new();
    let tool = ReadFileTool::new(&workspace.0).unwrap();
    for (suffix, total) in [("\nlast", 3), ("x", 2), ("xx\nlast", 3)] {
        let text = format!("first\n{}{suffix}", "a".repeat(64 * 1024));
        fs::write(workspace.0.join("long.txt"), text).unwrap();
        let result = call(&tool, json!({"path": "long.txt"})).await;
        assert_eq!(result["next_start"], 2);
        assert_eq!(result["total_lines"], total);
    }
}

#[tokio::test]
async fn edit_file_checks_input_and_intermediate_sizes_before_writing() {
    let workspace = TestWorkspace::new();
    let editor = EditFileTool::new(&workspace.0).unwrap();
    let path = workspace.0.join("large.txt");
    fs::write(&path, "start").unwrap();
    let error = editor
        .call(json!({
            "path": "large.txt",
            "edits": [
                {"old_text": "start", "new_text": "a".repeat(4097)},
                {"old_text": "a", "new_text": "b".repeat(4096), "replace_all": true}
            ]
        }))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("edit 2 of 2: result exceeds"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "start");

    let size = 16 * 1024 * 1024 + 1;
    fs::File::create(&path).unwrap().set_len(size).unwrap();
    let error = editor
        .call(json!({
            "path": "large.txt",
            "edits": [{"old_text": "x", "new_text": "y"}]
        }))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("input exceeds"));
    assert_eq!(fs::metadata(path).unwrap().len(), size);
}

#[tokio::test]
async fn edit_file_applies_ordered_hunks_atomically() {
    let workspace = TestWorkspace::new();
    let root = &workspace.0;
    let path = "notes.txt";
    fs::write(root.join(path), "alpha\nbeta\ngamma\ndelta\n").unwrap();
    let editor = EditFileTool::new(root).unwrap();

    let result = call(
        &editor,
        json!({
            "path": path,
            "edits": [
                { "old_text": "alpha", "new_text": "start" },
                { "old_text": "gamma", "new_text": "" },
                { "old_text": "beta", "new_text": "beta and delta" }
            ]
        }),
    )
    .await;
    assert_eq!(result["replacements"], 3);
    let edited = "start\nbeta and delta\n\ndelta\n";
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), edited);

    // A later miss fails the whole call, leaving none of the earlier hunks written.
    let error = editor
        .call(json!({
            "path": path,
            "edits": [
                { "old_text": "start", "new_text": "begin" },
                { "old_text": "absent", "new_text": "x" }
            ]
        }))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("edit 2 of 2: old_text was not found"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), edited);

    // An ambiguous hunk says how to resolve it, and replace_all renames in one call.
    let error = editor
        .call(json!({
            "path": path,
            "edits": [{ "old_text": "delta", "new_text": "epsilon" }]
        }))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("old_text matches 2 times; widen it until it is unique or set replace_all"),
        "{error}"
    );
    let result = call(
        editor,
        json!({
            "path": path,
            "edits": [{ "old_text": "delta", "new_text": "epsilon", "replace_all": true }]
        }),
    )
    .await;
    assert_eq!(result["replacements"], 2);
    assert_eq!(
        fs::read_to_string(root.join(path)).unwrap(),
        "start\nbeta and epsilon\n\nepsilon\n"
    );
}

#[tokio::test]
async fn workspace_mutations_preserve_existing_entries_and_require_unique_edits() {
    let workspace = TestWorkspace::new();
    let root = &workspace.0;
    let directory = CreateDirectoryTool::new(root).unwrap();
    let writer = WriteFileTool::new(root).unwrap();
    let editor = EditFileTool::new(root).unwrap();
    let copier = CopyPathTool::new(root).unwrap();
    let mover = MovePathTool::new(root).unwrap();
    let deleter = DeletePathTool::new(root).unwrap();

    call(directory, json!({ "path": "src/nested" })).await;
    let path = "src/nested/sample.txt";
    call(
        &writer,
        json!({ "path": path, "content": "hello hello world" }),
    )
    .await;
    assert!(
        writer
            .call(json!({ "path": path, "content": "overwritten" }))
            .await
            .is_err()
    );
    assert!(
        editor
            .call(json!({
                "path": path,
                "edits": [{ "old_text": "hello", "new_text": "bye" }]
            }))
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(root.join(path)).unwrap(),
        "hello hello world"
    );
    let schema = editor.spec().input_schema;
    assert_eq!(schema["required"], json!(["path", "edits"]));
    let edits = &schema["properties"]["edits"];
    assert_eq!(edits["type"], "array");
    assert_eq!(edits["minItems"], 1);
    let edit = &schema["$defs"]["Edit"];
    assert_eq!(edit["required"], json!(["old_text", "new_text"]));
    assert!(edit["properties"].get("replace_all").is_some());
    call(
        editor,
        json!({ "path": path, "edits": [{ "old_text": "world", "new_text": "世界" }] }),
    )
    .await;
    call(
        writer,
        json!({ "path": "occupied.txt", "content": "keep me" }),
    )
    .await;
    assert!(
        copier
            .call(json!({ "source": path, "destination": "occupied.txt" }))
            .await
            .is_err()
    );
    assert!(
        mover
            .call(json!({ "source": path, "destination": "occupied.txt" }))
            .await
            .is_err()
    );
    assert!(
        copier
            .call(json!({ "source": "src", "destination": "src/copy" }))
            .await
            .is_err()
    );
    call(copier, json!({ "source": "src", "destination": "backup" })).await;
    call(
        mover,
        json!({ "source": "backup/nested/sample.txt", "destination": "saved.txt" }),
    )
    .await;
    assert_eq!(
        fs::read_to_string(root.join("saved.txt")).unwrap(),
        "hello hello 世界"
    );
    assert!(!root.join("backup/nested/sample.txt").exists());

    assert!(deleter.call(json!({ "path": "src" })).await.is_err());
    assert!(
        deleter
            .call(json!({ "path": ".", "recursive": true }))
            .await
            .is_err()
    );
    call(deleter, json!({ "path": "src", "recursive": true })).await;
    assert!(!root.join("src").exists());
    assert_eq!(
        fs::read_to_string(root.join("occupied.txt")).unwrap(),
        "keep me"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_mutations_reject_symlinks_and_clean_up_failed_directory_copies() {
    let workspace = TestWorkspace::new();
    let outside = TestWorkspace::new();
    let source = workspace.0.join("src");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file.txt"), "data").unwrap();
    std::os::unix::fs::symlink(&outside.0, source.join("link")).unwrap();

    let writer = WriteFileTool::new(&workspace.0).unwrap();
    assert!(
        writer
            .call(json!({ "path": "src/link/file.txt", "content": "data" }))
            .await
            .is_err()
    );
    assert!(!outside.0.join("file.txt").exists());

    let copier = CopyPathTool::new(&workspace.0).unwrap();
    assert!(
        copier
            .call(json!({ "source": "src", "destination": "copy" }))
            .await
            .is_err()
    );
    assert!(!workspace.0.join("copy").exists());
}

#[tokio::test]
async fn distinguishes_invalid_patterns_from_io_failures() {
    let dir = TestWorkspace::new();
    let grep = GrepTool::new(&dir.0).unwrap();
    assert!(matches!(
        grep.call(json!({"pattern":"["})).await,
        Err(crate::ToolError::InvalidArguments { .. })
    ));
    assert!(
        matches!(grep.call(json!({"pattern":"x","path":"missing"})).await,Err(crate::ToolError::Other{source,..}) if source.is::<std::io::Error>())
    );
}
