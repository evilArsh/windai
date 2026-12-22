# Session execution and recovery in the `agent` crate

The `agent` crate runs multi-turn conversations on Tokio. Each session owns a `Tree` of execution nodes. The root node runs the main conversation. Each `Step::Spawn` in a model's call plan creates a child `Node` that runs another model or an external tool.

A **turn** is one task on a node. A model turn usually begins with a user message and ends with a final assistant reply or cancellation. A **job** is one dispatched model request or tool invocation. A single model turn can span several jobs as the model requests tools, receives results, and processes additional input.

For a saved session, start with [Rebuilding nodes and turns](#rebuilding-nodes-and-turns). To interpret a snapshot, see [Turn boundaries and reverse lookups](#turn-boundaries-and-reverse-lookups) and [Determining the recovered state](#determining-the-recovered-state). To trace a missing message, see [Effects of missing messages](#effects-of-missing-messages) and [Effects of missing node records](#effects-of-missing-node-records).

## Architecture and data flow

The `Agent` event loop serializes changes to the tree. An `Event` is an input to the state machine, such as a queued task, an approval, or a job completion. `Tree::reduce` applies the event, broadcasts observable entries called `Context` records, and returns instructions called `Effect` values.

```mermaid
flowchart TD
    client["Client"] -->|AgentHandle| queue["Command channel"]
    queue --> loopAgent["Agent event loop"]
    loopAgent -->|Event| tree["Tree"]
    tree -->|Context| client
    tree -->|Effects| loopAgent
    loopAgent -->|Record| logFile["Session log"]
    loopAgent -->|Build job| router["Router"]
    loopAgent -->|Dispatch or stop| jobs["JobDispatcher"]
    jobs --> model["ModelJob"]
    jobs --> tool["ToolCallJob"]
    model -->|Events| queue
    tool -->|Events| queue
```

The loop handles three effects. `Launch` asks the router to build a job and the dispatcher to run it. `Stop` cancels a specific job. `Record` appends an entry to the session log. If job construction fails, the loop passes the failure directly to the state machine. Running jobs send deltas, completions, and failures through the command channel.

### From a live event to a model request

The in-memory tree determines what a running session can do next. Each node keeps its accepted messages and system prompts in an ordered history called `Contexts`. A `Context` describes one event. Its `data` field holds the event kind (`Kind`), which determines whether the event enters the history, the log, or only the live event stream.

A message has a role and an ordered list of content blocks. A `ToolCallReq` block requests a tool invocation. A `ToolCallRes` block carries its result. The model supplies a `call_id` that connects the two blocks.

```text
Live execution
  Agent::apply
  ├─ Tree::reduce
  │  └─ Tree::emit for a recordable event
  │     ├─ Append Message or Prompt to the owning node's Contexts
  │     ├─ Broadcast the Context to live subscribers
  │     └─ Return Effect::Record
  └─ Process effects in order
     ├─ Record → Log::append
     └─ Launch → build a job with the node's current history

Restart
  Log::iter → fold
              ├─ Spawn            → create the node and inherit any history
              ├─ Message / Prompt → restore the entry on its owning node
              └─ settle           → determine the phase and root model
  Tree::restore → install the recovered nodes and wait for input

Each model request
  ModelJob::request → Contexts::messages() → adapter → request body
```

For a new task, the tree records the input in memory before the loop attempts to write it. A subscriber can observe the message even if its log write fails. The loop still processes the launch and later records. On restart, only readable records can contribute to the recovered tree.

See [events and effects](../crates/agent/src/tree/event.rs), the [event loop](../crates/agent/src/handler.rs), and the [state machine](../crates/agent/src/tree/reduce.rs).

## Opening a session

Register models with `Router::model` and external tool hosts with `Router::tool_host`. A tool host implements `ToolHost` to list and execute tools.

[`AppRegistry::builtin`](../crates/guide/src/app.rs) registers the [node tools](../crates/guide/src/nodes.rs) and other built-in hosts. It selects built-in help pages from the registered resource types. Before calling `AppRegistry::open`, use `registry.register_page` to add pages and `registry.guides()` to inspect them.

`AppRegistry::open` consumes the registry and returns an `Allocator` and a shared [`GuideRegistry`](../crates/guide/src/registry.rs). Each topic has its own router. Tool factories registered with `register_source` receive the shared guides and the topic context. The application and all topics see the same pages, even when they enable different Mods. A plain `Allocator::open` creates topics without tool hosts.

`AgentOptions` takes a task source (`source`), a session file path (`session`), and a cancellation token (`cancel`). A `TaskSource` supplies the current router and optionally prepares resource prompts. A standalone agent can pass `Arc::new(router)` as its source. A **topic** groups sessions that share a working directory and settings. Its sessions share the topic's source, which reflects changes to enabled models, tools, and resources.

```text
Standalone session
  Agent → Tree → Router implementing TaskSource

Sessions in one topic
  Agent A → Tree A ─┐
                    ├─→ shared topic Source
  Agent B → Tree B ─┘   ├─ router()  → current models and tool hosts
                        └─ prepare() → prompts for the requesting node's history
```

`Agent::new` synchronously reads the log, restores the tree, opens the log for appends, and returns the agent and a cloneable `AgentHandle`. Subscribe before spawning the loop to receive the first live events. Keep the join handle to wait for shutdown.

```rust
use agent::context::Context;
use agent::handler::{Agent, AgentHandle, AgentOptions};
use tokio::{sync::broadcast, task::JoinHandle};

fn open_session(
    options: AgentOptions,
) -> (AgentHandle, broadcast::Receiver<Context>, JoinHandle<()>) {
    let (agent, handle) = Agent::new(options);
    let events = handle.subscribe();
    let runner = tokio::spawn(agent.run());
    (handle, events, runner)
}
```

Use `Agent::read_snapshot(path)` to inspect a saved session without starting the event loop.

### Submitting input and handling approvals

- `enqueue(None, input, config).await` submits a task to the root. The input must be a `Role::User` message with a nonempty content array and no `ToolCallReq` items. The optional `config` map overrides settings for the request that consumes the input.
- `append_prompt(node, prompt).await` queues a system or user prompt for the next batch of tasks. A prompt alone does not start a request.
- Both methods fall back to the root for a missing or unknown node ID and create the root if necessary. External tool nodes and nodes waiting for approval ignore both commands.
- `subscribe()` returns a receiver for future `Context` entries. Use `context.node` to group events by node. `Kind::Message` carries a complete message and `Kind::Phase` reports a transition.
- On `Kind::Approve { call_id, tool, args, options }`, call `approve(node, call_id).await` or `deny(node, call_id, reason).await` with the **child node ID** from the entry. The `tool` field contains the full structured address (`ToolId`) of the proposed model or external tool. The decision takes effect only if the child is still `Suspended` with the same call ID.

These async commands return once the loop has processed them. Jobs run independently. The command channel holds 1,024 entries and senders wait when it fills. A stopped agent or closed channel yields `CoreError::Closed`. The broadcast channel retains 256 entries. A slow subscriber can receive `RecvError::Lagged` and use `snapshot().await` to refresh its view. The log cannot recover missed streaming deltas or phase changes.

### Inspecting and stopping work

A root in `Done` can still have active background children. Use the [task APIs](../crates/agent/src/handler/tasks.rs) to distinguish completion of a turn from completion of the session's work.

| Operation | Behavior |
| --- | --- |
| `node(id).await` or `snapshot().await` | Read a clone of one node or all nodes. An unknown ID passed to `node` returns `CoreError::Denied`. |
| `tasks().await` | Return a `TaskSnapshot` for node, ancestor, and subtree queries. |
| `wait_background(id, timeout).await` | Wait for a background node to finish. A timeout returns its current task result with `timed_out` set and leaves the job running. |
| `cancel(id).await` | Abort an active subtree. A terminal target returns `AlreadyFinished` even if a background child is busy. |
| `cancel_task().await` | Cancel active work across the tree and keep the event loop open for new input. Both cancellation methods return a `CancelReport` with the status and affected IDs. |
| `shutdown_if_idle().await` | Close the session only if the tree has no busy nodes. Return whether shutdown started. |
| `shutdown()` | Signal session cancellation, including background work. `is_stopped()` checks the token and command channel. Await `runner` to confirm that the loop has processed shutdown and waited for its jobs. |

Cancelling an active subtree stops its jobs and discards queued tasks and prompts. Cancelling all active work with `cancel_task()` leaves the session open without resuming the parent.

## Node lifecycle

A node's [phase](../crates/agent/src/tree/phase.rs) describes the current turn. `Suspended` means the node needs a decision before it can start. `Awaiting` means a model has issued a call plan and must account for its synchronous calls before continuing.

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Suspended : Approval required
    Idle --> Running : Input ready
    Suspended --> Running : Approved
    Suspended --> Done : Denied or failed
    Running --> Awaiting : Calls
    Awaiting --> Running : Resume
    Running --> Done : Reply or failure
    Idle --> Aborted : Shutdown
    Running --> Aborted : Cancel
    Awaiting --> Aborted : Cancel
    Suspended --> Aborted : Cancel
    Done --> Running : New turn
    Aborted --> Running : New turn
```

`Done` and `Aborted` are terminal for the turn. A **terminal reply** is an assistant message whose stop reason differs from `ToolCalls`. Check `Node::outcome()` to distinguish success, failure, denial, and cancellation. `Tree::is_quiescent()` returns true when no node is `Running`, `Awaiting`, or `Suspended`.

### Identifiers and history

| Identifier | Scope |
| --- | --- |
| `NodeId` | One node in the session tree. |
| `turn_id` | One task on a node. A new independent task receives a fresh `TurnId`. Every continuation of the task keeps it. |
| `by_turn` | The parent turn that dispatched a child's first turn. It is absent on root turns and later independent child turns. |
| `call_id` | One model-issued call. Its request, child routing information, approval decision, and result use the same ID. |
| `JobId` | One dispatch. The tree accepts deltas, completions, and job-specific failures only while the node is `Running` with that job ID. |
| `Context.id` | One entry, including a prompt, approval request, phase change, delta, message, or fault. |

The [tree](../crates/agent/src/tree.rs) assigns the first turn ID when it creates a node, before approval or dispatch. Each `Context` carries its own `id`, the owning `node`, the turn identifiers, and a timestamp `at` in Unix milliseconds. The [node](../crates/agent/src/tree/node.rs) keeps pending tasks and prompts separate from the history.

```text
Node
├─ parent, children      links in the execution tree
├─ spawn                 routing target, call ID and options when present
├─ turn, phase, job      current task, execution state and active dispatch
├─ pending               tasks and prompts waiting to be consumed
└─ contexts              ordered Vec<Context> shared through Arc<Contexts>
   ├─ inherited prefix   original node and turn IDs
   └─ local history      this node's prompts and messages in execution order
```

[Serialized nodes](../crates/agent/src/tree/report.rs) expose `node_id`, `children`, `phase`, `background`, and `created_at`. The creation time comes from the `Spawn` entry's `at` field. See [Reading node history](#reading-node-history) for the scope of each history query.

### Queued input and continuation

When a model requests calls, the parent records the assistant message with `StopReason::ToolCalls` and enters `Awaiting`. It can send another model request in the same turn once every synchronous child dispatched by that turn has finished. A synchronous child waiting for approval blocks this **continuation**. Background children and children that have moved on to independent turns do not block it.

Before continuing, the parent records the tool results and combines queued tasks in arrival order into one user message. The turn keeps its `turn_id` and `by_turn`. If the model gives a final answer instead of requesting calls, queued tasks start a new turn.

Prompts remain pending until a task arrives. The task source can prepare a full system prompt or a user-level resource update from history. System prompts enter history as separate `Kind::Prompt` entries.

Each user `Kind::Message` stores the task content in `data` and any user-level prompt blocks in `prompts`. The resource update comes first, followed by queued user prompts in arrival order. The `updates` field records which resources changed. Consumers can read the task through `Context::message_data()` and the prompt blocks through `Context::prompts()`. When building a model request, `Contexts::messages()` prepends these blocks to the task in a single user message and leaves the stored entry unchanged.

The following example shows where two queued tasks become one stored input. Each bracketed list represents the ordered content blocks of one message.

```text
Pending during a tool call
  Task ["task"] → Prompt ["hint"] → Task ["detail"]

Tree::resume consumes the queue after the tool result
  User
  ├─ data.content    ["task", "detail"]
  ├─ prompts         ["resource update", "hint"]
  └─ updates         changes to the resource digests

Contexts::messages() emits one user message
  ["resource update", "hint", "task", "detail"]
```

Pending items have no log records until the tree consumes them. Once recorded, the user message, its attached prompt blocks, and its resource updates survive or disappear together. A separate system prompt has its own record.

## Models, tools, and call plans

### Routing and naming

The [router](../crates/agent/src/router.rs) identifies each model and external tool with a [`ToolId`](../crates/agent/src/tools.rs) composed of `host_source`, `source`, `server_name`, and `tool_name`, in that order. Models use the reserved host `agent` and the server `model`. For example, the model `chat` from `demo` has the full name `agent_m_demo_m_model_m_chat`.

The router escapes each period as `_d_` and joins the parts with `_m_`. For example, `gpt-6.2` becomes `gpt-6_d_2`. Each escaped part must be nonempty and contain only ASCII letters, digits, underscores, or hyphens. Decoding must reproduce the original four parts. The router rejects invalid model addresses at registration and skips invalid or duplicate tool declarations. Duplicate model names within a source, duplicate host sources, and hosts claiming `agent` produce `ToolNameConflict`.

[Names exposed to the model](../crates/agent/src/router/names.rs) are limited to 64 bytes. For longer names, the router replaces the first three parts with a shared 16-digit hexadecimal alias. If the name still exceeds the limit, the router adds a second alias for the full name and truncates the escaped tool name.

`RequestTools::decide` resolves the returned name using the mapping captured for that request. The parent's assistant message preserves the name exactly as returned by the model. Approval, execution, and replay use the resolved `ToolId`. The session log therefore needs no alias table.

When the root needs a model or its previous choice becomes unavailable, the router randomly selects a language model with a nonempty API key. If none qualify, it considers all models with a key. A child model call fails if the requested model is unavailable.

The tree selects a model when it consumes queued tasks. The user entry records the target in `model` before the request starts, including for a child awaiting approval. If no root model is available, the tree still records the user input and leaves `model` empty. A model ID consists of the registered source and model name.

```text
Tree::resume → select root target or retain the delegated target
             → record User with the target model when consuming input
             → Launch { node, config }
Agent::launch → read the node's target and the task source's current router
              ├─ target available   → build the job for that target
              └─ target unavailable → record a failure
```

The root checks its selection again on a continuation, even when there is no new user input. The same turn can therefore contain replies from several models. Each model reply identifies the model that produced it and its adapter. Locally generated failure, denial, and cancellation messages carry no model ID.

### Arguments and validation

At the start of each model job, `Router::prepare_tools` captures the available declarations, input schemas, and supported scheduling options. The same snapshot determines how the agent interprets calls in the response. The model sends `call_arguments` as a JSON string. For a command tool that supports approval, the decoded object could look like this.

```json
{
  "params": { "command": "pwd" },
  "options": { "mode": "sync", "approval": true }
}
```

| Field | Default | Meaning |
| --- | --- | --- |
| `params` | Required | External tools accept arguments according to their input schema. Models take a nonempty array of `Content` items. The router preserves audio, files, and images and combines the remaining items into one text block. |
| `options.mode` | `"sync"` | Use `"background"` to let the parent continue before the child finishes. |
| `options.fork` | `false` | Inherit history preceding the dispatching turn's first user message. |
| `options.approval` | `false` | Suspend the model or tool call until the caller approves or denies it. |

`RequestTools::plan` processes `ToolCallReq` items in response order. Each becomes a `Step::Spawn` or `Step::Deny`. An unknown tool, malformed arguments, invalid model input, or an unsupported nondefault option denies that call. [`ToolArg` and `CallOptions`](../crates/agent/src/tools/options.rs) reject unknown fields. The host validates external tool parameters during job preparation.

The tree checks that call IDs are nonblank and unique within the response and that each approval step refers to a request in the response. A failed plan check fails the node. An individual `Step::Deny` records a fault and a tool response on the parent, allowing the remaining steps to proceed.

### Recording a delegated task

A [planned call](../crates/agent/src/tree/spawn.rs) (`Spawn`) contains a prepared input message and routing information (`SpawnInfo`). The routing information consists of a structured `ToolId`, a call ID, and scheduling options. Only the root has no caller. The tree records the parent relationship and routing information in a `Spawn` entry and stores the input in the child's history.

`ToolId::is_model()` identifies the reserved model host even if the model is no longer available. This selects the model execution path for both language and OCR models. The adapter determines which capabilities the model supports.

- A model child prepares the current prompts and records the proposed task as a user message. The approval dialog reads the task directly from `data`.
- An external tool child records a tool message containing a `ToolCallReq` block with the call ID, tool name, and JSON arguments. The tool host receives these arguments and, when requested, the inherited history preceding this message.

The tree records these entries before deciding whether to suspend the call. Approval launches the prepared task once. Denial or cancellation appends an assistant reply with `StopReason::Denied` or `StopReason::Aborted`. In either case, the transcript retains the input and inherited history. If a new task is submitted to the model child, the next model request includes this history and the terminal reply. A subsequent fork can inherit them as well.

### Synchronous and background results

Every entry in a child's first turn carries the dispatching parent turn's ID in `by_turn`. Only that first turn delivers a result to the parent. A new task submitted to a finished model child gets a fresh `turn_id` and clears `by_turn`.

Suppose parent turn `t1` issues two synchronous calls in one assistant message. Call `a` delegates to a model and call `b` runs an external tool. The branches show which child handles each call. Each node stores its own sequence of messages.

```text
Node 1 · turn t1
├─ User
├─ Assistant · ToolCalls(a, b)
│  ├─ a → Spawn node 2 · turn t2 · by_turn=t1
│  │      └─ User → Assistant End
│  └─ b → Spawn node 3 · turn t3 · by_turn=t1
│         └─ Tool [ToolCallReq(b)] → Assistant End
├─ Tool [ToolCallRes(b)]
├─ Tool [ToolCallRes(a)]
└─ Assistant End
```

The two `Tool` roles for call `b` serve different purposes. Node 3 reads its arguments from its own `ToolCallReq`. Node 1 receives a separate `ToolCallRes` for its next model request. The results can arrive in either order. The common `by_turn` identifies the waiting parent turn, and each `call_id` identifies the request satisfied by one result.

**Synchronous delivery** requires the parent to be `Awaiting` in the turn identified by `by_turn`. The parent records a tool response under the original `call_id`. A single external `ToolCallRes` retains its JSON value. A model child's output becomes text.

**Background delivery** immediately gives the parent a tool response containing `node_id`, `call_id`, `"background": true`, and a status of `running` or `suspended`. When the child finishes, the tree converts its output to user text and queues it on the parent as `Pending::Task`. The parent consumes it with other queued input at the next continuation or starts a new turn if it has already finished.

### Inherited history

With `options.fork` enabled, the child inherits the parent's history up to, but excluding, the first user message of the dispatching turn. The inherited entries include any system prompts immediately preceding that message and retain their original node, entry, and turn IDs. External tools can read this history from `CallCtx` extensions.

```text
                                     First user message of turn p1
                                     ↓
Parent   User → Assistant → System ┆ User → Assistant ToolCalls(a)
         └──── copied prefix ──────┘
Child    User → Assistant → System ┆ User → Assistant End
         └── owned by the parent ──┘ └─ turn c1, by_turn=p1
```

The parent ID and `by_turn` fix the boundary even if the parent begins another turn before approval. Recovery computes the prefix from the parent history available when it reads the child's `Spawn`. If the specified turn has no visible first user message owned by the parent, the child inherits nothing. A later parent record cannot retroactively extend that prefix.

## Jobs, streaming, and failures

The [job dispatcher](../crates/agent/src/jobs.rs) spawns one Tokio task per job and indexes cancellation tokens by `(NodeId, JobId)`. `Stop` cancels the matching token. Session shutdown signals cancellation, aborts unfinished nodes, and waits for the tracked tasks to exit. The dispatcher does not convert job panics into `Event::Failed`.

### Model requests

A [model job](../crates/agent/src/jobs/model.rs) selects a provider adapter with `ai::adapter_of`. The adapter builds the request body from the model configuration, `Contexts::messages()`, and the tool declarations for this request.

Configuration overrides replace top-level keys. A **module** supplies the base model configuration and request rules. The [topic source](../crates/topic/src/source.rs) applies topic settings over the module configuration at registration. The optional `enqueue` map (`Option<Map<String, Value>>`) has the highest priority. When tasks merge, later values win.

The agent passes these per-request overrides through `Effect::Launch`. They apply only to the request consuming that input and are never saved to node history or the log. Continuations and child requests use their own configuration at dispatch.

The router compiles [request rules](../crates/agent/src/rule.rs) from the JSON array in `rule_str` during registration. Invalid rules prevent registration. Rules can read the merged settings through `$ctx.config` and modify the JSON body before transmission. An evaluation error fails the job.

### Streaming and usage

Language models default to streaming. Set `"stream": false` to disable it. After rules run, the job uses `once_stream` only when the JSON body has `"stream": true`. All other requests use `once`.

[`BlockAbsorb`](../crates/agent/src/block.rs) maps provider item indices and content types to stable block indices. It accumulates text, reasoning, audio, and call arguments and merges metadata. The job batches pending changes on a 50 ms timer and flushes remaining changes when the stream ends. `Event::Delta` carries the node ID, job ID, and changes. On success, `Event::Completed` delivers the complete message with the model identity and adapter type. Failure or cancellation can leave visible deltas without a completed model response.

`Message.meta.usage` holds the provider's usage for one request. `Node::latest_model_reply()` returns the node's latest completed model reply, including one that requested tools. It excludes inherited replies. If that reply lacks usage data, the built-in `usage` tool returns `None`.

### External tool jobs

A [tool job](../crates/agent/src/jobs/toolcall.rs) builds a `ToolRequest` from the last three address parts and the arguments. `ToolHost::prepare` validates the request and supplies a timeout. The deadline starts after preparation. `CallCtx` carries the node ID, call ID, cancellation token, deadline, and extensions. `Agent::with_session` makes the topic and session IDs available to tool jobs.

The job consumes the stream from `ToolHost::call(request, ctx)`. It publishes `ToolDelta` batches on a 50 ms timer or when a batch reaches 128 items or 64 KiB of text. `ToolChunk::Finish` supplies the final JSON value for `ToolCallRes`. A timeout or a stream that ends without a result fails the job. On a [job error](../crates/agent/src/error.rs), the tree emits a `Fault` and records an assistant message with `StopReason::Failed`.

## Reading node history

The [history implementation](../crates/agent/src/context.rs) exposes two views of the same ordered entries. `Contexts::entries()` borrows the stored records, including incomplete tool exchanges and their model metadata. `Contexts::messages()` builds a fresh list of messages for the model, combines attached prompts with user content, and filters tool exchanges. Building a request leaves the stored records intact.

### Turn boundaries and reverse lookups

The session log can interleave records from several nodes. Within one node, messages belonging to a given turn form one contiguous run when system prompts are skipped. Each independent task gets a fresh ID. A continuation keeps the current ID. Inherited records occupy a single prefix.

```text
Turn IDs of one node's messages, in order
  Live       A A   B B B B   C C
  Readable   A A   B     B   C
  Recovered  A A   B B       C
```

Deleting records can shorten a run or remove it entirely. It cannot move a message from B past a message from C. This property lets `turn_messages` scan backwards, skip later turns, and stop at the first different turn after a match. The property depends on ordered execution and recovery. `Contexts::from(slice)` copies the supplied entries without checking their order.

| Query | Selection rule |
| --- | --- |
| `Contexts::turn(id)`, `Node::current_turn()` | Borrow the slice from the first to the last message of the selected turn. It includes intervening prompts and excludes leading and trailing prompts. A missing turn yields an empty slice. |
| `Contexts::last_message()` | Skip trailing prompts and take the last message in the entire history. It can belong to the inherited prefix. |
| `Node::last_in_turn()` | Check the node and turn of that last message. A mismatch yields `None` immediately. |
| `Node::turn_output()` | Accept the last message of this node's current turn only if it is a terminal reply. An unfinished turn yields `None` even if an earlier turn has an answer. |
| `Node::latest_model_reply()` | Search backwards for an assistant message with a model ID. The reply may come from an earlier turn or request tools. Reject a match owned by an ancestor. |
| `Contexts::tool_request(id, call_id)` | Search the specified turn for an assistant `ToolCalls` message containing that request ID. The [approval view](../crates/tui/src/backend/session.rs) uses the parent turn for this lookup. |
| `Contexts::unanswered(id)` | Inspect only the last group of calls and results, provided it starts with `ToolCalls` in the specified turn. Live cancellation adds aborted results only for outstanding calls in that group. |

The following root history uses three registered models, M1, M2, and M3. Turn C has no surviving reply. The final system prompt is visible in the history but has no effect on the last-message queries.

```text
Turn A   User(M1) → Assistant End(M1)
Turn B   User(M2) → Assistant ToolCalls(M2) → Tool result
Turn C   User(M3) → System

last_message()       → User(M3)
last_in_turn()       → User(M3)
turn_output()        → None
latest_model_reply() → Assistant ToolCalls(M2)
recovered root model → M3
```

The final answer from A cannot complete C. The reply from B still describes a real model request and may carry usage data. If a child has only inherited history, `last_message()` can find the parent's reply. Both `turn_output()` and `latest_model_reply()` return `None` for that child. Once the reverse search reaches the inherited prefix, all earlier entries also belong to ancestors.

### Resource prompts and history consumers

A resource **baseline** is the set of module digests represented in a node's history. The [topic prompt builder](../crates/topic/src/prompt.rs) walks `marked_entries()` backwards. For each module it keeps the newest update, including a removal, then fills in unchanged modules from the first full `Prompt.sources` it encounters. If no full baseline survives, the next input can receive a full resource prompt. A missing manually supplied system prompt cannot be reconstructed this way.

| Consumer | History read |
| --- | --- |
| [Node tools](../crates/guide/src/nodes.rs) | `identity` and `usage` read the latest local model reply. `result` reads the current turn's outcome and output. |
| [Session history](../crates/guide/src/scope.rs) | Reads and paginates text excerpts from root user and assistant messages. |
| [Terminal transcript](../crates/tui/src/ui/transcript.rs) | Compares stored entry IDs to reuse existing rows or rebuild the display. Streaming deltas can update the [live view](../crates/tui/src/backend/session.rs) without refreshing node snapshots. |
| [Token accounting](../crates/tui/src/ui/usage.rs) | Totals count usage reported by each node's own replies. Context window occupancy uses the latest root model reply and the matching model configuration. |

### Traversal and copying

`Contexts` stores one vector. Its iterators locate messages and turn boundaries on demand. Reading `entries()` borrows a slice. A reverse search stops at the first match and can scan the whole history on a miss. Reading a turn also requires finding its first message. Repeated user inputs within one recovered turn incur a scan of that turn for duplicate entry IDs.

Live `append` has amortized constant cost once the node has exclusive access to its history. Public `push` can scan the full history to check a new turn ID. Calling `extend` with many independent turns can therefore take quadratic time. See [Rebuilding nodes and turns](#rebuilding-nodes-and-turns) for the checks at each entry point.

Jobs and node snapshots share history through `Arc<Contexts>`. A write through `Arc::make_mut` can copy the entire history if another strong reference still exists. A fork copies its prefix at child creation. For an external tool with a fork, `Router::build` separates the final tool input and copies the preceding entries into the tool's history.

## Session logs and recovery

The [session log](../crates/agent/src/log.rs) stores one JSON object per line (JSONL). Recovery answers three separate questions. Which records belong to each node and turn? Did the current turn finish? Which messages can the next request include?

| Entries | Persistence and replay |
| --- | --- |
| `Spawn` | Stores the parent relationship, creation time, and available routing metadata, call ID, and options. The following message records the input separately. |
| `Message`, `Prompt` | Rebuild the node's message history, including system prompts. User messages omit the `prompts` field when it is empty. |
| `Fault` | Remains available through `Log::read` and is excluded from the recovered message history. |
| `Approve`, `Phase`, `Delta`, `ToolDelta` | Available only to live subscribers. |

### Missing and unreadable records

With a single writer appending in order, a failed write can leave a gap anywhere in the sequence of recordable events. Later writes can still succeed. The letters below stand for individual records in file order.

```text
Intended writes     A B C D E F G H
Interrupted tail    A B C D E
Single gap          A B   D E F G H
Consecutive gaps    A B       F G H
Separate gaps       A   C     F   H
No readable records ∅
```

Recovery assumes that surviving entries retain their order and identifiers. Reordered records, conflicting identifiers, concurrent writers, or edits that produce different valid JSON objects fall outside this assumption.

| File condition | Behavior |
| --- | --- |
| Creating the directory or opening the writer fails | `Log::open` warns and uses memory-only mode. Previously loaded history remains available. |
| Serialization or a write fails | The loop warns and continues. After a write error the writer prefixes the next record with a newline to separate it from a possible partial line. |
| The process exits during a write | The last line may be incomplete. A successful `write_all` does not imply a disk synchronization. |
| The final line lacks a newline | A complete JSON object is still readable. The next writer separates it from new data with a newline. |
| A line is blank, contains invalid UTF-8, or cannot decode as a `Context` | `Log::iter` skips the line and continues with the next one. |
| Reading encounters an I/O error | Iteration stops at the error. Recovery uses the readable prefix and leaves the original file intact. |
| The file is missing or cannot be opened for reading | The iterator yields no records. An open error other than a missing file produces a warning. An empty result alone cannot distinguish an empty session from an inaccessible one. |

If an existing file can be appended to after an unsuccessful read, the new tree can reuse node IDs from the unread history. The log has no separate mechanism for reconciling those histories.

### Rebuilding nodes and turns

[`fold`](../crates/agent/src/log/fold.rs) processes entries in file order. Each accepted `Spawn` creates a node with its first turn and optional parent turn. A child requires an existing parent. A repeated `Spawn` for an existing node leaves that node unchanged. The node must exist before it can receive a prompt or message.

Three paths append to the same history. Each establishes the ordering information available to it before calling `Contexts::append`.

```text
Live execution    Tree::emit ────────────────────────┐
External input    Contexts::push ────────────────────┼─→ Contexts::append
Log recovery      fold → Node::restore_context ──────┘
```

The tree assigns live turn IDs and orders messages before emission. Public `push` checks that a new turn ID has not appeared before. Within the same turn it requires the same node and permits an additional user message only after a tool message. `extend` applies these checks to each entry. All three paths accept system prompts as `Kind::Prompt` and non-system messages as `Kind::Message`. Only user messages can carry attached prompts or resource updates.

[`Node::restore_context`](../crates/agent/src/tree/node.rs) handles gaps in the saved sequence using the following rules.

| Incoming record | Admission rule |
| --- | --- |
| System prompt | Retain it without starting a turn or supplying the node's first input. |
| Message with a different `turn_id` | Only a model node can begin another turn, and only with a user message whose `by_turn` is absent. |
| Same turn, different `by_turn` | Reject the message. The origin must match the node's current turn. |
| Same turn, no local input yet | A model node requires `User`. An external tool node requires `Tool`. Inherited messages cannot satisfy this requirement. |
| Same turn, input present, no terminal reply | Accept assistant and tool messages. A model node also accepts another user entry if its `Context.id` has not appeared in the current turn. |
| Same turn, terminal reply already present | Ignore further messages for that turn. An independent user input can still start a new turn. |

For example, a tool exchange can disappear between two user messages. Suppose two pending tasks were combined into entry 004 before the interruption. The numbers identify stored entries. The same text can appear in several entries.

```text
                      Turn   Entry   Message
Completed task          A     001    User ["first"]
                        A     002    Assistant End ["answered"]
Interrupted task        B     003    User ["task"]
                                     (tool exchange missing)
                        B     004    User ["task", "detail"]
                      ─── restart ───
New input               C     005    User ["task"]
```

At restart, B has two user entries and no terminal reply. The next submission creates C. The node's `current_turn()` now contains only 005. The request can contain three adjacent user messages. Only the pending tasks that formed 004 were combined. Recovery preserves each saved input as a separate entry without resubmitting it.

### Determining the recovered state

After reading the log, `settle` recovers the root's routing target from the latest accepted entry carrying a model ID. A saved user input can preserve the selection when the associated reply is missing. Each child retains its own routing target from `Spawn`.

For every node, `settle` uses `turn_output()` to determine the phase. The [task result](../crates/agent/src/tree/report.rs) uses that phase and the terminal reply to report the outcome.

| Last local message in the current turn | `turn_output()` | Phase | Outcome |
| --- | --- | --- | --- |
| No message, including a prompt-only history | `None` | `Aborted` | `Cancelled` |
| User input, tool input, or tool result | `None` | `Aborted` | `Cancelled` |
| Assistant requesting tools | `None` | `Aborted` | `Cancelled` |
| Assistant with `End` | Reply | `Done` | `Succeeded` |
| Assistant with `Failed` | Reply | `Done` | `Failed` |
| Assistant with `Denied` | Reply | `Done` | `Denied` |
| Assistant with `Aborted` | Reply | `Aborted` | `Cancelled` |

An interrupted process and a lost terminal record can yield the same `Aborted` state. If a whole later turn is absent, the last identifiable turn may still be `Done`. `Tree::restore` installs the recovered nodes with no active jobs, pending input, or outstanding approvals. Further work starts with new input.

### Building a request from the recovered history

The same `Contexts::messages()` path runs for live and restored histories. A **tool batch** consists of one assistant call message and the contiguous tool responses immediately following it on the same node and turn. The scan operates on accepted node history. Interleaved log records for other nodes and rejected entries do not split a batch.

1. Group each entry with the consecutive tool messages that follow it on the same node and turn. Skip a group beginning with a tool message.
2. Treat a `ToolCalls` stop reason or a `ToolCallReq` block in the content or attached prompts as a call candidate. Only an assistant message with at least one request in its content can start a valid batch.
3. Require nonblank, distinct request IDs and exactly one `ToolCallRes` per request ID, with no extra results. Emit a complete batch in recorded order. Omit an incomplete or malformed batch in full.
4. For an ordinary group, emit its leading message with any user prompts prepended. Skip any orphan tool results and continue with the next group.

In the examples below, `S` is a system prompt, `U` a user message, `C(a,b)` an assistant request for calls `a` and `b`, `R(a)` the tool result for `a`, and `A` a terminal assistant reply. Subscripts distinguish messages. A slash separates turns in the illustrations.

```text
Stored entries, grouped by the request scan
  Turn 1   U1   [C(a,b) R(a)]   U2   [C(c,d) R(d) R(c)]   A
  Turn 2   U3   [C(e)]

Batch decisions
  a,b   omit   missing result b
  c,d   keep   both results present, d completed first
  e     omit   no result

History sent with the next input
  U1 U2 C(c,d) R(d) R(c) A U3 → new input
```

The incomplete calls remain visible through `entries()`. A recorded call can still provide model identity and usage data. Grouping scans the entries once. Within a batch of K calls, repeated searches for duplicate IDs and matching results can take O(K²) comparisons.

The model is expected to issue distinct call IDs across exchanges that could become adjacent after record loss. The code checks uniqueness within each request. If two requests in the same turn reuse an ID, losing the first result and second request can leave an indistinguishable pair from different exchanges.

### Effects of missing messages

The table assumes that the node's `Spawn` survived. `entries()` shows what the node retains after recovery. `messages()` shows what it can send before adding the next input. A bare `C` and `R` denote a single call and its result. The model receives the messages in sequence without the turn separators.

| Missing record or interruption | Readable log | Recovered `entries()` | Request `messages()` |
| --- | --- | --- | --- |
| Leading system prompt | `U A` | `U A` | `U A` |
| Sole input of the only turn | `A` | `∅` | `∅` |
| Sole input of the middle turn | `U1 A1 / A2 / U3 A3` | `U1 A1 / U3 A3` | `U1 A1 U3 A3` |
| Sole input of a turn with calls | `U1 A1 / C R A2` | `U1 A1` | `U1 A1` |
| First input, later input survives | `C R U2 A` | `U2 A` | `U2 A` |
| Additional input after an exchange | `U1 C R A` | `U1 C R A` | `U1 C R A` |
| Reply before a new turn | `U1 / U2 A2` | `U1 / U2 A2` | `U1 U2 A2` |
| Call request | `U R(a) R(b) A` | `U R(a) R(b) A` | `U A` |
| All results | `U C A` | `U C A` | `U A` |
| One of three results | `U C(a,b,c) R(a) R(c) A` | `U C(a,b,c) R(a) R(c) A` | `U A` |
| Result of the middle batch | `U C1 R1 C2 C3 R3 A` | `U C1 R1 C2 C3 R3 A` | `U C1 R1 C3 R3 A` |
| Result before an additional input | `U1 C U2 A` | `U1 C U2 A` | `U1 U2 A` |
| Entire exchange between inputs | `U1 U2 A` | `U1 U2 A` | `U1 U2 A` |
| Interruption during calls | `U C(a,b) R(a)` | `U C(a,b) R(a)` | `U` |
| Interruption after all results | `U C R` | `U C R` | `U C R` |

**Turn completion and batch completeness are independent.** The sequence `U C R` contains a complete exchange but leaves the turn `Aborted`. The sequence `U C A` with an `End` reply restores a `Done` turn even though the request omits `C`.

Two limits follow from the surviving records. If an additional user message disappears, the reply can still belong to the same turn even though part of its meaning is lost. If a second call request disappears and leaves `U C1 R1 R2 A`, the extra result makes the whole group invalid. The next request contains `U A`. Recovery cannot reliably reconstruct the missing boundary.

### Effects of missing node records

The parent and child record their own messages separately. In this example, turn `t1` on the parent dispatches a synchronous child. The child completes successfully. The parent then writes its own tool result.

```text
File order   Parent node 1                  Child node 2
    1        Spawn
    2        User
    3        Assistant ToolCalls(a)
    4                                       Spawn(parent=1, by_turn=t1)
    5                                       User or Tool input
    6                                       Assistant End
    7        Tool result(a)
    8        Assistant End
```

| Missing record | Consequence |
| --- | --- |
| Parent `Spawn` | The parent has no history. The child creation also fails because its parent is absent. A new submission can create a fresh root. |
| Child `Spawn` | The child has no history. The parent's own complete exchange remains usable. |
| Child input | The child exists. Its isolated output is rejected even if it inherited parent history. |
| Child terminal reply | The interrupted child recovers as `Aborted`. A saved result on the parent remains valid. |
| Parent tool result | The parent omits the incomplete exchange from its request. The child's terminal reply remains on the child. |
| Parent call request | The child can still be created from its `Spawn` if the parent exists. The orphan result is omitted from the parent's request. |
| Parent turn boundary needed for a fork | The child starts without inherited entries if the boundary cannot be found when its `Spawn` is read. |
| `Fault` | The terminal assistant reply, if present, still determines the outcome. A fault by itself cannot finish a turn. |

Recovery leaves the original log intact. It does not copy a child's output back into a gap on its parent, synthesize missing results, or restart a job. An aborted tool result recorded during live cancellation is an ordinary saved result. For example, if an earlier turn has `C(a,b) R(a)` and the active turn has `C(c,d) R(c)`, cancellation answers only `d`.

## Verification

Run the default suite from the repository root without provider credentials.

```sh
cargo test -p agent
```

The [log tests](../crates/agent/src/log.rs) cover appends after partial writes. The [fold tests](../crates/agent/src/log/fold.rs) check turn admission, fork boundaries, and model selection after a missing reply. The [handler tests](../crates/agent/src/handler.rs) exercise write failures and changes to model availability between recording and launch.

The [session tests](../crates/agent/tests/session_flow.rs) cover multi-turn execution, approvals, and tool results across restarts. The [record tests](../crates/agent/tests/record.rs) exercise adjacent user messages and result delivery. The [usage tests](../crates/agent/tests/usage_log.rs) verify that usage stays with the correct model message through delegation and recovery.

Two tests use live providers configured in the repository's `.env` and are ignored by default. [`llm_flow`](../crates/agent/tests/llm_flow.rs) checks prompts, two turns, and restored tool results. [`llm_jsonl`](../crates/agent/tests/llm_jsonl.rs) writes the broadcast stream and session log separately for comparison.
