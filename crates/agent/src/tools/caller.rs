use super::SessionIdentity;
use crate::error::{CoreError, Result};
use crate::handler::{AgentHandle, Caller, CancelReport, WaitResult};
use crate::router::{Catalog, CatalogQuery};
use crate::tree::{Node, NodeId, TaskSnapshot};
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

    pub async fn node(&self, id: NodeId) -> Result<Node> {
        self.handle()?.node(id).await
    }

    pub async fn catalog(&self, query: &CatalogQuery) -> Result<Catalog> {
        Ok(self.handle()?.router().await?.catalog(query))
    }

    pub async fn wait(&self, target: NodeId, timeout: Duration) -> Result<WaitResult> {
        if self
            .snapshot()
            .await?
            .ancestors(self.executor_id())
            .any(|node| node.id() == target)
        {
            return Err(CoreError::Denied(
                "cannot wait for the current call or its ancestors".into(),
            ));
        }
        self.handle()?.wait_background(target, timeout).await
    }
}
