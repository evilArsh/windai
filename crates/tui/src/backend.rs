mod cache;
mod edit;
mod resources;
mod session;

use crate::app::{Reason, TuiTools};
use agent::context::Kind;
use agent::handler::{CancelReport, CancelStatus};
use agent::log::Log;
use agent::tree::NodeId;
use ai::{Content, Message, Role};
use cache::Cache;
use chrono::Local;
pub use edit::{EditReply, EditRequest, Login, QUICKSTART, new_mod};
use futures::FutureExt;
pub use resources::{Catalog, Resource};
pub use session::{Approval, ApprovalId, Stream, View};
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::task::spawn_blocking;
use tokio::time::{MissedTickBehavior, interval};
use topic::{Allocator, Result, SessionInfo, TopicError, TopicEvent, TopicHandle};
use utils::dirs::{AppDirs, canonical_directory};

#[derive(Debug, PartialEq)]
pub enum Request {
    New,
    Resume(String),
    List(u64),
    Send(String),
    NextReason,
    SetReason(Reason),
    Reload,
    SetEnabled(Resource, bool),
    Edit(Box<EditRequest>),
    Decide { id: ApprovalId, allow: bool },
    CancelTask,
    Cancel(NodeId),
}

pub struct SessionRow {
    pub id: String,
    pub title: Option<String>,
    pub modified_ms: i64,
}

impl From<SessionInfo> for SessionRow {
    fn from(info: SessionInfo) -> Self {
        let mut root = None;
        let mut title = None;
        for entry in Log::iter(&info.path) {
            match entry.data {
                Kind::Spawn { parent: None, .. } => root = Some(entry.node),
                Kind::Message { data, .. } if Some(entry.node) == root && data.role.is_user() => {
                    title = data
                        .content
                        .iter()
                        .find_map(|part| match part {
                            Content::Text { content } => content.trim().lines().next(),
                            _ => None,
                        })
                        .map(|line| line.to_owned());
                    break;
                }
                _ => {}
            }
        }
        Self {
            id: info.id,
            title,
            modified_ms: info.modified_ms,
        }
    }
}

pub enum Update {
    Current(Current),
    Resources(Catalog, Refresh),
    Sessions(u64, std::result::Result<Vec<SessionRow>, String>),
    Switched(std::result::Result<Current, String>),
    ApprovalFailed(ApprovalId, String),
    SelectionFailed(Resource, String),
    Cancelled(Current, CancelReport),
    Notice(String),
    Edited(std::result::Result<EditReply, String>),
}

#[derive(Debug, PartialEq)]
pub enum Refresh {
    Sync,
    Reload,
    Selection(Resource),
}

#[derive(Default)]
pub struct Current {
    pub id: String,
    pub view: View,
    pub busy: Vec<String>,
    pub approvals: Vec<Arc<Approval>>,
}

pub struct Backend {
    allocator: Allocator,
    guides: Arc<guide::GuideRegistry>,
    topic: Arc<TopicHandle>,
    cache: Cache,
}

fn session_id() -> String {
    format!(
        "{}-{}",
        Local::now().format("%Y%m%d-%H%M%S"),
        nanoid::nanoid!(8)
    )
}

impl Backend {
    pub async fn open(dirs: AppDirs, cwd: &Path, limit: NonZeroUsize) -> Result<Self> {
        let work = canonical_directory(cwd).map_err(|source| TopicError::Io {
            path: cwd.to_path_buf(),
            source,
        })?;
        let hash = Sha256::digest(work.as_os_str().as_encoded_bytes());
        let id = nanoid::nanoid!(21, &nanoid::alphabet::SAFE, |size| hash[..size].to_vec());
        let mut registry = guide::AppRegistry::builtin(module_builtin::registry())?;
        registry.register_host(Arc::new(TuiTools))?;
        let (mut allocator, guides) = registry.open(dirs.clone(), Default::default())?;
        let topic = match allocator.open_topic(&id).await {
            Err(TopicError::Io { path, source })
                if source.kind() == ErrorKind::NotFound && path == dirs.topic_dir(&id) =>
            {
                allocator.create_topic(&id, &work).await?
            }
            other => other?,
        };
        let snapshot = topic.snapshot().await?;
        if snapshot.work_directory != work {
            return Err(TopicError::TopicFile {
                path: dirs.topic_meta(&id),
                reason: "the topic belongs to another workspace".into(),
            });
        }
        if !snapshot.config.contains_key(Reason::KEY) {
            topic.update_config(Reason::default().config()).await?;
        }
        tracing::info!(mods = %dirs.mods_root().display(), workspace = %work.display(), "Workspace opened");
        let cache = Cache::new(limit, session_id());
        Ok(Self {
            allocator,
            guides,
            topic,
            cache,
        })
    }

    fn current(&self) -> Update {
        Update::Current(self.snapshot())
    }

