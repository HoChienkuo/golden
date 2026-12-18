use crate::article::model::{Article, CreateArticleBody, UpdateArticleBody};
use crate::error::ApiError;
use crate::state::AppState;
use golden_boot::{
    ApiResponse, Body, Event, IntoResponse, KeepAlive, Multipart, Page, Response, ResponseEntity,
    Sse, State, StatusCode, Validate, delete_mapping, get_mapping, header, post_mapping,
    put_mapping,
};
use std::convert::Infallible;
use std::fs;
use std::time::Duration;
use tokio_stream::{StreamExt, wrappers::IntervalStream};

fn default_page() -> u32 {
    1
}
fn default_size() -> u32 {
    10
}

#[derive(Debug, serde::Deserialize, Validate)]
struct ArticlePageRequest {
    #[serde(default = "default_page")]
    #[validate(range(min = 1))]
    page: u32,
    #[serde(default = "default_size")]
    #[validate(range(min = 1, max = 100))]
    size: u32,
}

#[get_mapping("/articles/{id}", rejection = ApiError)]
async fn find_article(
    State(state): State<AppState>,
    #[path_variable] id: i64,
) -> Result<ResponseEntity<ApiResponse<Article>>, ApiError> {
    let article = state
        .article_service
        .find_by_id(id)
        .await?
        .ok_or(ApiError::ArticleNotFound(id))?;

    Ok(ResponseEntity::ok(ApiResponse::success(article)))
}

#[get_mapping("/articles", rejection = ApiError)]
async fn find_articles(
    State(state): State<AppState>,
    #[request_query(validate)] request: ArticlePageRequest,
) -> Result<ResponseEntity<ApiResponse<Page<Article>>>, ApiError> {
    let articles = state
        .article_service
        .find_all(request.page, request.size)
        .await?;

    let total = state.article_service.count().await?;

    let page = Page::new(articles, request.page, request.size, total as u64)?;

    Ok(ResponseEntity::ok(ApiResponse::success(page)))
}

#[post_mapping("/articles", rejection = ApiError)]
async fn create_article(
    State(state): State<AppState>,
    #[request_body] body: CreateArticleBody,
) -> Result<ResponseEntity<ApiResponse<Article>>, ApiError> {
    let article = state.article_service.create(body).await?;

    Ok(ResponseEntity::created(ApiResponse::success(article)))
}

#[put_mapping("/articles/{id}", rejection = ApiError)]
async fn update_article(
    State(state): State<AppState>,
    #[path_variable] id: i64,
    #[request_body] body: UpdateArticleBody,
) -> Result<ResponseEntity<ApiResponse<Article>>, ApiError> {
    let article = state
        .article_service
        .update(id, body)
        .await?
        .ok_or(ApiError::ArticleNotFound(id))?;

    Ok(ResponseEntity::ok(ApiResponse::success(article)))
}

#[delete_mapping("/articles/{id}", rejection = ApiError)]
async fn delete_article(
    State(state): State<AppState>,
    #[path_variable] id: i64,
) -> Result<ResponseEntity<ApiResponse<()>>, ApiError> {
    let deleted = state.article_service.delete(id).await?;

    if !deleted {
        return Err(ApiError::ArticleNotFound(id));
    }

    Ok(ResponseEntity::ok(ApiResponse::success_empty()))
}

#[get_mapping("/file/exmaple")]
async fn download() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            r#"attachment; filename="example.txt""#,
        )
        .body(Body::from("Hello GoldenBoot!"))
        .expect("static response headers are valid")
}

#[post_mapping("/upload")]
async fn upload(mut multipart: Multipart) -> Response {
    while let Some(field) = multipart.next_field().await.unwrap() {
        // 保存文件
        let file_name = field.file_name().unwrap_or("unnamed").to_string();
        let data = field.bytes().await.unwrap();
        fs::write(format!("./uploads/{}", file_name), data).unwrap();
    }

    Response::builder()
        .status(StatusCode::OK)
        .body("Upload success".into())
        .expect("static response headers are valid")
}

#[get_mapping("/sse/events")]
async fn events() -> impl IntoResponse {
    let interval = tokio::time::interval(Duration::from_secs(1));

    let mut index = 0_u64;

    let stream = IntervalStream::new(interval).map(move |_| {
        let current = index;
        index += 1;

        Ok::<Event, Infallible>(
            Event::default()
                .event("article")
                .id(current.to_string())
                .data(format!("event {current}")),
        )
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}
