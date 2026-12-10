# agent crate：会话执行与恢复

`agent` 在 Tokio 中运行多轮模型会话。调用方提交一条用户任务，模型可以直接回答，也可以调用外部工具或另一个模型，取得结果后继续回答。一次会话对应一棵 `Tree`：根节点承载主对话，调用计划中的每个 `Step::Spawn` 创建一个子节点（`Node`）。需要审批的工具先创建节点，获准后才执行。模型节点可经历多轮，每次派发的模型请求或工具调用称为**作业**（job），由 `JobId` 标识。

## 架构与数据流

```mermaid
flowchart LR
    client["调用方 / 界面"] -->|AgentHandle 命令| queue["Event 通道"]
    queue --> loopAgent["Agent 事件循环"]
    loopAgent -->|reduce| tree["Tree / Node"]
    tree -->|Context 广播| client
    tree -->|Effect| loopAgent
    loopAgent -->|Record| logFile["Log / 会话 JSONL"]
    loopAgent -->|Select 或构造作业| router["Router"]
    loopAgent -->|派发或取消| jobs["JobDispatcher"]
    jobs --> model["ModelJob / ai 适配器"]
    jobs --> tool["ToolCallJob / ToolHost"]
    model -->|增量、完成、失败| queue
    tool -->|完成、失败| queue
```

`Event` 是交给状态机的输入，例如排队、批准调用或作业完成。`Tree::reduce` 串行更新节点并广播 `Context`（供外部观察的条目），返回 `Effect`（由事件循环执行的指令）。四种指令分别负责选型 `Select`、启动 `Launch`、停止 `Stop` 和写入 `Record`。选型结果与作业构造错误在当前循环内回到 `Tree::reduce`，新产生的指令排到 FIFO 队尾；已经派发的异步作业通过事件通道返回。这样，多项调用可以并发执行，节点状态仍有确定的修改顺序。[事件与指令](../crates/agent/src/tree/event.rs) · [事件循环](../crates/agent/src/handler.rs) · [状态机](../crates/agent/src/tree/reduce.rs)

## 接入一个会话

以 `Router::model(ModelTool)` 注册可用模型，以 `Router::tool_host(Arc<dyn ToolHost>)` 注册外部工具。`AgentOptions` 携带路由器、会话文件路径 `session` 和关闭令牌 `cancel`。`Agent::new` 同步读取历史、恢复树并打开追加写入端，返回执行器及可克隆的 `AgentHandle`；`Agent::start` 还会在当前 Tokio 运行时派发事件循环。下面的接入方式允许调用方先订阅，再开始执行，并在关闭时等待事件循环收尾。

```rust
use agent::context::Context;
use agent::handler::{Agent, AgentHandle, AgentOptions};
use tokio::{sync::broadcast, task::JoinHandle};

fn open_session(options: AgentOptions) -> (AgentHandle, broadcast::Receiver<Context>, JoinHandle<()>) {
    let (agent, handle) = Agent::new(options);
    let events = handle.subscribe();
    let runner = tokio::spawn(agent.run());
    (handle, events, runner)
}
```

| 调用方操作 | 接口和可观察行为 |
| --- | --- |
| 提交任务 | `enqueue(None, input).await` 发往根节点；`input` 必须是内容数组非空的 `Role::User` 消息，且不含 `ToolCallReq`。`enqueue` 和 `append_prompt` 指定不存在的节点 ID 时也回退到根，必要时创建根。工具节点忽略这两种输入。 |
| 添加提示词 | `append_prompt(node, prompt).await` 接受 System 或 User，先排队，在下个用户任务开始时处理。仅添加提示词不会启动模型。 |
| 接收结果 | `subscribe()` 接收订阅后的 `Context`。按 `context.node` 跟踪节点，`Message` 给出完整内容，`Phase` 给出阶段。根节点 `Done` 时，后台子节点可能仍在运行。重新打开会话时可从 `Log::read` 读取已有记录。 |
| 处理审批 | 收到 `Kind::Approve { call_id, tool, args }` 后，使用该条目的节点 ID 和 `call_id` 调用 `approve` 或 `deny`。节点须处于 `Suspended` 且调用 ID 匹配。 |
| 停止 | `cancel(node)` 中止指定的非终态节点及其子树。`shutdown()` 触发会话取消令牌，覆盖仍在运行的后台节点。`is_stopped()` 反映令牌状态；需要确认事件循环处理完关闭与写入时，等待示例中的 `runner`。 |

命令成功返回表示事件已入队。事件通道容量为 1024，队列满时异步发送等待；接收端已关闭时返回 `CoreError::Closed`。广播保留 256 条记录，订阅者落后可能收到 `Lagged`。文件只保存持久化类别，无法补播遗漏的流式片段或阶段通知。[句柄与容量定义](../crates/agent/src/handler.rs) · [运行与订阅示例](../crates/agent/tests/llm_flow.rs)

## 节点生命周期

