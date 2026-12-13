use super::HistorySource;
use super::source::{ResourceChanges, ResourceState};
use agent::block::Block;
use agent::context::{Context, Kind, ModelId};
use agent::tree::{JobId, Node, NodeId, Phase};
use chrono::Utc;
use mcp::{BUILTIN_SOURCE, McpEvent, ServerId, ServiceState};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[derive(Debug, Serialize)]
pub struct EventEnvelope {
    pub version: u32,
    pub stream_id: Arc<str>,
    pub seq: u64,
    pub at: i64,
    pub event: Arc<AppEvent>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AppEvent {
    Snapshot {
        state: PublicState,
    },
    Catalog {
        revision: u64,
        change: ResourceChanges,
    },
    Mcp {
        change: McpEvent,
    },
    Topic {
        topic_id: String,
        event: TopicEvent,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TopicEvent {
    Opened {
        state: TopicStateView,
    },
    ResourcesChanged {
        revision: u64,
        changes: ResourceChanges,
    },
    ModelsUsedChanged {
        models: BTreeSet<ModelId>,
    },
    Mcp {
        change: TopicMcpEvent,
    },
    SessionOpened {
        session_id: String,
        state: SessionView,
    },
    Context {
        session_id: String,
        context: Arc<Context>,
    },
    SessionClosed {
        session_id: String,
    },
    Closed,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TopicMcpEvent {
    Bound {
        service: Binding,
    },
    StateChanged {
        service: McpEvent,
    },
    Unbound {
        source: String,
        server: String,
        reason: &'static str,
    },
}

#[derive(Debug, Serialize, Default)]
pub struct PublicState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<ResourceState>,
    pub services: Vec<McpEvent>,
    pub topics: BTreeMap<String, TopicStateView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Binding {
    pub source: String,
    pub server: String,
    pub state: Option<ServiceState>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopicStateView {
    pub work_directory: PathBuf,
    pub resources: ResourceState,
    pub models_used: BTreeSet<ModelId>,
    pub services: Vec<Binding>,
    pub sessions: BTreeMap<String, SessionView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionView {
    pub source: HistorySource,
    pub records: Arc<Vec<Arc<Context>>>,
    pub nodes: BTreeMap<NodeId, NodeView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeView {
    pub parent: Option<NodeId>,
    pub phase: Phase,
    pub job: Option<JobId>,
    pub model: Option<ModelId>,
    pub approval: Option<Arc<Context>>,
    pub output: BTreeMap<i64, Block>,
}

impl NodeView {
    fn new(node: &Node) -> Self {
        Self {
            parent: node.parent(),
            phase: node.phase(),
            job: node.job(),
            model: node.model().cloned(),
            approval: None,
            output: Default::default(),
        }
    }

    fn observe(&mut self, node: &Node, context: &Arc<Context>) {
        self.phase = node.phase();
        if self.job != node.job() || !self.phase.is_running() {
            self.output.clear();
        }
        self.job = node.job();
        if !self.phase.is_suspended() {
            self.approval = None;
        }
        match &context.data {
            Kind::Approve { .. } => self.approval = Some(context.clone()),
            Kind::Select { model } => self.model = Some(model.clone()),
            Kind::Message { .. } => self.output.clear(),
            Kind::Delta { delta } => {
                for part in delta {
                    self.output
                        .entry(part.index)
                        .and_modify(|block| {
                            block.absorb(part.content.clone());
                        })
                        .or_insert_with(|| Block::new(part.index, part.content.clone()));
                }
            }
            _ => (),
        }
    }
}

impl SessionView {
    pub(crate) fn new(records: Vec<Context>, nodes: &[Node], source: HistorySource) -> Self {
        Self {
            source,
            records: Arc::new(records.into_iter().map(Arc::new).collect()),
            nodes: nodes
                .iter()
                .map(|node| (node.id(), NodeView::new(node)))
                .collect(),
        }
    }
}

pub(crate) enum Scope {
    Global,
    Topic(String, Option<String>),
}

impl Scope {
    fn accepts(&self, event: &AppEvent) -> bool {
        match self {
            Self::Global => true,
            Self::Topic(id, session) => {
                let AppEvent::Topic { topic_id, event } = event else {
                    return false;
                };
                if id != topic_id {
                    return false;
                }
                match event {
                    TopicEvent::SessionOpened { session_id, .. }
                    | TopicEvent::SessionClosed { session_id }
                    | TopicEvent::Context { session_id, .. } => {
                        session.as_ref() == Some(session_id)
                    }
                    _ => true,
                }
            }
        }
    }
}

struct Subscriber {
    scope: Scope,
    stream_id: Arc<str>,
    seq: u64,
    tx: mpsc::Sender<EventEnvelope>,
}

impl Subscriber {
    fn send(&mut self, event: Arc<AppEvent>) -> bool {
        let result = self.tx.try_send(EventEnvelope {
            version: 1,
            stream_id: self.stream_id.clone(),
            seq: self.seq,
            at: Utc::now().timestamp_millis(),
            event,
        });
        self.seq += 1;
        result.is_ok()
    }
}

/// 队列溢出或发布器退出时结束当前流，调用方需重新订阅
pub struct Subscription {
    rx: mpsc::Receiver<EventEnvelope>,
}

impl Subscription {
    pub async fn recv(&mut self) -> Option<EventEnvelope> {
        self.rx.recv().await
    }
}

pub(crate) type Publisher = Arc<Mutex<Hub>>;

#[derive(Default)]
pub(crate) struct Hub {
    pub catalog: ResourceState,
    services: BTreeMap<ServerId, McpEvent>,
    topics: BTreeMap<String, TopicStateView>,
    subscribers: Vec<Subscriber>,
}

impl Hub {
    pub fn subscribe(&mut self, scope: Scope, recovered: Option<SessionView>) -> Subscription {
        let mut state = PublicState::default();
        match &scope {
            Scope::Global => {
                state.catalog = Some(self.catalog.clone());
                state.services = self.services.values().cloned().collect();
                state.topics = self.topics.clone();
            }
            Scope::Topic(id, session) => {
                if let Some(topic) = self.topics.get(id) {
                    let mut topic = topic.clone();
                    topic
                        .sessions
                        .retain(|key, _| Some(key) == session.as_ref());
                    if let (Some(key), Some(history)) = (session, recovered) {
                        topic.sessions.insert(key.clone(), history);
                    }
                    state.topics.insert(id.clone(), topic);
                }
            }
        }
        let (tx, rx) = mpsc::channel(256);
        let mut subscriber = Subscriber {
            scope,
            tx,
            seq: 0,
            stream_id: nanoid::nanoid!().into(),
        };
        subscriber.send(Arc::new(AppEvent::Snapshot { state }));
        self.subscribers.retain(|s| !s.tx.is_closed());
        self.subscribers.push(subscriber);
        Subscription { rx }
    }

    pub fn send(&mut self, event: AppEvent) {
        let event = Arc::new(event);
        self.subscribers.retain_mut(|s| {
            !s.tx.is_closed() && (!s.scope.accepts(&event) || s.send(event.clone()))
        });
    }

    fn send_topic(&mut self, id: &str, event: TopicEvent) {
        self.send(AppEvent::Topic {
            topic_id: id.to_owned(),
            event,
        });
    }

    pub fn open(&mut self, id: &str, state: TopicStateView) {
        self.topics.insert(id.to_owned(), state.clone());
        self.send_topic(id, TopicEvent::Opened { state });
    }

    pub fn close(&mut self, id: &str) {
        self.topics.remove(id);
        self.send_topic(id, TopicEvent::Closed);
        self.subscribers
            .retain(|s| !matches!(&s.scope, Scope::Topic(topic, _) if topic == id));
    }

    pub fn resources(&mut self, id: &str, state: ResourceState, changes: ResourceChanges) {
        if let Some(topic) = self.topics.get_mut(id) {
            let revision = state.revision;
            topic.resources = state;
            self.send_topic(id, TopicEvent::ResourcesChanged { revision, changes });
        }
    }

    pub fn clear_service(&mut self, id: &ServerId) {
        self.services.remove(id);
    }

    pub fn bindings(&self, desired: &BTreeSet<ServerId>) -> Vec<Binding> {
        let mut bindings = Vec::new();
        for id in desired {
            let state = self.services.get(id).map(|e| e.state.clone());
            bindings.push(Binding {
                source: id.source.clone(),
                server: id.name.clone(),
                state,
            });
        }
        for e in self
            .services
            .values()
            .filter(|e| e.source == BUILTIN_SOURCE)
        {
            bindings.push(Binding {
                source: e.source.clone(),
                server: e.server.clone(),
                state: Some(e.state.clone()),
            });
        }
        bindings
    }

    pub fn bind(&mut self, id: &str, desired: &BTreeSet<ServerId>) {
        let next = self.bindings(desired);
        let Some(topic) = self.topics.get_mut(id) else {
            return;
        };
        let old = mem::replace(&mut topic.services, next.clone());
        let mut changes = vec![];
        for binding in &old {
            if !next
                .iter()
                .any(|n| n.source == binding.source && n.server == binding.server)
            {
                let reason = if topic.resources.enabled_mods.contains(&binding.source) {
                    "definition_removed"
                } else {
                    "mod_disabled"
                };
                changes.push(TopicMcpEvent::Unbound {
                    source: binding.source.clone(),
                    server: binding.server.clone(),
                    reason,
                });
            }
        }
        for service in next {
            if !old.iter().any(|item| {
                item.source == service.source
                    && item.server == service.server
                    && item.state == service.state
            }) {
                changes.push(TopicMcpEvent::Bound { service });
            }
        }
        for change in changes {
            self.send_topic(id, TopicEvent::Mcp { change });
        }
    }

    pub fn mcp(&mut self, change: McpEvent) {
        let id = ServerId::new(&change.source, &change.server);
        if change.state == ServiceState::Removed {
            self.services.remove(&id);
        } else {
            self.services.insert(id, change.clone());
        }
        self.send(AppEvent::Mcp {
            change: change.clone(),
        });
        let mut receivers = Vec::new();
        for (key, topic) in &mut self.topics {
            let bindings = &mut topic.services;
            let pos = bindings
                .iter()
                .position(|s| s.source == change.source && s.server == change.server);
            if let Some(pos) = pos {
                if change.state == ServiceState::Removed {
                    if change.source == BUILTIN_SOURCE {
                        bindings.remove(pos);
                    } else {
                        // 快速重新启用时，先前连接的退出不撤销当前主题的绑定
                        bindings[pos].state = None;
                        continue;
                    }
                } else {
                    bindings[pos].state = Some(change.state.clone());
                }
            } else if change.source == BUILTIN_SOURCE && change.state == ServiceState::Starting {
                bindings.push(Binding {
                    source: change.source.clone(),
                    server: change.server.clone(),
                    state: Some(change.state.clone()),
                });
            } else {
                continue;
            }
            receivers.push(key.clone());
        }
        for topic in receivers {
            self.send_topic(
                &topic,
                TopicEvent::Mcp {
                    change: TopicMcpEvent::StateChanged {
                        service: change.clone(),
                    },
                },
            );
        }
    }

    pub fn session(&mut self, id: &str, session_id: String, state: SessionView) {
        if let Some(topic) = self.topics.get_mut(id) {
            topic.sessions.insert(session_id.clone(), state.clone());
            self.send_topic(id, TopicEvent::SessionOpened { session_id, state });
        }
    }

    pub fn end_session(&mut self, id: &str, session: &str) {
        if let Some(topic) = self.topics.get_mut(id)
            && topic.sessions.remove(session).is_some()
        {
            self.send_topic(
                id,
                TopicEvent::SessionClosed {
                    session_id: session.to_owned(),
                },
            );
        }
    }

    pub fn observe(&mut self, id: &str, session: &str, node: &Node, entry: &Context) {
        let Some(topic) = self.topics.get_mut(id) else {
            return;
        };
        let Some(view) = topic.sessions.get_mut(session) else {
            return;
        };
        let context = Arc::new(entry.clone());
        if context.should_record() {
            Arc::make_mut(&mut view.records).push(context.clone());
        }
        view.nodes
            .entry(node.id())
            .or_insert_with(|| NodeView::new(node))
            .observe(node, &context);
        let used = if let Kind::Select { model } = &context.data
            && topic.models_used.insert(model.clone())
        {
            Some(topic.models_used.clone())
        } else {
            None
        };
        self.send_topic(
            id,
            TopicEvent::Context {
                session_id: session.to_owned(),
                context,
            },
        );
        if let Some(models) = used {
            self.send_topic(id, TopicEvent::ModelsUsedChanged { models });
        }
    }
}
