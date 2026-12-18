use golden_boot::get_mapping;

#[get_mapping("/test", rejection = Error)]
async fn handler(
    #[request_query(unknown)] query: String,
) {}

fn main() {}
