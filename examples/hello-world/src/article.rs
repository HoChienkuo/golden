use golden_boot::{ApiResponse, ResponseEntity, State, get_mapping, header, post_mapping};

use crate::{error::ApiError, state::AppState};

#[get_mapping("/articles/{id}", rejection = ApiError)]
async fn get_article(
    State(state): State<AppState>,
    #[path_variable(name = "id")] article_id: u64,
    #[request_param(name = "page", default = 1)] page_number: u32,
    #[request_param(default = 10)] size: u32,
    #[request_header(name = header::AUTHORIZATION)] authorization: Option<String>,
) -> ResponseEntity<ApiResponse<String>> {
    let article = state.article_service.find(article_id).await;

    ResponseEntity::ok(ApiResponse::success(format!(
        "{article}, page={}, size={}, authorization={}",
        page_number,
        size,
        authorization.as_deref().unwrap_or("<none>"),
    )))
}

#[derive(Debug, serde::Deserialize)]
struct CreateArticleBody {
    name: String,
}

#[post_mapping("/articles/{id}", rejection = ApiError)]
async fn create_article(
    #[path_variable(name = "id")] article_id: u64,
    #[request_body] body: CreateArticleBody,
) -> ResponseEntity<ApiResponse<String>> {
    ResponseEntity::ok(ApiResponse::success(format!(
        "created article {}: {}",
        article_id, body.name,
    )))
}
