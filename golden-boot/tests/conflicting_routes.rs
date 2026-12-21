use golden_boot::{__private::create_router, ApplicationError, get_mapping, post_mapping};

#[get_mapping("/users/{id}")]
async fn read() {}

#[post_mapping("/users/{name}")]
async fn write() {}

#[test]
fn conflicting_capture_names_fail_before_axum_registration() {
    assert!(matches!(
        create_router(&()),
        Err(ApplicationError::ConflictingPathParameters {
            first_path: "/users/{id}",
            second_path: "/users/{name}",
            ..
        })
    ));
}
