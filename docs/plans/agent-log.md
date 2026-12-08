# agent: 日志、恢复与投影

本设计以 `crates/agent` 回到提交 `e54a027` 的状态为基线。旧的 `TreeEvent` 事件流、`Effect::Publish`、`task_pending` 不再存在，取而代之的是单一形状的 `Context` 日志，以及按日志恢复的终态树。

## 目标

1. agent 只产生一种东西：`Context`。状态机的每个输出都是一条 `Context`，不再有第二套事件类型。
2. `Context` 分两类：**持久化**（写入会话 jsonl）与**运行期**（只推给订阅者）。两类都进同一条推送流，界面按同一流折叠即可得到状态。
3. reducer 内同步写日志：写成功与否在同一处决定后续行为。
4. 恢复 = 读 jsonl、折叠成节点、补齐缺失的工具结果、按上下文定终态。恢复后的树是封闭的（全部终态、无在途任务），不续跑。
5. `Node.contexts` 是内存中的完整事实，日志是它的持久化子集；写失败不改变内存。

## 概念

**Context（日志条目）**：`{ node, at, kind }`。`node` 是所属节点，`at` 是毫秒时间戳，`kind` 是发生的事。所有 kind 共用这一层形状，序列化为平铺 JSON。

**持久化判定**：`Context::persist()` 为真的 kind 写入 jsonl 并进入 `Node.contexts`；为假的不写、不进 `contexts`，只推给订阅者。判定属于类型本身，不依赖调用点。

| kind | 含义 | 持久化 |
| --- | --- | --- |
| `Spawn` | 节点首次运行，携带 `parent` / `detached` / `tool` / `call_id` / `call_params` | 是 |
| `Fork` | 子节点继承父节点上下文到指定条目（`from` / `upto` 为条目 id） | 是 |
| `Message` | 一条消息（user / assistant / tool），带 `stop_reason` | 是 |
| `Prompt` | 追加的提示词，渲染时并入其后的用户消息 | 是 |
| `Approve` | 待批准的调用（`call_id` / `tool` / `args`） | 否 |
| `Select` | 选定服务该节点的模型 | 否 |
| `Phase` | 阶段迁移 | 否 |
| `Delta` | 流式增量 | 否 |
| `Fault` | 写日志失败等故障记录，供界面提示 | 否 |

**Node 的确定字段**：`id`、`parent`，以及 `spawn: Option<Spawn>`。计划步骤与节点的调用是同一个类型，且两类的差异由变体表达：

```rust
pub enum Spawn {
    ModelRun(ModelRun),
    ToolCall(ToolCall),
}

pub struct ModelRun {
    pub tool: String,
    /// 模型调用能力可能以 tool_call 的方式承载, 根节点为 None
    pub call_id: Option<String>,
    pub input: Vec<Content>,
    pub fork: bool,
    pub detached: bool,
}

pub struct ToolCall {
    pub tool: String,
    pub call_id: String,
    pub call_params: Option<Value>,
    pub fork: bool,
    pub detached: bool,
    pub suspended: bool,
}
```

变体就是身份：`ToolCall` 必有 `call_id`，只有它需要批准；消费载荷后变体仍在，因此不需要额外的类型标记。首轮输入各取所需——`ModelRun.input` 被 `mem::take` 成空 vec（创建时内容必非空，空只表示已消费），`ToolCall.call_params` 被 `take` 成 `None`；前者物化成 user 消息，后者交给工具任务。`fork` 决定创建时是否继承父节点的上下文前缀，`detached` 决定它是后台节点。

根节点在选型前没有 `spawn`（`None`），`Spawn` 日志的 `data` 因此可空；`handler` 见到 `None` 才挑选模型，选定后创建 `ModelRun` 并写入 `tool`。其余字段（`job`、`pending`、`phase`、`logged`）是运行期状态：恢复后 `job` / `pending` 为空、`logged` 为 `Some(true)`，`phase` 由上下文推出终态。`children` 由 `parent` 重建。

```rust
pub struct Plan {
    pub steps: Vec<Step>,
}

pub enum Step {
    Spawn(Spawn),
    Deny { call_id: String, reason: String },
}
```

**可恢复标记**：节点在内存中带一个 `logged: Option<bool>`。`None` 表示自己的 `Spawn` 尚未写入（节点由计划创建但还没开始运行），`Some(true)` 表示已写入，`Some(false)` 表示写入失败、该节点此后只存在于内存。`Spawn` 在节点的首次 `start_round` 时写入，因此已创建但从未运行的节点不会在日志里留下空壳。

