use std::borrow::Cow;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::error::Error;

/// A provider-neutral description of a tool exposed to a language model.
///
/// This is the common currency between the `#[tool]` registry and each
/// provider's wire format. A provider converts it into its own tool type by
/// implementing [`FromToolSpec`], which is how the same registered tools can be
/// rendered for OpenAI, Anthropic or any other backend.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    /// The name the model uses to request the tool.
    pub name: Cow<'static, str>,
    /// A human-readable description that helps the model choose the tool.
    pub description: Cow<'static, str>,
    /// The JSON Schema describing the tool's parameters.
    pub input_schema: Value,
    /// Whether the agent should end the run with this tool's result instead of
    /// feeding it back to the model for another round.
    ///
    /// Providers never see this flag; it only drives the agent loop.
    pub return_direct: bool,
}

impl ToolSpec {
    /// Builds a spec from a name, a description and its JSON Schema, with
    /// [`return_direct`](Self::return_direct) set to `false`.
    pub fn new(
        name: impl Into<Cow<'static, str>>,
        description: impl Into<Cow<'static, str>>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            return_direct: false,
        }
    }

    /// Builds a tool description from the JSON Schema of its argument type.
    /// Field doc comments become parameter descriptions.
    pub fn from_schema<T: schemars::JsonSchema>(
        name: impl Into<Cow<'static, str>>,
        description: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self::new(name, description, input_schema::<T>())
    }

    // Keep built-in schemas compact and advertise optional arguments by omission.
    pub(crate) fn builtin<T: schemars::JsonSchema>(
        name: &'static str,
        description: impl Into<Cow<'static, str>>,
    ) -> Self {
        let mut spec = Self::from_schema::<T>(name, description);
        if let Some(Value::Object(properties)) = spec.input_schema.get_mut("properties") {
            for field in properties.values_mut().filter_map(Value::as_object_mut) {
                field.remove("default");
                field.remove("format");
                if let Some(ty) = field.get_mut("type")
                    && let Some(types) = ty.as_array_mut()
                {
                    types.retain(|ty| ty != "null");
                    if types.len() == 1 {
                        *ty = types[0].clone();
                    }
                }
            }
        }
        spec
    }

    /// Sets whether the agent ends the run with this tool's result.
    pub fn with_return_direct(mut self, return_direct: bool) -> Self {
        self.return_direct = return_direct;
        self
    }
}

/// Generates the parameter schema shared by tool specs and the tool macro.
#[doc(hidden)]
pub fn input_schema<T: schemars::JsonSchema>() -> Value {
    let mut schema = schemars::schema_for!(T);
    schema.remove("$schema");
    schema.remove("title");
    schema.to_value()
}

pub(crate) fn parse_arguments<T: serde::de::DeserializeOwned>(
    name: &'static str,
    args: Value,
) -> Result<T, Error> {
    let invalid = |message| Error::Tool {
        name: name.to_owned(),
        message,
    };
    if !args.is_object() {
        return Err(invalid("arguments must be a JSON object".to_owned()));
    }
    serde_json::from_value(args).map_err(|err| invalid(err.to_string()))
}

/// A callable tool exposed to a language model.
///
/// Tools are normally declared with the [`#[tool]`](macro@crate::tool) attribute,
/// which registers a [`ToolDefinition`] implementing this trait. Implement it
/// directly with [`#[async_trait]`](macro@crate::async_trait) to borrow state across awaits.
///
/// ```
/// use golden_agent::{async_trait, Error, Tool, ToolSpec};
/// use serde_json::Value;
///
/// #[derive(schemars::JsonSchema)]
/// struct Args {}
///
/// struct Greeting(String);
///
/// #[async_trait]
/// impl Tool for Greeting {
///     fn spec(&self) -> ToolSpec {
///         ToolSpec::from_schema::<Args>("greeting", "Return the configured greeting.")
///     }
///
///     async fn call(&self, _args: Value) -> Result<String, Error> {
///         Ok(Value::String(self.0.clone()).to_string())
///     }
/// }
/// ```
#[async_trait]
pub trait Tool: Send + Sync {
    /// The provider-neutral description of this tool.
    fn spec(&self) -> ToolSpec;

