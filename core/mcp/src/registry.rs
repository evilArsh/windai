use super::builtin;
use super::connector::{CallOutcome, Connection, ToolDescriptor};
use super::error::{McpError, Result};
use super::runner::{self, LaunchPlan};
use crate::{McpConfig, McpDefinition, McpOptions};
use rmcp::ServerHandler;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq)]
pub struct BoundTool {
    pub server: String,
    pub tool: ToolDescriptor,
}

#[derive(Clone)]
pub struct RegistryHandle {
    inner: Arc<Registry>,
}

impl RegistryHandle {
    pub(crate) fn spawn(options: McpOptions) -> Self {
        Self {
            inner: Arc::new(Registry {
                servers: RwLock::new(HashMap::new()),
                locks: Arc::new(StartupLocks::default()),
                options,
                closed: AtomicBool::new(false),
            }),
        }
    }

    /// 启动服务；同名同定义已在运行时直接复用
    pub fn acquire(&self, definition: McpDefinition) {
        let name = definition.name.clone();
        let _ = self.send_or_create(&name, ServerCommand::Acquire(definition));
    }

    pub fn release(&self, name: &str) {
        let _ = self.send_existing(name, ServerCommand::Release);
    }

    /// 接入内建服务，实例名取自 `get_info` 的服务名
    pub async fn acquire_builtin<S>(&self, server: S) -> Result<()>
    where
        S: ServerHandler,
    {
        let name = server.get_info().server_info.name;
        let (connection, server_task) = builtin::connect(server, &self.inner.options).await?;
        let cancel = CancellationToken::new();
        let deadline = Instant::now() + self.inner.options.connect_timeout;
        let tools = match connection.list_tools(cancel, deadline).await {
            Ok(tools) => tools,
            Err(error) => {
                server_task.abort();
                connection.close().await;
                return Err(error);
            }
        };
        let adopted = Adopted {
            connection,
            tools,
            server_task,
        };
        if let Some(ServerCommand::AdoptBuiltin(adopted)) =
            self.send_or_create(&name, ServerCommand::AdoptBuiltin(adopted))
        {
            adopted.server_task.abort();
            let _ = adopted.server_task.await;
            adopted.connection.close().await;
            return Err(McpError::ShuttingDown);
        }
        Ok(())
    }

    pub fn list_tools(&self) -> Vec<BoundTool> {
        let servers = self.read();
        let mut tools = Vec::new();
        for (name, slot) in servers.iter() {
            let snapshot = slot.snapshot.borrow();
            if snapshot.connection.is_none() {
                continue;
            }
            for tool in snapshot.tools.iter() {
                tools.push(BoundTool {
                    server: name.clone(),
                    tool: tool.clone(),
                });
            }
        }
        tools
    }

