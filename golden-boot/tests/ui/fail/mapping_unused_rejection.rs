use golden_boot::get_mapping;

#[get_mapping("/test", rejection = Error)]
async fn handler(
    page: golden_boot::Query<String>,
) {}

fn main() {}
