use golden_boot::get_mapping;

#[get_mapping("/", rejection = Error, rejection = Error)]
async fn repeated_rejection(#[request_param] value: u32) {}

#[get_mapping("/")]
async fn missing_header_name(#[request_header()] token: String) {}

#[get_mapping("/")]
async fn repeated_name(#[path_variable(name = "id", name = "key")] id: u32) {}

#[get_mapping("/")]
async fn repeated_default(#[request_param(default = 1, default = 2)] page: u32) {}

#[get_mapping("/")]
async fn unknown_option(#[request_param(optional)] page: u32) {}

#[get_mapping("/")]
async fn two_states(a: golden_boot::State<u32>, b: golden_boot::State<u32>) {}

#[get_mapping("/")]
async fn generic<T>(#[request_param] value: T) {}

fn main() {}