```mermaid
stateDiagram-v2
    [*] --> Idle : 创建根节点
    [*] --> Running : 创建可直接执行的子节点
    [*] --> Suspended : 工具调用等待审批
    Idle --> Running : 用户任务就绪
    Suspended --> Running : 批准
    Suspended --> Done : 拒绝并生成结果
    Running --> Awaiting : 模型发出调用计划
    Awaiting --> Running : 同步子节点均已终止，模型续跑
    Running --> Done : 最终回答或内部失败
    Idle --> Aborted : 取消
    Running --> Aborted : 取消
    Awaiting --> Aborted : 取消
    Suspended --> Aborted : 取消
    Done --> Running : 模型节点收到新任务
    Aborted --> Running : 模型节点收到新任务
```

- **执行身份。** `NodeId` 标识整场会话中的节点，`JobId` 标识一次派发，`call_id` 对应模型发出的某次工具请求。节点保存父子关系、`phase`、当前 `job`、调用描述 `spawn` 和是否已向父节点交付。完成事件、增量及带作业 ID 的失败事件只有在节点仍为 `Running` 且 ID 匹配时才生效，迟到结果不会覆盖下一轮。
- **输入与历史。** `Node.pending` 保存尚未消费的任务和提示词，`Node.contexts` 保存已经形成的请求历史。每条 System 提示词单独进入历史，User 提示词与排队输入合成一条用户消息。这条消息的 `Context.id` 是本任务的**锚**，本轮工具调用、响应及最终回答以 `parent_id` 引用它。模型请求持有 `Arc<Contexts>` 快照，节点后续写入通过 `Arc::make_mut` 处理。
- **续跑条件。** 有调用计划时，父节点先记录助手的调用消息，再转为 `Awaiting`。同步子节点全部到达终态后，父节点用已有历史启动下一次模型作业，这称为**续跑**。续跑沿用同一任务锚，也不会消费排队的用户消息和提示词；当前任务收尾后再开始新任务。
- **终态与空闲。** `Done` 表示该轮已产出结果，内部错误也可产生 `Done`；`Aborted` 表示中止或恢复时缺乏完整收尾。树维护非终态节点数，`Tree::is_quiescent()` 在计数为零时为真。`Idle`、等待审批和后台运行的节点都计入该数。

[节点与输入](../crates/agent/src/tree/node.rs) · [树与活跃计数](../crates/agent/src/tree.rs) · [阶段定义](../crates/agent/src/tree/phase.rs)

## 模型、工具与调用计划

`Router` 将模型和工具宿主统一声明为模型可调用的函数。函数名由 `source + "_m_" + name` 组成，例如 `files_m_read`；模型使用保留来源 `agent_model`。名称组件使用 ASCII 字母、数字、下划线和连字符，工具名组件最长 64 字节。相同模型名、重复宿主来源或宿主占用保留来源会触发 `ToolNameConflict`。根节点首次选型时，路由器按注册名的排序取第一个名称有效的 LLM；没有 LLM 时取第一个名称有效的其他模型。模型子调用通常已由调用名指定模型。[声明与命名](../crates/agent/src/tools.rs) · [注册与选型](../crates/agent/src/router.rs)

外部宿主实现 `ToolHost::source`、`list_tools` 和异步 `call(tool, arguments)`。`Tool` 声明业务参数的 JSON Schema 及可选能力。模型发送的 `call_arguments` 是编码为字符串的 JSON 对象，解码后的结构如下；示例假设该工具声明支持三个选项。

```json
{"params":{"path":"README.md"},"mode":"sync","fork":true,"approval":true}
```

| 参数 | 行为 |
| --- | --- |
| `params` | 必填。外部宿主只接收这里的 JSON 值及工具的本地名。若有输入 Schema，在生成计划和构造作业时校验，验证器按工具全名缓存，Schema 变化时重新编译。模型工具则接受非空的 `Content` 数组，保留音频、文件和图片，其余内容合并为文本。 |
| `mode` | 缺省为 `sync`，`background` 创建后台子节点。是否允许指定该字段由工具声明决定。 |
| `fork` | 缺省为 `false`。启用后，复制父节点最近一条用户消息之前的历史前缀，用于子节点上下文。外部宿主的 `call` 参数仍只含工具名和 `params`。 |
| `approval` | 外部工具支持且请求为 `true` 时挂起等待审批。模型工具虽然也声明该字段，当前 `ModelRun` 没有挂起字段，模型子调用会直接执行。 |

`Router::plan` 按助手消息中 `ToolCallReq` 的顺序生成 `Step::Spawn` 或 `Step::Deny`。未知工具、无效参数或未支持的选项会使该次调用生成拒绝步骤；`ToolArg` 也拒绝未知字段。`Tree::reduce` 核对非空计划的调用 ID 与消息中的 ID 顺序一致，且计划内 ID 唯一。单项拒绝在父历史中写入对应工具响应，其余步骤仍可派发；计划整体不匹配则以节点内部故障收尾。[计划与参数校验](../crates/agent/src/router.rs) · [计划分派](../crates/agent/src/tree/reduce.rs)

