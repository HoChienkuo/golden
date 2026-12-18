//! Runtime helpers used by generated routing code.
use super::RequestError;
use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Path, Query, Request},
    http::{HeaderName, request::Parts},
};
use serde::de::DeserializeOwned;
use std::{collections::HashMap, fmt::Display, str::FromStr};

/// Read the route captures once for all path parameters.
pub async fn paths(parts: &mut Parts) -> Result<HashMap<String, String>, RequestError> {
    Path::from_request_parts(parts, &())
        .await
        .map(|Path(values)| values)
        .map_err(|error| RequestError::PathExtraction {
            message: error.to_string(),
        })
}

/// Parse a required route capture.
pub fn path<T: FromStr>(
    paths: &HashMap<String, String>,
    name: &'static str,
) -> Result<T, RequestError>
where
    T::Err: Display,
{
    let value = paths.get(name).ok_or(RequestError::MissingPath { name })?;
    value
        .parse::<T>()
        .map_err(|error| RequestError::InvalidPath {
            name,
            value: value.clone(),
            message: error.to_string(),
        })
}

/// Deserialize the query into a DTO or a map of scalar parameters.
pub fn query<T: DeserializeOwned>(parts: &Parts) -> Result<T, RequestError> {
    Query::try_from_uri(&parts.uri)
        .map(|Query(values)| values)
        .map_err(|error| RequestError::QueryExtraction {
            message: error.to_string(),
        })
}

/// Parse a query value, leaving absence distinct from invalid input.
pub fn param<T: FromStr>(
    params: &HashMap<String, String>,
    name: &'static str,
) -> Result<Option<T>, RequestError>
where
    T::Err: Display,
{
    params
        .get(name)
        .map(|value| {
            value
                .parse::<T>()
                .map_err(|error| RequestError::InvalidQuery {
                    name,
                    value: value.clone(),
                    message: error.to_string(),
                })
        })
        .transpose()
}

/// Extract a header without including the raw value in the error.
pub fn header<T: FromStr>(parts: &Parts, name: &HeaderName) -> Result<Option<T>, RequestError>
where
    T::Err: Display,
{
    let Some(value) = parts.headers.get(name) else {
        return Ok(None);
    };
    let invalid = |message| RequestError::InvalidHeader {
        name: name.to_string(),
        message,
    };
    let text = value.to_str().map_err(|e| invalid(e.to_string()))?;
    text.parse::<T>()
        .map(Some)
        .map_err(|e| invalid(e.to_string()))
}

/// Deserialize the JSON body using Axum's configured body limit.
pub async fn body<T: DeserializeOwned>(request: Request) -> Result<T, RequestError> {
    Json::from_request(request, &())
        .await
        .map(|Json(value)| value)
        .map_err(|error| RequestError::InvalidBody {
            message: error.to_string(),
        })
}

/// Validate a deserialized query or JSON value.
pub fn validate(value: &impl validator::Validate) -> Result<(), RequestError> {
    value.validate().map_err(|error| RequestError::Validation {
        message: error.to_string(),
    })
}