    /// Invokes the tool with the model-provided JSON arguments and returns the
    /// JSON-encoded result.
    async fn call(&self, args: Value) -> Result<String, Error>;
}

#[async_trait]
impl<T: Tool + ?Sized> Tool for &T {
    fn spec(&self) -> ToolSpec {
        (**self).spec()
    }

    async fn call(&self, args: Value) -> Result<String, Error> {
        (**self).call(args).await
    }
}

/// A provider's wire-format tool, built from a neutral [`ToolSpec`].
///
/// Every provider implements this for its own tool type — for example
/// [`openai::Tool`](crate::llm::openai::Tool) and
/// [`anthropic::Tool`](crate::llm::anthropic::Tool) — so that a single set of
/// registered tools can be rendered into any provider's request.
pub trait FromToolSpec: Sized {
    /// Builds the provider representation from a neutral spec.
    fn from_tool_spec(spec: &ToolSpec) -> Self;
}

/// A statically registered tool, collected through the `inventory` crate by the
/// [`#[tool]`](macro@crate::tool) attribute macro.
///
/// The function-pointer fields let the macro register a plain `async fn` without
/// instantiating a value; prefer the [`Tool`] trait when invoking it.
#[doc(hidden)]
pub struct ToolDefinition {
    /// The tool name, used by the model to request it.
    pub name: &'static str,
    /// A human-readable description of the tool.
    pub description: &'static str,
    /// Builds the JSON Schema describing the tool's parameters.
    pub schema: fn() -> Value,
    /// Deserializes the arguments, invokes the function and serializes the result.
    pub call: fn(Value) -> BoxFuture<'static, Result<String, Error>>,
    /// Whether the agent ends the run with this tool's result.
    pub return_direct: bool,
}

#[async_trait]
impl Tool for ToolDefinition {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: Cow::Borrowed(self.name),
            description: Cow::Borrowed(self.description),
            input_schema: (self.schema)(),
            return_direct: self.return_direct,
        }
    }

    async fn call(&self, args: Value) -> Result<String, Error> {
        (self.call)(args).await
    }
}

inventory::collect!(ToolDefinition);

/// Returns every statically registered tool, sorted by name.
///
/// Fails with [`Error::DuplicateTool`] if two registered tools share a name, so
/// a collision surfaces at startup instead of silently dropping a tool.
pub fn registered_tools() -> Result<Vec<&'static ToolDefinition>, Error> {
    let mut tools = inventory::iter::<ToolDefinition>
        .into_iter()
        .collect::<Vec<_>>();
    tools.sort_by_key(|tool| tool.name);

    // Duplicates are adjacent after sorting.
    for pair in tools.windows(2) {
        if pair[0].name == pair[1].name {
            return Err(Error::DuplicateTool {
                name: pair[0].name.to_string(),
            });
        }
    }

    Ok(tools)
}

/// Returns the neutral [`ToolSpec`] of every registered tool, sorted by name.
///
/// Fails with [`Error::DuplicateTool`] if two registered tools share a name.
pub fn tool_specs() -> Result<Vec<ToolSpec>, Error> {
    Ok(registered_tools()?
        .into_iter()
        .map(|tool| tool.spec())
        .collect())
}

/// Renders every registered tool into a provider's wire format.
///
/// The provider type is inferred from the binding, so the same call renders the
/// tools for any provider implementing [`FromToolSpec`]:
///
/// ```
/// use golden_agent::llm::{anthropic, openai};
///
/// let openai_tools: Vec<openai::Tool> = golden_agent::render_tools()?;
/// let anthropic_tools: Vec<anthropic::Tool> = golden_agent::render_tools()?;
/// # Ok::<(), golden_agent::Error>(())
/// ```
///
/// Fails with [`Error::DuplicateTool`] if two registered tools share a name.
pub fn render_tools<T: FromToolSpec>() -> Result<Vec<T>, Error> {
    Ok(tool_specs()?.iter().map(T::from_tool_spec).collect())
}
