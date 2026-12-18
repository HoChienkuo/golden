use golden_boot::{__private::create_router, Body, Method, Request, StatusCode};
use tower::ServiceExt;

macro_rules! route {
    ($mapping:ident,$handler:ident,$path:literal,$status:ident) => {
        #[golden_boot::$mapping($path)]
        async fn $handler() -> StatusCode {
            StatusCode::$status
        }
    };
}

route!(get_mapping, read, "/items", OK);
route!(post_mapping, create, "/items", CREATED);
route!(put_mapping, replace, "/items", ACCEPTED);
route!(patch_mapping, edit, "/items", NO_CONTENT);
route!(delete_mapping, remove, "/items", RESET_CONTENT);
route!(options_mapping, options, "/items", PARTIAL_CONTENT);
route!(trace_mapping, trace, "/items", MULTI_STATUS);
route!(head_mapping, metadata, "/metadata", NO_CONTENT);
route!(connect_mapping, tunnel, "/tunnel", FORBIDDEN);

#[tokio::test]
async fn dispatches_each_mapping_and_distinguishes_unknown_paths_from_wrong_methods() {
    let app = create_router(&()).unwrap();
    for (method, path, status) in [
        (Method::GET, "/items", 200),
        (Method::HEAD, "/items", 200),
        (Method::POST, "/items", 201),
        (Method::PUT, "/items", 202),
        (Method::PATCH, "/items", 204),
        (Method::DELETE, "/items", 205),
        (Method::OPTIONS, "/items", 206),
        (Method::TRACE, "/items", 207),
        (Method::HEAD, "/metadata", 204),
        (Method::CONNECT, "/tunnel", 403),
        (Method::GET, "/metadata", 405),
        (Method::GET, "/missing", 404),
    ] {
        let request = Request::builder()
            .method(&method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "{method} {path}");
    }
}
