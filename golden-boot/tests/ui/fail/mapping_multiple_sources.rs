use golden_boot::get_mapping;

#[get_mapping("/test", rejection = Error)]
async fn handler(
    #[path_variable]
    #[request_param]
    id: u64,
) {}

fn main() {}
