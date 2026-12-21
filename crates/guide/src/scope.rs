use agent::context::{Kind, ModelId};
use agent::tools::SessionIdentity;
use agent::tree::{Node, Phase, is_busy};
use ai::{Content, Role};
use module_models::ModelKey;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Weak};
use tools::{tool, tool_router};
use topic::{Result, SessionInfo, TopicError, TopicHandle, TopicSnapshot};

/// Model selection for this topic
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ModelSelection {
    #[serde(flatten)]
    target: ModelKey,
    /// Whether to enable the model in this topic
    enabled: bool,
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

pub struct TopicTools(pub Weak<TopicHandle>);

impl TopicTools {
    fn topic(&self) -> Result<Arc<TopicHandle>> {
        self.0.upgrade().ok_or(TopicError::Closed)
    }
}

#[tool_router(host, source = "topic")]
impl TopicTools {
    #[tool(description = "Inspect this topic's settings, Mods, resources and model availability.")]
    pub async fn inspect(&self) -> Result<TopicSnapshot> {
        self.topic()?.snapshot().await
    }

    #[tool(description = "Enable an installed Mod in this topic.")]
    async fn enable_mod(
        &self,
        /// Installed Mod name from guide/list_mods
        name: String,
    ) -> Result<()> {
        self.topic()?.set_mod_enabled(name, true).await
    }

    #[tool(description = "Disable a Mod in this topic without uninstalling it.")]
    async fn disable_mod(
        &self,
        /// Mod name from enabled_mods in topic/inspect
        name: String,
    ) -> Result<()> {
        self.topic()?.set_mod_enabled(name, false).await
    }

    #[tool(description = "Enable or disable a model in this topic.")]
    async fn set_model_enabled(&self, args: ModelSelection) -> Result<()> {
        let id = ModelId {
            source: args.target.source,
            name: args.target.model,
        };
        self.topic()?.set_model_enabled(id, args.enabled).await
    }

    #[tool(description = "List this topic's saved sessions, most recently modified first.")]
    pub async fn sessions(&self) -> Result<Vec<SessionInfo>> {
        self.topic()?.list_sessions().await
    }

    #[tool(description = "Create and open an empty session without switching the UI to it.")]
    pub async fn create_session(
        &self,
        /// New session ID, unique in this topic and valid as a file name
        id: String,
    ) -> Result<SessionReport> {
        self.topic()?.create_session(&id).await?;
        self.session_status(id).await
    }

    #[tool(description = "Open a saved session without switching the UI to it.")]
    pub async fn open_session(
        &self,
        /// Saved session ID from topic/sessions
        id: String,
    ) -> Result<SessionReport> {
        let topic = self.topic()?;
        if !topic.list_sessions().await?.iter().any(|s| s.id == id) {
            return Err(TopicError::MissingSession(id));
        }
        topic.open_session(&id).await?;
        self.session_status(id).await
    }

    #[tool(description = "Close another idle session while preserving its history.")]
    pub async fn close_session(
        &self,
        /// ID of an idle session other than the calling session
        id: String,
        #[context] caller: Arc<SessionIdentity>,
    ) -> Result<()> {
        let topic = self.topic()?;
        if id == caller.session_id || topic.id() != caller.topic_id {
            return Err(TopicError::ActiveSession);
        }
        topic.close_idle_session(id).await
    }

    #[tool(description = "Check a session's state without opening it.")]
    pub async fn session_status(
        &self,
        /// Open or saved session ID in this topic
        id: String,
    ) -> Result<SessionReport> {
        let topic = self.topic()?;
        let open = topic.active_session(&id).await?.is_some();
        let nodes = topic.session_history(&id).await?;
        Ok(SessionReport {
            id,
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
        let nodes = self.topic()?.session_history(&args.id).await?;
        let Some(root) = nodes.iter().find(|node| node.parent().is_none()) else {
            return Ok(Vec::new());
        };
        Ok(root
            .contexts()
            .entries()
            .iter()
            .filter_map(|entry| {
                let Kind::Message { data, .. } = &entry.data else {
                    return None;
                };
                if entry.node != root.id() || !matches!(data.role, Role::User | Role::Assistant) {
                    return None;
                }
                let text = data
                    .content
                    .iter()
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
