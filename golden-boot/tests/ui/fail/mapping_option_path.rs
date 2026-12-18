use golden_boot::get_mapping;

#[get_mapping("/test", rejection = Error)]
async fn handler(
    #[path_variable]
    id: Option<u64>,
) {}

fn main() {}
