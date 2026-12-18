use golden_boot::get_mapping;

#[get_mapping("/test", rejection = Error)]
async fn handler(
    #[request_param(name = "")]
    page: u32,
) {}

fn main() {}
