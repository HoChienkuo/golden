use golden_boot::{
    __private::axum::body::to_bytes, ApiResponse, IntoResponse, Page, PaginationError,
    ResponseEntity, StatusCode, header,
};
use serde_json::{Value, json};

#[tokio::test]
async fn serializes_api_envelopes_with_custom_status_and_headers() {
    for (status, payload, expected) in [
        (
            StatusCode::CREATED,
            ApiResponse::success(42),
            json!({"code":0,"msg":"success","data":42}),
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            ApiResponse::error(12, "invalid"),
            json!({"code":12,"msg":"invalid","data":null}),
        ),
    ] {
        let response = ResponseEntity::status(status)
            .with_header(header::CACHE_CONTROL, "no-store".parse().unwrap())
            .with_header(header::ETAG, r#""v1""#.parse().unwrap())
            .body(payload)
            .into_response();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::ETAG], r#""v1""#);
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
    assert_eq!(
        serde_json::to_value(ApiResponse::success_empty()).unwrap(),
        json!({"code":0,"msg":"success","data":null})
    );
}

#[test]
fn paginates_empty_exact_partial_and_large_totals() {
    for (page, total, pages, previous, next) in [
        (1, 0, 0, false, false),
        (1, 10, 1, false, false),
        (1, 11, 2, false, true),
        (2, 21, 3, true, true),
        (3, 21, 3, true, false),
        (1, u64::MAX, u64::MAX / 10 + 1, false, true),
    ] {
        let result = Page::<u8>::new(vec![], page, 10, total).unwrap();
        assert_eq!(
            (
                result.total_pages(),
                result.has_previous(),
                result.has_next()
            ),
            (pages, previous, next),
            "page={page}, total={total}"
        );
    }
    let mapped = Page::new(vec![7], 2, 10, 11)
        .unwrap()
        .map(|id| id.to_string());
    assert_eq!(
        serde_json::to_value(mapped).unwrap(),
        json!({
            "items":["7"],"page":2,"size":10,"total":11,"totalPages":2,"hasPrevious":true,"hasNext":false
        })
    );
}

#[test]
fn rejects_zero_page_and_size_separately() {
    assert!(matches!(
        Page::<()>::new(vec![], 0, 10, 0),
        Err(PaginationError::InvalidPage)
    ));
    assert!(matches!(
        Page::<()>::new(vec![], 1, 0, 0),
        Err(PaginationError::InvalidSize)
    ));
}
