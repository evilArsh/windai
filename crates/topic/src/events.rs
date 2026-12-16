use agent::context::Context;
use mcp::McpEvent;
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::broadcast::{Receiver, Sender, error::RecvError};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TopicEvent {
    Agent {
        session_id: String,
        context: Arc<Context>,
    },
    Mcp {
        event: McpEvent,
    },
    ResourcesChanged,
    SessionClosed {
        session_id: String,
    },
}

pub(crate) async fn forward_session(
    topic: Sender<TopicEvent>,
    session_id: String,
    mut events: Receiver<Context>,
    mut agent: JoinHandle<()>,
) {
    loop {
        // A retained AgentHandle keeps the broadcast channel open after shutdown.
        let context = tokio::select! {
            biased;
            result = events.recv() => match result {
                Ok(context) => context,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            },
            result = &mut agent => {
                if let Err(error) = result {
                    log::warn!("agent exited abnormally: {error}");
                }
                break;
            }
        };
        let _ = topic.send(TopicEvent::Agent {
            session_id: session_id.clone(),
            context: Arc::new(context),
        });
    }
}
