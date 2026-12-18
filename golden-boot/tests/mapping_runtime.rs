use golden_boot::__private::axum::{
    body::{Body, to_bytes},
    http::Request,
};
use golden_boot::{
    __private::create_router, IntoResponse, RequestError, Response, StatusCode, Validate,
    get_mapping, header, post_mapping,
};
use serde::Deserialize;
use tower::ServiceExt;

#[derive(Debug, thiserror::Error)]
enum TestError {
    #[error(transparent)]
    Request(#[from] RequestError),
}

impl IntoResponse for TestError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, self.to_string()).into_response()
    }
}

#[get_mapping("/articles/{id}", rejection = TestError)]
async fn read_article(
    #[path_variable(name = "id")] article_id: u64,
    #[request_param(default = 1)] page: u32,
    #[request_param(name = "q")] search: Option<String>,
    #[request_header(name = header::AUTHORIZATION)] authorization: Option<String>,
) -> String {
    format!(
        "id={};page={};search={};authorization={}",
        article_id,
        page,
        search.as_deref().unwrap_or("none"),
        authorization.as_deref().unwrap_or("none"),
    )
}

#[derive(Debug, Deserialize)]
struct ArticleBody {
    name: String,
}

#[post_mapping("/articles/{id}", rejection = TestError)]
async fn create_article(#[path_variable] id: u64, #[request_body] body: ArticleBody) -> String {
    format!("id={};name={}", id, body.name)
}

#[derive(Debug, Deserialize, Validate)]
struct PageRequest {
    #[validate(range(min = 1, max = 100))]
    size: u32,
}

#[get_mapping("/pages", rejection = TestError)]
async fn validate_page(#[request_query(validate)] request: PageRequest) -> String {
    request.size.to_string()
}

async fn response_text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body should be readable");

    String::from_utf8(bytes.to_vec()).expect("response body should be UTF-8")
}

#[tokio::test]
async fn extracts_path_query_default_optional_query_and_header() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/articles/42?q=golden")
                .header(header::AUTHORIZATION, "Bearer test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_text(response).await,
        "id=42;page=1;search=golden;authorization=Bearer test",
    );
}

#[get_mapping("/required/{id}", rejection = TestError)]
async fn required_parts(
    #[path_variable] id: u64,
    #[request_param(name = "page-size")] page_size: u32,
    #[request_header(name = header::HeaderName::from_static("x-request-id"))] request_id: u64,
) -> String {
    format!(
        "id={};page-size={};request-id={}",
        id, page_size, request_id,
    )
}

#[tokio::test]
async fn reports_missing_renamed_query_parameter() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/required/1")
                .header("x-request-id", "9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_text(response).await,
        "missing query parameter `page-size`",
    );
}

#[tokio::test]
async fn reports_invalid_path_name_and_value() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/required/not-a-number?page-size=10")
                .header("x-request-id", "9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response_text(response).await;
    assert!(body.contains("path variable `id`"));
    assert!(body.contains("value `not-a-number`"));
}

#[tokio::test]
async fn reports_invalid_query_name_and_value() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/required/1?page-size=large")
                .header("x-request-id", "9")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response_text(response).await;
    assert!(body.contains("query parameter `page-size`"));
    assert!(body.contains("value `large`"));
}

#[tokio::test]
async fn reports_the_actual_missing_header_name() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/required/1?page-size=10")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_text(response).await,
        "missing request header `x-request-id`",
    );
}

#[tokio::test]
async fn reports_invalid_header_without_echoing_its_value() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/required/1?page-size=10")
                .header("x-request-id", "secret-invalid-value")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response_text(response).await;
    assert!(body.contains("request header `x-request-id`"));
    assert!(!body.contains("secret-invalid-value"));
}

#[tokio::test]
async fn extracts_json_body_together_with_path() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/articles/7")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"name":"GoldenBoot"}"#))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_text(response).await, "id=7;name=GoldenBoot");
}

#[tokio::test]
async fn converts_invalid_json_to_the_user_rejection() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/articles/7")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("not-json"))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        response_text(response)
            .await
            .contains("invalid JSON request body")
    );
}

#[tokio::test]
async fn converts_validation_failure_to_the_user_rejection() {
    let app = create_router(&()).unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/pages?size=0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(
        response_text(response)
            .await
            .contains("request validation failed")
    );
}

#[post_mapping("/validated/{id}")]
async fn validated(
    #[request_body(validate)] body: PageRequest,
    method: golden_boot::Method,
    #[path_variable] id: u64,
    #[request_param(default)] offset: u32,
) -> String {
    format!("{method}/{id}/{}/{offset}", body.size)
}

#[tokio::test]
async fn validates_json_and_preserves_argument_order() {
    let app = create_router(&()).unwrap();
    for (size, status, expected) in [
        (0, StatusCode::BAD_REQUEST, "Invalid request"),
        (5, StatusCode::OK, "POST/3/5/0"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/validated/3")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(format!(r#"{{"size":{size}}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response_text(response).await, expected);
    }
    assert_eq!(
        validated(PageRequest { size: 2 }, golden_boot::Method::POST, 1, 4).await,
        "POST/1/2/4"
    );
}

#[post_mapping("/native")]
async fn native(#[request_param] prefix: String, body: String) -> String {
    format!("{prefix}{body}")
}

#[tokio::test]
async fn query_parameters_allow_a_native_body_extractor() {
    let response = create_router(&())
        .unwrap()
        .oneshot(
            Request::post("/native?prefix=hello")
                .body(Body::from(" world"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response_text(response).await, "hello world");
}

#[tokio::test]
async fn explicit_page_overrides_default_and_absent_options_are_none() {
    let response = create_router(&())
        .unwrap()
        .oneshot(
            Request::get("/articles/12?page=4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_text(response).await,
        "id=12;page=4;search=none;authorization=none"
    );
}

#[tokio::test]
async fn distinguishes_query_deserialization_from_validation() {
    let app = create_router(&()).unwrap();
    for (query, status, message) in [
        ("size=1", StatusCode::OK, "1"),
        ("size=100", StatusCode::OK, "100"),
        (
            "size=101",
            StatusCode::BAD_REQUEST,
            "request validation failed",
        ),
        (
            "size=bad",
            StatusCode::BAD_REQUEST,
            "failed to extract query parameters",
        ),
        (
            "",
            StatusCode::BAD_REQUEST,
            "failed to extract query parameters",
        ),
    ] {
        let request = Request::get(format!("/pages?{query}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "{query}");
        let text = response_text(response).await;
        assert!(text.starts_with(message), "{query}: {text}");
    }
}

#[tokio::test]
async fn rejects_invalid_json_shape_and_content_type_before_calling_handler() {
    let app = create_router(&()).unwrap();
    for (mime, body) in [
        ("application/json", "{}"),
        ("application/json", r#"{"name":42}"#),
        ("text/plain", r#"{"name":"valid"}"#),
    ] {
        let request = Request::post("/articles/7")
            .header(header::CONTENT_TYPE, mime)
            .body(Body::from(body))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{mime}: {body}");
        assert!(
            response_text(response)
                .await
                .starts_with("invalid JSON request body")
        );
    }
}
