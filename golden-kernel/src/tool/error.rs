use std::borrow::Cow;

/// Errors surfaced by the tool contract.
///
/// This is the narrow, provider-neutral failure type of [`Tool`](crate::tool::Tool)
/// and statically registered [`ToolDefinition`](crate::tool::ToolDefinition)
/// calls. It deliberately mentions neither HTTP nor model protocols: an
/// application-level error enum (such as `golden_agent::Error`) wraps it via
/// `From` for the full agent run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ToolError {
    /// The requested tool is unavailable.
    #[error("unknown tool: {name}")]
    Unknown {
        /// The requested name.
        name: Cow<'static, str>,
    },
    /// The tool itself failed while running.
    #[error("tool `{name}` failed: {message}")]
    Execution {
        /// The tool's registered name.
        name: Cow<'static, str>,
        /// A model-readable description of the failure.
        message: String,
    },
    /// Two registered tools share the same name.
    #[error("duplicate tool name: {name}")]
    Duplicate {
        /// The duplicated tool name.
        name: Cow<'static, str>,
    },
    /// The model-provided arguments did not match the tool's schema.
    #[error("invalid arguments for tool `{name}`: {message}")]
    InvalidArguments {
        /// The tool's registered name.
        name: Cow<'static, str>,
        /// A model-readable description of the mismatch.
        message: String,
    },
    /// A failure raised by another layer, kept as a typed source for
    /// middleware to inspect.
    #[error("tool `{name}` failed: {source}")]
    Other {
        /// The tool's registered name.
        name: Cow<'static, str>,
        /// The underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

impl ToolError {
    /// Preserves existing tool failures and wraps errors from fallible tool functions.
    #[doc(hidden)]
    pub fn from_result(
        name: &'static str,
        error: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> Self {
        match error.into().downcast::<Self>() {
            Ok(error) => *error,
            Err(source) => Self::Other {
                name: name.into(),
                source,
            },
        }
    }

    /// Returns the name associated with this failure.
    pub fn name(&self) -> &str {
        match self {
            Self::Unknown { name }
            | Self::Duplicate { name }
            | Self::Execution { name, .. }
            | Self::InvalidArguments { name, .. }
            | Self::Other { name, .. } => name,
        }
    }

    /// Reports a missing tool.
    pub fn unknown(name: impl Into<Cow<'static, str>>) -> Self {
        Self::Unknown { name: name.into() }
    }

    /// Reports a conflicting registration.
    pub fn duplicate(name: impl Into<Cow<'static, str>>) -> Self {
        Self::Duplicate { name: name.into() }
    }

    /// Builds an [`Execution`](Self::Execution) error.
    pub fn execution(name: impl Into<Cow<'static, str>>, message: impl std::fmt::Display) -> Self {
        Self::Execution {
            name: name.into(),
            message: message.to_string(),
        }
    }

    /// Builds an [`InvalidArguments`](Self::InvalidArguments) error.
    pub fn invalid_arguments(
        name: impl Into<Cow<'static, str>>,
        message: impl std::fmt::Display,
    ) -> Self {
        Self::InvalidArguments {
            name: name.into(),
            message: message.to_string(),
        }
    }

    /// Builds an [`Other`](Self::Other) error from any underlying error.
    pub fn other(
        name: impl Into<Cow<'static, str>>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Other {
            name: name.into(),
            source: Box::new(source),
        }
    }
}