    /// 通过服务名调用工具；只有已发布连接的条目会被使用
    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
        deadline: Instant,
    ) -> CallOutcome {
        let connection = {
            let servers = self.read();
            let Some(slot) = servers.get(server) else {
                return CallOutcome::Failed(format!("the mcp server {server} is not running"));
            };
            let snapshot = slot.snapshot.borrow();
            snapshot.connection.as_ref().map(Arc::clone)
        };
        match connection {
            Some(connection) => connection.call(tool, arguments, cancel, deadline).await,
            None => CallOutcome::Failed(format!("the mcp server {server} is not running")),
        }
    }

    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let slots: Vec<Slot> = {
            let mut servers = self.write();
            std::mem::take(&mut *servers).into_values().collect()
        };
        for slot in &slots {
            let _ = slot.commands.send(ServerCommand::Shutdown);
        }
        for slot in slots {
            let _ = slot.task.await;
        }
    }

    fn send_or_create(&self, name: &str, command: ServerCommand) -> Option<ServerCommand> {
        let mut servers = self.write();
        if self.inner.closed.load(Ordering::SeqCst) {
            return Some(command);
        }
        let options = self.inner.options.clone();
        let locks = Arc::clone(&self.inner.locks);
        let slot = servers
            .entry(name.to_owned())
            .or_insert_with(|| spawn_slot(options, locks));
        match slot.commands.send(command) {
            Ok(()) => None,
            Err(error) => Some(error.0),
        }
    }

    fn send_existing(&self, name: &str, command: ServerCommand) -> Option<ServerCommand> {
        let servers = self.read();
        let slot = servers.get(name)?;
        match slot.commands.send(command) {
            Ok(()) => None,
            Err(error) => Some(error.0),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, HashMap<String, Slot>> {
        self.inner
            .servers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, HashMap<String, Slot>> {
        self.inner
            .servers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct Registry {
    servers: RwLock<HashMap<String, Slot>>,
    locks: Arc<StartupLocks>,
    options: McpOptions,
    closed: AtomicBool,
}

impl Drop for Registry {
    fn drop(&mut self) {
        let servers = self
            .servers
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for slot in servers.values() {
            slot.task.abort();
        }
    }
}

struct Slot {
    commands: mpsc::UnboundedSender<ServerCommand>,
    snapshot: watch::Receiver<Arc<Snapshot>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Snapshot {
    connection: Option<Arc<Connection>>,
    tools: Arc<[ToolDescriptor]>,
}

struct Running {
    /// `None` 表示内建服务
    definition: Option<McpDefinition>,
    connection: Arc<Connection>,
    tools: Arc<[ToolDescriptor]>,
    server_task: Option<JoinHandle<()>>,
}

impl Running {
    fn matches(&self, definition: &McpDefinition) -> bool {
        self.definition.as_ref() == Some(definition)
    }
}

enum ServerCommand {
    Acquire(McpDefinition),
    Release,
    AdoptBuiltin(Adopted),
    Shutdown,
}

struct Adopted {
    connection: Arc<Connection>,
    tools: Vec<ToolDescriptor>,
    server_task: JoinHandle<()>,
}

struct Started {
    connection: Arc<Connection>,
    tools: Vec<ToolDescriptor>,
}

fn spawn_slot(options: McpOptions, locks: Arc<StartupLocks>) -> Slot {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (state, snapshot) = watch::channel(Arc::new(Snapshot::default()));
    let task = tokio::spawn(serve(command_rx, options, locks, state));
    Slot {
        commands,
        snapshot,
        task,
    }
}

async fn serve(
    mut commands: mpsc::UnboundedReceiver<ServerCommand>,
    options: McpOptions,
    locks: Arc<StartupLocks>,
    state: watch::Sender<Arc<Snapshot>>,
) {
    let mut running: Option<Running> = None;
    while let Some(command) = commands.recv().await {
        match command {
            ServerCommand::Acquire(definition) => {
                if running
                    .as_ref()
                    .is_some_and(|current| current.matches(&definition))
                {
                    continue;
                }
                publish(&state, None);
                close(running.take()).await;
                let name = definition.name.clone();
                match start(&options, &locks, &definition).await {
                    Ok(started) => {
                        running = Some(Running {
                            definition: Some(definition),
                            connection: started.connection,
                            tools: Arc::from(started.tools),
                            server_task: None,
                        });
                        publish(&state, running.as_ref());
                    }
                    Err(error) => log::warn!("cannot start the mcp server {name}: {error}"),
                }
            }
            ServerCommand::Release => {
                if running.is_some() {
                    publish(&state, None);
                    close(running.take()).await;
                }
            }
            ServerCommand::AdoptBuiltin(adopted) => {
                if running
                    .as_ref()
                    .is_some_and(|current| current.definition.is_none())
                {
                    close_adopted(adopted).await;
                    continue;
                }
                publish(&state, None);
                close(running.take()).await;
                running = Some(Running {
                    definition: None,
                    connection: adopted.connection,
                    tools: Arc::from(adopted.tools),
                    server_task: Some(adopted.server_task),
                });
                publish(&state, running.as_ref());
            }
            ServerCommand::Shutdown => {
                publish(&state, None);
                close(running.take()).await;
                break;
            }
        }
    }
}

fn publish(state: &watch::Sender<Arc<Snapshot>>, running: Option<&Running>) {
    let snapshot = match running {
        Some(running) => Snapshot {
            connection: Some(Arc::clone(&running.connection)),
            tools: Arc::clone(&running.tools),
        },
        None => Snapshot::default(),
    };
    state.send_replace(Arc::new(snapshot));
}

async fn close(running: Option<Running>) {
    let Some(running) = running else {
        return;
    };
    if let Some(server_task) = running.server_task {
        server_task.abort();
        let _ = server_task.await;
    }
    running.connection.close().await;
}

async fn close_adopted(adopted: Adopted) {
    adopted.server_task.abort();
    let _ = adopted.server_task.await;
    adopted.connection.close().await;
}

async fn start(
    options: &McpOptions,
    locks: &StartupLocks,
    definition: &McpDefinition,
) -> Result<Started> {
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
    let cancel = CancellationToken::new();
    let deadline = Instant::now() + options.connect_timeout;
    match connection.list_tools(cancel, deadline).await {
        Ok(tools) => Ok(Started { connection, tools }),
        Err(error) => {
            connection.close().await;
            Err(error)
        }
    }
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
