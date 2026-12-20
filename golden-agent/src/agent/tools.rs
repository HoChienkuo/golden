use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockWriteGuard};

use crate::ToolError;
use crate::tool::{Tool, ToolSpec, registered_tools};

/// A name-indexed collection of the tools an agent may call.
///
/// Selection is always by a tool's registered name — the wire name the model
/// requests — never by the Rust function name. Build one with
/// [`ToolSet::registered`], narrow it with [`ToolSet::only`], and add runtime
/// tools with [`ToolSet::with_tool`].
///
/// ```no_run
/// use golden_agent::ToolSet;
///
/// // Narrow the registered tools down to a subset, by their wire names.
/// let tools = ToolSet::registered()?.only(["get_weather", "calculate"])?;
/// # Ok::<(), golden_agent::Error>(())
/// ```
#[derive(Clone, Default)]
pub struct ToolSet {
    tools: Arc<BTreeMap<String, Arc<dyn Tool>>>,
}

impl ToolSet {
    /// Creates an empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Collects every tool registered with [`#[tool]`](macro@crate::tool).
    ///
    /// Fails with [`ToolError::Duplicate`] if two registered tools share a name,
    /// so a collision surfaces at startup instead of silently dropping a tool.
    pub fn registered() -> Result<Self, ToolError> {
        let mut set = Self::new();
        for definition in registered_tools()? {
            Arc::make_mut(&mut set.tools).insert(definition.name.to_string(), Arc::new(definition));
        }
        Ok(set)
    }

    /// Keeps only the tools with the given registered names.
    ///
    /// Fails with [`ToolError::Unknown`] if any name is not in the set, so a
    /// typo surfaces instead of silently dropping the tool.
    pub fn only<I, S>(mut self, names: I) -> Result<Self, ToolError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let names: Vec<String> = names
            .into_iter()
            .map(|name| name.as_ref().to_string())
            .collect();

        for name in &names {
            if !self.tools.contains_key(name) {
                return Err(ToolError::unknown(name.clone()));
            }
        }

        Arc::make_mut(&mut self.tools).retain(|name, _| names.contains(name));
        Ok(self)
    }

    /// Adds a tool, replacing any tool with the same name.
    pub fn with_tool(mut self, tool: impl Tool + 'static) -> Self {
        self.insert(tool);
        self
    }

    /// Inserts a tool, returning the previous implementation if replaced.
    pub fn insert(&mut self, tool: impl Tool + 'static) -> Option<Arc<dyn Tool>> {
        Arc::make_mut(&mut self.tools).insert(tool.spec().name.into_owned(), Arc::new(tool))
    }

    /// Inserts a new name, leaving the original intact on [`ToolError::Duplicate`].
    pub fn try_insert(&mut self, tool: impl Tool + 'static) -> Result<(), ToolError> {
        let name = tool.spec().name.into_owned();
        if self.contains(&name) {
            return Err(ToolError::duplicate(name));
        }
        Arc::make_mut(&mut self.tools).insert(name, Arc::new(tool));
        Ok(())
    }

    /// Removes and returns the named tool, if present.
    pub fn remove(&mut self, name: &str) -> Option<Arc<dyn Tool>> {
        Arc::make_mut(&mut self.tools).remove(name)
    }

    /// Returns whether a tool is registered under this name.
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Removes every tool from this set.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Iterates over tools in wire-name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Arc<dyn Tool>)> {
        self.tools.iter().map(|(name, tool)| (name.as_str(), tool))
    }

    pub(super) fn with_static(mut self, fixed: &Self) -> Self {
        if self.is_empty() {
            return fixed.clone();
        }
        if !fixed.is_empty() {
            Arc::make_mut(&mut self.tools)
                .extend(fixed.tools.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        self
    }

    /// Returns the tool with the given name, if present.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Returns the neutral specs of every tool, for sending to the model.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|tool| tool.spec()).collect()
    }

    /// Returns the number of tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Returns whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

/// A shared collection of runtime tools. Clones observe the same updates.
///
/// An agent takes a snapshot before each model call and keeps it through the
/// entire tool batch. Removal affects subsequent steps and does not cancel
/// in-flight calls. Enforce revocable permissions at execution time.
///
/// ```
/// use golden_agent::{ToolRegistry, ToolSet};
///
/// let registry = ToolRegistry::new();
/// registry.replace(ToolSet::registered()?);
/// let snapshot = registry.snapshot();
/// registry.clear();
/// # Ok::<(), golden_agent::ToolError>(())
/// ```
#[derive(Clone, Default)]
pub struct ToolRegistry {
    inner: Arc<RwLock<ToolSet>>,
}

impl ToolRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn write(&self) -> RwLockWriteGuard<'_, ToolSet> {
        self.inner.write().unwrap_or_else(|err| err.into_inner())
    }

    /// Captures the current name-to-tool mapping. Tool instances remain shared.
    pub fn snapshot(&self) -> ToolSet {
        self.inner
            .read()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    /// Inserts or replaces one tool, returning the previous implementation.
    pub fn insert(&self, tool: impl Tool + 'static) -> Option<Arc<dyn Tool>> {
        // Never run a tool's spec or destructor while holding the registry lock.
        let name = tool.spec().name.into_owned();
        let tool = Arc::new(tool);
        Arc::make_mut(&mut self.write().tools).insert(name, tool)
    }

    /// Atomically inserts a tool or returns [`ToolError::Duplicate`] on collision.
    pub fn try_insert(&self, tool: impl Tool + 'static) -> Result<(), ToolError> {
        let name = tool.spec().name.into_owned();
        let mut tools = self.write();
        if tools.contains(&name) {
            return Err(ToolError::duplicate(name));
        }
        Arc::make_mut(&mut tools.tools).insert(name, Arc::new(tool));
        Ok(())
    }

    /// Removes one tool without affecting snapshots already handed out.
    pub fn remove(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.write().remove(name)
    }

    /// Publishes a complete tool set atomically, returning the previous set.
    pub fn replace(&self, tools: ToolSet) -> ToolSet {
        std::mem::replace(&mut *self.write(), tools)
    }

    /// Removes all tools from the registry.
    pub fn clear(&self) {
        self.replace(ToolSet::new());
    }
}
