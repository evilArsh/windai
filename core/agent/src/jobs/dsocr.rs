use super::{Task, TaskContext};
use crate::tree::event::Event;
use tokio::sync::mpsc;
use wind_ai::{Content, Message, Model, Ocr, Role};

/// 文件文字识别
pub struct DsOcrTask {
    pub adapter: Ocr,
    pub model: Model,
    pub input: Content,
}

impl DsOcrTask {
    pub fn new(adapter: Ocr, input: Content, model: Model) -> Self {
        Self {
            adapter,
            model,
            input,
        }
    }
}

#[async_trait::async_trait]
impl Task for DsOcrTask {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        let cancel = ctx.cancel.clone();
        let Self {
            adapter,
            model,
            input,
        } = *self;
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => Event::Aborted {
                node,
                job,
                result: Message::new(Role::Assistant, vec![Content::new_text("aborted")]),
            },
            outcome = adapter.once(&model, &input) => match outcome {
                Ok(result) => Event::Completed { node, job, result },
                Err(error) => {
                    log::error!("[DsOcrTask] ocr run failed on node {node} job {job}: {error}");
                    Event::Failed {
                        node,
                        job: Some(job),
                        error: error.to_string(),
                    }
                }
            },
        };
        let _ = event_tx.send(event).await;
    }
}
