use crate::{ModName, Result, Scope, SessionInfo, TopicError, TopicSnapshot};
use agent::context::{Kind, ModelId};
use agent::tools::SessionIdentity;
use agent::tree::{Node, Phase, is_busy};
use ai::{Content, Role};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tools::{tool, tool_router};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelSelection {
    pub source: String,
    pub model: String,
    pub enabled: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionKey {
    pub id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionPage {
    pub id: String,
    #[serde(default)]
    pub offset: usize,
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct SessionReport {
    pub id: String,
    pub open: bool,
    pub busy: bool,
    pub root_phase: Option<Phase>,
    pub nodes: usize,
}

#[derive(Serialize)]
pub struct SessionMessage {
    pub role: Role,
    pub at: i64,
    pub text: String,
}

fn excerpt(text: &str) -> String {
    text.chars().take(512).collect()
}

#[tool_router(host, source = "topic")]
impl Scope {
    #[tool(
        description = "Inspect the current topic, working directory, installed and enabled Mods, resources, model selections, availability and context limits."
    )]
    pub async fn inspect(&self) -> Result<TopicSnapshot> {
        self.handle()?.snapshot().await
    }

    #[tool(description = "Enable an installed Mod for this topic only.")]
    pub async fn enable_mod(&self, args: ModName) -> Result<()> {
        self.handle()?.enable_mod(args.name).await
    }

    #[tool(
        description = "Unload a Mod from this topic by disabling it. Keeps the installed files and all other topics unchanged."
    )]
    pub async fn disable_mod(&self, args: ModName) -> Result<()> {
        self.handle()?.disable_mod(args.name).await
    }

    #[tool(
        description = "Enable or disable one model in this topic. Other model selections remain unchanged."
    )]
    pub async fn set_model_enabled(&self, args: ModelSelection) -> Result<()> {
        let id = ModelId {
            source: args.source,
            name: args.model,
        };
        self.handle()?.set_model_enabled(id, args.enabled).await
    }

    #[tool(
        description = "List saved sessions of this topic with their open state and modification time. Use session_history to read messages."
    )]
    pub async fn sessions(&self) -> Result<Vec<SessionInfo>> {
        self.handle()?.list_sessions().await
    }

    #[tool(
        description = "Create and open a new, empty session with a unique ID in this topic. Leaves the UI selection unchanged."
    )]
    pub async fn create_session(&self, args: SessionKey) -> Result<SessionReport> {
        self.handle()?.create_session(&args.id).await?;
        self.session_status(args).await
    }

    #[tool(
        description = "Open an existing session in this topic without switching the foreground UI."
    )]
    pub async fn open_session(&self, args: SessionKey) -> Result<SessionReport> {
        let topic = self.handle()?;
        if !topic.list_sessions().await?.iter().any(|s| s.id == args.id) {
            return Err(TopicError::MissingSession(args.id));
        }
        topic.open_session(&args.id).await?;
        self.session_status(args).await
    }

    #[tool(description = "Close another idle session in this topic. Preserves its saved history.")]
    pub async fn close_session(
        &self,
        args: SessionKey,
        #[context] caller: Arc<SessionIdentity>,
    ) -> Result<()> {
        let topic = self.handle()?;
        if args.id == caller.session_id || topic.id() != caller.topic_id {
            return Err(TopicError::ActiveSession);
        }
        topic.close_idle_session(args.id).await
    }

    #[tool(
        description = "Inspect saved or running session state without opening a closed session."
    )]
    pub async fn session_status(&self, args: SessionKey) -> Result<SessionReport> {
        let topic = self.handle()?;
        let open = topic.active_session(&args.id).await?.is_some();
        let nodes = topic.session_history(&args.id).await?;
        Ok(SessionReport {
            id: args.id,
            open,
            busy: is_busy(&nodes),
            root_phase: nodes.iter().find(|n| n.parent().is_none()).map(Node::phase),
            nodes: nodes.len(),
        })
    }

    #[tool(
        description = "Read paged root conversation excerpts in this topic. Offset is zero-based, limit defaults to 10. Omits reasoning, tools and system instructions."
    )]
    pub async fn session_history(&self, args: SessionPage) -> Result<Vec<SessionMessage>> {
        let nodes = self.handle()?.session_history(&args.id).await?;
        let Some(root) = nodes.iter().find(|node| node.parent().is_none()) else {
            return Ok(Vec::new());
        };
        Ok(root
            .contexts()
            .entries()
            .iter()
            .filter_map(|entry| {
                let Kind::Message {
                    data, prompt_parts, ..
                } = &entry.data
                else {
                    return None;
                };
                if entry.node != root.id() || !matches!(data.role, Role::User | Role::Assistant) {
                    return None;
                }
                let text = data
                    .content
                    .iter()
                    .skip(prompt_parts.unwrap_or_default())
                    .filter_map(|part| {
                        if let Content::Text { content } = part {
                            Some(content.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then(|| SessionMessage {
                    role: data.role,
                    at: entry.at,
                    text: excerpt(&text),
                })
            })
            .skip(args.offset)
            .take(args.limit.unwrap_or(10).clamp(1, 50))
            .collect())
    }
}