### 同步调用与后台交付

以根节点收到“读取文件”为例，设用户消息 ID 为 `u1`，工具调用 ID 为 `c1`。模型节点第一次运行后和续跑后的历史顺序如下。括号内标出工具关联 ID，箭头表示条目的先后顺序。

```text
父节点  User[u1] → Assistant 请求(c1) → Tool 结果(c1) → Assistant 最终回答
                           ↓                  ↑
工具节点                创建并执行 ─────→ Assistant 输出
```

父历史中的三条非用户消息都引用 `u1`。工具子节点创建时取得祖先的任务锚；模型子节点若有自己的输入，则产生自己的用户锚。同步交付要求父节点仍处于 `Awaiting`。节点自身输出统一保存为 Assistant；交付给父节点时，单个工具结果保留原 JSON 值，模型子调用的输出转成文本，按原 `call_id` 包装为工具响应。无调用 ID 的模型子节点直接交付消息。`delivered` 标记限制同一子节点向父节点交付一次。[调用与交付](../crates/agent/src/tree/reduce.rs)

后台调用在父历史中立即写一条带原 `call_id` 的工具状态响应，父节点即可继续。后台节点真正完成时，将输出转成用户文本，加入父节点的 `Pending::Task`。若父节点已就绪，这份交付可以触发新任务；若父节点正在运行，它会与其余排队输入一同消费。

## 作业、流式输出与故障

`JobDispatcher` 为每次派发创建 Tokio 任务，以 `(NodeId, JobId)` 索引取消令牌。`ModelJob` 和 `ToolCallJob` 均通过事件通道交付结果。节点取消时，`Stop` 取消对应令牌；会话关闭时，事件循环先中止剩余节点，再取消调度器中的作业。当前调度器没有将作业 panic 转换为 `Event::Failed` 的处理。[作业调度](../crates/agent/src/jobs.rs)

- **模型请求。** `ModelJob` 通过 `ai::adapter_of` 选择适配器，将请求历史和当前工具声明交给适配器构造请求体。模型注册时编译 `rule_str` 提供的 JSON 数组规则，并从模型配置构建求值上下文。规则编译失败会告警并跳过规则；有效规则在发送前改写 JSON 请求体，执行错误进入作业失败流程。[模型作业](../crates/agent/src/jobs/model.rs) · [请求规则](../crates/agent/src/rule.rs)
- **流式输出。** 模型配置 `stream: true` 时使用 `once_stream`，其余情况使用 `once`。`BlockAbsorb` 按提供商条目索引和内容类型把片段归入稳定的块索引，累积文本、推理、音频或调用参数，并合并元数据。待推送的变化按 50 毫秒定时器批量发送，结束时刷新。`BlockDelta` 携带本次片段；最终 `Message` 携带完整结果并用于规划工具调用。[内容块聚合](../crates/agent/src/block.rs)
- **工具执行。** `ToolCallJob` 调用宿主，将返回的 JSON 值包装成 `ToolCallRes`，连同节点和作业 ID 回传。没有可用模型、构造作业失败、提供商或宿主返回错误时，`Tree::reduce` 先发 `Fault`，再生成含错误文本的 `Assistant(End)`；订阅者需要结合 `Fault` 判断内部错误。[工具作业](../crates/agent/src/jobs/toolcall.rs) · [错误类型](../crates/agent/src/error.rs)

## 会话文件与重启

`Agent` 将 `Spawn`、`Fork`、完整消息、提示词和 `Fault` 追加到 JSONL 文件。写入失败通过 `RecordFailed` 回到状态机，任务仍可完成。创建或继承记录失败会抑制该节点及后代的后续普通记录，避免继续写入无法重建的分支。`Tree::new` 可以独立使用，适合驱动事件并检查状态转换的测试。

重启按 `Log::read → fold → Tree::restore` 重建历史。对于已创建的节点，System 始终作为独立提示词进入历史。`Message(User)` 建立锚，助手和工具消息须通过 `parent_id` 引用全树中此前已见的用户锚。有效的 `Aborted` 消息按原样保留。恢复在开始下一任务前和节点收尾时检查缺少响应的工具调用，补齐后由最后一条普通消息确定终态。恢复出的节点均为终态，排队输入和在途作业不跨进程保留。完整格式、过滤顺序、补齐 ID 和失败处置见 [会话记录与恢复](plans/agent-record.md)。

## 验证入口

在仓库根目录执行 `cargo test -p agent` 可验证事件循环和记录恢复，无需访问模型服务。`llm_flow` 和 `llm_jsonl` 是默认忽略的真实提供商用例，需要仓库 `.env` 中的模型配置。前者验证两轮问答、提示词和恢复后的工具结果；后者同时写出广播流与会话文件，可对照哪些记录持久化。[恢复与交付用例](../crates/agent/tests/record.rs) · [真实模型流程](../crates/agent/tests/llm_flow.rs) · [JSONL 对照用例](../crates/agent/tests/llm_jsonl.rs)