除了自身的标记，写日志前还要检查祖先链：`Tree::restorable(node)` 沿 `parent` 向上，只要有一个节点是 `Some(false)` 就整体不可恢复。这样父节点的 `Spawn` 写失败后，已经创建的子节点也不会写出引用未知父节点的日志。

## Context 形状

```rust
pub struct Context {
    pub node: NodeId,
    /// 日志条目的唯一标识
    pub id: String,
    pub at: i64,
    #[serde(flatten)]
    pub data: Kind,
}

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    Spawn {
        parent: Option<NodeId>,
        data: Option<Spawn>,
    },
    Fork { from: NodeId, upto: usize },
    Message {
        data: Message,
        #[serde(default, skip_serializing_if = "StopReason::is_end")]
        stop_reason: StopReason,
    },
    Prompt { data: Message },
    Select { tool: String },
    Phase { to: Phase },
    Delta { delta: Vec<BlockDelta> },
    Fault { error: String },
}

#[serde(rename_all = "snake_case")]
pub enum StopReason {
    #[default]
    End,
    Error,
    Aborted,
}
```

`stop_reason` 对所有消息生效，包括工具结果：正常结束为 `End`，合成或中断的消息为 `Error` / `Aborted`。`End` 不落盘，保持旧日志可读。

## log 模块

`crates/agent/src/log/` 分两个文件：

- `log.rs`：会话文件。
  - `Log::open(path) -> Log`：建父目录并以追加方式打开。打不开时退化为内存模式（没有写入端），后续 `append` 一律返回失败，节点按写失败处理。
  - `Log::memory()`：不写任何地方；`Log::with_writer(writer)`：交给调用方指定的写入端（测试注入写失败即用此入口）。
  - `Log::append(&Context) -> crate::Result<()>`：`serde_json` 序列化后一次 `write_all`（含换行），不缓冲、不 `fsync`。同步调用，由 reducer 在事件循环内直接执行。
  - `Log::read(path) -> Vec<Context>`：逐行解析；遇到无法解析的行即停止（崩溃可能留下半行），并记一条 warn。
- `log/fold.rs`：把 `Vec<Context>` 折叠成节点，并封闭成终态。
  - 逐条处理：`Spawn` 建节点并挂到父节点；`Fork` 在父节点的上下文里找到 `upto` 指向的条目（含），把到它为止的内容作为子节点的初始上下文——找不到该 id 时放弃这段前缀，只保留子节点自己的消息；`Message` / `Prompt` 追加到所属节点。其余 kind 跳过。
  - 未知父节点的 `Spawn` 丢弃并记 warn（父节点不可恢复时子节点本来也不会写入）。
  - **补工具结果**：对每个节点，收集上下文中的 `ToolCallReq`，找出没有对应 `ToolCallRes` 的调用，在末尾追加一条 `stop_reason: Aborted` 的 tool 消息，内容为中断说明。补写只发生在内存，不写回文件。
  - **定终态**：按最后一条持久化消息决定 `phase`——assistant / tool 且 `stop_reason: End` 为 `Done`；`Error` 为 `Failed`；`Aborted` 为 `Aborted`；最后是 user、prompt 或没有消息为 `Aborted`。为了让"末尾是 user 即未完成"成立，节点自己的输出在写入上下文时统一记为 assistant：适配器可能以 user 角色返回结果（如 OCR），这只影响展示，交付给父节点的仍是按调用构造的工具结果。清空 `job` 与 `pending`。
  - 折叠后所有节点终态，`Tree::is_quiescent()` 为真，即"封闭"。

## reducer

reducer 的每次写入走同一个入口：

```rust
fn emit(&mut self, context: Context) -> bool
```

执行顺序：

1. 推送给订阅者（`broadcast::Sender<Context>`）。推送失败（无订阅者或订阅者落后）不影响后续。
2. `context.persist()` 为假则返回成功。
3. 目标节点 `logged` 不为 `Some(true)` 则跳过写入（内存模式），返回成功。
4. 追加到 jsonl。成功返回成功；失败则交给写失败处置，返回失败。

调用方在产生持久化日志之前先把它推入 `Node.contexts`，因此无论写入是否成功，`contexts` 都是完整的。返回值只用于决定是否继续本轮。

