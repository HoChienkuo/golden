use golden_boot::get_mapping;

#[get_mapping("/test", rejection = Error)]
async fn handler(
    #[request_param(default = 1)]
    page: Option<u32>,
) {}

fn main() {}
