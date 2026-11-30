use super::rule::{apply_rules_to_content, rules_of};
use super::{Lines, Task, TaskContext};
use crate::tools::plan::ToolPlan;
use crate::tree::event::Event;
use tokio::sync::mpsc;
use wind_ai::{Content, Model, Ocr};
use wind_rule::RuleSet;

/// 文件文字识别
pub struct DsOcrJob {
    adapter: Ocr,
    model: Model,
    input: Vec<Content>,
    rules: Option<RuleSet>,
}

impl DsOcrJob {
    pub fn new(adapter: Ocr, input: Vec<Content>, model: Model) -> Self {
        log::debug!(
            "[New DsOcrTask]\nmodel: {}\nadapter: {}\ninput: {}",
            model,
            adapter.as_ref(),
            Lines(&input)
        );
        Self {
            adapter,
            rules: rules_of(&model),
            model,
            input,
        }
    }
}

#[async_trait::async_trait]
impl Task for DsOcrJob {
    async fn run(self: Box<Self>, ctx: TaskContext, event_tx: mpsc::Sender<Event>) {
        let node = ctx.node;
        let job = ctx.job;
        log::debug!(
            "[DsOcrTask]\nmodel: {:?}, input: {:?}",
            self.model,
            self.input
        );
        let Self {
            adapter,
            model,
            mut input,
            rules,
        } = *self;
        if let Some(rules) = &rules
            && let Err(error) = apply_rules_to_content(rules, &model, &mut input)
        {
            log::error!("[DsOcrTask] rules failed on node {node} job {job}: {error}");
            let _ = event_tx
                .send(Event::Failed {
                    node,
                    job: Some(job),
                    error: error.to_string(),
                })
                .await;
            return;
        }
        let event = match adapter.once(&model, &input).await {
            Ok(result) => Event::Completed {
                node,
                job,
                result,
                plan: ToolPlan::default(),
            },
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
