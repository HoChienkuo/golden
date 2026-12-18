# golden-tools

Optional built-in tools for `golden-agent`.

## Features

- `fs` enables file operations and search.
- `terminal` enables shell commands.
- `fetch` enables HTTP requests and HTML-to-Markdown conversion.

All three features are enabled by default.

From a sibling crate, select features in `Cargo.toml`.

```toml
[dependencies]
golden-tools = { path = "../golden-tools", default-features = false, features = ["fs"] }
```
