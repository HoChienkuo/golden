use golden_boot::{IntoResponse, RequestError, Response, post_mapping};
use serde::Deserialize;

struct ApiError;

impl From<RequestError> for ApiError {
    fn from(_: RequestError) -> Self {
        Self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        ().into_response()
    }
}

#[derive(Deserialize)]
struct Body {
    name: String,
}

#[post_mapping("/test/{id}", rejection = ApiError)]
async fn handler(#[path_variable] id: u64, #[request_body] body: Vec<Body>) {
    let _ = (id, body);
}

fn main() {}