### 写入时机

- `Spawn`：节点首次 `start_round` 时写入（`Kind::Spawn { parent, data: Option<Spawn> }`，根节点选型前为 `null`，模型节点的内容不入日志、改由消息承载），随后写入 `Fork`（若继承前缀），再写入本轮输入。
- 首轮输入：`logged` 为 `None` 即首轮。输入在首轮被取走：`ModelRun.input` 物化成一条 user 消息并落库，`ToolCall.call_params` 经 `Effect::Launch { params }` 交给工具任务。节点此后只剩变体，不再持有载荷。
- `Message`：入队后进入 `pending`，在 `start_round` 转入 `contexts` 时写入——首轮输入与排队中的用户消息合并成一条（提示词保持独立，写在它前面），因此每一轮只产生一条 user 消息。`Awaiting` 的节点收齐结果后续跑时**不取** `pending`，直接带着投影运行；排队消息留到续跑结束后的下一轮。模型输出、工具结果、交付给父节点的结果在产生时写入。
- `Prompt`：追加时立即写入。
- `Phase` / `Delta` / `Select` / `Fault`：只推送。

`pending` 中的消息尚未落库，进程崩溃即丢失（设计上不考虑保留）。这保证"节点首次运行才写日志"：节点在真正开始一轮之前，日志里没有它。

**调用节点只运行一次**：`Input::Args` 的节点执行一次工具调用后不再接受新输入，向其 `enqueue` 会被忽略并记一条 warn。否则同一个 `call_id` 会再次执行，父节点收到重复的工具结果。模型节点可以多轮运行，后续轮次由 `pending` 与等待中的工具结果驱动。

### 写失败处置

| 失败对象 | 处置 | 节点状态 |
| --- | --- | --- |
| `Spawn` | 标记 `logged = Some(false)`，继续运行，本轮及以后全部只在内存 | 正常运行，不可恢复 |
| `Fork` | 标记子节点 `logged = Some(false)`，继续运行 | 同上 |
| `Prompt` | 记 warn 与 `Fault`，继续运行 | 不变 |
| user 消息 | 不启动本轮；合成一条 `stop_reason: Error` 的 assistant 并**尝试写入**；写入再失败则只留内存 | `Failed` |
| 含工具请求的 assistant 消息 | 不继续运行；在内存合成各工具的 tool 结果（`Aborted`）；推送 `Fault` | `Failed` |
| 普通 assistant 消息 | 本轮已结束；在内存合成一条内容为报错信息的 assistant（不写日志） | `Failed` |
| tool 结果消息 | 记 warn 与 `Fault`；工具副作用已经发生，不回滚，本轮继续，该节点转内存模式 | 继续运行 |

`Fault` 是运行期日志：推给界面说明"日志写失败"，不进 `contexts`、不落库。

合成 assistant 时写入失败不再触发新的处置（避免递归），只保留在内存。

## 投影

模型请求的上下文由 `Contexts::render()` 计算，规则只有一条：`Prompt` 并入其后的第一条用户消息之前，其后再无用户消息的 `Prompt` 不渲染。其余消息按上下文顺序原样进入请求。

`contexts` 是内存里的完整事实：工具请求与结果由 reducer 保证成对（正常轮次受 `ready` 约束，中止与写失败路径会合成结果），恢复时 `fold` 也会补齐缺失的工具结果。所以投影不做过滤、也不做补写——`stop_reason` 只用于恢复后推导节点的终态。

投影是纯函数，不修改节点。

## 接口

```rust
pub struct AgentOptions {
    pub cancel: CancellationToken,
    pub router: Router,
    /// 会话 jsonl 路径
    pub session: PathBuf,
}

impl Agent {
    pub fn start(options: AgentOptions) -> AgentHandle;
}

impl AgentHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<Context>;
    pub async fn enqueue(&self, node: Option<NodeId>, input: Message) -> Result<()>;
    pub async fn append_prompt(&self, node: Option<NodeId>, prompt: Message) -> Result<()>;
    pub async fn approve(&self, node: NodeId, call_id: impl Into<String>) -> Result<()>;
    pub async fn deny(&self, node: NodeId, call_id: impl Into<String>, reason: impl Into<String>) -> Result<()>;
    pub async fn cancel(&self, node: NodeId) -> Result<()>;
    pub fn shutdown(&self);
    pub fn is_stopped(&self) -> bool;
}
```

