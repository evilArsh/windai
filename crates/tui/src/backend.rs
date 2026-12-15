mod cache;
mod resources;
mod session;

use agent::tree::NodeId;
use ai::{Content, Message, Role};
use cache::Cache;
use chrono::Local;
pub use resources::{Catalog, Resource};
pub use session::{Stream, View};
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::time::{MissedTickBehavior, interval};
use topic::{Allocator, Result, SessionInfo, TopicError, TopicHandle};
use utils::dirs::{AppDirs, canonical_directory};

#[derive(Debug, PartialEq)]
pub enum Request {
    New,
    Resume(String),
    List,
    Send(String),
    Reload,
    Toggle(Resource),
    Decide {
        node: NodeId,
        call_id: String,
        allow: bool,
    },
    CancelTask,
    Cancel(NodeId),
}

pub enum Update {
    Current(Current),
    Resources(Catalog, Option<Resource>),
    Sessions(Vec<SessionInfo>),
    Notice(String),
}

#[derive(Default)]
pub struct Current {
    pub id: String,
    pub view: View,
    pub busy: Vec<String>,
}

pub struct Backend {
    allocator: Allocator,
    topic: TopicHandle,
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
        let id = format!("workspace-{hash:x}");
        tracing::info!(mods = %dirs.mods_root().display(), workspace = %work.display(), "Opening workspace");
        let mut allocator = Allocator::open(dirs.clone(), Default::default())?;
        let topic = match allocator.open_topic(&id).await {
            Err(TopicError::Io { path, source })
                if source.kind() == ErrorKind::NotFound && path == dirs.topic_dir(&id) =>
            {
                allocator.create_topic(&id, &work).await?
            }
            other => other?,
        };
        if topic.snapshot().await?.work_directory != work {
            return Err(TopicError::TopicFile {
                path: dirs.topic_meta(&id),
                reason: "the topic belongs to another workspace".into(),
            });
        }
        let cache = Cache::new(limit, session_id());
        Ok(Self {
            allocator,
            topic,
            cache,
        })
    }

    fn current(&self) -> Update {
        let cache = &self.cache;
        Update::Current(Current {
            id: cache.current.clone(),
            view: cache
                .sessions
                .get(&cache.current)
                .map(|s| s.view.clone())
                .unwrap_or_default(),
            busy: cache
                .sessions
                .iter()
                .filter(|(_, session)| session.view.busy())
                .map(|(id, _)| id.clone())
                .collect(),
        })
    }

    async fn request(&mut self, request: Request) -> Result<Update> {
        match request {
            Request::New => {
                self.cache.current = session_id();
                tracing::debug!(session = %self.cache.current, "New session");
                return Ok(self.current());
            }
            Request::Resume(id) => {
                self.cache.resume(&self.topic, id).await?;
                tracing::debug!(session = %self.cache.current, "Resumed session");
                return Ok(self.current());
            }
            Request::List => return Ok(Update::Sessions(self.topic.list_sessions().await?)),
            Request::Reload => {
                tracing::info!("Reloading Mods");
                self.allocator.rescan().await?;
                return self.catalog(None).await;
            }
            Request::Toggle(item) => return Ok(self.toggle(item).await),
            Request::Send(text) => {
                tracing::trace!(session = %self.cache.current, "Enqueuing task");
                self.cache
                    .load(&self.topic, &self.cache.current.clone())
                    .await?;
                let message = Message::new(Role::User, vec![Content::new_text(text)]);
                self.cache
                    .current_mut()?
                    .handle
                    .enqueue(None, message)
                    .await?;
            }
            Request::Decide {
                node,
                call_id,
                allow,
            } => {
                let handle = &self.cache.current_mut()?.handle;
                if allow {
                    handle.approve(node, call_id).await?;
                } else {
                    handle.deny(node, call_id, "denied by user").await?;
                }
            }
            Request::CancelTask => {
                let Some(session) = self.cache.sessions.get(&self.cache.current) else {
                    return Ok(self.current());
                };
                for node in session
                    .view
                    .nodes
                    .iter()
                    .filter(|n| !n.phase().is_terminal())
                {
                    if node
                        .parent()
                        .and_then(|id| session.view.node(id))
                        .is_none_or(|parent| parent.phase().is_terminal())
                    {
                        session.handle.cancel(node.id()).await?;
                    }
                }
            }
            Request::Cancel(node) => self.cache.current_mut()?.handle.cancel(node).await?,
        }
        self.cache.sync(&self.topic).await?;
        Ok(self.current())
    }

    pub async fn run(mut self, mut requests: Receiver<Request>, updates: Sender<Update>) {
        self.serve(&mut requests, updates).await;
        self.allocator.shutdown().await;
    }

    async fn serve(&mut self, requests: &mut Receiver<Request>, updates: Sender<Update>) {
        let mut ticks = interval(Duration::from_millis(40));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let notify = |result: Result<Update>| {
            updates.send(result.unwrap_or_else(|e| {
                tracing::error!(error = %e, "Session operation failed");
                Update::Notice(e.to_string())
            }))
        };
        if notify(self.catalog(None).await).await.is_err()
            || notify(Ok(self.current())).await.is_err()
        {
            return;
        }
        loop {
            let next = tokio::select! {
                request = requests.recv() => match request {
                    Some(request) => self.request(request).await,
                    None => break,
                },
                _ = ticks.tick(), if self.cache.idle_count() < self.cache.sessions.len() => {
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
    use super::{Backend, Current, Request, Resource, Update};
    use agent::context::ModelId;
    use ai::Content;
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
    use utils::dirs::AppDirs;

    #[tokio::test]
    async fn evicts_least_recently_used_agent_and_recovers_messages_in_the_same_workspace() {
        let tmp = TempDir::new().unwrap();
        let dirs = AppDirs::under(tmp.path().join("data"));
        let open = |root| Backend::open(dirs.clone(), root, NonZeroUsize::new(2).unwrap());
        let mut app = open(tmp.path()).await.unwrap();
        app.request(Request::New).await.unwrap();
        assert!(app.topic.list_sessions().await.unwrap().is_empty());
        let first = app.cache.current.clone();
        app.request(Request::Send("draft".into())).await.unwrap();
        app.request(Request::New).await.unwrap();
        let second = app.cache.current.clone();
        app.request(Request::Send("resume me".into()))
            .await
            .unwrap();
        let evicted = app.cache.sessions[&second].handle.clone();
        app.request(Request::Resume(first.clone())).await.unwrap();
        app.request(Request::New).await.unwrap();
        app.request(Request::Send("third".into())).await.unwrap();
        assert_eq!(app.cache.sessions.len(), 2);
        assert!(evicted.is_stopped());
        assert!(app.cache.sessions.contains_key(&first));
        let Update::Current(state) = app.request(Request::Resume(second.clone())).await.unwrap()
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
        let Update::Sessions(list) = reopened.request(Request::List).await.unwrap() else {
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
        assert!(other.topic.list_sessions().await.unwrap().is_empty());
        other.allocator.shutdown().await;
    }
    async fn streaming_provider(dirs: &AppDirs, name: &str) -> TcpListener {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mod_dir = dirs.mod_root(name);
        fs::create_dir_all(mod_dir.join("models")).unwrap();
        fs::write(
            mod_dir.join("mod.json"),
            json!({"name":name,"version":1,"default_enabled":true}).to_string(),
        )
        .unwrap();
        fs::write(mod_dir.join("models").join("test.json"), json!({
            "adapter":"openai_completion","base_url":format!("http://{}",listener.local_addr().unwrap()),"api_key":"test",
            "models":[{"name":"chat","config":{"stream":true}}]
        }).to_string()).unwrap();
        listener
    }

    async fn next_request(listener: &TcpListener) -> TcpStream {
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
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["stream"],
            true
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
                Update::Current(view) if done(&view) => return view,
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
                let Update::Current(session) = backend.request(Request::Resume(id)).await.unwrap()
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
            let toggle = |source: &str| {
                Request::Toggle(Resource::Model(ModelId {
                    source: source.into(),
                    name: "chat".into(),
                }))
            };
            tx.send(toggle("two")).await.unwrap();
            for (source, selected, other) in [("one", &one, &two), ("two", &two, &one)] {
                if source == "two" {
                    tx.send(toggle("one")).await.unwrap();
                    tx.send(toggle("two")).await.unwrap();
                }
                tx.send(Request::Send(format!("ask {source}")))
                    .await
                    .unwrap();
                let mut socket = tokio::select! {
                    socket = next_request(selected) => socket,
                    _ = other.accept() => panic!("request sent to an unchecked model"),
                };
                chunk(&mut socket, json!({"content":source})).await;
                socket.shutdown().await.unwrap();
                let state = until(&mut rx, |s| {
                    s.view.root().is_some_and(|node| {
                        node.phase().is_done() && node.model().is_some_and(|id| id.source == source)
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
                        .last()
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

    #[tokio::test]
    async fn active_background_child_survives_switches_and_returns_to_the_idle_budget() {
        timeout(Duration::from_secs(15), async {
            let tmp = TempDir::new().unwrap();
            let dirs = AppDirs::under(tmp.path());
            let listener = streaming_provider(&dirs, "demo").await;
            let mut backend = Backend::open(dirs, tmp.path(), NonZeroUsize::MIN).await.unwrap();
            backend.request(Request::Send("parent".into())).await.unwrap();
            let id = backend.cache.current.clone();
            let first = backend.cache.sessions[&id].handle.clone();
            let (tx, requests) = mpsc::channel(16);
            let (updates, mut rx) = mpsc::channel(16);
            let worker = tokio::spawn(backend.run(requests, updates));
            let mut root = next_request(&listener).await;
            let args = json!({"options":{"mode":"background","approval":true},"params":[Content::new_text("child")]});
            chunk(&mut root, json!({"tool_calls":[{"index":0,"id":"nested","type":"function","function":{
                "name":"agent_m_demo_m_model_m_chat","arguments":args.to_string()}}]})).await;
            root.shutdown().await.unwrap();
            let mut continuation = next_request(&listener).await;
            chunk(&mut continuation, json!({"content":"parent done"})).await;
            continuation.shutdown().await.unwrap();
            let state = until(&mut rx, |s| s.view.root().is_some_and(|r| r.phase().is_done())
                && s.view.node(2).is_some_and(|n| n.phase().is_suspended())).await;
            assert_eq!(state.busy, std::slice::from_ref(&id));
            tx.send(Request::New).await.unwrap();
            let new = until(&mut rx, |s| s.id != id).await;
            assert_eq!(new.busy, std::slice::from_ref(&id));
            assert!(new.view.root().is_none());
            assert!(!first.is_stopped());
            tx.send(Request::Resume(id.clone())).await.unwrap();
            tx.send(Request::Decide {node:2, call_id:"nested".into(), allow:true}).await.unwrap();
            let mut child = next_request(&listener).await;
            chunk(&mut child, json!({"content":"第"})).await;
            chunk(&mut child, json!({"content":"一段"})).await;
            let live = until(&mut rx, |s| s.view.live.get(&2).and_then(|stream| stream.blocks.get(&0))
                .is_some_and(|b| b.content == Content::new_text("第一段"))).await;
            assert!(!live.view.live.contains_key(&1));
            assert_eq!(live.view.root().unwrap().contexts().last().unwrap().clone().to_text(),"parent done");
            tx.send(Request::New).await.unwrap();
            let other = until(&mut rx, |s| s.id != id).await;
            tx.send(Request::Send("separate session".into())).await.unwrap();
            let mut separate = next_request(&listener).await;
            chunk(&mut separate, json!({"content":"separate"})).await;
            separate.shutdown().await.unwrap();
            until(&mut rx, |s| s.id == other.id && s.view.root().is_some_and(|root| root.phase().is_done())).await;
            assert!(!first.is_stopped());
            chunk(&mut child, json!({"content":"结束"})).await;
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
            assert_eq!(restored.view.node(2).unwrap().contexts().last().unwrap().clone().to_text(), "第一段结束");
            assert_eq!(restored.view.root().unwrap().contexts().last().unwrap().clone().to_text(), "done");
            drop(tx);
            worker.await.unwrap();
        }).await.unwrap();
    }
}
