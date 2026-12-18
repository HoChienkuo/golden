//! Golden framework foundation.
//!
//! The `web` feature provides the annotation-driven HTTP runtime: routing,
//! application bootstrap, request extraction, and response helpers. The
//! `agent` feature provides the provider-neutral tool contract: [`ToolSpec`],
//! the [`Tool`] trait, `inventory` registration, and [`ToolError`]. Both are
//! enabled by default; consumers that need only one domain can disable the
//! other to skip its dependencies.

#[cfg(feature = "agent")]
pub mod tool;

#[cfg(feature = "agent")]
pub use tool::{
    FromToolSpec, Tool, ToolDefinition, ToolError, ToolSpec, input_schema, parse_arguments,
    registered_tools, render_tools, tool_specs,
};

#[cfg(feature = "web")]
mod application;
#[cfg(feature = "web")]
mod error;
#[cfg(feature = "web")]
pub mod request;
#[cfg(feature = "web")]
pub mod response;
#[cfg(feature = "web")]
mod routing;

#[cfg(feature = "web")]
pub use application::DEFAULT_PORT;

#[cfg(feature = "web")]
#[doc(hidden)]
pub use application::{run, run_fallible};
#[cfg(feature = "web")]
pub use error::ApplicationError;

#[cfg(feature = "web")]
pub use response::{
    ApiResponse, Page, PaginationError, ResponseEntity, ResponseEntityBuilder, ResponseEntityError,
};

#[cfg(feature = "web")]
#[doc(hidden)]
pub use routing::{RouteDefinition, create_router};

#[doc(hidden)]
pub mod __private {
    #[cfg(feature = "web")]
    pub use axum;
    pub use inventory;
    pub use serde;
    #[cfg(feature = "web")]
    pub use validator;
}

/// Common web types used by GoldenBoot handlers.
#[cfg(feature = "web")]
pub mod web {
    pub use axum::{
        Form, Json,
        body::{Body, BodyDataStream, Bytes},
        extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State},
        http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
        response::{
            IntoResponse, Response, Sse,
            sse::{Event, KeepAlive},
        },
    };
}

#[cfg(feature = "web")]
pub use request::RequestError;

#[cfg(feature = "web")]
pub mod header {
    pub use axum::http::header::*;
}

#[cfg(feature = "web")]
pub use validator::{Validate, ValidationErrors};

#[cfg(feature = "web")]
pub mod multipart {
    pub use axum::extract::multipart::{Field, MultipartError};
}

#[cfg(feature = "web")]
pub mod sse {
    pub use axum::response::sse::{Event, KeepAlive};
}
