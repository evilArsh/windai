# agent crate：会话执行与恢复

`agent` 在 Tokio 中运行多轮模型会话。一次会话对应一棵 `Tree`，根节点承载主对话，调用计划中的每个 `Step::Spawn` 创建一个子节点（`Node`）。**轮次**（turn）表示模型节点处理一项用户任务的过程，从一条用户消息开始，到最终助手回复或中止时结束。模型可在一轮内多次调用外部工具或其他模型，每批调用结束后可接收追加的用户输入。每次派发的模型请求或工具调用称为**作业**（job），由 `JobId` 标识。

## 架构与数据流

```mermaid
flowchart LR
    client["调用方 / 界面"] -->|AgentHandle 命令| queue["Command 通道"]
    queue --> loopAgent["Agent 事件循环"]
    loopAgent -->|reduce| tree["Tree / Node"]
    tree -->|Context 广播| client
    tree -->|Effect| loopAgent
    loopAgent -->|Record| logFile["Log / 会话 JSONL"]
    loopAgent -->|构造作业| router["Router"]
    loopAgent -->|派发或取消| jobs["JobDispatcher"]
    jobs --> model["ModelJob / ai 适配器"]
    jobs --> tool["ToolCallJob / ToolHost"]
    model -->|增量、完成、失败| queue
    tool -->|增量、完成、失败| queue
```

`Event` 是交给状态机的输入，例如排队、批准调用或作业完成。`Tree::reduce` 串行更新节点并广播 `Context`（供外部观察的条目），返回 `Effect`（由事件循环执行的指令）。三种指令分别负责启动作业 `Launch`、停止作业 `Stop` 和写入记录 `Record`。作业构造失败时，事件循环将错误直接交给状态机。异步作业通过命令通道返回结果。模型作业完成时，实际使用的模型标识和适配器类型随助手消息一起写入日志。[事件与指令](../crates/agent/src/tree/event.rs) · [事件循环](../crates/agent/src/handler.rs) · [状态机](../crates/agent/src/tree/reduce.rs)

## 接入一个会话

以 `Router::model(Model)` 注册可用模型，以 `Router::tool_host(Arc<dyn ToolHost>)` 注册外部工具。`AgentOptions` 携带路由器、会话文件路径 `session` 和关闭令牌 `cancel`。`Agent::new` 同步读取历史、恢复树并打开追加写入端，返回执行器及可克隆的 `AgentHandle`；`Agent::start` 还会在当前 Tokio 运行时派发事件循环。下面的接入方式允许调用方先订阅，再开始执行，并在关闭时等待事件循环收尾。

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
| 提交任务 | `enqueue(None, input, config).await` 发往根节点。`config` 的类型为 `Option<Map<String, Value>>`，仅覆盖消费该输入的请求参数。`input` 必须是内容数组非空的 `Role::User` 消息，且不含 `ToolCallReq`。`enqueue` 和 `append_prompt` 指定不存在的节点 ID 时也回退到根，必要时创建根。工具节点忽略这两种输入。 |
| 添加提示词 | `append_prompt(node, prompt).await` 接受 System 或 User，与下批用户输入一起处理。仅添加提示词不会启动模型。 |
| 接收结果 | `subscribe()` 接收订阅后的 `Context`。按 `context.node` 跟踪节点，`Message` 给出完整内容，`Phase` 给出阶段。根节点 `Done` 时，后台子节点可能仍在运行。重新打开会话时可从 `Log::read` 读取已有记录。 |
| 处理审批 | 收到 `Kind::Approve { call_id, tool, args, options }` 后，使用该条目的节点 ID 和 `call_id` 调用 `approve` 或 `deny`。`tool` 是模型原始调用名，`args` 是待审批的 `params`，`options` 是调度选项。节点须处于 `Suspended` 且调用 ID 匹配。 |
| 停止 | `cancel(node)` 中止指定的非终态节点及其子树。`shutdown()` 触发会话取消令牌，覆盖仍在运行的后台节点。`is_stopped()` 反映令牌状态；需要确认事件循环处理完关闭与写入时，等待示例中的 `runner`。 |

提交输入、追加提示词和处理审批时，句柄等待事件循环处理对应命令后返回。模型与工具在独立的异步作业中运行。命令通道容量为 1024，队列满时异步发送等待。接收端已关闭时返回 `CoreError::Closed`。广播保留 256 条记录，订阅者落后可能收到 `Lagged`。文件只保存持久化类别，无法补播遗漏的流式片段或阶段通知。[句柄与容量定义](../crates/agent/src/handler.rs) · [运行与订阅示例](../crates/agent/tests/llm_flow.rs)

## 节点生命周期

