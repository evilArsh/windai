# Session execution and recovery in the `agent` crate

The `agent` crate runs multi-turn conversations on Tokio. Each session owns a `Tree` of execution nodes. The root node runs the main conversation. Each `Step::Spawn` in a model's call plan creates a child `Node` that runs another model or an external tool.

A **turn** is one task on a node. A model turn usually begins with a user message and ends with a final assistant reply or cancellation. A **job** is one dispatched model request or tool invocation. A single model turn can span several jobs as the model requests tools, receives results, and processes additional input.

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

See [events and effects](../crates/agent/src/tree/event.rs), the [event loop](../crates/agent/src/handler.rs), and the [state machine](../crates/agent/src/tree/reduce.rs).

## Opening a session

Register models with `Router::model` and external tool hosts with `Router::tool_host`. A tool host implements `ToolHost` to list and execute tools. `Router::with_defaults()` includes the [built-in node tools](../crates/agent/src/tools/nodes.rs). Pass the router, the session file path (`session`), and a cancellation token (`cancel`) in `AgentOptions`.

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

`Agent::start(options)` spawns the loop on the current Tokio runtime and returns only the handle. To inspect a saved session before starting it, use `Agent::read_snapshot(path)` and pass the resulting nodes to `Agent::from_nodes`.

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

`Done` and `Aborted` are terminal for the turn. Check `Node::outcome()` to distinguish success, failure, denial, and cancellation. `Tree::is_quiescent()` returns true when no node is `Running`, `Awaiting`, or `Suspended`.

### Identifiers and history

| Identifier | Scope |
| --- | --- |
| `NodeId` | One node in the session tree. |
| `TurnId` | One task on a node. `Node::turn().id()` identifies the current turn. `Node::turn().by()` identifies the parent turn that dispatched it, if any. |
| `call_id` | One call in a model response. The corresponding tool result carries the same ID. |
| `JobId` | One dispatch. The tree accepts deltas, completions, and job-specific failures only while the node is `Running` with that job ID. |
| `Context.id` | One entry, including a prompt, approval request, phase change, delta, message, or fault. |

The [tree](../crates/agent/src/tree.rs) assigns the first turn ID when it creates a node, before approval or dispatch. A [node](../crates/agent/src/tree/node.rs) holds pending tasks and prompts separately from its ordered history (`Contexts`). Jobs share an `Arc<Contexts>` snapshot. Subsequent writes use `Arc::make_mut` to preserve the snapshot.

`Contexts::entries()` exposes the stored history. `turn(id)` selects the range from the first through the last message of a turn, excluding leading system prompts. `tool_request(id, call_id)` finds the assistant message that requested a call. `last_message()` returns the latest message, while `Node::turn_output()` returns only the current turn's terminal assistant reply.

[Serialized nodes](../crates/agent/src/tree/report.rs) expose `node_id`, `children`, `phase`, `background`, and `created_at`. The creation time is a Unix timestamp in milliseconds, restored from the `Spawn` entry's `at` field.

### Queued input and continuation

When a model requests calls, the parent records the assistant message with `StopReason::ToolCalls` and enters `Awaiting`. It can send another model request in the same turn once every synchronous child dispatched by that turn has finished. A synchronous child waiting for approval blocks this **continuation**. Background children and children that have moved on to independent turns do not block it.

Before continuing, the parent records the tool results and combines queued tasks in arrival order into one user message. The turn keeps its `turn_id` and `by_turn`. If the model gives a final answer instead of requesting calls, queued tasks start a new turn.

Prompts remain pending until a task arrives. With `Agent::with_source`, a `TaskSource` supplies the current router and can prepare a full system prompt or a user-level resource update from history. System prompts enter history as separate `Kind::Prompt` entries.

Each user `Kind::Message` stores the task content in `data` and any user-level prompt blocks in `prompts`. The resource update comes first, followed by queued user prompts in arrival order. The `updates` field records which resources changed. Consumers can read the task through `Context::message_data()` and the prompt blocks through `Context::prompts()`. When building a model request, `Contexts::messages()` prepends these blocks to the task in a single user message and leaves the stored entry unchanged.

## Models, tools, and call plans

### Routing and naming

The [router](../crates/agent/src/router.rs) identifies each model and external tool with a [`ToolId`](../crates/agent/src/tools.rs) composed of `host_source`, `source`, `server_name`, and `tool_name`, in that order. Models use the reserved host `agent` and the server `model`. For example, the model `chat` from `demo` has the full name `agent_m_demo_m_model_m_chat`.

