use super::{Task, TaskContext};
use crate::tree::event::Event;
use tokio::sync::mpsc;
use wind_ai::DeepSeekOcr;
use wind_ai::OcrRequest;

/// 文件文字识别
pub struct DsOcrTask {
    pub adapter: DeepSeekOcr,
    pub request: OcrRequest,
    pub endpoint: Option<String>,
    pub base_url: String,
    pub api_key: String,
}

impl DsOcrTask {
    pub fn new(
        adapter: DeepSeekOcr,
        request: OcrRequest,
        endpoint: Option<String>,
        base_url: String,
        api_key: String,
    ) -> Self {
        Self {
            adapter,
            request,
            endpoint,
            base_url,
            api_key,
        }
    }
}

#[async_trait::async_trait]
impl Task for DsOcrTask {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;

        let event = match self
            .adapter
            .once(
                &self.base_url,
                self.endpoint.as_deref(),
                &self.api_key,
                &self.request,
            )
            .await
        {
            Ok(result) => Event::Completed {
                node,
                job,
                result: result.into(),
            },
            Err(error) => {
                log::error!("[jobs] ocr run failed on node {node} job {job}: {error}");
                Event::Failed {
                    node,
                    job,
                    error: error.to_string(),
                }
            }
        };
        let _ = event_tx.send(event).await;
    }
}
