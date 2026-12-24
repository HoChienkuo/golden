use futures_util::StreamExt;
use golden_agent::{
    Agent, AgentEvent, ChatRequest, DeepSeekLlm, DeepSeekModel, FallbackModel, Message,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("DEEPSEEK_API_KEY").is_err() {
        eprintln!("set DEEPSEEK_API_KEY to run this example");
        return Ok(());
    }

    // The primary model is set with `model`; `fallback_model` lists the
    // candidates tried when it fails with an error another provider might not
    // hit. Candidates are tried in order, primary first. Streaming calls switch
    // only before any text is forwarded.
    //
    // `on_switch` observes each switch; it receives the model names that failed
    // and took over.
    let fallback = FallbackModel::new()
        .model(DeepSeekLlm::from_env(), DeepSeekModel::Flash.as_str())
        .on_switch(|failed, model| {
            println!("[fallback] {failed} -> {model}");
        });

    let agent = Agent::builder()
        // A deliberately invalid model name, so the primary call fails.
        .model(DeepSeekLlm::from_env())
        .request(ChatRequest::new("deepseek-missing-model"))
        .fallback_model(fallback)
        .build()?;

    let mut stream = agent.stream(Message::user("Say hello in one short sentence."));

    while let Some(event) = stream.next().await {
        match event? {
            AgentEvent::Text(text) => print!("{text}"),
            AgentEvent::Reasoning(thinking) => print!("\x1b[2m{thinking}\x1b[0m"),
            AgentEvent::ToolCall(_) | AgentEvent::ToolResult { .. } => {}
            AgentEvent::Done => println!(),
        }
    }

    Ok(())
}
