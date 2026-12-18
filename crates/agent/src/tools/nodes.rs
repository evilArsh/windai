use super::SessionIdentity;
use crate::context::{Context, ModelId};
use crate::error::{CoreError, Result};
use crate::handler::{AgentHandle, Caller, CancelReport, WaitResult};
use crate::router::{Catalog, CatalogQuery};
use crate::tree::{Node, NodeId, SpawnInfo, TaskResult, TaskSnapshot};
use ::tools::{ToolRequest, tool, tool_router};
use ai::Usage;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Weak};
use std::time::Duration;

pub struct AgentCaller {
    pub(crate) handle: Weak<AgentHandle>,
    pub(crate) caller: Caller,
    pub(crate) session: Option<Arc<SessionIdentity>>,
}

impl AgentCaller {
    pub fn node_id(&self) -> NodeId {
        self.caller.model
    }

    pub fn executor_id(&self) -> NodeId {
        self.caller.executor
    }

    pub fn session(&self) -> Option<&SessionIdentity> {
        self.session.as_deref()
    }

    fn handle(&self) -> Result<Arc<AgentHandle>> {
        self.handle.upgrade().ok_or(CoreError::Closed)
    }

    pub async fn snapshot(&self) -> Result<TaskSnapshot> {
        self.handle()?.tasks().await
    }

    pub async fn cancel(&self, target: NodeId) -> Result<CancelReport> {
        self.handle()?
            .request_cancel(Some(target), Some(self.caller))
            .await
    }
}

/// A model or tool node in this session
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// ID of the target node
    pub node_id: NodeId,
}

/// Optional node selection in this session
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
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
    let timeout = request.arguments["timeout_ms"].as_u64().unwrap_or_default();
    Duration::from_millis(timeout.saturating_add(2_000))
}

pub struct AgentTools;

#[tool_router(host, source = "nodes")]
impl AgentTools {
    #[tool(description = "Identify the current topic, session, calling model and executing node.")]
    pub async fn identity(&self, #[context] actor: Arc<AgentCaller>) -> Result<Identity> {
        let node = actor.handle()?.node(actor.node_id()).await?;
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
        actor.handle()?.node(args.node_id).await
    }

    #[tool(description = "Inspect the session's execution tree or a subtree.")]
    pub async fn tree(&self, args: Scope, #[context] actor: Arc<AgentCaller>) -> Result<Vec<Node>> {
        actor.snapshot().await?.into_subtree(args.node_id)
    }

    #[tool(description = "List this session's background tasks in all states.")]
    pub async fn background(&self, #[context] actor: Arc<AgentCaller>) -> Result<Vec<Node>> {
        Ok(actor
            .handle()?
            .snapshot()
            .await?
            .into_iter()
            .filter(|node| node.spawn().is_some_and(SpawnInfo::is_detached))
            .collect())
    }

    #[tool(description = "List calls awaiting approval in this session.")]
    pub async fn approvals(&self, #[context] actor: Arc<AgentCaller>) -> Result<Vec<Node>> {
        Ok(actor
            .handle()?
            .snapshot()
            .await?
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
        Ok(actor.handle()?.node(args.node_id).await?.task_result())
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
        if actor
            .snapshot()
            .await?
            .ancestors(actor.executor_id())
            .any(|node| node.id() == args.node_id)
        {
            return Err(CoreError::Denied(
                "cannot wait for the current call or its ancestors".into(),
            ));
        }
        actor
            .handle()?
            .wait_background(args.node_id, Duration::from_millis(args.timeout_ms.into()))
            .await
    }

    #[tool(description = "Read token usage for the latest model reply, or null if unreported.")]
    pub async fn usage(
        &self,
        args: Scope,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<Option<Usage>> {
        let id = args.node_id.unwrap_or_else(|| actor.node_id());
        let node = actor.handle()?.node(id).await?;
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
        Ok(actor.handle()?.router().await?.catalog(&args))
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