    fn snapshot(&self) -> Current {
        let cache = &self.cache;
        let mut approvals: Vec<_> = cache
            .sessions()
            .values()
            .flat_map(|s| s.approvals.values().cloned())
            .collect();
        approvals.sort_by_key(|item| item.at);
        Current {
            approvals,
            id: cache.id().to_owned(),
            view: cache
                .sessions()
                .get(cache.id())
                .map(|s| s.view.clone())
                .unwrap_or_default(),
            busy: cache
                .sessions()
                .iter()
                .filter(|(_, session)| session.view.busy())
                .map(|(id, _)| id.clone())
                .collect(),
        }
    }

    async fn set_reason(&self, reason: Reason) -> Result<Update> {
        self.topic.update_config(reason.config()).await?;
        self.catalog(Refresh::Sync).await
    }

    async fn list(topic: Arc<TopicHandle>, id: u64) -> Update {
        let rows: Result<Vec<SessionRow>> = async {
            let sessions = topic.list_sessions().await?;
            Ok(
                spawn_blocking(move || sessions.into_iter().map(SessionRow::from).collect())
                    .await?,
            )
        }
        .await;
        Update::Sessions(id, rows.map_err(|e| e.to_string()))
    }

    async fn request(&mut self, request: Request) -> Result<Update> {
        match request {
            Request::New => {
                self.cache.start(session_id());
                return Ok(Update::Switched(Ok(self.snapshot())));
            }
            Request::Resume(id) => {
                let result = self
                    .cache
                    .resume(&self.topic, id)
                    .await
                    .map(|()| self.snapshot())
                    .map_err(|e| e.to_string());
                return Ok(Update::Switched(result));
            }
            Request::List(id) => return Ok(Self::list(self.topic.clone(), id).await),
            Request::Reload => {
                self.allocator.rescan().await?;
                return self.catalog(Refresh::Reload).await;
            }
            Request::Edit(operation) => {
                let reply = operation
                    .run(self.allocator.modules(), &self.topic, &self.guides)
                    .await
                    .map_err(|e| e.to_string());
                return Ok(Update::Edited(reply));
            }
            Request::SetEnabled(item, enabled) => {
                return Ok(self
                    .set_enabled(item.clone(), enabled)
                    .await
                    .unwrap_or_else(|e| Update::SelectionFailed(item, e.to_string())));
            }
            Request::NextReason => {
                let snapshot = self.topic.snapshot().await?;
                let reason = Reason::selected(&snapshot.config)
                    .unwrap_or_default()
                    .next();
                return self.set_reason(reason).await;
            }
            Request::SetReason(reason) => return self.set_reason(reason).await,
            Request::Send(text) => {
                tracing::trace!(session = %self.cache.id(), "Enqueuing task");
                self.cache.load_current(&self.topic).await?;
                let message = Message::new(Role::User, vec![Content::new_text(text)]);
                let session = self.cache.current_mut()?;
                session.handle.enqueue(None, message, None).await?;
            }
            Request::Decide { id, allow } => {
                return Ok(match self.cache.decide(&self.topic, &id, allow).await {
                    Ok(()) => self.current(),
                    Err(e) => Update::ApprovalFailed(id, e.to_string()),
                });
            }
            Request::CancelTask | Request::Cancel(_) => {
                let report = match request {
                    Request::Cancel(node) => self.cache.current_mut()?.handle.cancel(node).await?,
                    _ => match self.cache.sessions().get(self.cache.id()) {
                        Some(session) => session.handle.cancel_task().await?,
                        None => CancelReport {
                            status: CancelStatus::Idle,
                            target: None,
                            cancelled: vec![],
                        },
                    },
                };
                if self.cache.sessions().contains_key(self.cache.id()) {
                    self.cache.sync(&self.topic).await?;
                }
                return Ok(Update::Cancelled(self.snapshot(), report));
            }
        }
        self.cache.sync(&self.topic).await?;
        Ok(self.current())
    }

    pub async fn run(mut self, mut requests: Receiver<Request>, updates: Sender<Update>) {
        self.serve(&mut requests, updates).await;
        self.deny_pending().await;
        self.allocator.shutdown().await;
    }

    async fn deny_pending(&mut self) {
        let _ = self.cache.resync(&self.topic).await;
        for session in self.cache.sessions().values() {
            if session.approvals.is_empty() {
                continue;
            }
            for review in session.approvals.values() {
                let id = &review.id;
                if session
                    .handle
                    .deny(id.node, id.call_id.clone(), "denied on exit")
                    .await
                    .is_err()
                {
                    tracing::warn!(session = %id.session, node = id.node, "Failed to deny pending approval");
                }
            }
            // The deny command is queued, so wait for the agent to consume it before shutdown
            if session.handle.snapshot().await.is_err() {
                tracing::warn!("Failed to verify pending denials on exit");
            }
        }
    }