```mermaid
stateDiagram-v2
    [*] --> Idle : 创建节点
    Idle --> Suspended : 调用等待审批
    Idle --> Running : 输入就绪，无需审批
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

- **执行身份。** `NodeId` 标识会话中的节点，`TurnId` 标识该节点的一轮任务，`call_id` 标识模型发出的工具请求。`Node::turn()` 返回当前轮次 `Turn`，其中 `id()` 返回本轮标识，`by()` 返回派发该任务的父节点轮次标识。独立任务没有派发来源。`Context.id` 只标识单条记录。节点在首次派发或等待审批前取得首个 `turn_id`，因此提示词、审批、阶段变化、增量和故障均可标明所属轮次。作业的完成事件、增量及带作业 ID 的失败事件仅在节点仍为 `Running` 且 `JobId` 匹配时生效。
- **输入与历史。** `Node.pending` 保存待消费的任务和提示词，`Node.contexts` 保存节点历史。`Contexts::entries` 提供前端展示所需的记录，`Contexts::messages` 从同一份历史生成模型请求所需的消息。System 提示词作为 `Kind::Prompt` 单独进入历史。User 提示词作为 `Kind::PromptUpdate` 记录，其内容与排队输入合成一条 `Message(User)`。回放时从合成消息恢复用户输入。模型请求持有 `Arc<Contexts>` 快照，节点后续写入通过 `Arc::make_mut` 处理。
- **续跑条件。** 父节点以 `StopReason::ToolCalls` 记录助手的调用消息，进入 `Awaiting`。状态机检查子节点的派发来源、执行模式和阶段。当前轮次的同步子节点全部结束后，父节点再次请求模型，称为**续跑**。等待审批的同步调用仍会阻塞续跑。后台调用以及已重新接收独立任务的子节点不阻塞父节点。
- **排队输入。** 续跑前，状态机先写入全部工具结果，再将排队任务按到达顺序合为一条 User 消息，沿用当前 `turn_id` 和 `by_turn`。只有提示词时，提示词保留至下批任务。模型直接返回最终回答时，排队任务开启新轮次。
- **终态与空闲。** `Done` 表示该轮已产出结果，内部错误也可产生 `Done`。`Aborted` 表示中止或恢复时缺少完整收尾。`Tree::is_quiescent()` 检查所有节点的阶段。任一节点处于 `Running`、`Awaiting` 或 `Suspended` 时，树仍处于活动状态。
- **节点快照。** 工具读取的节点仅含 `node_id`、`children`、`spawn`、`phase`、`background` 和 `created_at`。`spawn` 包含工具名、调用类型、调用标识和调度选项。`created_at` 是节点创建时的 Unix 毫秒时间戳，回放时取自创建记录的 `at`。

[节点与输入](../crates/agent/src/tree/node.rs) · [树与节点查询](../crates/agent/src/tree.rs) · [阶段定义](../crates/agent/src/tree/phase.rs)

## 模型、工具与调用计划

`Router` 把每个模型和每件外部工具映射为 `ToolId { host_source, source, server_name, tool_name }`，再用 `_m_` 连接四段形成模型可见的声明名。模型固定登记为 `agent + 模型来源 + model + 模型名`，例如 `agent_m_demo_m_model_m_chat`；宿主来源 `agent` 为保留值。各段只允许 ASCII 字母、数字、下划线和连字符；声明名中的 `.` 会转义为 `_d_`（`gpt-6.2` 声明为 `gpt-6_d_2`），解析时还原。完整声明名最长 64 字节；超长时前三个段共享一个 10 位十六进制别名，仍超限则跳过该声明。段内含 `_m_`、非法字符或无法唯一分段的声明会被跳过并告警。同一来源下的重复模型名、重复宿主来源或宿主占用 `agent` 会触发 `ToolNameConflict`。根节点首次选型或已选模型不可用时，路由器从具备密钥的语言模型中随机选择一个。没有可用语言模型时，候选范围扩大到其他模型。模型子调用使用调用名指定的模型。[声明与命名](../crates/agent/src/tools.rs) · [名称编码](../crates/agent/src/router/names.rs) · [注册与选型](../crates/agent/src/router.rs)

外部宿主通过 `ToolHost` 提供来源、工具列表和调用接口。`ToolRequest` 保存工具地址的后三段及业务参数。`CallCtx` 提供节点、调用标识、取消令牌、截止时间和扩展数据。工具声明包含业务参数的 JSON Schema 和支持的调度选项。模型以 JSON 字符串传递 `call_arguments`。下例为支持同步执行与审批的命令工具调用。

```json
{"params":{"command":"pwd"},"options":{"mode":"sync","approval":true}}
```

| 参数 | 行为 |
| --- | --- |
| `params` | 必填。外部工具按自身的输入 Schema 校验参数。模型工具接收非空的 `Content` 数组，保留音频、文件和图片，其余内容合并为文本。 |
| `options.mode` | 缺省为 `sync`，`background` 创建后台子节点。 |
| `options.fork` | 缺省为 `false`。启用后，子节点继承父节点派发轮次的首条用户消息之前的历史。外部工具可从 `CallCtx` 扩展数据中读取这段历史。 |
| `options.approval` | 缺省为 `false`。外部工具和模型调用在启用审批时均挂起等待决定。审批条目中的 `tool` 保留模型发出的原始调用名。 |

`Router` 在模型作业启动时用 `prepare_tools` 生成声明快照，`RequestTools::plan` 按助手消息中 `ToolCallReq` 的顺序生成 `Step::Spawn` 或 `Step::Deny`。未知工具、无法解析的 `ToolArg` 或工具未声明的选项会使该次调用生成拒绝步骤；`ToolArg` 也拒绝未知字段。业务参数 Schema 不在计划阶段校验，而在作业执行前进行。`Tree::reduce` 检查调用 ID 是否非空且唯一，并检查需要审批的步骤是否包含对应的调用及输入。校验失败时节点以内部故障收尾。单项拒绝在父历史中写入对应工具响应，其余步骤仍可派发。[计划与参数校验](../crates/agent/src/router.rs) · [计划分派](../crates/agent/src/tree/reduce.rs)

### 同步调用与后台交付

子节点首轮的每条记录均以 `by_turn` 指向父节点发出调用时的 `turn_id`。外部工具节点以及在审批阶段被拒绝或中止的节点也有独立轮次，可在没有自身用户消息的情况下产生终态回复。手动向已结束的模型子节点提交新任务时，节点取得新的 `turn_id` 并清空 `by_turn`。

假设父节点在轮次 `t1` 发出调用 `c1`，工具子节点的轮次为 `t2`。下图的横向箭头表示记录顺序。

```text
父节点  turn_id=t1              User → Assistant 请求(c1) → Tool 结果(c1) → Assistant 最终回答
                                         ↓                    ↑