一个 `Agent` 对应一个会话文件。`Agent::new` 打开文件、读取已有日志、折叠成树，再启动事件循环；上层不需要分两步调用。`Tree::open(path, events)` 与 `Tree::with_log(log, events)` 作为测试可用的构造入口保留。

`AgentHandle::restore(Vec<Node>)` 删除：恢复的唯一来源是会话文件，运行时替换整棵树会与日志游标冲突。`Event::Recovered` 随之删除。

## 删除清单

- `TreeEvent`、`AgentHandle::subscribe` 的旧签名、`Effect::Publish`、`handler::publish` / `notify`。
- `Node::task_pending`、`push_task_pending`、`replace_task_pending`、`archive_task_pending`，以及句柄上与之配套的 `Completed.input`。
- `Node::result`、`Node::delivered`、`take_result`、`collect_results`、`set_delivered`：交付改为在子节点终止时直接把结果写入父节点 `contexts` 并落库。
- `Event::Recovered`、`Command::Restore`、`Agent::handle_command`。
- `Router::build` 的 `task_pending` 参数，改为只接收 `Arc<Contexts>`。

## 测试

`crates/agent/tests/log.rs` 覆盖下列场景；`tests/llm_flow.rs` 用一次真实请求验证审批、交付、多轮与重启恢复。

1. `round_trip`：一轮完整交互写出的 jsonl，重新 `Tree::open` 后节点、阶段、上下文与内存树一致，且树静止。
2. `restore_backfills_tool_results`：只有工具请求、没有结果的日志，恢复后得到一条 `Aborted` 的合成结果。
3. `restore_terminal_phases`：`Done` / `Failed` / `Aborted` 三种结尾分别得到对应阶段。
4. `restore_unknown_parent`：父节点缺失的 `Spawn` 被丢弃。
5. `spawn_written_on_first_round`：计划创建但未运行的挂起子节点不在日志里。
6. `spawn_write_failure_stays_in_memory`：`Spawn` 写失败后节点继续运行，后续日志全部跳过。
7. `user_write_failure_aborts_the_round`：本轮不启动，合成 assistant 只留内存，推送 `Fault`。
8. `user_write_failure_writes_the_synthetic_answer`：合成 assistant 本身能写入时落库。
9. `pending_messages_stay_in_memory_on_failure`：多次入队时，写失败之后的消息仍留在内存。
10. `tool_request_write_failure_stops_dispatch`：不派发子任务、内存合成 tool 结果、推送 `Fault`。
11. `answer_write_failure_keeps_the_error_in_memory`：日志里只有 user，内存里有输出与报错 assistant。
12. `runtime_logs_reach_subscribers_only`：`Phase` / `Delta` 出现在订阅流里，文件只含持久化日志。
13. `projection_keeps_every_message`：投影按上下文顺序保留全部消息，`stop_reason` 不影响投影、也不补写结果。
14. `user_role_output_completes`：适配器以 user 角色返回结果时，节点仍以 `Done` 结束。
15. `abort_persists_tool_results`：中止时合成的 tool 结果写入日志。
16. `delivery_writes_the_parent`：子节点结果出现在父节点 `contexts` 与日志中。
17. `detached_child_delivers_a_message`：后台节点以 user 消息交付，`detached` 在恢复后仍然成立。
18. `spawn_carries_the_node_input`：工具节点的 `Spawn` 带 `call_params`，模型节点的内容以 user 消息落库。
19. `enqueue_to_a_call_node_is_ignored`：向已完成的调用节点入队不会重跑工具，父节点仍只有一条结果。
20. `handler_round_trip`：通过 `AgentHandle` 跑一轮，关闭后重新打开会话，得到封闭树。

## 已定决策

- 工具结果写失败：继续运行，该节点转内存模式。工具副作用无法回滚，父节点仍可拿到结果并落库，恢复时由补工具结果兜底。
- `pending` 中的消息在轮次开始时落库，因此进程崩溃会丢失。这同时保证了"节点首次运行才写日志"。
- `Fork` 落库、`Select` 不落库。前者保证恢复后子节点的历史前缀完整，后者只属于运行期。
- 会话文件路径经 `AgentOptions.session` 进入 agent，构造即恢复，不提供运行期替换整棵树的接口。
- 首轮输入统一挂在 `Node.call` 上，不再在创建时按类型拆成"写 `call_params`"与"塞 `pending`"；向调用节点入队被忽略。
