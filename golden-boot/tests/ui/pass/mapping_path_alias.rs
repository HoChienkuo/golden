use golden_boot::get_mapping;

#[get_mapping("/teams/{team}/users/{id}")]
async fn user(#[path_variable(name = "id")] user_id: u64) -> String {
    user_id.to_string()
}

fn main() {}