    async fn serve(&mut self, requests: &mut Receiver<Request>, updates: Sender<Update>) {
        let mut ticks = interval(Duration::from_millis(40));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let notify = |result: Result<Update>| {
            updates.send(result.unwrap_or_else(|e| {
                let message = e.to_string();
                tracing::error!("Backend operation failed");
                Update::Notice(message)
            }))
        };
        let mut changes = self.allocator.subscribe_catalog();
        let mut events = match self.topic.subscribe().await {
            Ok(events) => events,
            Err(error) => {
                let _ = notify(Err(error)).await;
                return;
            }
        };
        if let Err(error) = self.cache.resync(&self.topic).await {
            let _ = notify(Err(error)).await;
            return;
        }
        if notify(self.catalog(Refresh::Sync).await).await.is_err()
            || notify(Ok(self.current())).await.is_err()
        {
            return;
        }
        let listing = futures::future::Fuse::terminated();
        tokio::pin!(listing);
        loop {
            let next = tokio::select! {
                _ = updates.closed() => break,
                rows = &mut listing => Ok(rows),
                request = requests.recv() => match request {
                    Some(Request::List(id)) => {
                        listing.set(Self::list(self.topic.clone(), id).fuse());
                        continue;
                    }
                    Some(request) => self.request(request).await,
                    None => break,
                },
                revision = changes.changed() => {
                    if revision.is_err() { break; }
                    self.catalog(Refresh::Sync).await
                }
                event = events.recv() => match event {
                    Ok(TopicEvent::ResourcesChanged) => self.catalog(Refresh::Sync).await,
                    Ok(TopicEvent::SessionClosed { session_id }) => {
                        if !self.cache.forget(&session_id) { continue; }
                        Ok(self.current())
                    }
                    Ok(TopicEvent::Agent { session_id, context }) if matches!(context.data, Kind::Approve { .. }) || self.cache.idle(&session_id) => {
                        self.cache.observe(&self.topic, &session_id).await.map(|_| self.current())
                    }
                    Err(RecvError::Lagged(_)) => {
                        let synced = self.cache.resync(&self.topic).await.map(|_| self.current());
                        if notify(synced).await.is_err() { break; }
                        self.catalog(Refresh::Sync).await
                    }
                    Err(RecvError::Closed) => break,
                    _ => continue,
                },
                _ = ticks.tick(), if self.cache.idle_count() < self.cache.sessions().len() => {
                    match self.cache.refresh(&self.topic).await {
                        Ok(true) => Ok(self.current()),
                        Ok(false) => continue,
                        Err(error) => Err(error),
                    }
                }
            };
            if notify(next).await.is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    mod schema;

    use super::{Backend, Current, Reason, Request, Resource, SessionRow, Update};
    use agent::context::{Context, Kind, ModelId, TurnId};
    use agent::log::Log;
    use ai::{Content, Message, Role, Tools};
    use serde_json::{Value, json};
    use std::fs;
    use std::net::Ipv4Addr;
    use std::num::NonZeroUsize;
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc::{self, Receiver};
    use tokio::time::timeout;
    use topic::{SessionInfo, TopicHandle};
    use utils::dirs::AppDirs;

    #[tokio::test]
    async fn builtin_tools_describe_their_arguments_and_fields() {
        let tmp = TempDir::new().unwrap();
        let app = Backend::open(AppDirs::under(tmp.path()), tmp.path(), NonZeroUsize::MIN)
            .await
            .unwrap();
        let session = app.topic.open_session("tools").await.unwrap();
        let mut router = session.router().await.unwrap().as_ref().clone();
        router
            .model(ai::Model::new(
                "demo",
                "test",
                "chat",
                "Delegate a request",
                ai::AdapterType::OpenAICompletion,
                "https://example.invalid",
                "test",
            ))
            .unwrap();
        let routes = router.route_views();
        assert!(routes.iter().any(|route| route.id.is_model()));
        assert!(routes.iter().any(|route| !route.id.is_model()));
        let mut missing = Vec::new();
        for Tools::Function(tool) in router.tools() {
            assert!(
                tool.description.is_some_and(|s| !s.trim().is_empty()),
                "missing description for {}",
                tool.name
            );
            let parameters = tool.parameters.unwrap();
            assert!(parameters["properties"].get("params").is_some());
            schema::check(&tool.name, &parameters, false, &mut missing);
        }
        app.allocator.shutdown().await;
        assert!(
            missing.is_empty(),
            "missing descriptions:\n{}",
            missing.join("\n")
        );
    }

    #[tokio::test]
    async fn guide_pages_describe_their_schemas() {
        let tmp = TempDir::new().unwrap();
        let app = Backend::open(AppDirs::under(tmp.path()), tmp.path(), NonZeroUsize::MIN)
            .await
            .unwrap();
        let mut missing = Vec::new();
        let mut schemas = 0;
        for id in app.guides.index().keys() {
            let page = app.guides.read(id).unwrap();
            schemas += schema::check_page(id, &page.content, &mut missing);
        }
        app.allocator.shutdown().await;
        assert!(schemas > 0, "no schemas found in guide pages");
        assert!(
            missing.is_empty(),
            "missing descriptions:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn session_titles_use_the_first_root_input_and_exclude_merged_prompts() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("title.jsonl");
        let mut log = Log::open(&path);
        let row = || {
            SessionRow::from(SessionInfo {
                id: "title".to_owned(),
                open: false,
                modified_ms: 42,
                path: path.clone(),
            })
        };
        let root = TurnId::generate();
        let child = TurnId::generate();
        log.append(&Context::new(
            8,
            root.clone(),
            Kind::Spawn {
                parent: None,
                data: None,
            },
        ))
        .unwrap();
        log.append(&Context::new(
            8,
            root.clone(),
            Kind::message(Message::new(
                Role::System,
                vec![Content::new_text("x".repeat(100_000))],
            )),
        ))
        .unwrap();
        log.append(&Context::new(
            9,
            child.clone(),
            Kind::Spawn {
                parent: Some(8),
                data: None,
            },
        ))
        .unwrap();
        log.append(&Context::new(
            9,
            child,
            Kind::message(Message::new(Role::User, vec![Content::new_text("child")])),
        ))
        .unwrap();
        assert!(row().title.is_none());
        let mut input = Context::new(
            8,
            root.clone(),
            Kind::message(Message::new(
                Role::User,
                vec![
                    Content::new_image("image"),
                    Content::new_text("  "),
                    Content::new_text(format!("  \n  {}\nsecond line", "Ｗ".repeat(100))),
                ],
            )),
        );
        if let Kind::Message { prompts, .. } = &mut input.data {
            prompts.push(Content::new_text("updated prompt"));
        }
        log.append(&input).unwrap();
        log.append(&Context::new(
            8,
            TurnId::generate(),
            Kind::message(Message::new(Role::User, vec![Content::new_text("later")])),
        ))
        .unwrap();
        assert_eq!(row().title, Some("Ｗ".repeat(100)));
    }

    #[tokio::test]
    async fn reason_is_saved_without_sending_and_shared_only_within_the_workspace() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        let open = |root| Backend::open(dirs.clone(), root, NonZeroUsize::MIN);
        let mut backend = open(tmp.path()).await.unwrap();
        let meta = dirs.topic_meta(backend.topic.id());
        let saved = || serde_json::from_slice::<Value>(&fs::read(&meta).unwrap()).unwrap();
        assert_eq!(saved()["config"]["reason"], "medium");
        let config = [("temperature".into(), json!(0.2))].into_iter().collect();
        backend.topic.update_config(config).await.unwrap();
        for (request, level) in [
            (Request::NextReason, "high"),
            (Request::NextReason, "xhigh"),
            (Request::SetReason(Reason::default().next()), "high"),
        ] {
            let Update::Resources(catalog, _) = backend.request(request).await.unwrap() else {
                panic!("expected a topic snapshot")
            };
            assert_eq!(catalog.reason().label(), level);
            assert_eq!(
                saved()["config"],
                json!({"reason":level, "temperature":0.2})
            );
        }
        assert!(backend.topic.list_sessions().await.unwrap().is_empty());
        backend.allocator.shutdown().await;

        let mut reopened = open(tmp.path()).await.unwrap();
        assert_eq!(
            reopened.topic.snapshot().await.unwrap().config["reason"],
            "high"
        );
        fs::rename(&meta, meta.with_extension("backup")).unwrap();
        fs::create_dir(&meta).unwrap();
        assert!(reopened.request(Request::NextReason).await.is_err());
        assert!(
            reopened
                .request(Request::SetReason(Reason::default()))
                .await
                .is_err()
        );
        assert_eq!(
            reopened.topic.snapshot().await.unwrap().config["reason"],
            "high"
        );
        reopened.allocator.shutdown().await;

        let other = tmp.path().join("other");
        fs::create_dir(&other).unwrap();
        let separate = open(&other).await.unwrap();
        assert_eq!(
            separate.topic.snapshot().await.unwrap().config["reason"],
            "medium"
        );
        separate.allocator.shutdown().await;
    }

    #[tokio::test]
    async fn evicts_least_recently_used_agent_and_recovers_messages_in_the_same_workspace() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        let open = |root| Backend::open(dirs.clone(), root, NonZeroUsize::new(2).unwrap());
        let mut app = open(tmp.path()).await.unwrap();
        let topic_id = app.topic.id().to_owned();
        assert_eq!(topic_id.len(), 21);
        assert!(
            topic_id
                .chars()
                .all(|c| nanoid::alphabet::SAFE.contains(&c))
        );
        app.request(Request::New).await.unwrap();
        assert!(app.topic.list_sessions().await.unwrap().is_empty());
        let first = app.cache.id().to_owned();
        app.request(Request::Send("draft".into())).await.unwrap();
        app.request(Request::New).await.unwrap();
        let second = app.cache.id().to_owned();
        app.request(Request::Send("resume me".into()))
            .await
            .unwrap();
        let evicted = app.cache.sessions()[&second].handle.clone();
        app.request(Request::Resume(first.clone())).await.unwrap();
        app.request(Request::New).await.unwrap();
        app.request(Request::Send("third".into())).await.unwrap();
        assert_eq!(app.cache.sessions().len(), 2);
        assert!(evicted.is_stopped());
        assert!(app.cache.sessions().contains_key(&first));
        let Update::Switched(Ok(state)) =
            app.request(Request::Resume(second.clone())).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(
            state.view.root().unwrap().contexts().messages()[1]
                .clone()
                .to_text(),
            "resume me"
        );
        app.allocator.shutdown().await;
        let mut reopened = open(tmp.path()).await.unwrap();
        assert_eq!(reopened.topic.id(), topic_id);
        let Update::Sessions(_, Ok(list)) = reopened.request(Request::List(1)).await.unwrap()
        else {
            panic!()
        };
        assert!(
            list.iter()
                .any(|s| s.id == second && s.title.as_deref() == Some("resume me"))
        );
        reopened.allocator.shutdown().await;
        let other = tmp.path().join("other");
        fs::create_dir(&other).unwrap();
        let other = open(&other).await.unwrap();
        assert_ne!(other.topic.id(), topic_id);
        assert!(other.topic.list_sessions().await.unwrap().is_empty());
        other.allocator.shutdown().await;
    }
    async fn streaming_provider(dirs: &AppDirs, name: &str) -> TcpListener {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mod_dir = dirs.mod_root(name);
        fs::create_dir_all(mod_dir.join("models")).unwrap();
        fs::write(
            mod_dir.join("mod.json"),
            json!({"name":name,"version":"1","default_enabled":true}).to_string(),
        )
        .unwrap();
        fs::write(mod_dir.join("models").join("test.json"), json!({
            "provider":"test_host","adapter":"openai_completion","base_url":format!("http://{}",listener.local_addr().unwrap()),"api_key":"test",
            "models":[{"name":"chat"}]
        }).to_string()).unwrap();
        listener
    }

    async fn next_request(listener: &TcpListener) -> TcpStream {
        request_at_level(listener, "medium").await
    }

    async fn request_at_level(listener: &TcpListener, reason: &str) -> TcpStream {
        let (socket, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(socket);
        let mut length = None;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse().unwrap());
            }
        }
        let mut body = vec![0; length.unwrap()];
        reader.read_exact(&mut body).await.unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["stream"], true);
        assert_eq!(request["reason"], reason);
        assert!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == "tui_m__builtin_m_tui_m_help")
        );
        let mut socket = reader.into_inner();
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        socket
    }

    async fn chunk(stream: &mut TcpStream, delta: Value) {
        let data = json!({"id":"r","created":1,"model":"chat","object":"chat.completion.chunk","choices":[{"index":0,"delta":delta}]});
        stream
            .write_all(format!("data: {data}\n\n").as_bytes())
            .await
            .unwrap();
    }

    async fn until(rx: &mut Receiver<Update>, done: impl Fn(&Current) -> bool) -> Current {
        loop {
            match rx.recv().await.unwrap() {
                Update::Current(view) | Update::Switched(Ok(view)) | Update::Cancelled(view, _)
                    if done(&view) =>
                {
                    return view;
                }
                Update::Notice(message) => panic!("unexpected notice {message}"),
                _ => (),
            }
        }
    }

    #[tokio::test]
    async fn cancelling_a_submission_and_closing_the_ui_stop_the_right_sessions() {
        timeout(Duration::from_secs(10), async {
            let tmp = TempDir::new().unwrap();
            let dirs = AppDirs::under(tmp.path());
            let listener = streaming_provider(&dirs, "demo").await;
            let open = || Backend::open(dirs.clone(), tmp.path(), NonZeroUsize::MIN);
            let backend = open().await.unwrap();
            let (tx, requests) = mpsc::channel(16);
            let (updates, mut rx) = mpsc::channel(16);
            let worker = tokio::spawn(backend.run(requests, updates));
            let first = until(&mut rx, |_| true).await.id;
            tx.send(Request::Send("background".into())).await.unwrap();
            let _background = next_request(&listener).await;
            tx.send(Request::New).await.unwrap();
            let second = until(&mut rx, |s| s.id != first).await.id;
            tx.send(Request::Send("foreground".into())).await.unwrap();
            tx.send(Request::CancelTask).await.unwrap();
            let state = until(&mut rx, |s| {
                s.view.root().is_some_and(|n| n.phase().is_aborted())
            })
            .await;
            assert_eq!(state.id, second);
            assert_eq!(state.busy, std::slice::from_ref(&first));
            drop(tx);
            drop(rx);
            worker.await.unwrap();

            let mut backend = open().await.unwrap();
            for id in [first, second] {
                let Update::Switched(Ok(session)) =
                    backend.request(Request::Resume(id)).await.unwrap()
                else {
                    panic!("expected a session");
                };
                assert!(session.view.root().unwrap().phase().is_aborted());
                assert!(session.busy.is_empty());
            }
            backend.allocator.shutdown().await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn toggling_models_routes_the_next_turn_of_the_same_session() {
        timeout(Duration::from_secs(15), async {
            let tmp = TempDir::new().unwrap();
            let dirs = AppDirs::under(tmp.path());
            let one = streaming_provider(&dirs, "one").await;
            let two = streaming_provider(&dirs, "two").await;
            let backend = Backend::open(dirs, tmp.path(), NonZeroUsize::MIN)
                .await
                .unwrap();
            let (tx, requests) = mpsc::channel(16);
            let (updates, mut rx) = mpsc::channel(16);
            let worker = tokio::spawn(backend.run(requests, updates));
            let id = until(&mut rx, |_| true).await.id;
            let select = |source: &str, enabled| {
                Request::SetEnabled(
                    Resource::Model(ModelId {
                        source: source.into(),
                        name: "chat".into(),
                    }),
                    enabled,
                )
            };
            tx.send(select("two", false)).await.unwrap();
            for (source, selected, other, level) in
                [("one", &one, &two, "medium"), ("two", &two, &one, "xhigh")]
            {
                if source == "two" {
                    tx.send(select("one", false)).await.unwrap();
                    tx.send(select("two", true)).await.unwrap();
                    tx.send(Request::NextReason).await.unwrap();
                    tx.send(Request::NextReason).await.unwrap();
                }
                tx.send(Request::Send(format!("ask {source}")))
                    .await
                    .unwrap();
                let mut socket = tokio::select! {
                    socket = request_at_level(selected, level) => socket,
                    _ = other.accept() => panic!("request sent to an unchecked model"),
                };
                chunk(&mut socket, json!({"content":source})).await;
                socket.shutdown().await.unwrap();
                let state = until(&mut rx, |s| {
                    s.view.root().is_some_and(|node| {
                        node.phase().is_done()
                            && node
                                .latest_model_reply()
                                .and_then(Context::model)
                                .is_some_and(|id| id.source == source)
                    })
                })
                .await;
                assert_eq!(state.id, id);
                assert_eq!(
                    state
                        .view
                        .root()
                        .unwrap()
                        .contexts()
                        .last_message()
                        .and_then(Context::message_data)
                        .unwrap()
                        .clone()
                        .to_text(),
                    source
                );
            }
            drop(tx);
            worker.await.unwrap();
        })
        .await
        .unwrap();
    }

    async fn suspend(topic: &TopicHandle, listener: &TcpListener, id: &str) {
        let handle = topic.open_session(id).await.unwrap();
        let mut events = handle.subscribe();
        let input = Message::new(Role::User, vec![Content::new_text("delegate")]);
        handle.enqueue(None, input, None).await.unwrap();
        let mut socket = next_request(listener).await;
        let args = json!({"options":{"approval":true}, "params":[Content::new_text("task")]});
        chunk(
            &mut socket,
            json!({"tool_calls":[{"index":0,"id":"shared","type":"function","function":{
                "name":"agent_m_demo_m_model_m_chat","arguments":args.to_string()}}]}),
        )
        .await;
        socket.shutdown().await.unwrap();
        while !matches!(events.recv().await.unwrap().data, Kind::Approve { .. }) {}
    }

    #[tokio::test]
    async fn graceful_shutdown_denies_pending_approvals_before_closing_sessions() {
        timeout(Duration::from_secs(10), async {
            let tmp = TempDir::new().unwrap();
            let dirs = AppDirs::under(tmp.path());
            let listener = streaming_provider(&dirs, "demo").await;
            let backend = Backend::open(dirs.clone(), tmp.path(), NonZeroUsize::MIN)
                .await
                .unwrap();
            let path = dirs.session_file(backend.topic.id(), "review");
            suspend(&backend.topic, &listener, "review").await;
            let (tx, requests) = mpsc::channel(1);
            let (updates, mut rx) = mpsc::channel(1);
            let worker = tokio::spawn(backend.run(requests, updates));
            until(&mut rx, |s| !s.approvals.is_empty()).await;
            drop(rx);
            drop(tx);
            worker.await.unwrap();
            assert!(Log::iter(&path).any(|entry| entry.node == 2
                && entry.stop_reason() == Some(agent::context::StopReason::Denied)));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn approvals_for_sessions_opened_outside_the_ui_stay_isolated() {
        timeout(Duration::from_secs(10), async {
            let tmp = TempDir::new().unwrap();
            let dirs = AppDirs::under(tmp.path());
            let listener = streaming_provider(&dirs, "demo").await;
            let backend = Backend::open(dirs, tmp.path(), NonZeroUsize::MIN)
                .await
                .unwrap();
            let topic = backend.topic.clone();
            let foreground = backend.cache.id().to_owned();
            suspend(&topic, &listener, "first").await;
            let (tx, requests) = mpsc::channel(16);
            let (updates, mut rx) = mpsc::channel(16);
            let worker = tokio::spawn(backend.run(requests, updates));
            let state = until(&mut rx, |s| s.approvals.len() == 1).await;
            assert_eq!(state.approvals[0].model.as_ref().unwrap().source, "demo");
            let first = state.approvals[0].id.clone();
            assert_eq!(first.session, "first");
            assert_eq!(first.topic, topic.id());
            suspend(&topic, &listener, "second").await;
            let state = until(&mut rx, |s| s.approvals.len() == 2).await;
            let second = state
                .approvals
                .iter()
                .find(|p| p.id.session == "second")
                .unwrap()
                .id
                .clone();
            assert_eq!((second.node, &second.call_id), (first.node, &first.call_id));
            tx.send(Request::Decide {
                id: second,
                allow: false,
            })
            .await
            .unwrap();
            let state = until(&mut rx, |s| s.approvals.len() == 1).await;
            assert_eq!(state.approvals[0].id, first);
            assert_eq!(state.id, foreground);
            let mut continuation = next_request(&listener).await;
            chunk(&mut continuation, json!({"content":"denied"})).await;
            continuation.shutdown().await.unwrap();
            topic.close_session("first").await.unwrap();
            let state = until(&mut rx, |s| s.approvals.is_empty()).await;
            assert_eq!(state.id, foreground);
            tx.send(Request::Decide {
                id: first,
                allow: true,
            })
            .await
            .unwrap();
            drop(tx);
            worker.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn active_background_child_survives_switches_and_returns_to_the_idle_budget() {
        timeout(Duration::from_secs(15), async {
            let tmp = TempDir::new().unwrap();
            let dirs = AppDirs::under(tmp.path());
            let listener = streaming_provider(&dirs, "demo").await;
            let mut backend = Backend::open(dirs, tmp.path(), NonZeroUsize::MIN).await.unwrap();
            backend.request(Request::Send("parent".into())).await.unwrap();
            let id = backend.cache.id().to_owned();
            let first = backend.cache.sessions()[&id].handle.clone();
            let (tx, requests) = mpsc::channel(16);
            let (updates, mut rx) = mpsc::channel(16);
            let worker = tokio::spawn(backend.run(requests, updates));
            let mut root = next_request(&listener).await;
            tx.send(Request::New).await.unwrap();
            let new = until(&mut rx, |s| s.id != id).await;
            assert!(new.view.root().is_none());
            let args = json!({"options":{"mode":"background","approval":true},"params":[Content::new_text("child")]});
            chunk(&mut root, json!({"tool_calls":[{"index":0,"id":"nested","type":"function","function":{
                "name":"agent_m_demo_m_model_m_chat","arguments":args.to_string()}}]})).await;
            root.shutdown().await.unwrap();
            let mut continuation = next_request(&listener).await;
            chunk(&mut continuation, json!({"content":"parent done"})).await;
            continuation.shutdown().await.unwrap();
            let state = until(&mut rx, |s| !s.approvals.is_empty()).await;
            assert_eq!(state.busy, std::slice::from_ref(&id));
            assert_eq!(state.id, new.id);
            let target = state.approvals[0].id.clone();
            assert_eq!(target.session, id);
            assert_eq!(target.node, 2);
            assert_eq!(target.call_id, "nested");
            assert!(!first.is_stopped());
            tx.send(Request::Decide { id: target, allow: true }).await.unwrap();
            let approved = until(&mut rx, |s| s.approvals.is_empty()).await;
            assert_eq!(approved.id, new.id);
            tx.send(Request::Resume(id.clone())).await.unwrap();
            let mut child = next_request(&listener).await;
            chunk(&mut child, json!({"content":"First"})).await;
            chunk(&mut child, json!({"content":" part"})).await;
            let live = until(&mut rx, |s| s.view.live.get(&2).and_then(|stream| stream.blocks.get(&0))
                .is_some_and(|b| b.content == Content::new_text("First part"))).await;
            assert!(!live.view.live.contains_key(&1));
            assert_eq!(live.view.root().unwrap().contexts().last_message().and_then(Context::message_data).unwrap().clone().to_text(),"parent done");
            tx.send(Request::New).await.unwrap();
            let other = until(&mut rx, |s| s.id != id).await;
            tx.send(Request::Send("separate session".into())).await.unwrap();
            let mut separate = next_request(&listener).await;
            chunk(&mut separate, json!({"content":"separate"})).await;
            separate.shutdown().await.unwrap();
            until(&mut rx, |s| s.id == other.id && s.view.root().is_some_and(|root| root.phase().is_done())).await;
            assert!(!first.is_stopped());
            chunk(&mut child, json!({"content":" done"})).await;
            child.shutdown().await.unwrap();
            let mut final_round = next_request(&listener).await;
            chunk(&mut final_round, json!({"content":"done"})).await;
            final_round.shutdown().await.unwrap();
            let settled = until(&mut rx, |s| s.id == other.id && s.busy.is_empty()).await;
            assert!(!settled.view.busy());
            assert!(first.is_stopped());
            tx.send(Request::Resume(id.clone())).await.unwrap();
            let restored = until(&mut rx, |s| s.id == id).await;
            assert!(restored.view.live.is_empty());
            assert_eq!(restored.view.node(2).unwrap().contexts().last_message().and_then(Context::message_data).unwrap().clone().to_text(), "First part done");
            assert_eq!(restored.view.root().unwrap().contexts().last_message().and_then(Context::message_data).unwrap().clone().to_text(), "done");
            drop(tx);
            worker.await.unwrap();
        }).await.unwrap();
    }
}

#[cfg(test)]
mod session_recovery {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[tokio::test]
    async fn config_custom_reason_survives_restart() {
        let dir = TempDir::new().unwrap();
        let open = || Backend::open(AppDirs::under(dir.path()), dir.path(), NonZeroUsize::MIN);
        for value in [json!("custom"), json!(null), json!("none"), json!("low")] {
            let backend = open().await.unwrap();
            let patch = [
                ("reason".into(), value.clone()),
                ("other".into(), json!(17)),
            ]
            .into_iter()
            .collect();
            backend.topic.update_config(patch).await.unwrap();
            let expected = backend.topic.snapshot().await.unwrap().config;
            assert_eq!(expected["reason"], value);
            backend.allocator.shutdown().await;
            for _ in 0..2 {
                let reopened = open().await.unwrap();
                let config = reopened.topic.snapshot().await.unwrap().config;
                reopened.allocator.shutdown().await;
                assert_eq!(config, expected);
            }
        }
    }

    #[tokio::test]
    async fn resume_reflects_external_enqueue() {
        let dir = TempDir::new().unwrap();
        let mut backend = Backend::open(AppDirs::under(dir.path()), dir.path(), NonZeroUsize::MIN)
            .await
            .unwrap();
        backend
            .request(Request::Resume("old".into()))
            .await
            .unwrap();
        backend.request(Request::New).await.unwrap();
        let handle = backend.topic.open_session("old").await.unwrap();
        handle
            .enqueue(
                None,
                Message::new(Role::User, vec![Content::new_text("external")]),
                None,
            )
            .await
            .unwrap();
        let snapshot = handle.snapshot().await.unwrap();
        assert!(!snapshot.is_empty());
        let Update::Switched(Ok(current)) = backend
            .request(Request::Resume("old".into()))
            .await
            .unwrap()
        else {
            panic!()
        };
        backend.allocator.shutdown().await;
        assert_eq!(current.view.nodes.len(), snapshot.len());
    }
}

#[cfg(test)]
mod session_requests {
    use super::*;
    use crate::ui::{Action, App};
    use crossterm::event::{Event, KeyCode};
    use ratatui::{Terminal, backend::TestBackend};
    use std::fs;
    use tempfile::TempDir;

    #[tokio::test]
    async fn failed_resume_must_not_send_to_previous_session() {
        let dir = TempDir::new().unwrap();
        let dirs = AppDirs::under(dir.path());
        let mut backend = Backend::open(dirs.clone(), dir.path(), NonZeroUsize::MIN)
            .await
            .unwrap();
        let previous = backend.cache.id().to_owned();
        let path = dirs.session_file(backend.topic.id(), "selected");
        fs::write(&path, "").unwrap();
        let mut app = App::default();
        app.update(backend.current());
        app.event(Event::Paste("/resume".into()));
        let Action::Request(list) = app.event(Event::Key(KeyCode::Enter.into())) else {
            panic!()
        };
        app.update(backend.request(list).await.unwrap());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let Action::Request(resume) = app.event(Event::Key(KeyCode::Enter.into())) else {
            panic!("select the saved session")
        };
        assert_eq!(resume, Request::Resume("selected".into()));
        fs::rename(&path, path.with_extension("old")).unwrap();
        fs::create_dir(&path).unwrap();
        app.event(Event::Paste("for selected only".into()));
        let send = app.event(Event::Key(KeyCode::Enter.into()));
        let response = backend.request(resume).await.unwrap();
        assert!(matches!(response, Update::Switched(Err(_))));
        app.update(response);
        assert_eq!(send, Action::None);
        assert_eq!(backend.cache.id(), previous);
        if let Action::Request(request) = send {
            let _ = backend.request(request).await;
        }
        backend.allocator.shutdown().await;
        let log = dirs.session_file(backend.topic.id(), &previous);
        let contents = fs::read_to_string(log).unwrap_or_default();
        assert!(
            !contents.contains("for selected only"),
            "wrote queued text to previous session"
        );
    }
}

#[cfg(test)]
mod responsiveness {
    use super::*;
    use tempfile::TempDir;
    use tokio::{sync::mpsc, time::timeout};

    #[test]
    fn a_blocked_title_reader_does_not_delay_cancellation_or_lose_receipts() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let dir = TempDir::new().unwrap();
            let backend = Backend::open(AppDirs::under(dir.path()), dir.path(), NonZeroUsize::MIN)
                .await
                .unwrap();
            let (tx, requests) = mpsc::channel(1);
            let (updates, mut rx) = mpsc::channel(1);
            let worker = tokio::spawn(backend.run(requests, updates));
            assert!(matches!(rx.recv().await, Some(Update::Resources(..))));
            assert!(matches!(rx.recv().await, Some(Update::Current(_))));
            // Occupy the only blocking thread until the cancel receipt reaches the UI
            let (release, gate) = std::sync::mpsc::channel();
            let (started, wait) = tokio::sync::oneshot::channel();
            let blocker = spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = gate.recv();
            });
            wait.await.unwrap();
            timeout(Duration::from_secs(3), async {
                tx.send(Request::List(7)).await.unwrap();
                tokio::task::yield_now().await;
                tx.send(Request::CancelTask).await.unwrap();
                tx.send(Request::New).await.unwrap();
                tokio::task::yield_now().await;
                assert_eq!(rx.len(), 1);
                assert!(matches!(
                    rx.recv().await,
                    Some(Update::Cancelled(
                        _,
                        CancelReport {
                            status: CancelStatus::Idle,
                            ..
                        }
                    ))
                ));
                assert!(matches!(rx.recv().await, Some(Update::Switched(Ok(_)))));
                release.send(()).unwrap();
                assert!(matches!(rx.recv().await, Some(Update::Sessions(7, Ok(_)))));
            })
            .await
            .unwrap();
            blocker.await.unwrap();
            drop(tx);
            worker.await.unwrap();
        });
    }
}
