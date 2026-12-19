use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::store::{Namespace, Store};
use crate::tool::{Tool, ToolAnnotations, ToolError, ToolSpec};

/// A tool that saves a fact into the [`Store`] under a namespace.
///
/// Registered automatically by [`AgentBuilder::store`](crate::AgentBuilder::store).
pub struct RememberTool {
    pub(crate) store: Arc<dyn Store>,
}

/// A tool that recalls facts from the [`Store`] under a namespace prefix.
///
/// Registered automatically by [`AgentBuilder::store`](crate::AgentBuilder::store).
pub struct RecallTool {
    pub(crate) store: Arc<dyn Store>,
}

#[derive(Deserialize, JsonSchema)]
struct RememberArgs {
    /// The namespace path, e.g. ["users", "u-42", "prefs"].
    namespace: Namespace,
    /// The fact's key, unique within the namespace.
    key: String,
    /// The JSON value to remember.
    value: Value,
}

#[derive(Deserialize, JsonSchema)]
struct RecallArgs {
    /// The namespace prefix to search, e.g. ["users", "u-42"].
    namespace: Namespace,
    /// Maximum number of facts to return (default 10).
    #[serde(default)]
    #[schemars(with = "i64")]
    limit: Value,
}

#[async_trait::async_trait]
impl Tool for RememberTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<RememberArgs>(
            "remember",
            "Save a fact or preference under a namespace for later recall.",
        )
        .with_annotations(ToolAnnotations::MUTATING)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        let RememberArgs {
            namespace,
            key,
            value,
        } = crate::tool::parse_arguments("remember", args)?;
        self.store
            .put(&namespace, &key, value)
            .await
            .map_err(|err| ToolError::other("remember", err))?;
        Ok(json!({ "saved": true, "namespace": namespace, "key": key }).to_string())
    }
}

#[async_trait::async_trait]
impl Tool for RecallTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::builtin::<RecallArgs>("recall", "Recall saved facts under a namespace prefix.")
            .with_annotations(ToolAnnotations::READ_ONLY)
    }

    async fn call(&self, args: Value) -> Result<String, ToolError> {
        let RecallArgs { namespace, limit } = crate::tool::parse_arguments("recall", args)?;
        // Preserve the default for absent or malformed limits.
        let limit = limit.as_u64().unwrap_or(10) as usize;
        let items = self
            .store
            .search(&namespace, 0, limit)
            .await
            .map_err(|err| ToolError::other("recall", err))?;
        Ok(json!(items).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_tools_accept_json_null_and_default_the_recall_limit() {
        let store = Arc::new(crate::store::InMemoryStore::new());
        let remember = RememberTool {
            store: store.clone(),
        };
        let recall = RecallTool { store };
        assert_eq!(
            remember.spec().input_schema["required"],
            json!(["namespace", "key", "value"])
        );
        assert_eq!(recall.spec().input_schema["required"], json!(["namespace"]));
        remember
            .call(json!({"namespace": ["user"], "key": "a", "value": null}))
            .await
            .unwrap();
        let output = recall.call(json!({"namespace": ["user"]})).await.unwrap();
        let items: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(items[0]["key"], "a");
        assert!(
            matches!(recall.call(json!({})).await, Err(ToolError::InvalidArguments { name, .. }) if name == "recall")
        );
    }
}
