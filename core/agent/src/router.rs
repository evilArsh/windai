use crate::error::{CoreError, Result};
use crate::jobs::dsocr::DsOcrTask;
use crate::jobs::llm::LlmTask;
use std::sync::Arc;
use wind_ai::{ChatAdapter, DeepSeekOcr, Model, Tools};

use crate::jobs::Task;
use crate::tree::{Node, TaskKind};

pub struct Router {
    llm: LlmRoute,
    ocr: DsOcrRoute,
}

pub struct LlmRoute {
    adapter: Arc<dyn ChatAdapter>,
    model: Model,
    tools: Option<Vec<Tools>>,
    base_url: String,
    api_key: String,
}

pub struct DsOcrRoute {
    adapter: DeepSeekOcr,
    model: Model,
    base_url: String,
    api_key: String,
}

impl Router {
    pub fn new(llm: LlmRoute, ocr: DsOcrRoute) -> Self {
        Self { llm, ocr }
    }

    pub fn build(&self, node: &Node) -> Result<Box<dyn Task>> {
        match node.kind {
            TaskKind::Llm => {
                let body = self.llm.adapter.build_request(
                    &self.llm.model,
                    &node.contexts,
                    self.llm.tools.as_deref(),
                )?;
                Ok(Box::new(LlmTask::new(
                    body,
                    Arc::clone(&self.llm.adapter),
                    self.llm.model.clone(),
                    self.llm.tools.clone(),
                    self.llm.base_url.clone(),
                    self.llm.api_key.clone(),
                )))
            }
            TaskKind::DsOcr => Ok(Box::new(DsOcrTask::new(
                self.ocr.adapter,
                self.ocr.request,
                self.ocr.model.endpoint,
                self.ocr.base_url,
                self.ocr.api_key,
            ))),
            TaskKind::ToolCall => Err(CoreError::Internal(TaskKind::ToolCall.to_string())),
        }
    }
}
