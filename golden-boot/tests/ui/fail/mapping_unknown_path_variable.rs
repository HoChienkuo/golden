use golden_boot::get_mapping;

#[get_mapping("/users/{id}")]
async fn implicit(#[path_variable] user_id: u64) {}

#[get_mapping("/users/{id}")]
async fn explicit(#[path_variable(name = "user_id")] id: u64) {}

fn main() {}