子节点  turn_id=t2, by_turn=t1          Spawn ─────────→ Assistant 输出
```

同步交付要求父节点仍处于 `Awaiting` 且当前轮次与子节点的 `by_turn` 一致。子节点以 Assistant 保存自身输出。交付时父节点按原 `call_id` 生成本轮的 Tool 响应，外部工具的单个结果保留 JSON 值，模型子调用的输出转为文本。仅保留派发来源 `by_turn` 的子节点首轮向父节点交付结果。[调用与交付](../crates/agent/src/tree/reduce.rs)

后台调用同样保留派发来源。父节点立即记录带原 `call_id` 的工具状态响应。后台节点完成后，输出转为用户文本加入父节点的 `Pending::Task`。若父节点即将续跑，该结果随其他排队输入一同进入续跑请求。若父节点已结束，该结果开启新轮次。

### 轮次查询与历史继承

`Contexts` 仅保存按顺序排列的历史条目。查询时，`turn(id)` 定位从首条消息到末条消息的区间，`tool_request(id, call_id)` 定位发出调用的助手消息，`last_message()` 返回最后一条消息记录。`Node::turn_output()` 仅返回当前节点本轮的终态助手消息。

启用 `options.fork` 后，子节点按 `Spawn` 记录中的父节点和 `by_turn` 定位派发轮次，继承父节点有效历史中该轮首条用户消息之前的全部记录，包含紧邻用户消息的 System 提示词。继承的记录保留原节点、记录标识和轮次。后台审批即使延迟至父节点开始下一轮，继承边界也保持不变。若指定轮次缺少父节点自身的用户消息，则跳过继承。

## 作业、流式输出与故障

`JobDispatcher` 为每次派发创建 Tokio 任务，以 `(NodeId, JobId)` 索引取消令牌。`ModelJob` 和 `ToolCallJob` 均通过事件通道交付结果。节点取消时，`Stop` 取消对应令牌；会话关闭时，事件循环先中止剩余节点，再取消调度器中的作业。当前调度器没有将作业 panic 转换为 `Event::Failed` 的处理。[作业调度](../crates/agent/src/jobs.rs)

- **请求配置。** 话题（Topic）为同一工作目录下的会话提供共享配置。注册模型时，话题配置按顶层键覆盖模块（Mod）中的模型配置。`enqueue` 的 `config` 随输入排队，合并多条输入时，同名顶层键以后提交的值为准。状态机将单次覆盖项随 `Effect::Launch` 交给模型作业，优先于话题配置。单次覆盖项不写入节点或日志。续跑和子模型调用使用派发时各自的有效配置。规则仅由 Mod 定义，可通过 `$ctx.config` 读取合并结果。
- **模型请求。** `ModelJob` 通过 `ai::adapter_of` 选择适配器，将请求历史和 `Router::prepare_tools` 生成的工具声明快照交给适配器构造请求体；同一份快照也用于解析本次回答的调用计划。模型注册时编译 `rule_str` 提供的 JSON 数组规则，并从模型配置构建求值上下文。规则编译失败会阻止模型注册。有效规则在发送前改写 JSON 请求体，执行错误进入作业失败流程。[模型作业](../crates/agent/src/jobs/model.rs) · [请求规则](../crates/agent/src/rule.rs)
- **流式输出。** 语言模型默认开启流式输出，显式配置 `"stream": false` 可关闭。规则改写后的请求体中 `stream` 为 `true` 时使用 `once_stream`，其余情况使用 `once`。`BlockAbsorb` 按提供商条目索引和内容类型把片段归入稳定的块索引，累积文本、推理、音频或调用参数，并合并元数据。待推送的内容按 50 毫秒间隔批量发送，结束时刷新。`Event::Delta` 仅携带作业标识、节点标识和内容变化。模型作业成功完成后通过 `Event::Completed` 交付完整消息。流失败或取消时丢弃尚未完成的响应。[内容块聚合](../crates/agent/src/block.rs)
- **用量。** `Message.meta.usage` 保存提供商返回的单次请求用量。`Node::latest_model_reply()` 返回本节点最近一次已完成的模型回复，包含发起工具调用的回复，排除继承的祖先回复。该回复未提供用量时，查询结果为空。[消息与请求历史](../crates/agent/src/context.rs)
- **工具执行。** `ToolCallJob` 调用 `ToolHost::prepare` 校验请求并取得超时设置。校验完成后开始计时，随后消费 `call(request, ctx)` 返回的流。增量通过 `ToolDelta` 广播给订阅者。最终值封装为 `ToolCallRes` 交付给父节点。作业失败时，状态机发布 `Fault` 并以 `StopReason::Failed` 记录错误消息。[工具作业](../crates/agent/src/jobs/toolcall.rs) · [错误类型](../crates/agent/src/error.rs)

## 会话文件与重启

`Agent` 以内存中的树和节点历史为准，逐条尝试将 `Spawn`、完整消息、提示词和 `Fault` 追加到 JSONL 文件。`Spawn` 保存节点关系、路由、调用标识和选项，省略仅供首次派发使用的模型输入和工具参数。文件打开失败时，会话在内存中继续执行。单条写入失败只产生诊断警告，后续记录仍可写入。写盘结果不参与状态转换。

重启时，`Log::iter` 跳过无法解析的行，`fold` 根据可归属的记录重建节点历史，`Tree::restore` 接收恢复后的节点。缺少创建记录或父节点的分支无法恢复。用户消息可开启新轮次，也可在工具调用后向同一轮次追加输入。即使工具结果未写入，后续的有效输入仍可保留。助手和工具消息须匹配当前轮次及其派发来源。只有工具节点和审批阶段终止的调用允许在本轮用户消息缺失时直接收尾。

一批工具调用由一条助手调用消息和紧随其后的同节点、同轮次工具结果组成。前端可以展示残缺记录。构造模型请求时，只有调用 ID 非空、唯一且与结果一一对应的整批消息才会按记录顺序发送。孤立的工具结果会被跳过。主动取消产生的中止结果按实际记录保留。回放不补写结果，也不重新执行工具。[节点历史](../crates/agent/src/context.rs) · [记录回放](../crates/agent/src/log/fold.rs)

`End`、`Failed`、`Denied` 分别表示成功、失败、拒绝，对应阶段均为 `Done`。明确中止或缺少终态助手回复时恢复为 `Aborted`。根节点从自身最近一条带模型标识的助手消息恢复路由。排队输入和在途作业仅在运行时保留。

## 验证入口

在仓库根目录执行 `cargo test -p agent` 可验证事件循环、记录恢复、工具调用计划与内容块聚合，无需访问模型服务；`session_flow` 覆盖多轮会话、审批和重启后的工具结果。`llm_flow` 和 `llm_jsonl` 是默认忽略的真实提供商用例，需要仓库 `.env` 中的模型配置。前者验证两轮问答、提示词和恢复后的工具结果；后者同时写出广播流与会话文件，可对照哪些记录持久化。[会话流程用例](../crates/agent/tests/session_flow.rs) · [恢复与交付用例](../crates/agent/tests/record.rs) · [真实模型流程](../crates/agent/tests/llm_flow.rs) · [JSONL 对照用例](../crates/agent/tests/llm_jsonl.rs)
