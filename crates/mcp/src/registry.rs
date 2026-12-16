use super::builtin;
use super::connector::{CallEvent, CallOutcome, Connection, Inflight, ToolDescriptor};
use super::error::{McpError, Result};
use super::runner::{self, LaunchPlan};
use crate::{BUILTIN_SOURCE, McpConfig, McpDefinition, McpOptions, ServerId};
use async_stream::stream;
use futures::stream::{BoxStream, StreamExt};
use rmcp::ServerHandler;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::mem;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct McpEvent {
    pub source: String,
    pub server: String,
    #[serde(flatten)]
    pub state: ServiceState,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServiceState {
    Starting,
    Ready { tools: Vec<String> },
    ToolsChanged { tools: Vec<String> },
    Failed { stage: &'static str },
    Stopping,
    Stopped,
    Removed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoundTool {
    pub source: String,
    pub server: String,
    pub tool: ToolDescriptor,
}

type ConfigFilter = dyn Fn(&ServerId, &McpConfig) -> bool + Send + Sync;

#[derive(Clone)]
pub struct RegistryHandle {
    inner: Arc<Registry>,
    filter: Option<Arc<ConfigFilter>>,
}

struct Registry {
    servers: RwLock<HashMap<ServerId, Slot>>,
    locks: Arc<StartupLocks>,
    options: McpOptions,
    closed: AtomicBool,
    events: broadcast::Sender<McpEvent>,
}

struct Slot {
    target: Option<Target>,
    current: Option<Published>,
    failure: Option<&'static str>,
    commands: mpsc::UnboundedSender<Command>,
    task: JoinHandle<()>,
}

#[derive(Clone, PartialEq)]
enum Target {
    Builtin,
    Mod(Arc<McpConfig>),
}

#[derive(Clone)]
struct Published {
    connection: Arc<Connection>,
    tools: Arc<[ToolDescriptor]>,
}

struct Running {
    published: Published,
    server_task: Option<JoinHandle<()>>,
}

impl Running {
    async fn close(self) {
        self.published.connection.close().await;
        if let Some(task) = self.server_task {
            task.abort();
            let _ = task.await;
        }
    }
}

type BuiltinStart = Pin<Box<dyn Future<Output = Result<(Arc<Connection>, JoinHandle<()>)>> + Send>>;
enum Command {
    Acquire(McpDefinition),
    Builtin(BuiltinStart, oneshot::Sender<Result<()>>),
    Release,
    Shutdown,
}

impl RegistryHandle {
    pub(crate) fn spawn(options: McpOptions) -> Self {
        Self {
            filter: None,
            inner: Arc::new(Registry {
                servers: RwLock::default(),
                locks: Arc::default(),
                options,
                events: broadcast::channel(256).0,
                closed: AtomicBool::new(false),
            }),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<McpEvent> {
        self.inner.events.subscribe()
    }

    pub fn filtered(
        &self,
        filter: impl Fn(&ServerId, &McpConfig) -> bool + Send + Sync + 'static,
    ) -> Self {
        let previous = self.filter.clone();
        Self {
            inner: self.inner.clone(),
            filter: Some(Arc::new(move |id, config| {
                previous.as_ref().is_none_or(|check| check(id, config)) && filter(id, config)
            })),
        }
    }

    pub fn matches(&self, id: &ServerId, config: &McpConfig) -> bool {
        matches!(self.read().get(id).and_then(|slot| slot.target.as_ref()),
            Some(Target::Mod(current)) if current.as_ref() == config)
    }

    pub fn acquire(&self, definition: McpDefinition) -> bool {
        if definition.source == BUILTIN_SOURCE {
            return false;
        }
        let id = ServerId::new(&definition.source, &definition.name);
        let target = Target::Mod(Arc::new(definition.config.clone()));
        self.schedule(id, target, Command::Acquire(definition))
            .unwrap_or(false)
    }

    pub async fn acquire_builtin<S: ServerHandler>(&self, server: S) -> Result<()> {
        let id = ServerId::new(BUILTIN_SOURCE, server.get_info().server_info.name);
        let options = self.inner.options.clone();
        let (tx, rx) = oneshot::channel();
        let start = Box::pin(async move { builtin::connect(server, &options).await });
        if self.schedule(id, Target::Builtin, Command::Builtin(start, tx))? {
            rx.await.map_err(|_| McpError::ShuttingDown)??;
        }
        Ok(())
    }

    fn schedule(&self, id: ServerId, target: Target, command: Command) -> Result<bool> {
        let mut slots = self.write();
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(McpError::ShuttingDown);
        }
        let slot = slots.entry(id.clone()).or_insert_with(|| {
            let (commands, rx) = mpsc::unbounded_channel();
            let worker = Worker {
                id,
                registry: Arc::downgrade(&self.inner),
                events: self.inner.events.clone(),
                options: self.inner.options.clone(),
                locks: self.inner.locks.clone(),
                commands: rx,
                running: None,
            };
            Slot {
                target: None,
                current: None,
                failure: None,
                commands,
                task: tokio::spawn(worker.run()),
            }
        });
        if slot.target.as_ref() == Some(&target) && slot.failure.is_none() {
            return Ok(false);
        }
        slot.current = None;
        slot.target = Some(target);
        slot.failure = None;
        slot.commands
            .send(command)
            .map_err(|_| McpError::ShuttingDown)?;
        Ok(true)
    }

    pub fn release(&self, source: &str, name: &str) {
        if source != BUILTIN_SOURCE
            && let Some(slot) = self.write().get_mut(&ServerId::new(source, name))
            && slot.target.take().is_some()
        {
            slot.current = None;
            let _ = slot.commands.send(Command::Release);
        }
    }

    fn visible(&self, id: &ServerId, target: &Target) -> bool {
        match target {
            Target::Builtin => true,
            Target::Mod(config) => self.filter.as_ref().is_none_or(|accept| accept(id, config)),
        }
    }

    pub fn services(&self) -> Vec<McpEvent> {
        let entries: Vec<_> = self
            .read()
            .iter()
            .filter_map(|(id, slot)| {
                Some((
                    id.clone(),
                    slot.target.clone()?,
                    slot.current.clone(),
                    slot.failure,
                ))
            })
            .collect();
        let mut events: Vec<_> = entries
            .into_iter()
            .filter_map(|(id, target, current, failure)| {
                if !self.visible(&id, &target) {
                    return None;
                }
                let state = if let Some(stage) = failure {
                    ServiceState::Failed { stage }
                } else if let Some(current) = current {
                    let mut tools: Vec<_> = current.tools.iter().map(|t| t.name.clone()).collect();
                    tools.sort();
                    if current.connection.ready() {
                        ServiceState::Ready { tools }
                    } else {
                        ServiceState::Stopped
                    }
                } else {
                    ServiceState::Starting
                };
                Some(McpEvent {
                    source: id.source.clone(),
                    server: id.name.clone(),
                    state,
                })
            })
            .collect();
        events.sort_by(|a, b| (&a.source, &a.server).cmp(&(&b.source, &b.server)));
        events
    }

    pub fn list_tools(&self) -> Vec<BoundTool> {
        let entries: Vec<_> = self
            .read()
            .iter()
            .filter_map(|(id, slot)| {
                Some((id.clone(), slot.target.clone()?, slot.current.clone()?))
            })
            .collect();
        let mut tools = Vec::new();
        for (id, target, current) in entries {
            if current.connection.ready() && self.visible(&id, &target) {
                tools.extend(current.tools.iter().cloned().map(|tool| BoundTool {
                    source: id.source.clone(),
                    server: id.name.clone(),
                    tool,
                }));
            }
        }
        tools.sort_by(|a, b| {
            (&a.source, &a.server, &a.tool.name).cmp(&(&b.source, &b.server, &b.tool.name))
        });
        tools
    }

    pub async fn call(
        &self,
        source: &str,
        server: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
        deadline: Instant,
    ) -> CallOutcome {
        let mut stream = self.call_stream(source, server, tool, arguments, cancel, deadline);
        while let Some(event) = stream.next().await {
            if let CallEvent::Finish(result) = event {
                return result;
            }
        }
        CallOutcome::Failed("MCP stream ended without a result".into())
    }

    pub fn call_stream<'a>(
        &'a self,
        source: &'a str,
        server: &'a str,
        tool: &'a str,
        arguments: Value,
        cancel: CancellationToken,
        deadline: Instant,
    ) -> BoxStream<'a, CallEvent> {
        Box::pin(stream! {
            match self.select_tool(source, server, tool) {
                Ok(permit) => {
                    let mut events = permit.stream(tool, arguments, cancel, deadline);
                    while let Some(event) = events.next().await {
                        yield event;
                    }
                }
                Err(message) => yield CallEvent::Finish(CallOutcome::Failed(message.into())),
            }
        })
    }

    fn select_tool(
        &self,
        source: &str,
        server: &str,
        tool: &str,
    ) -> std::result::Result<Inflight, &'static str> {
        let id = ServerId::new(source, server);
        let selected = {
            let slots = self.read();
            slots.get(&id).and_then(|slot| {
                let target = slot.target.as_ref()?;
                let current = slot.current.as_ref()?;
                if !current.connection.ready()
                    || !current.tools.iter().any(|entry| entry.name == tool)
                {
                    return None;
                }
                Some((target.clone(), current.connection.enter()))
            })
        };
        let Some((target, permit)) = selected else {
            return Err("MCP tool unavailable");
        };
        if !self.visible(&id, &target) {
            return Err("MCP service disabled");
        }
        Ok(permit)
    }

    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let slots = mem::take(&mut *self.write());
        for slot in slots.values() {
            let _ = slot.commands.send(Command::Shutdown);
        }
        for slot in slots.into_values() {
            let _ = slot.task.await;
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, HashMap<ServerId, Slot>> {
        self.inner.servers.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, HashMap<ServerId, Slot>> {
        self.inner
            .servers
            .write()
            .unwrap_or_else(|e| e.into_inner())
    }
}

struct Worker {
    id: ServerId,
    registry: Weak<Registry>,
    events: broadcast::Sender<McpEvent>,
    options: McpOptions,
    locks: Arc<StartupLocks>,
    commands: mpsc::UnboundedReceiver<Command>,
    running: Option<Running>,
}

impl Worker {
    fn emit(&self, state: ServiceState) {
        let _ = self.events.send(McpEvent {
            source: self.id.source.clone(),
            server: self.id.name.clone(),
            state,
        });
    }

    fn update(&self, change: impl FnOnce(&mut Slot)) -> bool {
        let Some(registry) = self.registry.upgrade() else {
            return false;
        };
        let mut slots = registry.servers.write().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = slots.get_mut(&self.id) else {
            return false;
        };
        if slot.target.is_none() || !self.commands.is_empty() {
            return false;
        }
        change(slot);
        true
    }

    fn publish(&self, changed: bool) {
        let Some(running) = &self.running else { return };
        if self.update(|slot| slot.current = Some(running.published.clone())) {
            let tools = running
                .published
                .tools
                .iter()
                .map(|t| t.name.clone())
                .collect();
            self.emit(if changed {
                ServiceState::ToolsChanged { tools }
            } else {
                ServiceState::Ready { tools }
            });
        }
    }

    async fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            self.emit(ServiceState::Stopping);
            running.close().await;
            self.emit(ServiceState::Stopped);
        }
    }

    async fn fail(&mut self, stage: &'static str) {
        if self.update(|slot| {
            slot.current = None;
            slot.failure = Some(stage);
        }) {
            self.emit(ServiceState::Failed { stage });
        }
        if let Some(running) = self.running.take() {
            running.close().await;
        }
    }

    async fn install(&mut self, started: Result<Running>) -> Result<()> {
        match started {
            Ok(running) => {
                self.running = Some(running);
                self.publish(false);
                Ok(())
            }
            Err(error) => {
                self.fail("start").await;
                Err(error)
            }
        }
    }

    async fn refresh_tools(&mut self) {
        let Some(running) = &mut self.running else {
            return;
        };
        match list(&running.published.connection, &self.options).await {
            Ok(tools) if running.published.tools.as_ref() != tools => {
                running.published.tools = tools.into();
                self.publish(true);
            }
            Ok(_) => (),
            Err(_) => self.fail("tools").await,
        }
    }

    async fn run(mut self) {
        loop {
            let command = if let Some(running) = &self.running {
                let connection = &running.published.connection;
                tokio::select! {
                    biased;
                    command = self.commands.recv() => command,
                    () = connection.disconnected.cancelled() => {
                        self.fail("disconnected").await;
                        continue;
                    }
                    () = connection.changed.notified() => {
                        self.refresh_tools().await;
                        continue;
                    }
                }
            } else {
                self.commands.recv().await
            };
            self.stop().await;
            match command {
                Some(Command::Acquire(definition)) => {
                    if !self.update(|_| {}) {
                        continue;
                    }
                    self.emit(ServiceState::Starting);
                    let started = start(&self.options, &self.locks, &definition).await;
                    let _ = self.install(started).await;
                }
                Some(Command::Builtin(start, reply)) => {
                    self.emit(ServiceState::Starting);
                    let started = match start.await {
                        Ok((connection, task)) => {
                            prepare(connection, Some(task), &self.options).await
                        }
                        Err(error) => Err(error),
                    };
                    let _ = reply.send(self.install(started).await);
                }
                Some(Command::Release) => {
                    self.emit(ServiceState::Removed);
                    let Some(registry) = self.registry.upgrade() else {
                        return;
                    };
                    let mut slots = registry.servers.write().unwrap_or_else(|e| e.into_inner());
                    if self.commands.is_empty()
                        && slots
                            .get(&self.id)
                            .is_some_and(|slot| slot.target.is_none())
                    {
                        slots.remove(&self.id);
                        return;
                    }
                }
                Some(Command::Shutdown) | None => {
                    self.emit(ServiceState::Removed);
                    return;
                }
            }
        }
    }
}

async fn list(connection: &Connection, options: &McpOptions) -> Result<Vec<ToolDescriptor>> {
    connection
        .list_tools(
            CancellationToken::new(),
            Instant::now() + options.connect_timeout,
        )
        .await
}

async fn prepare(
    connection: Arc<Connection>,
    server_task: Option<JoinHandle<()>>,
    options: &McpOptions,
) -> Result<Running> {
    match list(&connection, options).await {
        Ok(tools) => Ok(Running {
            published: Published {
                connection,
                tools: tools.into(),
            },
            server_task,
        }),
        Err(error) => {
            if let Some(task) = server_task {
                task.abort();
            }
            connection.close().await;
            Err(error)
        }
    }
}

async fn start(
    options: &McpOptions,
    locks: &StartupLocks,
    definition: &McpDefinition,
) -> Result<Running> {
    let connection = match &definition.config {
        McpConfig::Stdio {
            command, args, cwd, ..
        } => {
            let plan = runner::plan(command, args, cwd)?;
            let _guard = locks.acquire(&plan.startup_key).await;
            Connection::open(definition, &plan, options).await?
        }
        McpConfig::StreamableHttp { .. } => {
            let plan = LaunchPlan {
                program: PathBuf::new(),
                args: Vec::new(),
                cwd: PathBuf::new(),
                startup_key: definition.name.clone(),
            };
            Connection::open(definition, &plan, options).await?
        }
    };
    prepare(connection, None, options).await
}

#[derive(Default)]
struct StartupLocks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl StartupLocks {
    async fn acquire(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Arc::clone(
                locks
                    .entry(key.to_owned())
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        lock.lock_owned().await
    }
}
