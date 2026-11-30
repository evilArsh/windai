# Tree 架构与执行时序

## 设计概要

`Tree` 是 Agent 的节点状态树，负责输入排队、工具调用分派、父子节点结果交付及恢复调度。节点是具有独立上下文的执行主体；job 是节点的一次实际执行，例如一次 LLM 请求、一次 builtin 调用或一次 MCP 调用。一个节点可以执行多个 job。

本设计采用以下数据流：

```text
新输入 → pending → task_pending → 请求副本 → 执行
                         ↓ job 结束
                     contexts
                         └→ 首次最终结果 result → 父节点领取一次
```

`pending` 保存后续输入，`task_pending` 保存当前 job 的输入，`contexts` 保存已经结束的 job 的历史。job 执行期间不消费 `task_pending`。job 结束后归档本次输入；如果输出要求继续调用工具，则建立下一次 job 的输入，继续当前任务。

`delivered` 表示节点向父节点的首次结果交付已经完成。父节点第一次领取 `result` 后，将子节点的 `delivered` 永久设置为 `true`。子节点随后可以处理自己的排队输入，但后续输出只进入自身历史，不再写入 `result`，也不再触发父节点调度。

本文以确认的设计语义和当前实现为依据。文中的“提交”指一次事件处理中的内存状态更新，不表示已经完成数据库持久化。相关要求见[恢复与持久化边界](#恢复与持久化边界)。

## 核心概念

| 概念          | 定义                                                                              |
| ------------- | --------------------------------------------------------------------------------- |
| 节点 `Node`   | 保存上下文、输入队列、执行状态及父子关系的执行主体                                |
| job           | 节点的一次实际执行，由 `JobId` 标识；每次启动或重试分配新的 job ID                |
| 当前任务      | 从一批普通输入开始，到产生最终输出为止的执行过程，可能包含多个 job                |
| 工具链        | LLM 输出工具请求、子节点执行、LLM 消费工具响应的连续过程；可以重复多次            |
| `ToolCallReq` | 包含 `call_id`、`call_name` 和 `call_arguments` 的结构化工具请求                  |
| `ToolCallRes` | 包含 `call_id` 和结果内容的结构化响应，与对应工具请求配对                         |
| 交付          | 将子节点的 `result` 移入父节点对应队列，并将子节点的 `delivered` 设置为 `true`    |
| 同步子节点    | `detached == false`，首次结果参与父节点当前工具链                                 |
| 后台子节点    | `detached == true`，实际结果作为父节点后续普通输入，不阻塞当前工具链              |
| 终态          | `Done`、`Failed` 或 `Aborted`；表示当前执行过程已结束，不代表节点永远不能再次执行 |

必须区分三个时刻：

- **job 结束**：本次请求已返回。返回工具请求时，节点仍需继续执行工具链。
- **当前任务结束**：得到最终输出、失败或被取消，节点进入终态。
- **结果完成交付**：父节点领取首次结果，子节点获得处理后续排队输入的条件。

因此，`Done` 不等于 `delivered == true`。节点可以已经完成，但仍因结果尚未领取而停止处理后续输入。

## 总体架构

```mermaid
flowchart LR
    caller["调用方"] --> handle["AgentHandle"]
    handle --> queue["Event 队列"]
    queue --> agent["Agent 事件循环"]
    agent --> tree["Tree.reduce"]
    task -->|ToolPlan 随完成事件返回| queue
    tree --> nodes["Node 状态与消息"]
    tree --> effects["Effect 列表"]
    effects --> execute["Agent.execute"]
    execute -->|Launch| router["Router.build"]
    router --> jobs["Jobs.launch"]
    jobs --> task["Task.run"]
    task -->|完成、失败或增量事件| queue
    execute -->|Stop| stop["Jobs.stop"]
    stop -->|取消令牌| task
    execute -->|Publish| notify["TreeEvent 通知"]
```

| 组件     | 职责                                                       | 边界                     |
| -------- | ---------------------------------------------------------- | ------------------------ |
| `Tree`   | 更新节点状态、移动消息、产生执行效果                       | 不直接请求模型或执行工具 |
| `Node`   | 保存输入、历史、首次结果和交付状态                         | 不直接创建异步任务       |
| `Agent`  | 串行处理事件、执行效果、构建请求副本                       | 父子状态转换由 Tree 决定 |
| `Router` | 解析工具名称与输入，构建 `Task`，并移交上下文所有权        | 不持有节点状态           |
| `Jobs`   | 管理异步任务及 `(NodeId, JobId)` 对应的取消令牌            | 不决定结果交付规则       |
| `Task`   | 执行请求并产生事件；模型任务按 Router 声明生成调用决定     | 不直接修改 Tree          |

`Tree.reduce` 完成当前事件的状态更新后返回 `Effect`。`Agent` 按顺序执行效果；任务构建等同步步骤产生的新事件，会在后续原有效果之前处理。异步任务事件通过队列返回。

节点状态由事件循环串行修改。异步任务只携带节点标识、job 标识和取消令牌，不直接持有可变节点。

## 数据模型与消息所有权

### Tree 与节点标识

`Tree` 保存节点映射 `nodes`、根节点标识 `root`，以及 `node_seq`、`job_seq` 两个 ID 计数器。

| 字段                      | 含义                                                            |
| ------------------------- | --------------------------------------------------------------- |
| `id: NodeId`              | 节点身份，在节点后续执行过程中保持不变                          |
| `parent: Option<NodeId>`  | 父节点；根节点为 `None`                                         |
| `children: Vec<NodeId>`   | 历史创建的子节点，包括已经交付的子节点                          |
| `route: Option<String>`   | 节点使用的工具名称；根节点首次启动时确定，之后保持              |
| `phase: Phase`            | 当前执行状态                                                    |
| `job: Option<JobId>`      | 当前运行实例；结束、暂停及恢复加载时清除                        |
| `task_id: Option<String>` | 父节点分配的任务关联标识，通常等于工具请求的 `call_id`          |
| `detached: bool`          | 首次结果是否按后台普通输入方式交付                              |
| `delivered: bool`         | 首次结果是否已交付；根节点创建时为 `true`，普通子节点为 `false` |
| `error: Option<String>`   | 当前保存的执行错误                                              |

`job` 标识一次执行实例，`task_id` 标识父子调用关系。恢复重试时更新 `job`，保持原工具调用的 `task_id` 和 `call_id`。

### 四类消息容器

| 字段                         | 内容                                            | 写入时机                                 | 移出时机                                |
| ---------------------------- | ----------------------------------------------- | ---------------------------------------- | --------------------------------------- |
| `contexts: Vec<Message>`     | 已结束 job 的输入与原始输出历史                 | job 完成归档时                           | 正常执行不移出                          |
| `pending: Vec<Message>`      | 尚未开始处理的新输入及后台交付消息              | Enqueue 或后台结果交付时                 | 开始下一项任务时整体移入 `task_pending` |
| `task_pending: Vec<Message>` | 当前 job 输入；等待工具时包含请求及已收到的响应 | 新任务启动、工具请求返回、同步结果交付时 | 本次 job 结束时移入 `contexts`          |
| `result: Option<Message>`    | 尚未被父节点领取的首次最终结果                  | 未交付子节点最终结束时                   | 父节点取走，同时设置 `delivered = true` |

`task_pending` 不仅存放工具请求。普通用户输入、结构化文件输入及 builtin/MCP 调用输入，均可以成为当前 job 的 `task_pending`。

```mermaid
flowchart TD
    incoming["新输入"] --> pending["pending：后续输入"]
    pending -->|允许开始新任务时移动| active["task_pending：当前输入"]
    history["contexts：已提交历史"] --> request["请求上下文副本"]
    active -->|复制| request
    request --> run["执行 job"]
    run --> decision{"是否返回工具请求"}
    decision -->|是| archive["旧 task_pending 移入 contexts"]
    archive --> calls["新工具请求放入 task_pending"]
    calls --> children["分派子节点并等待"]
    children -->|同步响应追加| active
    decision -->|否| commit["当前输入和原始输出归档"]
    commit --> delivery{"需要首次交付"}
    delivery -->|是| result["result：等待领取"]
    delivery -->|否| local["仅保存在自身历史"]
    result --> consume["父节点领取并设置 delivered"]
    consume -->|同步结果| parentactive["父 task_pending"]
    consume -->|后台结果转换为文本| parentpending["父 pending"]
```

新任务开始时，`take_pending` 对输入排序：工具请求、工具响应、其他非 User 消息、普通 User 消息。普通 User 消息合并到最后；工具参数、文件等结构化内容保持原类型，不能因合并而转为文本。

### 必须保持的约束

- job 执行期间，已有 `task_pending` 不被新输入替换；新输入进入 `pending`。
- 启动 job 时只读取 `task_pending` 和 `contexts`，不提前归档输入。
- 工具链尚未结束时，即使 `pending` 非空，也不能将其并入当前工具链。
- `result` 非空时，不开始下一项任务；后续输入继续排队。
- `delivered` 仅允许从 `false` 变为 `true`，后续不会重置。
- 已交付节点后续完成时不再设置 `result`，不再唤醒父节点。
- 已交付子节点可以继续运行，其运行状态不再参与父节点同步等待。
- 根节点没有结果领取者，创建时设置 `delivered = true`。
- 从最终消息中按顺序提取 `ToolCallReq`；文本等其他块按原样归档。

## 状态与调度条件

| 状态        | 含义                                  | 关键数据                                        |
| ----------- | ------------------------------------- | ----------------------------------------------- |
| `Running`   | 当前 job 已启动，或恢复后等待重启     | `task_pending` 保留输入，实际启动后 `job` 有值  |
| `Awaiting`  | 当前 LLM job 已返回工具请求，等待响应 | `task_pending` 保存请求及已有响应，`job = None` |
| `Suspended` | 调用等待人工审批                      | `task_pending` 保存待执行输入，尚未分配 job     |
| `Done`      | 当前任务正常结束                      | 输入已归档，可能存在待交付结果                  |
| `Failed`    | 当前任务失败                          | 输入与失败输出已归档，可能存在待交付失败结果    |
| `Aborted`   | 当前任务被取消                        | 当前输入与取消输出已归档，后续 `pending` 保留   |

```mermaid
stateDiagram-v2
    [*] --> Done: 创建空闲根节点
    Done --> Running: 无待交付结果且存在输入
    Running --> Awaiting: 返回 ToolCallReq
    Awaiting --> Running: 响应齐备且同步等待结束
    Running --> Done: 返回最终输出
    Running --> Failed: 执行或构建失败
    [*] --> Suspended: 创建待审批子节点
    Suspended --> Running: Approve
    Suspended --> Failed: Deny
    Running --> Aborted: Abort
    Awaiting --> Aborted: Abort
    Suspended --> Aborted: Abort
    Failed --> Running: 后续调度且无待交付结果
    Aborted --> Running: 后续调度且无待交付结果
```

终态到 `Running` 的转换均受 `result` 阻塞规则约束。`finish_job` 产生终态后，当前事件处理中可能立即启动后续任务，因此一次 `reduce` 返回时，节点可能已经再次处于 `Running`。

`resume` 的主要处理顺序如下：

1. `Suspended` 保持不动。
2. 领取满足条件的子结果，并尝试启动这些已交付子节点的排队任务。
3. 当前节点已经 `Running`，或自身 `result` 尚未领取时，不启动本节点。
4. 当前节点为 `Awaiting` 时，检查每个 `call_id` 是否已有响应，并检查未交付同步子节点是否结束。
5. 条件满足后启动当前 `task_pending`；仅当它为空时，才从 `pending` 移入新输入。

父节点正在运行时仍可领取后台结果，但这些结果只进入 `pending`，不改变正在执行的请求。

## 普通输入与最终结果时序

### 请求组装

所有工具调用使用相同的组装入口：

```text
Router.build(&node)
```

| 执行类型                | Router 实际使用的数据                         |
| ------------------- | -------------------------------------- |
| LLM                 | `contexts` 后接 `task_pending`，构成完整请求副本  |
| OCR 等一次性能力          | 当前 `task_pending`；当前 OCR 实现仅取第一个内容项    |
| Builtin / Mod / MCP | `task_pending` 中已解包的工具请求，读取调用 ID 和业务参数 |

仅 LLM 任务复制完整历史，工具执行不复制与该次调用无关的对话。

`Router` 是 Agent 及其整棵 Tree 唯一的工具名称解析入口。一个名称先按覆盖顺序确定归属，后者覆盖前者，顺序为 builtin/capability、`ToolHost`、`ModHost`。`Router` 不缓存 Host 清单，声明与解析每次都同步查询 Host；移除高优先级 Host 后，同一名称自动回退到剩余来源。能力以统一的参数信封向模型声明，内建工具与外部工具使用相同的声明结构。builtin 与 capability 不允许重名：该名称不发布、不参与根节点选择，同名调用返回配置错误。

`Router` 按值持有内建工具管理器 `BuiltinHost`，克隆 Router 时一并复制。每个内建工具分别由实现 `ToolHost` 的结构体提供：`FsRead`、`FsWrite`、`FsScan`、`FsExec` 和 `SkillsList`。`BuiltinHost` 通过工具名称索引转发调用，不按具体工具类型分支。新增工具通过 `BuiltinHost::register` 注册构造函数；构造函数接收 `BuiltinContext`，即当前 mod 与 MCP Host 引用的集合，并返回 `Arc<dyn ToolHost>`。注册时校验工具声明，拒绝非法名称、非法 schema 和重名；注册失败不改变已有工具集合。

工具的业务参数通过各自的输入 schema 向调用方与模型公开，`BuiltinHost` 不接收具体工具的配置。`fs_scan` 的 `limit` 指定本次扫描的最大条目数，省略时为 2000；`fs_exec` 的 `timeout_ms` 指定本次执行的超时毫秒数，省略时为 30000。两项参数均须为正整数，显式值直接用于本次调用，不受额外配置上限截断，也不改变后续调用的默认值。

修改 mod 或 MCP 槽位时，Router 将当前的 Host 引用同步到已挂载的内建管理器，管理器调用各注册构造函数生成使用新引用的实例。工具声明在注册时固定，构造函数重新执行时须提供相同的声明。后续调用使用新实例，已构建的工具任务继续使用构建时的 Router 与 Host。无依赖的工具可以在构造函数中返回已有实例的 `Arc` 副本，以保留实例状态。

`Router::build` 在节点启动时按当前 Router 重新解析名称，并把解析结果绑定到任务：能力创建一次 LLM 或 OCR 请求，普通工具创建一次 Host 调用。根节点没有路由时，`build` 从未被覆盖的能力中选择一个写入节点；子节点没有路由则失败。工具任务持有构建时的 Router，因此 Host 替换只影响之后构建的任务。

`ToolPlan` 是模型最终消息中各次调用的决定列表。只有 `build_plan` 解开模型信封，检查名称归属、业务参数和调度选项。Tree 先核对决定与调用 ID，再分派、拒绝或挂起。`Tool.approval` 开启时，模型可以根据上下文传入 `approval = true` 请求本次调用的人工审批；传入 `false` 或省略时直接通过其他校验并执行。未开启的工具拒绝请求审批，`false` 与省略均不请求审批。工具子节点保存实际参数，审批通知与调用方读取同一份值。例如模型传入 `{"params":{"params":"a.txt"},"approval":true}`，审批通知和工具都收到 `{"params":"a.txt"}`。能力子节点保存展开后的内容，审批通知展示同一组内容。

### 普通任务执行

```mermaid
sequenceDiagram
    actor User as 调用方
    participant Agent
    participant Tree
    participant Node
    participant Job
    User->>Agent: Enqueue(A)
    Agent->>Tree: reduce(Enqueue)
    Tree->>Node: pending 追加 A
    Tree->>Node: pending 移入 task_pending
    Tree->>Node: 分配 job，设置 Running
    Tree-->>Agent: Launch
    Agent->>Node: 读取 contexts 和 task_pending
    Agent->>Job: 使用请求副本执行
    User->>Agent: Enqueue(B)
    Agent->>Tree: reduce(Enqueue)
    Tree->>Node: B 留在 pending
    Job-->>Agent: Completed(output)
    Agent->>Tree: 校验 job 并处理结果
    Tree->>Node: 当前输入和原始输出归档
    Tree->>Node: 清除 job，设置 Done
    Tree-->>Agent: PhaseChanged 效果
    Note over Agent: 终态相位先广播 Done
    alt 子节点尚未交付
        Tree->>Node: 设置 result，等待父节点领取
        Note over Node: B 仍在 pending
    else 根节点或已经交付
        Tree->>Node: 不设置 result
        Tree->>Node: B 移入 task_pending
        Tree-->>Agent: 下一次 Launch
    end
```

### 原始输出与交付结果

节点自身历史保存实际输出，父节点领取的结果按父子调用协议组装：

| 输出形式                      | 自身 `contexts`     | 首次交付的 `result`                                  |
| ----------------------------- | ------------------- | ---------------------------------------------------- |
| LLM 最终裸结果                | 原始 Assistant 输出 | 有 `task_id` 时包装为 `Role::Tool` 的 `ToolCallRes`  |
| OCR 等能力的裸结果            | 原始能力输出        | 有 `task_id` 时手动包装为 `ToolCallRes`              |
| builtin/MCP 返回的工具响应    | 原始 Tool 输出      | 直接保存，不重复包装                                 |
| 其他能力直接返回工具响应      | 原始 Tool 输出      | 同样直接使用，作为兼容输出路径                       |
| 无 `task_id` 的非根节点裸结果 | 原始输出            | 当前实现保留原始消息；正常工具子节点应具有 `task_id` |
| 根节点或已交付节点            | 原始输出            | 不设置 `result`                                      |

手动包装使用 `task_id` 作为 `call_id`，将 `output.to_text()` 作为响应内容。`detached` 不改变自身归档或首次 `result` 的组装方式；后台文本转换发生在父节点领取时。

## 同步工具链时序

LLM 返回工具请求时，旧 `task_pending` 先进入 `contexts`，新工具请求留在 `task_pending`。工具请求此时不重复写入 `contexts`。

```mermaid
sequenceDiagram
    participant Tree
    participant Parent as 父节点
    participant LLM as 父 LLM job
    participant Child as 工具子节点
    participant Tool as 工具 job
    LLM-->>Tree: Completed(原始消息, ToolPlan)
    Tree->>Parent: 旧 task_pending 移入 contexts
    Tree->>Parent: 新请求放入 task_pending，进入 Awaiting
    Tree->>Child: spawn，设置 task_id
    Tree->>Tool: Launch 子 job
    Note over Parent: 新用户输入继续留在 pending
    Tool-->>Tree: Completed(工具响应或裸结果)
    Tree->>Child: 归档输入和输出，设置首次 result
    Tree->>Parent: 检查 Awaiting 与 call_id 配对
    Tree->>Child: take_result，delivered = true
    Tree->>Parent: 响应追加到 task_pending
    opt 子节点已有后续 pending
        Tree->>Child: 启动后续独立任务
    end
    Note over Parent,Child: 已交付子节点不再阻塞父节点
    Tree->>Parent: 检查全部响应与同步等待条件
    Tree->>LLM: 使用完整历史和当前工具输入继续执行
    alt 再次返回工具请求
        LLM-->>Tree: 新 ToolCallReq
        Tree->>Parent: 归档旧请求和响应，建立新 task_pending
        Note over Tree,Tool: 再次分派工具子节点
    else 返回最终答案
        LLM-->>Tree: 最终输出
        Tree->>Parent: 归档请求、响应及答案
        Note over Parent: 当前任务结束，适用一次性交付规则
    end
```

多个同步工具并行执行时，可以逐个领取已经结束的结果；未完成调用继续等待。不能仅凭一个子节点结束就重新请求 LLM。

继续执行需要同时满足：

- `task_pending` 中每个工具请求都有对应 `ToolCallRes`。
- 尚未交付、非后台的同步子节点均已进入终态。

未知工具或参数解析失败时，不创建子节点，直接向父节点 `task_pending` 补充对应错误响应。其他调用也已完成时，父节点可立即继续执行。

## 一次性交付与子节点后续执行

### 领取前后

```mermaid
sequenceDiagram
    participant Parent as 父节点
    participant Tree
    participant Child as 子节点
    participant Next as 子节点后续 job
    Note over Child: Done，未交付，result 有值
    Tree->>Child: 新输入追加到 pending
    Note over Child: result 未领取，禁止启动下一项任务
    Tree->>Tree: 子节点完成或恢复调度，检查领取条件
    Tree->>Child: 取走 result
    Tree->>Child: delivered 永久设置为 true
    Tree->>Parent: 结果进入对应队列
    Tree->>Child: pending 移入 task_pending
    Tree->>Next: Launch
    Next-->>Tree: Completed
    Tree->>Child: 输入和输出仅写入 contexts
    Note over Parent,Child: 不再生成 result，不触发父节点调度
```

`delivered` 的一次性范围是节点与父节点之间的交付关系，不是可重复使用的消费确认位。后续 job 即使产生相同内容，也不会形成第二次交付。

`children` 保留历史子节点。父节点等待时必须忽略已交付子节点，否则这些节点执行后续任务时进入 `Running`，会错误阻塞父节点。

已交付子节点仍可创建自己的工具子节点。每个新子节点具有独立的 `delivered = false`，不受祖先节点已交付状态影响。

### 消息演变示例

`U1`、`U2` 表示两批用户输入，`Q1` 表示工具请求，`R1` 表示响应，`A1` 表示最终答案。下表中的节点为根节点。

| 时刻                    | `contexts`     | `task_pending` | `pending` | `phase`  |
| ----------------------- | -------------- | -------------- | --------- | -------- |
| U1 启动                 | 空             | U1             | 空        | Running  |
| 执行期间收到 U2         | 空             | U1             | U2        | Running  |
| LLM 返回 Q1             | U1             | Q1             | U2        | Awaiting |
| 领取 R1 并继续 LLM      | U1             | Q1、R1         | U2        | Running  |
| 返回 A1，启动下一项任务 | U1、Q1、R1、A1 | U2             | 空        | Running  |

若该节点是尚未交付的子节点，最后一步改为：归档 U1、Q1、R1、A1，保存首次 `result`，清空 `task_pending`，U2 继续保留在 `pending`，节点处于 `Done`。父节点领取后，U2 才开始执行。

## 后台工具时序

后台调用的协议响应与实际完成结果用途不同：

- 分派时生成的后台标记是当前工具请求的 `ToolCallRes`，写入父节点 `task_pending`。
- 实际完成后的首次结果由父节点领取，经 `to_text_content(Role::User)` 转为普通消息，写入父节点 `pending`。

两者不能作为同一个 `call_id` 的两条 Tool 响应同时写入父节点历史。

```mermaid
sequenceDiagram
    participant Tree
    participant Parent as 父节点
    participant Child as 后台子节点
    participant LLM as 父 LLM job
    Tree->>Parent: task_pending 保存 ToolCallReq
    Tree->>Parent: task_pending 追加后台标记响应
    Tree->>Child: spawn detached 子节点
    Note over Parent,Child: 父节点不等待后台任务完成
    Tree->>LLM: 消费请求与后台标记
    Child-->>Tree: 首次任务完成
    Tree->>Child: 保存首次 result
    Tree->>Child: 领取 result，delivered = true
    Tree->>Parent: 转为 User 文本后追加到 pending
    Note over Parent: 正在运行的 task_pending 保持不变
    LLM-->>Tree: 当前工具链返回最终输出
    Tree->>Parent: 完成归档
    opt 父节点没有待交付 result
        Tree->>Parent: 后台消息等 pending 移入 task_pending
        Tree->>LLM: 开始下一项任务
    end
```

模型选择 `approval = true` 的后台调用先创建待审批节点，并向父节点写入后台标记；审批通过后转入后台执行，父节点不等待。被拒绝时，错误结果按后台结果规则转为父节点 `pending`，作为下一次运行的输入。工具开启 `approval` 且本次调用省略该参数或传入 `false` 时，仍可后台执行。

## 恢复与持久化边界

### 恢复入口与判定

恢复输入通过 `AgentHandle::restore` 提供。该方法用给定的节点集合覆盖全部树节点，随后逐个处理 `Recovered`。`restore` 只在树静止时接受，否则返回 `CoreError::Denied`；静止的判定与 `TreeEvent::Sealed` 相同：没有节点，或全部节点为终态且不存在排队输入和未领取结果。`restore` 以传入节点为准。正在执行的节点因此不会被 `restore` 覆盖。

Host 槽位不经过树，由 `AgentHandle::set_builtin`、`AgentHandle::set_module`、`AgentHandle::set_mcp` 分别替换，传入 `None` 表示清空。这些方法不要求树静止：Agent 用 `Arc::make_mut` 修改自己的 `Router`，没有任务持有旧 Router 时原地更新，否则先复制再修改。已构建的任务继续使用构建时的 Router 与 Host，后续构建的任务使用新配置。生产 mod 与 MCP Host 的组装由调用方负责。

`Tree::restore` 校正节点及 job 计数器，并清除旧 `job`。旧进程的任务已经不存在，不能将旧 job 标识视为仍在执行的证明。其他节点数据保持恢复时的值。

| 恢复状态                         | 行为                                                 |
| -------------------------------- | ---------------------------------------------------- |
| 已经有新 `job`                   | 不重复启动；可能已被先前恢复事件或父节点领取行为启动 |
| `Running` 且 `task_pending` 非空 | 使用原输入分配新 job 并重新执行                      |
| `Running` 且 `task_pending` 为空 | 产生缺失输入失败，不以 `pending` 冒充原执行输入      |
| `Awaiting`                       | 领取已有子结果并等待剩余响应，不重复创建工具子节点   |
| 终态且结果待领取                 | 尝试通知父节点领取；领取前自身后续任务保持排队       |
| 终态且无待交付结果               | 根据已有输入继续正常调度                             |
| `Suspended`                      | 使用保存的输入重发审批通知，不启动调用               |

缺失执行输入失败后，失败结果和后续输入仍遵守正常交付规则。根节点没有交付阻塞，因此可能在记录失败后启动下一批 `pending`；这不是重放原任务。

```mermaid
sequenceDiagram
    participant Snapshot as 节点恢复数据
    participant Agent
    participant Tree
    participant Job
    Snapshot->>Agent: AgentHandle::restore 节点集合
    loop 覆盖全部节点
        Agent->>Tree: restore
        Tree->>Tree: 校正 ID 并清除旧 job
    end
    loop 逐个节点恢复
        Agent->>Tree: Recovered(node)
        alt 已分配新 job
            Tree-->>Agent: 无需重复启动
        else Running 且输入完整
            Tree->>Tree: 保留 task_pending，分配新 job
            Tree-->>Agent: Launch
            Agent->>Job: 使用原输入副本重试
        else Awaiting
            Tree->>Tree: 领取已有子结果并检查响应
            opt 响应齐备
                Tree-->>Agent: Launch 父节点后续 job
            end
        else 终态且结果待领取
            Tree->>Tree: 按一次性交付规则推进父子节点
        else Suspended
            Tree-->>Agent: ApprovalRequested
        end
    end
```

恢复运行态工具时，按当前 Router 核对输入并使用保存的业务参数重试。`Tool.approval` 仅允许模型按次申请审批，不使运行态节点重新挂起；待审批节点仍按原状态重新发布审批请求。`call_id` 保持不变，运行实例使用新的 `job`。重试可能重复外部副作用，本设计不保证跨重启恰好执行一次。

父节点领取结果后尚未完成自身 job 时，结果已存在父节点 `task_pending`，子节点 `delivered` 已为 `true`。恢复父节点只需重用当前输入，不再次向子节点索取结果。

### 持久化要求

当前代码提供节点恢复入口，尚未实现数据库快照写入。未来存储实现必须保持以下更新的一致性：

- 新任务开始：`pending → task_pending` 的移动与执行状态更新。
- job 完成：输入归档、输出归档、`result` 设置、状态更新及 `job` 清除。
- 工具分派：父节点保存工具请求、子节点创建及父节点 `Awaiting` 状态。
- 结果交付：子节点 `result` 清除、`delivered = true` 与父节点对应队列写入。

例如，若保存了子节点已交付，却没有保存父节点收到的消息，恢复时将丢失结果；反向部分保存则可能重复交付。

恢复不依赖额外执行输入副本、消费范围记录或结果版本表。`task_pending` 保存当前输入，`pending` 隔离后续输入，`result` 和 `delivered` 约束首次交付。

## 失败、暂停与取消

### 失败和旧事件过滤

任务构建失败与执行失败都通过 `Failed` 返回 Tree。当前输入和失败消息归档，节点进入 `Failed`；存在父任务关联时构造对应工具失败响应，避免父节点永久等待。

带 job ID 的 `Completed`、`Failed` 和 `Partial`，仅在节点为 `Running` 且 `node.job` 匹配时处理。已结束、取消或重试前的旧 job 事件不能覆盖新状态。

`Partial` 只发布增量通知，不提前归档输入，也不完成结果交付。

### 工具审批

`Suspended` 仅用于待审批的工具节点与能力子节点。宿主订阅 `ApprovalRequested` 查看节点 ID、调用 ID 与待执行的参数或内容，回复时回传同一节点 ID 与调用 ID。`approve(node, task_id)` 使用原输入启动一次，`deny(node, task_id, reason)` 不启动 job，直接向父节点交付错误结果。节点处于 `Suspended` 且 `task_id` 与保存的调用 ID 一致时才接受回复；已处理节点因相位不再是 `Suspended` 而忽略重复回复，调用 ID 不一致的回复同样被忽略。审批身份只由节点 ID 与调用 ID 决定，恢复前后相同的一对标识按同一待审批调用处理。取消待审批节点不产生 `Stop`。两种审批方法的成功返回表示事件已入队，后续状态通过订阅通知观察。

### 取消时序

```mermaid
sequenceDiagram
    actor Caller as 调用方
    participant Agent
    participant Tree
    participant Child as 子节点
    participant Parent as 目标节点
    participant Jobs
    Caller->>Agent: Abort(node)
    Agent->>Tree: reduce(Abort)
    Tree->>Tree: 计算子树后序遍历
    Tree->>Child: 先终止未结束子节点并生成取消结果
    Tree->>Parent: 收集终态子结果
    Tree->>Parent: 为未配对请求补 aborted 响应
    Tree->>Parent: 当前输入和取消输出归档
    Tree->>Parent: 保留后续 pending，设置 Aborted
    Tree-->>Agent: PhaseChanged 与 Stop 效果
    Agent->>Jobs: stop(node, job)
    Jobs->>Jobs: 取消对应运行实例
    Note over Parent: 已交付节点不再生成对父 result
```

取消遵循以下规则：

- 子树按后序处理，先子节点后父节点，使父节点可以收集取消结果。
- 归档当前 `task_pending`，后续 `pending` 保留。
- 等待工具的节点为缺失响应补充 `aborted`，保留已有响应。
- builtin/MCP 直接生成对应调用的取消响应，不为自身同一调用再补第二条响应。
- 未交付子节点的取消结果仍可被父节点领取；已交付节点只记录自身取消历史。
- 取消当前任务不删除排队任务。首次取消结果被父节点领取后，子节点可按正常规则执行排队输入。
- 取消目标子树时，内部收集结果不立即重新启动该子树中的节点。

原先混用 `pending` 时，取消需要从中取走当前工具请求与响应，并保留其他输入。采用本文的数据分离后，当前工具请求与响应位于 `task_pending`，取消消费该字段，整体保留后续 `pending`。当前实现不迁移旧数据中混入 `pending` 的在途工具消息；恢复数据必须符合新的字段职责。

当前 `Abort` 入口对终态目标直接返回，因此不提供对已结束父节点继续取消所有仍运行后代的行为。可接收后续输入的能力节点仍可按正常规则调度；一次工具调用的节点不接受新的执行参数。

`AgentHandle::shutdown` 取消 Agent 和运行任务，不执行逐节点 `Abort` 归档，两者不能等同。若随后从保存的运行态节点恢复，仍按[恢复入口与判定](#恢复入口与判定)处理。

## 事件、效果与静止判定

| 输入事件    | Tree 的主要行为                                    |
| ----------- | -------------------------------------------------- |
| `Enqueue`   | 追加 `pending`；节点允许执行时尝试开始新任务       |
| `Approve`   | 节点 ID 与调用 ID 匹配时启动待审批子节点           |
| `Deny`      | 拒绝匹配的待审批子节点，不执行调用并返回错误结果   |
| `Completed` | 校验 job，归档本次输入，进入工具等待或最终结束流程 |
| `Failed`    | 校验有效执行，归档失败并参与首次交付               |
| `Partial`   | 校验 job 后发布增量通知                            |
| `Abort`     | 后序取消目标子树，归档当前任务并产生停止效果       |
| `Recovered` | 根据恢复字段重试、等待、交付或保持暂停             |

| 执行效果             | Agent 的行为                                                          |
| -------------------- | --------------------------------------------------------------------- |
| `Launch { node }`    | 为根节点确定路由，读取当前 job 和输入副本，构建任务并交给 Jobs        |
| `Stop { node, job }` | 取消对应运行实例                                                      |
| `Publish(TreeEvent)` | 发布节点、状态、增量或静止通知；终态相位先补发 `Done`；广播并写入日志 |

`AgentHandle::subscribe` 返回 `broadcast::Receiver<TreeEvent>`，每个订阅者各自收到一份广播副本。落后超过容量的订阅者收到 `Lagged`，最旧的事件被丢弃。

`Tree::is_quiescent` 要求所有节点同时满足：

```text
phase 为终态
pending 为空
task_pending 为空
result 为空
```

因此，所有 job 停止不一定意味着树静止：排队输入或尚未领取的结果都使其不静止。`Suspended` 不是终态，也不满足静止条件。

一次 `reduce` 使树从非静止变为静止时，产生 `TreeEvent::Sealed`。该事件表示当前工作已经处理完，不代表树不可再次接受输入。

节点经 `finish_job` 进入终态时，Tree 只发布 `TreeEvent::PhaseChanged`。`TreeEvent::Done` 由 Agent 在执行 `Publish` 时生成：相位为 `Done`、`Failed` 或 `Aborted` 的 `PhaseChanged` 之前，先广播同一节点的 `Done`；`content` 取节点归档到 `contexts` 末条的输出，因此不包含为交付父节点而生成的工具结果包装。没有订阅者时跳过生成，节点输出不被复制。根节点的结果不写入 `result`，其最终输出由 `Done` 通知给出。已处于终态的节点重复结束或再次取消不产生 `PhaseChanged`，因此也没有 `Done`。

## 实现索引与维护检查

| 文件与方法                                                | 对应职责                                     |
| --------------------------------------------------------- | -------------------------------------------- |
| [tree.rs](core/agent/src/tree.rs) 的 `Node::take_pending` | 移动、排序及合并下一批输入，保持结构化内容   |
| 同文件的 `Node::finish_job`                               | 归档当前输入和输出，按交付状态设置首次结果   |
| 同文件的 `Node::take_result`                              | 一次性领取结果并永久设置 `delivered`         |
| 同文件的 `Tree::restore`                                  | 覆盖全部节点、校正 ID、清除旧 job            |
| [reduce.rs](core/agent/src/tree/reduce.rs) 的 `completed` | 区分工具链继续与最终结束                     |
| `tools.rs` 的 `build_plan`                                | 解开模型信封并为各工具调用生成决定           |
| 同文件的 `collect_results`                                | 将同步结果送入当前输入、后台结果送入后续输入 |
| 同文件的 `resume`、`start_round`                          | 检查阻塞条件、准备当前输入并启动 job         |
| 同文件的 `abort_node`、`reenter_parent_if_ready`          | 取消归档及未交付节点的父节点推进             |
| [handler.rs](core/agent/src/handler.rs) 的 `launch`       | 组装请求副本并以可变借用交给 Router 构建     |
| [router.rs](core/agent/src/router.rs)                     | 按名称解析来源并构建实际任务                 |
| [jobs.rs](core/agent/src/jobs.rs)                         | 异步执行、事件返回和运行实例取消             |

变更实现时，应优先验证以下行为：

- 执行期间新增输入留在 `pending`，不混入当前工具链。
- 未领取结果阻止节点下一轮执行。
- 已交付子节点后续输出不再交付，也不唤醒父节点。
- 已交付子节点即使再次运行，也不阻塞父节点。
- 后台实际结果仅进入父节点 `pending`，不重复生成工具响应。
- 恢复使用原 `task_pending`，不重复 spawn，不重复启动已分配新 job 的节点。
- 原始工具参数和文件输入在请求组装中保持结构化形式。
- 取消保留后续输入，并为当前未配对工具请求补齐取消响应。

对应回归用例位于 `tree/reduce.rs` 和 `handler.rs` 的内部测试模块。可使用以下命令验证实现：

```bash
cargo test -p wind-agent
cargo test --workspace --no-fail-fast
```

Agent 通过 Mod 注册的调用方执行 MCP 工具，不负责实现网络传输、启动 MCP 服务或加载 JS 引擎。数据库持久化不在当前实现范围内。
