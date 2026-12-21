use agent::{
    context::{Context, ModelId},
    error::Result,
    handler::{CancelReport, WaitResult},
    router::{Catalog, CatalogQuery},
    tools::{AgentCaller, SessionIdentity},
    tree::{Node, NodeId, SpawnInfo, TaskResult},
};
use ai::Usage;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tools::{ToolRequest, tool, tool_router};

/// A model or tool node in this session
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// Use a node ID from this session's execution tree
    pub node_id: NodeId,
}

/// Optional node selection in this session
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeSelection {
    /// Node ID. Omit to list all nodes or read the caller's token usage
    pub node_id: Option<NodeId>,
}

/// Background task and wait duration
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitArgs {
    /// Background task node ID, excluding the current call and its ancestors
    pub node_id: NodeId,
    /// Maximum wait in milliseconds. Use 0 to check immediately
    pub timeout_ms: u32,
}

#[derive(Debug, Serialize)]
pub struct Identity {
    pub session: Option<SessionIdentity>,
    pub node_id: NodeId,
    pub parent_id: Option<NodeId>,
    pub executor_id: NodeId,
    pub model: Option<ModelId>,
}

fn wait_timeout(request: &ToolRequest) -> Duration {
    let timeout = WaitArgs::deserialize(&request.arguments)
        .map(|args| u64::from(args.timeout_ms))
        .unwrap_or_default();
    Duration::from_millis(timeout.saturating_add(2_000))
}

pub struct AgentTools;

#[tool_router(host, source = "nodes")]
impl AgentTools {
    #[tool(description = "Identify the current topic, session, calling model and executing node.")]
    pub async fn identity(&self, #[context] actor: Arc<AgentCaller>) -> Result<Identity> {
        let node = actor.node(actor.node_id()).await?;
        Ok(Identity {
            session: actor.session().cloned(),
            node_id: node.id(),
            parent_id: node.parent(),
            executor_id: actor.executor_id(),
            model: node.latest_model_reply().and_then(Context::model).cloned(),
        })
    }

    #[tool(description = "Inspect a node's execution state and children.")]
    pub async fn status(&self, args: Target, #[context] actor: Arc<AgentCaller>) -> Result<Node> {
        actor.node(args.node_id).await
    }

    #[tool(description = "Inspect the session's execution tree or a subtree.")]
    pub async fn tree(
        &self,
        args: NodeSelection,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<Vec<Node>> {
        actor.snapshot().await?.into_subtree(args.node_id)
    }

    #[tool(description = "List this session's background tasks in all states.")]
    pub async fn background(&self, #[context] actor: Arc<AgentCaller>) -> Result<Vec<Node>> {
        Ok(actor
            .snapshot()
            .await?
            .into_subtree(None)?
            .into_iter()
            .filter(|node| node.spawn().is_some_and(SpawnInfo::is_detached))
            .collect())
    }

    #[tool(description = "List calls awaiting approval in this session.")]
    pub async fn approvals(&self, #[context] actor: Arc<AgentCaller>) -> Result<Vec<Node>> {
        Ok(actor
            .snapshot()
            .await?
            .into_subtree(None)?
            .into_iter()
            .filter(|node| node.phase().is_suspended())
            .collect())
    }

    #[tool(description = "Read a node's outcome, output or error.")]
    pub async fn result(
        &self,
        args: Target,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<TaskResult> {
        Ok(actor.node(args.node_id).await?.task_result())
    }

    #[tool(description = "Cancel an active descendant and its subtree.")]
    pub async fn cancel(
        &self,
        args: Target,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<CancelReport> {
        actor.cancel(args.node_id).await
    }

    #[tool(
        description = "Wait for a background task's result without cancelling it on timeout.",
        timeout = wait_timeout
    )]
    pub async fn wait(
        &self,
        args: WaitArgs,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<WaitResult> {
        actor
            .wait(args.node_id, Duration::from_millis(args.timeout_ms.into()))
            .await
    }

    #[tool(description = "Read token usage for the latest model reply, or null if unreported.")]
    pub async fn usage(
        &self,
        args: NodeSelection,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<Option<Usage>> {
        let id = args.node_id.unwrap_or_else(|| actor.node_id());
        let node = actor.node(id).await?;
        Ok(node
            .latest_model_reply()
            .and_then(Context::message_data)
            .and_then(|message| message.meta.usage))
    }

    #[tool(description = "List tool hosts, callable models and tools available in this session.")]
    pub async fn catalog(
        &self,
        args: CatalogQuery,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<Catalog> {
        actor.catalog(&args).await
    }
}

#[cfg(test)]
mod tests {
    use super::AgentTools;
    use ::tools::{BUILTIN_SOURCE, ToolHost, ToolRequest};
    use serde_json::json;

    #[test]
    fn caller_and_session_authority_cannot_be_set_in_arguments() {
        let mut request = ToolRequest {
            source: BUILTIN_SOURCE.into(),
            server_name: "nodes".into(),
            tool_name: "cancel".into(),
            arguments: json!({"node_id":9}),
        };
        assert!(AgentTools.validate(&request).is_ok());
        for extra in [
            "session_id",
            "topic_id",
            "actor",
            "parent_id",
            "caller",
            "executor",
        ] {
            request.arguments = json!({"node_id":9, (extra): 1});
            assert!(AgentTools.validate(&request).is_err(), "{extra}");
        }
    }
}
