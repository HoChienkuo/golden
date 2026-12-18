# golden-macros

Procedural macros for `golden-boot` and `golden-agent`.

## Features

- `web` groups application and route macros. These macros are currently always available.
- `agent` enables `#[tool]`.
- `all` (default) enables both features.

From a sibling crate, select features in `Cargo.toml`.

```toml
[dependencies]
golden-macros = { path = "../golden-macros", default-features = false, features = ["web"] }
```
