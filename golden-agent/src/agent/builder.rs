use std::sync::Arc;

use super::{Agent, AgentConfig, MaxStepsPolicy, Middleware, ToolRegistry, ToolSet};
use crate::Error;
use crate::checkpointer::Checkpointer;
use crate::llm::chat::{ChatModel, ChatRequest};
use crate::store::{RecallTool, RememberTool, Store};

/// Builds an [`Agent`].
#[derive(Default)]
pub struct AgentBuilder {
    model: Option<Arc<dyn ChatModel>>,
    request: Option<ChatRequest>,
    tools: ToolSet,
    tool_registry: Option<ToolRegistry>,
    system_prompt: Option<String>,
    middlewares: Vec<Arc<dyn Middleware>>,
    config: AgentConfig,
    max_steps_policy: MaxStepsPolicy,
    checkpointer: Option<Arc<dyn Checkpointer>>,
    store: Option<Arc<dyn Store>>,
}

impl AgentBuilder {
    /// Sets the chat model from any [`ChatModel`] implementation.
    pub fn model(mut self, model: impl ChatModel + 'static) -> Self {
        self.model = Some(Arc::new(model));
        self
    }

    /// Sets the chat model from a shared handle.
    pub fn shared_model(mut self, model: Arc<dyn ChatModel>) -> Self {
        self.model = Some(model);
        self
    }

    /// Sets the base request.
    ///
    /// Its model name and sampling options are kept; its messages and tools are
    /// replaced on every step.
    pub fn request(mut self, request: ChatRequest) -> Self {
        self.request = Some(request);
        self
    }

    /// Adds a shared registry whose changes take effect at the next model step.
    /// Fixed tools from [`Self::tools`] and [`Self::store`] take precedence.
    pub fn tool_registry(mut self, registry: ToolRegistry) -> Self {
        self.tool_registry = Some(registry);
        self
    }

    /// Sets the fixed tools the agent may call.
    pub fn tools(mut self, tools: ToolSet) -> Self {
        self.tools = tools;
        self
    }

    /// Sets the leading system prompt for every run.
    ///
    /// Without an explicit prompt, the agent keeps a leading system message
    /// from the conversation or uses "You are a helpful assistant."
    pub fn system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(prompt.into());
        self
    }

    /// Appends a middleware.
    pub fn middleware(mut self, middleware: impl Middleware + 'static) -> Self {
        self.middlewares.push(Arc::new(middleware));
        self
    }

    /// Replaces the runtime configuration.
    pub fn config(mut self, config: AgentConfig) -> Self {
        self.config = config;
        self
    }

    /// Sets the maximum number of model/tool cycles.
    pub fn max_steps(mut self, max_steps: usize) -> Self {
        self.config.max_steps = max_steps;
        self
    }

    /// Chooses how to use the last step. Defaults to [`MaxStepsPolicy::Error`].
    pub fn max_steps_policy(mut self, policy: MaxStepsPolicy) -> Self {
        self.max_steps_policy = policy;
        self
    }

    /// Sets how many tool calls from one model response may run concurrently.
    ///
    /// `1` runs them sequentially; values above one enable parallel execution,
    /// which is worth it for reads and network calls. `0` behaves as `1`. See
    /// [`AgentConfig::max_concurrent_tool_calls`] for the ordering caveat that
    /// keeps the default at one.
    pub fn max_concurrent_tool_calls(mut self, limit: usize) -> Self {
        self.config.max_concurrent_tool_calls = limit;
        self
    }

    /// Sets whether a failing tool aborts the run instead of being fed back to
    /// the model as an errored tool result.
    pub fn abort_on_tool_error(mut self, abort: bool) -> Self {
        self.config.abort_on_tool_error = abort;
        self
    }

    /// Sets the checkpointer that persists and restores conversation history.
    pub fn checkpointer(mut self, cp: impl Checkpointer + 'static) -> Self {
        self.checkpointer = Some(Arc::new(cp));
        self
    }

    /// Enables long-term memory: stores `store` on the agent and registers the
    /// `remember` / `recall` tools bound to it.
    pub fn store(mut self, store: impl Store + 'static) -> Self {
        self.store = Some(Arc::new(store));
        self
    }

    /// Builds the agent.
    ///
    /// Fails with [`Error::MissingSetting`] if the model or base request was not
    /// provided.
    pub fn build(mut self) -> Result<Agent, Error> {
        let model = self.model.ok_or(Error::MissingSetting { name: "model" })?;
        let request = self
            .request
            .ok_or(Error::MissingSetting { name: "request" })?;

        // Register the `remember` / `recall` tools when a store is configured.
        if let Some(store) = self.store.clone() {
            self.tools = self
                .tools
                .with_tool(RememberTool {
                    store: Arc::clone(&store),
                })
                .with_tool(RecallTool { store });
        }

        Ok(Agent {
            model,
            request,
            tools: self.tools,
            tool_registry: self.tool_registry,
            system_prompt: self.system_prompt,
            middlewares: self.middlewares,
            config: self.config,
            max_steps_policy: self.max_steps_policy,
            checkpointer: self.checkpointer,
            store: self.store,
        })
    }
}
