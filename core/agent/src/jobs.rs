use super::tree::event::Event;
use super::tree::{JobId, NodeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wind_ai::{Content, Message};

pub mod dsocr;
pub mod llm;
pub mod mcpcall;
pub mod toolcall;

#[async_trait::async_trait]
pub trait Task: Send + Sync + 'static {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>);
}

pub struct TaskContext {
    pub node: NodeId,
    pub job: JobId,
    pub cancel: CancellationToken,
    // pub contexts: Option<Vec<Message>>,
    // pub input: Vec<Content>,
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