The router escapes each period as `_d_` and joins the parts with `_m_`. For example, `gpt-6.2` becomes `gpt-6_d_2`. Each escaped part must be nonempty and contain only ASCII letters, digits, underscores, or hyphens. Decoding must reproduce the original four parts. The router rejects invalid model addresses at registration and skips invalid or duplicate tool declarations. Duplicate model names within a source, duplicate host sources, and hosts claiming `agent` produce `ToolNameConflict`.

[Names exposed to the model](../crates/agent/src/router/names.rs) are limited to 64 bytes. For longer names, the router replaces the first three parts with a shared 16-digit hexadecimal alias. If the name still exceeds the limit, the router adds a second alias for the full name and truncates the escaped tool name.

`RequestTools::decide` resolves the returned name using the mapping captured for that request. The parent's assistant message preserves the name exactly as returned by the model. Approval, execution, and replay use the resolved `ToolId`. The session log therefore needs no alias table.

When the root needs a model or its previous choice becomes unavailable, the router randomly selects a language model with a nonempty API key. If none qualify, it considers all models with a key. A child model call fails if the requested model is unavailable.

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

For example, suppose parent turn `t1` makes synchronous call `c1` and the child runs turn `t2`. The following table shows the order of the main records.

| Parent (`turn_id=t1`) | Child (`turn_id=t2`, `by_turn=t1`) |
| --- | --- |
| User submits a task. | |
| Assistant requests `c1`. | |
| | `Spawn` records the child and its parent. |
| | The child records its input and waits for approval if required. |
| | Assistant records the child's output. |
| Tool message returns the result for `c1`. | |
| Assistant gives the final answer. | |

**Synchronous delivery** requires the parent to be `Awaiting` in the turn identified by `by_turn`. The parent records a tool response under the original `call_id`. A single external `ToolCallRes` retains its JSON value. A model child's output becomes text.

**Background delivery** immediately gives the parent a tool response containing `node_id`, `call_id`, `"background": true`, and a status of `running` or `suspended`. When the child finishes, the tree converts its output to user text and queues it on the parent as `Pending::Task`. The parent consumes it with other queued input at the next continuation or starts a new turn if it has already finished.

### Inherited history

With `options.fork` enabled, the child inherits the parent's history up to, but excluding, the first user message of the dispatching turn. The inherited entries include any system prompts immediately preceding that message and retain their original node, entry, and turn IDs. External tools can read this history from `CallCtx` extensions.

The parent ID and `by_turn` fix the boundary even if the parent begins another turn before approval. If the identified turn does not start with the parent's own user message, the child inherits nothing.

Cancelling an active subtree stops its jobs and discards queued tasks and prompts. Cancelling all active work with `cancel_task()` leaves the session open without resuming the parent.

## Jobs, streaming, and failures

The [job dispatcher](../crates/agent/src/jobs.rs) spawns one Tokio task per job and indexes cancellation tokens by `(NodeId, JobId)`. `Stop` cancels the matching token. Session shutdown signals cancellation, aborts unfinished nodes, and waits for the tracked tasks to exit. The dispatcher does not convert job panics into `Event::Failed`.

### Model requests

A [model job](../crates/agent/src/jobs/model.rs) selects a provider adapter with `ai::adapter_of`. The adapter builds the request body from the model configuration, `Contexts::messages()`, and the tool declarations for this request.

Configuration overrides replace top-level keys. In sessions managed by the [topic source](../crates/topic/src/source.rs), a **topic** groups sessions that share a working directory and settings. A **module** supplies the base model configuration and request rules. Topic settings override the module configuration at registration. The optional `enqueue` map (`Option<Map<String, Value>>`) has the highest priority. When tasks merge, later values win.

The agent passes these per-request overrides through `Effect::Launch`. They apply only to the request consuming that input and are never saved to node history or the log. Continuations and child requests use their own configuration at dispatch.

The router compiles [request rules](../crates/agent/src/rule.rs) from the JSON array in `rule_str` during registration. Invalid rules prevent registration. Rules can read the merged settings through `$ctx.config` and modify the JSON body before transmission. An evaluation error fails the job.

### Streaming and usage

Language models default to streaming. Set `"stream": false` to disable it. After rules run, the job uses `once_stream` only when the JSON body has `"stream": true`. All other requests use `once`.

