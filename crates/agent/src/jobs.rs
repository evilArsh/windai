use super::handler::Command;
use super::tree::{JobId, NodeId};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tools::Extensions;

pub mod model;
pub mod toolcall;

struct Lines<'a, T>(pub &'a [T]);

impl<T: fmt::Display> fmt::Display for Lines<'_, T> {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        for (index, item) in self.0.iter().enumerate() {
            if index > 0 {
                formatter.write_str("\n")?;
            }
            write!(formatter, "{item}")?;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
pub trait Job: Send + Sync + 'static {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Command>);
}

pub struct TaskContext {
    pub config: Option<Map<String, Value>>,
    pub node: NodeId,
    pub job: JobId,
    pub cancel: CancellationToken,
    pub extensions: Extensions,
}

pub struct JobDispatcher {
    tasks: TaskTracker,
    event_tx: mpsc::Sender<Command>,
    running: Arc<Mutex<HashMap<(NodeId, JobId), CancellationToken>>>,
}

impl JobDispatcher {
    pub fn new(event_tx: mpsc::Sender<Command>) -> Self {
        Self {
            tasks: TaskTracker::new(),
            event_tx,
            running: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    // todo: catch panics
    pub fn dispatch(&self, ctx: TaskContext, task: Box<dyn Job>) {
        let node = ctx.node;
        let job = ctx.job;
        let running = Arc::clone(&self.running);
        let event_tx = self.event_tx.clone();

        running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((node, job), ctx.cancel.clone());

        self.tasks.spawn(async move {
            let cancel = ctx.cancel.clone();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => (),
                _ = task.run(ctx, event_tx) => (),
            };
            running
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&(node, job));
        });
    }

    pub fn stop(&self, node: NodeId, job: JobId) {
        let token = self
            .running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&(node, job))
            .cloned();
        if let Some(token) = token {
            token.cancel();
        }
    }

    pub async fn shutdown(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }
}
