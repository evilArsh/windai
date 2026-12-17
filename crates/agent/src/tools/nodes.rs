use super::SessionIdentity;
use crate::context::{Context, ModelId};
use crate::error::{CoreError, Result};
use crate::handler::{AgentHandle, Caller, CancelReport, WaitResult};
use crate::router::{Catalog, CatalogQuery};
use crate::tree::{NodeId, NodeStatus, Spawn, TaskResult, TaskSnapshot};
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub node_id: NodeId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub node_id: Option<NodeId>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitArgs {
    pub node_id: NodeId,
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
    #[tool(
        description = "Identify the current topic, session, calling model node, parent and executing tool node."
    )]
    pub async fn identity(&self, #[context] actor: Arc<AgentCaller>) -> Result<Identity> {
        let node = actor.handle()?.node(actor.node_id()).await?;
        Ok(Identity {
            session: actor.session().cloned(),
            node_id: node.id(),
            parent_id: node.parent(),
            executor_id: actor.executor_id(),
            model: node
                .contexts()
                .latest_reply(node.id())
                .and_then(Context::model)
                .cloned(),
        })
    }

    #[tool(
        description = "Inspect a node's parent, children, call, execution phase, outcome, wait reason, start time and elapsed time."
    )]
    pub async fn status(
        &self,
        args: Target,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<NodeStatus> {
        let snapshot = actor.snapshot().await?;
        Ok(snapshot.status(snapshot.node(args.node_id)?))
    }

    #[tool(description = "Inspect all nodes in this session or the subtree rooted at node_id.")]
    pub async fn tree(
        &self,
        args: Scope,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<Vec<NodeStatus>> {
        let snapshot = actor.snapshot().await?;
        Ok(snapshot
            .subtree(args.node_id)?
            .into_iter()
            .map(|node| snapshot.status(node))
            .collect())
    }

    #[tool(description = "List all background tasks in this session, including completed tasks.")]
    pub async fn background(&self, #[context] actor: Arc<AgentCaller>) -> Result<Vec<NodeStatus>> {
        let snapshot = actor.snapshot().await?;
        Ok(snapshot
            .nodes()
            .filter(|node| node.spawn().is_some_and(Spawn::is_detached))
            .map(|node| snapshot.status(node))
            .collect())
    }

    #[tool(
        description = "List calls waiting for user approval with caller, executor, tool, and call ID."
    )]
    pub async fn approvals(&self, #[context] actor: Arc<AgentCaller>) -> Result<Vec<NodeStatus>> {
        let snapshot = actor.snapshot().await?;
        Ok(snapshot
            .nodes()
            .filter(|node| node.phase().is_suspended())
            .map(|node| snapshot.status(node))
            .collect())
    }

    #[tool(description = "Read a node's execution outcome, returned value or error.")]
    pub async fn result(
        &self,
        args: Target,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<TaskResult> {
        Ok(actor.handle()?.node(args.node_id).await?.task_result())
    }

    #[tool(
        description = "Cancel an active descendant and its subtree. Reports the IDs actually cancelled. You cannot cancel yourself, your ancestors or sibling branches."
    )]
    pub async fn cancel(
        &self,
        args: Target,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<CancelReport> {
        actor.cancel(args.node_id).await
    }

    #[tool(description = "Wait up to timeout_ms for a background task to finish and return its result. Zero checks immediately. Timeout leaves it running.", timeout = wait_timeout)]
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

    #[tool(
        description = "Read token usage from the latest completed model reply, or null if unreported. Omit node_id to query the calling node."
    )]
    pub async fn usage(
        &self,
        args: Scope,
        #[context] actor: Arc<AgentCaller>,
    ) -> Result<Option<Usage>> {
        let id = args.node_id.unwrap_or_else(|| actor.node_id());
        let node = actor.handle()?.node(id).await?;
        Ok(node
            .contexts()
            .latest_reply(id)
            .and_then(Context::message_data)
            .and_then(|message| message.meta.usage))
    }

    #[tool(
        description = "List tool hosts, callable models and tools visible to model nodes in this session. Filter by host_source, source, server_name or tool_name. Set include_schema to inspect parameters."
    )]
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
