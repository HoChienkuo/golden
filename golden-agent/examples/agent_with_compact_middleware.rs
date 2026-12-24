//! Context compaction with the `Compacting` middleware.
//!
//! Runs several turns on one thread against a deliberately small context window
//! so the compaction middleware folds older turns into a system summary. The
//! full history stays in memory and in the checkpointer; only the summary and
//! the most recent turns are sent to the model.
//!
//! # The default summarizer
//!
//! `Compacting` uses [`DeterministicSummarizer`] by default: it makes no model
//! call and simply renders the compressed turns as a fixed outline —
//! `## Objective`, `## Tool Calls`, `## Outcomes` — quoting the original text.
//! That is a cheap, testable, hallucination-free *skeleton* summary, not a
//! semantic rewrite.
//!
//! To have a model write the summary, replace the summarizer with
//! [`LlmSummarizer`]:
//!
//! ```ignore
//! use golden_agent::{ChatRequest, Compacting, LlmSummarizer};
//!
//! let compacting = Compacting::default()
//!     .context_window(128_000)
//!     .summarizer(LlmSummarizer::new(
//!         DeepSeekLlm::from_env(),
//!         ChatRequest::new(DeepSeekModel::Flash.as_str()),
//!     ));
//! ```
//!
//! The LLM summarizer receives the same compressed turns (plus any prior
//! summary) and returns one summary string; everything else about the pipeline
//! is unchanged.

use golden_agent::{
    Agent, ChatRequest, Compacting, Context, DeepSeekLlm, DeepSeekModel, InMemoryCheckpointer,
    Message, SUMMARY_NAME, ThreadId,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("DEEPSEEK_API_KEY").is_err() {
        eprintln!("set DEEPSEEK_API_KEY to run this example");
        return Ok(());
    }

    let checkpointer = InMemoryCheckpointer::new();

    // `Compacting::default()` triggers at 80% of the context window and also
    // falls back to compacting when the model reports a context-overflow error.
    // It uses the default `DeterministicSummarizer` (see the module docs) — a
    // structured outline assembled from the original text, with no model call.
    // The window is intentionally small here so the example compacts quickly;
    // for a real model, pass its actual window (e.g. 128_000).
    let compacting = Compacting::default()
        .context_window(2_000)
        .keep_recent_turns(1);

    let agent = Agent::builder()
        .model(DeepSeekLlm::from_env())
        .request(ChatRequest::new(DeepSeekModel::Flash.as_str()))
        .system_prompt("You answer concisely. Remember what the user told you.")
        .checkpointer(checkpointer)
        .middleware(compacting)
        .build()?;

    let mut context = Context::new();
    context.insert(ThreadId("thread-1".to_string()));

    // Run several turns on the same thread. Once the history approaches the
    // window, the oldest turns are replaced by a single summary.
    let questions = [
        "My favourite colour is blue. Do not forget.",
        "What's a quick dinner idea?",
        "And something vegetarian?",
        "Now: what was my favourite colour?",
    ];

    for question in questions {
        let result = agent
            .invoke_with_context(Message::user(question), context.clone())
            .await?;

        let visible: Vec<_> = result
            .messages()
            .iter()
            .filter(|message| message.is_context)
            .map(|message| {
                if message.name.as_deref() == Some(SUMMARY_NAME) {
                    "<<summary>>".to_string()
                } else {
                    message.text().into_owned()
                }
            })
            .collect();

        println!(
            "Q: {question}\nA: {}\nvisible to model: {visible:?}\n",
            result.text()
        );

        // Print the summary itself the first time one appears, so its outline
        // shape (Objective / Tool Calls / Outcomes) is visible.
        if let Some(summary) = result
            .messages()
            .iter()
            .find(|message| message.name.as_deref() == Some(SUMMARY_NAME))
        {
            println!(
                "Summary produced by DeterministicSummarizer:\n{}\n",
                summary.text()
            );
        }
    }

    Ok(())
}
