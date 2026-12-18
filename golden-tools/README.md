# golden-tools

Optional built-in tools for `golden-agent`.

## Features

- `fs` enables file operations and search.
- `terminal` enables shell commands.
- `fetch` enables HTTP requests and HTML-to-Markdown conversion.

These three features are enabled by default.
Opt into `document` for both readers, or select `pdf` (`ReadDocumentTool`),
`office` (both readers), or `csv` (`ReadSpreadsheetTool`).
Each reader enables `fs` and takes a workspace root via `new(root)`.

From a sibling crate, select features in `Cargo.toml`.

```toml
[dependencies]
golden-tools = { path = "../golden-tools", default-features = false, features = ["fs"] }
```