[`BlockAbsorb`](../crates/agent/src/block.rs) maps provider item indices and content types to stable block indices. It accumulates text, reasoning, audio, and call arguments and merges metadata. The job batches pending changes on a 50 ms timer and flushes remaining changes when the stream ends. `Event::Delta` carries the node ID, job ID, and changes. On success, `Event::Completed` delivers the complete message with the model identity and adapter type. Failure or cancellation can leave visible deltas without a completed model response.

`Message.meta.usage` holds the provider's usage for one request. `Node::latest_model_reply()` returns the node's latest completed model reply, including one that requested tools. It excludes inherited replies. If that reply lacks usage data, the built-in `usage` tool returns `None`.

### External tool jobs

A [tool job](../crates/agent/src/jobs/toolcall.rs) builds a `ToolRequest` from the last three address parts and the arguments. `ToolHost::prepare` validates the request and supplies a timeout. The deadline starts after preparation. `CallCtx` carries the node ID, call ID, cancellation token, deadline, and extensions. `Agent::with_session` makes the topic and session IDs available to tool jobs.

The job consumes the stream from `ToolHost::call(request, ctx)`. It publishes `ToolDelta` batches on a 50 ms timer or when a batch reaches 128 items or 64 KiB of text. `ToolChunk::Finish` supplies the final JSON value for `ToolCallRes`. A timeout or a stream that ends without a result fails the job. On a [job error](../crates/agent/src/error.rs), the tree emits a `Fault` and records an assistant message with `StopReason::Failed`.

## Session logs and recovery

The in-memory tree determines session state. The [session log](../crates/agent/src/log.rs) stores one JSON object per line (JSONL). If opening the file fails, the session continues in memory. A failed append produces a warning. The loop still attempts later writes, and state transitions stand even if a write fails.

| Entries | Persistence and replay |
| --- | --- |
| `Spawn` | Stores the parent relationship, creation time, and available routing metadata, call ID, and options. The following message records the input separately. |
| `Message`, `Prompt` | Rebuild the node's message history, including system prompts. User messages omit the `prompts` field when it is empty. |
| `Fault` | Remains available through `Log::read` and is excluded from the recovered message history. |
| `Approve`, `Phase`, `Delta`, `ToolDelta` | Available only to live subscribers. |

`Log::iter` skips blank lines and malformed JSON records. [`fold`](../crates/agent/src/log/fold.rs) rebuilds nodes and their histories, then `Tree::restore` installs the recovered nodes. A child needs a prior parent record, and each node needs its own `Spawn`. If the session ends while approval is pending, replay restores the recorded input and marks the child as aborted. It does not resume the approval or execute the call.

A model node starts a turn with a user message. An external tool node starts with the tool request recorded at spawn. During execution, queued user input follows the tool results in the same turn. If the entire tool exchange is missing from the log, replay retains both user messages in order. Assistant and tool messages must match the current turn and its origin. A terminal reply closes the turn.

The [request history](../crates/agent/src/context.rs) treats an assistant call message and the immediately following tool responses on the same node and turn as a batch. Incomplete batches remain visible in `entries()`. To reach the provider through `messages()`, a batch must have nonblank, unique call IDs with exactly one result per call. The agent preserves record order and skips orphan results. Live cancellation records aborted results for outstanding calls. Replay neither fabricates missing results nor reruns tools.

Terminal replies with `End`, `Failed`, or `Denied` restore the node as `Done`. An explicit abort or missing terminal reply restores it as `Aborted`. The root recovers its model from its own latest assistant message carrying a model ID. Pending input and in-flight jobs do not survive restart.

## Verification

Run the default suite from the repository root without provider credentials.

```sh
cargo test -p agent
```

The [session tests](../crates/agent/tests/session_flow.rs) cover multi-turn execution, approvals, and tool results across restarts. The [record tests](../crates/agent/tests/record.rs) exercise replay and result delivery. The [usage tests](../crates/agent/tests/usage_log.rs) verify that usage stays with the correct model message through delegation and replay.

Two tests use live providers configured in the repository's `.env` and are ignored by default. [`llm_flow`](../crates/agent/tests/llm_flow.rs) checks prompts, two turns, and restored tool results. [`llm_jsonl`](../crates/agent/tests/llm_jsonl.rs) writes the broadcast stream and session log separately for comparison.
