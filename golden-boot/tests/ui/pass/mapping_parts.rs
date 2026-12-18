use golden_boot::{IntoResponse, RequestError, Response, header, post_mapping};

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

#[post_mapping("/test/{id}", rejection = ApiError)]
async fn handler(
    #[path_variable] id: u64,

    #[request_param(default = 1)] page: u32,

    #[request_header(name = header::AUTHORIZATION)] authorization: Option<String>,
) {
    let _ = (id, page, authorization);
}

fn main() {}
