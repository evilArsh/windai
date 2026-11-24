use super::tree::event::Event;
use super::tree::{JobId, NodeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub mod dsocr;
pub mod llm;
pub mod mcpcall;
pub mod toolcall;

/// 单次工具调用的最长等待时间
pub(crate) const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct Lines<'a, T>(pub &'a [T]);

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
pub trait Task: Send + Sync + 'static {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>);
}

pub struct TaskContext {
    pub node: NodeId,
    pub job: JobId,
    pub cancel: CancellationToken,
}

pub struct Jobs {
    event_tx: mpsc::Sender<Event>,
    running: Arc<Mutex<HashMap<(NodeId, JobId), CancellationToken>>>,
}

impl Jobs {
    pub fn new(event_tx: mpsc::Sender<Event>) -> Self {
        Self {
            event_tx,
            running: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    // todo: panic 兜底
    pub fn launch(&self, ctx: TaskContext, task: Box<dyn Task>) {
        let node = ctx.node;
        let job = ctx.job;
        let running = Arc::clone(&self.running);
        let event_tx = self.event_tx.clone();

        running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((node, job), ctx.cancel.clone());

        tokio::spawn(async move {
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

    pub fn shutdown(&self) {
        let mut running = self
            .running
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for token in running.values() {
            token.cancel();
        }
        running.clear();
    }
}
