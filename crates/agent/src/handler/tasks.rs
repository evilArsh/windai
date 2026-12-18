use super::{Agent, AgentHandle, Caller, Command};
use crate::context::Kind;
use crate::error::{CoreError, Result};
use crate::tree::event::Event;
use crate::tree::{NodeId, SpawnInfo, TaskResult, TaskSnapshot};
use serde::Serialize;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, sleep_until};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelStatus {
    Cancelled,
    NotFound,
    AlreadyFinished,
    Idle,
    Forbidden,
    StaleCaller,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CancelReport {
    pub status: CancelStatus,
    pub target: Option<NodeId>,
    pub cancelled: Vec<NodeId>,
}

#[derive(Debug, Serialize)]
pub struct WaitResult {
    pub timed_out: bool,
    pub task: TaskResult,
}

impl AgentHandle {
    pub async fn cancel(&self, node: NodeId) -> Result<CancelReport> {
        self.request_cancel(Some(node), None).await
    }

    pub async fn cancel_task(&self) -> Result<CancelReport> {
        self.request_cancel(None, None).await
    }

    pub(crate) async fn request_cancel(
        &self,
        target: Option<NodeId>,
        caller: Option<Caller>,
    ) -> Result<CancelReport> {
        self.request(|reply| Command::Cancel {
            target,
            caller,
            reply,
        })
        .await
    }

    pub async fn tasks(&self) -> Result<TaskSnapshot> {
        Ok(TaskSnapshot::new(self.snapshot().await?))
    }

    pub async fn wait_background(&self, node_id: NodeId, timeout: Duration) -> Result<WaitResult> {
        let mut events = self.subscribe();
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| CoreError::Denied("invalid timeout".into()))?;
        loop {
            let node = self.node(node_id).await?;
            if !node.spawn().is_some_and(SpawnInfo::is_detached) {
                return Err(CoreError::Denied(format!(
                    "node {node_id} is not a background task"
                )));
            }
            if node.phase().is_terminal() || Instant::now() >= deadline {
                return Ok(WaitResult {
                    timed_out: !node.phase().is_terminal(),
                    task: node.task_result(),
                });
            }
            loop {
                tokio::select! {
                    biased;
                    () = self.cancel.cancelled() => return Err(CoreError::Closed),
                    () = sleep_until(deadline) => break,
                    next = events.recv() => match next {
                        Ok(entry) if entry.node == node_id && matches!(entry.data, Kind::Phase { to } if to.is_terminal()) => break,
                        Ok(_) => continue,
                        Err(RecvError::Closed) => return Err(CoreError::Closed),
                        Err(RecvError::Lagged(_)) => break,
                    }
                }
            }
        }
    }
}

impl Agent {
    pub(super) fn cancel_nodes(
        &mut self,
        target: Option<NodeId>,
        caller: Option<Caller>,
    ) -> CancelReport {
        let skipped = |status| CancelReport {
            status,
            target,
            cancelled: Vec::new(),
        };
        if let Some(caller) = caller {
            if !self.tree.node(caller.executor).is_some_and(|node| {
                node.job() == Some(caller.job)
                    && node.parent() == Some(caller.model)
                    && node.spawn().is_some_and(SpawnInfo::is_call)
            }) {
                return skipped(CancelStatus::StaleCaller);
            }
            let Some(id) = target else {
                return skipped(CancelStatus::Forbidden);
            };
            if self.tree.node(id).is_none() {
                return skipped(CancelStatus::NotFound);
            }
            if id == caller.executor
                || !self
                    .tree
                    .ancestors(id)
                    .skip(1)
                    .any(|node| node.id() == caller.model)
            {
                return skipped(CancelStatus::Forbidden);
            }
        }
        let nodes = if let Some(id) = target {
            let Some(node) = self.tree.node(id) else {
                return skipped(CancelStatus::NotFound);
            };
            if node.phase().is_terminal() {
                return skipped(CancelStatus::AlreadyFinished);
            }
            self.tree.subtree_post_order(id)
        } else {
            self.tree.all_node_ids()
        };
        let cancelled: Vec<_> = nodes
            .into_iter()
            .filter(|&id| {
                self.tree
                    .node(id)
                    .is_some_and(|node| node.phase().is_busy())
            })
            .collect();
        if cancelled.is_empty() {
            return skipped(CancelStatus::Idle);
        }
        self.apply(target.map_or(Event::Shutdown, |node| Event::Abort { node }));
        CancelReport {
            status: CancelStatus::Cancelled,
            target,
            cancelled,
        }
    }
}
