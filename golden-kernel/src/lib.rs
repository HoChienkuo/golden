//! Golden framework foundation.
//!
//! The `web` feature provides the annotation-driven HTTP runtime: routing,
//! application bootstrap, request extraction, and response helpers. The
//! optional `tool` feature provides the tool contract and registration.
//! Only `web` is enabled by default.

#[cfg(feature = "tool")]
pub mod tool;

#[cfg(feature = "tool")]
pub use tool::{
    FromToolSpec, Tool, ToolAnnotations, ToolDefinition, ToolError, ToolSpec, input_schema,
    parse_arguments, registered_tools, render_tools, tool_specs,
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
/// Application entry points that extend the assembled router before serving.
#[cfg(feature = "web")]
pub use application::{run_fallible_with, run_with};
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
    #[cfg(feature = "tool")]
    pub use crate::tool::{ToolAnnotations, ToolDefinition, input_schema};
    #[cfg(feature = "web")]
    pub use axum;
    pub use inventory;
    pub use serde;
    #[cfg(feature = "web")]
    pub use validator;
    #[cfg(feature = "tool")]
    pub use {futures_util, schemars, serde_json};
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
