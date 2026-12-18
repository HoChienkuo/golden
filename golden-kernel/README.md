# golden-kernel

Shared runtime and tool interfaces for `golden-boot` and `golden-agent`.

## Features

- `web` (default) provides the HTTP runtime and routing.
- `tool` provides tool interfaces, registration, and errors.
- `all` enables both.

From a sibling crate, select features in `Cargo.toml`.

```toml
[dependencies]
golden-kernel = { path = "../golden-kernel", default-features = false, features = ["tool"] }
```
