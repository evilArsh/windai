use super::{Lines, Task, TaskContext};
use crate::tree::event::Event;
use tokio::sync::mpsc;
use wind_ai::{Content, Model, Ocr};

/// 文件文字识别
pub struct DsOcrTask {
    pub adapter: Ocr,
    pub model: Model,
    pub input: Vec<Content>,
}

impl DsOcrTask {
    pub fn new(adapter: Ocr, input: Vec<Content>, model: Model) -> Self {
        log::debug!(
            "[New DsOcrTask]\nmodel: {}\nadapter: {}\ninput: {}",
            model,
            adapter.as_ref(),
            Lines(&input)
        );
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
        log::debug!("[DS Ocr]\nmodel: {:?}, input: {:?}", self.model, self.input);
        let Self {
            adapter,
            model,
            input,
        } = *self;
        let event = match adapter.once(&model, &input).await {
            Ok(result) => Event::Completed { node, job, result },
            Err(error) => {
                log::error!("[DsOcrTask] ocr run failed on node {node} job {job}: {error}");
                Event::Failed {
                    node,
                    job: Some(job),
                    error: error.to_string(),
                }
            }
        };
        let _ = event_tx.send(event).await;
    }
}
