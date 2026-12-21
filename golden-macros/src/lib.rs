mod application;
mod crate_path;
mod mappings;
#[cfg(feature = "agent")]
mod tool_attr;

use crate::mappings::HttpMethod;
use proc_macro::TokenStream;

/// Marks an async `main` function as a GoldenBoot application entry point.
///
/// The Axum server listens on port `8080` by default.
/// Return a cloneable value to expose application state through Axum's
/// `State<T>` extractor. Returning `()` creates a stateless application.
/// Every automatically registered `State<T>` handler must use the same `T`
/// returned by the application entry point.
///
/// Write the extractor directly as `State<AppState>` or
/// `golden_boot::State<AppState>`. Type aliases for `State<T>` cannot be
/// recognized during procedural macro expansion. Application state should be
/// cheap to clone, typically by containing `Arc<T>`, connection pools, and
/// other shared handles rather than large owned collections.
///
/// Initialization may fail by returning a type whose final path segment is
/// named `Result`, such as `Result<AppState, E>`, `std::io::Result<AppState>`,
/// or `anyhow::Result<AppState>`. Its error must implement
/// `Error + Send + Sync + 'static`. The original error is kept as the source of
/// `ApplicationError::Initialization`. A differently named type alias for
/// `Result` cannot be recognized during procedural macro expansion.
///
/// # Example
///
/// ```ignore
/// use golden_boot::golden_boot_application;
/// use std::sync::Arc;
///
/// #[golden_boot_application(port = 9090)]
/// async fn main() -> AppState {
///     AppState {
///         article_service: Arc::new(ArticleService::new()),
///     }
/// }
/// ```
///
/// A fallible initializer can use `?` normally:
///
/// ```ignore
/// #[golden_boot_application]
/// async fn main() -> Result<AppState, StartupError> {
///     let database = connect_database().await?;
///     Ok(AppState::new(database))
/// }
/// ```
#[proc_macro_attribute]
pub fn golden_boot_application(arguments: TokenStream, item: TokenStream) -> TokenStream {
    application::expand(arguments, item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Maps an async handler to an HTTP GET request. All mapping macros support
/// `path_variable`, `request_param`, `request_header`, `request_query` and
/// `request_body` on named parameters. Query DTOs and JSON bodies accept
/// `(validate)`. Override HTTP 400 with `rejection = ApiError` after the path.
///
/// ```ignore
/// #[get_mapping("/articles/{id}")]
/// async fn article(#[path_variable] id:u64, #[request_param(default = 1)] page:u32) -> String {
///     format!("{id}/{page}")
/// }
/// ```
#[proc_macro_attribute]
pub fn get_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Get)
}

/// Maps an async handler to an HTTP POST request.
#[proc_macro_attribute]
pub fn post_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Post)
}

/// Maps an async handler to an HTTP PUT request.
#[proc_macro_attribute]
pub fn put_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Put)
}

/// Maps an async handler to an HTTP PATCH request.
#[proc_macro_attribute]
pub fn patch_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Patch)
}

/// Maps an async handler to an HTTP DELETE request.
#[proc_macro_attribute]
pub fn delete_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Delete)
}

/// Maps an async handler to an HTTP HEAD request.
#[proc_macro_attribute]
pub fn head_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Head)
}

/// Maps an async handler to an HTTP OPTIONS request.
#[proc_macro_attribute]
pub fn options_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Options)
}

/// Maps an async handler to an HTTP TRACE request.
#[proc_macro_attribute]
pub fn trace_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Trace)
}

/// Maps an async handler to an HTTP CONNECT request.
#[proc_macro_attribute]
pub fn connect_mapping(arguments: TokenStream, item: TokenStream) -> TokenStream {
    expand_mapping(arguments, item, HttpMethod::Connect)
}

fn expand_mapping(arguments: TokenStream, item: TokenStream, method: HttpMethod) -> TokenStream {
    mappings::expand(arguments, item, method)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Registers an `async fn` as a tool callable by a language model.
///
/// The tool's name defaults to the function name and its description to the
/// doc comment. Both can be overridden with `#[tool(name = "...",
/// description = "...")]`.
///
/// Declare `#[tool(return_direct)]` (or `#[tool(return_direct = true)]`) to
/// end the agent run as soon as this tool executes: its result becomes the
/// final answer — echoed as the last assistant message — instead of being fed
/// back to the model for another round.
///
/// Describe what the tool does to the world with `#[tool(read_only)]`,
/// `#[tool(destructive)]`, `#[tool(idempotent)]` and `#[tool(open_world)]`, each
/// accepting a bare flag or an explicit `= true` / `= false`. Providers never
/// see these; a host reads `ToolSpec::annotations` to decide approval prompts
/// and retries without keeping a table of tool names. Flags left out keep the
/// conservative default (`destructive` and `open_world` true), so an
/// unannotated tool is assumed harmful rather than harmless.
///
/// Parameters are derived from the function signature and exposed to the model
/// as a JSON Schema. Extra arguments are rejected. A `String` output reaches the
/// model verbatim; every other output is serialized to JSON. For explicit
/// `Result<T, E>` returns, only `Ok(T)` is encoded.
/// Errors must convert into `Box<dyn std::error::Error + Send + Sync>`.
/// Existing `ToolError` values propagate unchanged. Use the name `Result`
/// in the signature so the macro can recognize fallible tools.
///
/// A parameter's schema entry defaults to its Rust type. Describe a parameter
/// for the model with `#[param(description = "...")]`, and override whether it
/// is listed as required with `#[param(required = false)]` (by default
/// `Option<T>` parameters are optional and all others are required).
/// Explicitly setting `required = false` requires `Default` on the parameter
/// type. Omitted and JSON `null` values both use `Default::default()`.
///
/// Custom parameters must implement both `serde::Deserialize` and
/// `schemars::JsonSchema`. Use field doc comments to describe their properties.
///
/// # Example
///
/// ```ignore
/// use golden_agent::tool;
///
/// /// Get the current weather for a city.
/// #[tool]
/// async fn get_weather(
///     #[param(description = "City name, e.g. Taipei")]
///     city: String,
///     #[param(description = "Temperature unit: celsius or fahrenheit")]
///     unit: Option<String>,
/// ) -> String {
///     format!("{city}: 20°C")
/// }
/// ```
///
/// A custom parameter type expands its fields into the schema:
///
/// ```ignore
/// use schemars::JsonSchema;
///
/// #[derive(serde::Deserialize, JsonSchema)]
/// struct Order {
///     /// Name of the item to order.
///     item: String,
///     /// How many units to order.
///     quantity: u32,
/// }
/// ```
#[cfg(feature = "agent")]
#[proc_macro_attribute]
pub fn tool(arguments: TokenStream, item: TokenStream) -> TokenStream {
    tool_attr::expand(arguments, item)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
