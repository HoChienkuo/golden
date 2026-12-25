use golden_agent::{Agent, ChatRequest, GeminiLlm, GeminiModel, Message, ToolSet, tool};

/// Get the current weather for a city.
#[tool]
async fn get_weather(city: String) -> String {
    format!("The weather in {city} is 20 degrees celsius")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("GEMINI_API_KEY").is_err() {
        eprintln!("set GEMINI_API_KEY to run this example");
        return Ok(());
    }

    let agent = Agent::builder()
        .model(GeminiLlm::from_env())
        .request(ChatRequest::new(GeminiModel::Gemini38Flash.as_str()))
        .tools(ToolSet::registered()?)
        .system_prompt("You answer concisely and call tools when needed.")
        .max_steps(8)
        .build()?;

    let result = agent
        .invoke(Message::user("What's the weather in Beijing?"))
        .await?;
    println!("{}", result.text());

    Ok(())
}
