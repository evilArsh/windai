use crate::{ModName, Result, Scope, SessionInfo, TopicError, TopicSnapshot};
use agent::context::{Kind, ModelId};
use agent::tools::SessionIdentity;
use agent::tree::{Node, Phase, is_busy};
use ai::{Content, Role};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tools::{tool, tool_router};

/// Model selection for this topic
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelSelection {
    /// Name of the Mod that provides the model
    pub source: String,
    /// Model name within the Mod
    pub model: String,
    /// Whether to enable the model in this topic
    pub enabled: bool,
}

/// A session in this topic
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionKey {
    /// Session ID, unique within the topic and valid as a file name
    pub id: String,
}

/// A page of conversation excerpts
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionPage {
    /// ID of the session to read in this topic
    pub id: String,
    /// Number of messages to skip. Defaults to 0
    #[serde(default)]
    pub offset: usize,
    /// Maximum messages to return, from 1 to 50. Defaults to 10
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
    #[tool(description = "Inspect this topic's settings, Mods, resources and model availability.")]
    pub async fn inspect(&self) -> Result<TopicSnapshot> {
        self.handle()?.snapshot().await
    }

    #[tool(description = "Enable an installed Mod in this topic.")]
    pub async fn enable_mod(&self, args: ModName) -> Result<()> {
        self.handle()?.enable_mod(args.name).await
    }

    #[tool(description = "Disable a Mod in this topic without uninstalling it.")]
    pub async fn disable_mod(&self, args: ModName) -> Result<()> {
        self.handle()?.disable_mod(args.name).await
    }

    #[tool(description = "Enable or disable a model in this topic.")]
    pub async fn set_model_enabled(&self, args: ModelSelection) -> Result<()> {
        let id = ModelId {
            source: args.source,
            name: args.model,
        };
        self.handle()?.set_model_enabled(id, args.enabled).await
    }

    #[tool(description = "List this topic's saved sessions, most recently modified first.")]
    pub async fn sessions(&self) -> Result<Vec<SessionInfo>> {
        self.handle()?.list_sessions().await
    }

    #[tool(description = "Create and open an empty session without switching the UI to it.")]
    pub async fn create_session(&self, args: SessionKey) -> Result<SessionReport> {
        self.handle()?.create_session(&args.id).await?;
        self.session_status(args).await
    }

    #[tool(description = "Open a saved session without switching the UI to it.")]
    pub async fn open_session(&self, args: SessionKey) -> Result<SessionReport> {
        let topic = self.handle()?;
        if !topic.list_sessions().await?.iter().any(|s| s.id == args.id) {
            return Err(TopicError::MissingSession(args.id));
        }
        topic.open_session(&args.id).await?;
        self.session_status(args).await
    }

    #[tool(description = "Close another idle session while preserving its history.")]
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

    #[tool(description = "Check a session's state without opening it.")]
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
        description = "Read user and assistant text excerpts from a session's root conversation."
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
