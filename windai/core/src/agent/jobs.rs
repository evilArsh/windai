use super::handler::Command;
use super::tree::event::Event;
use super::tree::{JobId, NodeId};
use super::{Ctx, Input, Outcome, Runner};
use crate::error::panic_text;
use futures::FutureExt;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub struct JobRequest {
    pub node: NodeId,
    pub job: JobId,
    pub input: Input,
}

pub struct Jobs {
    runner: Arc<dyn Runner>,
    sink: mpsc::Sender<Command>,
    running: Arc<Mutex<HashMap<(NodeId, JobId), CancellationToken>>>,
}

impl Jobs {
    pub fn new(runner: Arc<dyn Runner>, sink: mpsc::Sender<Command>) -> Self {
        Self {
            runner,
            sink,
            running: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn launch(&self, request: JobRequest) {
        let JobRequest { node, job, input } = request;
        let cancel = CancellationToken::new();
        self.running
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((node, job), cancel.clone());

        let runner = Arc::clone(&self.runner);
        let sink = self.sink.clone();
        let running = Arc::clone(&self.running);

        tokio::spawn(async move {
            let ctx = Ctx::new(node, job, cancel.clone());
            let caught = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                result = AssertUnwindSafe(runner.run(ctx, input)).catch_unwind() => Some(result),
            };
            running
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&(node, job));

            let Some(caught) = caught else {
                return;
            };
            let event = match caught {
                Ok(outcome) => report(node, job, outcome),
                Err(payload) => {
                    log::error!(
                        "[jobs] runner panicked on node {node} job {job}: {}",
                        panic_text(payload.as_ref())
                    );
                    Event::Aborted { node, job }
                }
            };
            if sink
                .send(Command {
                    event,
                    applied: None,
                })
                .await
                .is_err()
            {
                log::debug!("[jobs] report dropped because the agent is gone");
            }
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

fn report(node: NodeId, job: JobId, outcome: Outcome) -> Event {
    match outcome {
        Outcome::Completed(_) => Event::Completed { node, job },
        Outcome::Failed(failure) => Event::Failed {
            node,
            job,
            error: failure.error,
        },
        Outcome::Suspend(suspended) => Event::Suspended {
            node,
            job,
            external_wait_id: suspended.external_wait_id,
        },
        Outcome::Spawn { spawn } => Event::Spawned { node, job, spawn },
    }
}
