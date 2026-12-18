use golden_boot::{get_mapping, post_mapping};

struct NotDeserializable;

#[post_mapping("/body")]
async fn body(#[request_body] _body: NotDeserializable) {}

#[post_mapping("/validate")]
async fn validate(#[request_body(validate)] _body: String) {}

struct NoConversion;

impl golden_boot::IntoResponse for NoConversion {
    fn into_response(self) -> golden_boot::Response {
        ().into_response()
    }
}

#[get_mapping("/conversion", rejection = NoConversion)]
async fn conversion(#[request_param] _id: u32) {}

fn main() {}
