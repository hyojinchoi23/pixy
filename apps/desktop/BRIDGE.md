# Desktop bridge contract

The desktop screen targets serve protocol 2. The Rust bridge owns one connection to `pixy serve`. The screen communicates through Tauri commands. Field names crossing the Tauri boundary are camelCase.

The web demo and the fake host use builders from `src/store/wireFixtures.ts`. The live contract test feeds `fixtures/serve-v2.jsonl`, including forwarded events and advance ranges, through `src/store/wire.ts` and the screen store.

The poll tests run a verbatim copy of Tauri 2.13.0's `scripts/core.js` from `fixtures/` to exercise its invoke callback registry. Rust and screen tests share the ahead-cursor exchange in `fixtures/ahead-cursor.json`.

To record the live fixture, run the following from `apps/desktop/src-tauri` with a built Pixy executable. The recorder sets the child's `PIXY_PACKAGE_DIR` to this checkout's `packages/coding-agent` and uses that same directory for prompt path normalization. The test otherwise compares the live exchange with the checked-in recording by event type, field name, and value type.

```sh
PIXY_DESKTOP_PIXY=/path/to/pixy PIXY_RECORD_FIXTURES=1 cargo test --test serve records_or_checks_the_serve_v2_exchange
```

## Commands (`invoke`)

Every command returns a promise. A failure rejects with a `BridgeError` object (below), never a bare string.

| JS call | Returns | Does |
|---|---|---|
| `invoke("connect")` | `ConnectReply` | Connect to `pixy serve` and return metadata and the current connection state. Start it detached when nothing answers. An existing `connected` or `reconnecting` connection is reused. |
| `invoke("next_batch", { after })` | `BridgeBatch\| null` | Acknowledge the last queued batch and wait up to 10 seconds for the next one. An idle poll returns an empty batch. A newer request supersedes any older waiter, which resolves with `null`. |
| `invoke("set_open_sessions", { ids })` | `null` | Replace the set of session IDs receiving full events. The screen confirms registration of the wanted set before reading a newly open view or recovering a locked one. |
| `invoke("list_sessions")` | `SessionSummary[]` | `host.list` |
| `invoke("list_stored", { cwd?, all? })` | `StoredSession[]` | `host.list_stored` (newest first) |
| `invoke("create_session", { cwd, args? })` | `AttachInfo` | `host.create`; queue events for the new session |
| `invoke("attach_session", { session, since, expectedConversationId? })` | `AttachInfo` | `host.attach`; optionally constrain the attachment to the given conversation ID. Buffered events with `seq > since`, then live ones, enter the bridge queue. If the bridge already follows the session, it detaches that subscription before attaching again. Attach and detach operations serialize per session. |
| `invoke("detach_session", { session })` | `null` | `host.detach`; the session keeps running |
| `invoke("close_session", { session })` | `null` | `host.close` |
| `invoke("session_request", { session, kind, fields })` | `{ key: ConversationKey; data: unknown }` | Send an allowlisted session command and preserve the response's origin key. For `get_messages`, return a snapshot of the current conversation. |
| `invoke("quit_and_stop_sessions")` | `null` | Wait for any initial connect or reconnect already underway. On a compatible connection, send `host.shutdown` (ADR-104) and wait for serve to close the connection before exiting. A missing or closed connection allows exit. If connect found an incompatible serve, check its endpoint and allow exit only when the endpoint is absent or refuses the connection. Otherwise return the original `protocolMismatch`. The entire operation shares one 5-second deadline. On rejection or timeout, the app stays open. |

The session must be created or attached through the bridge before `session_request`. The allowlist accepts these command fields in addition to `expected`.

| Command | Fields |
|---|---|
| `prompt` | `message`, `streamingBehavior` |
| `set_model` | `provider`, `modelId` |
| `set_thinking_level` | `level` |
| `extension_ui_response` | `requestId`, `answer` |
| `get_messages`, `get_session_stats`, `get_available_models`, `get_state`, `abort`, `clear_queue` | None |

A host `session` identifies the subscription and command address for the lifetime of that host session. Its current `ConversationKey` identifies the conversation and generation. The generation increases across switches, including a return to an earlier conversation ID or a branch change within the same file. The sequence continues across generations.

Send `expected: ConversationKey` with each command except `get_messages`. The bridge rejects an absent or malformed key with `kind: "command"` and `code: "missing_expected"`. The host checks the expected key when accepting a write. An outdated key or a switch in progress can reject with `code: "stale_conversation"` and the current key in `data.current`. Host conversation errors preserve the host message and code. Other command errors carry the message. The screen captures the key from the rendered control and never retries a write under a different key.

Overlapping screen quit requests share one invocation. Pending connects and polls stay active during the attempt, so a rejection leaves the existing lifecycle in place. After a successful quit, the screen stops its poll. Serve can still finish an accepted shutdown after the quit deadline. Once the connection closes, a second quit exits immediately.

The macOS menu item "Quit Pixy and stop sessions" runs the same step as `quit_and_stop_sessions`. On failure it emits the Tauri event `pixy://quit-failed` with the `BridgeError` as its payload. The shell listens from startup, including when the first `connect` fails.

## Types

```ts
type ConnectInfo = {
  agentDir: string        // PIXY_CODING_AGENT_DIR, else ~/.pixy/agent
  endpoint: string        // endpoint_in(agentDir)
  started: boolean        // true when this call launched `pixy serve`
  protocol: number        // 2
}

type ConnectReply = { info: ConnectInfo; connection: ConnectionItem }

type ConnectionItem = {
  kind: "connection"; state: "connected" | "reconnecting" | "closed"; attempt?: number
  revision: number; disconnectRevision?: number
}

type ConversationKey = { conversationId: string; generation: number }

type SessionSummary = {
  session: string; key: ConversationKey; title: string | null; sessionFile: string | null
  cwd: string; state: "running" | "closed"; exitCode: number | null; lastSeq: number; attached: number
  isStreaming?: boolean; pendingUiRequestCount?: number
}

type StoredSession = {
  path: string; id: string; cwd: string; name: string | null; parentSessionPath: string | null
  created: number | null; modified: number; messageCount: number; firstMessage: string
}

type AttachInfo = {
  session: string; key: ConversationKey; title: string | null; sessionFile: string | null
  cwd: string; state: "running" | "closed"; firstSeq: number; lastSeq: number; gap: boolean
  isStreaming: boolean; pendingUiRequestCount: number
}

type ConversationSnapshot = {
  key: ConversationKey
  snapshotSeq: number
  messages: unknown[]
  state: Record<string, unknown>
  activeTurn: {
    assistant: Record<string, unknown> | null
    tools: {
      toolCallId: string; toolName: string; args: unknown; parentToolCallId?: string; partialResult?: unknown
    }[]
  } | null
  queue: { steering: string[]; followUp: string[] }
  pendingUiRequests: {
    key: ConversationKey; requestId: string; method: string; payload: object; expiresAt?: number
  }[]
}

type BridgeError = {
  kind: "serveNotFound" | "serveStartFailed" | "protocolMismatch" | "disconnected" | "timeout"
      | "command" | "notAttached" | "alreadyAttached" | "io" | "protocol"
  message: string
  code?: string
  data?: unknown
}

type BridgeBatch = { batchId: number; resetCursor?: true; byteSize: number; itemBytes: number[]; items: BridgeItem[] }
type BridgeItem =
  | { kind: "event"; session: string; seq: number; key?: ConversationKey; body: Record<string, unknown> }
  | { kind: "advance"; session: string; firstSeq: number; seq: number; viewSafe?: boolean }
  | { kind: "resync"; session: string; seq: number; settled?: { key: ConversationKey; seq: number } }
  | { kind: "replayPending"; session: string }
  | { kind: "gap"; session: string; firstSeq: number }   // events before firstSeq were dropped
  | { kind: "lost"; session: string }                     // the bridge no longer follows this session
  | ConnectionItem
  | { kind: "failure"; error: BridgeError }               // something failed that no `invoke` call is waiting for
```

Conversation events carry the origin key on the event envelope, alongside `session` and `seq`. `host.conversation_changed` and `host.stderr` consume regular sequence numbers without a key. `host.gap` carries `firstSeq` and arrives as a `gap` item through `SessionEvent::Gap`. The bridge keeps the response's conversation key. `get_messages` uses the same key in its envelope and snapshot.

Serve returns `isStreaming` and `pendingUiRequestCount` at `lastSeq` in each create and attach response. The bridge forwards those fields directly. Running-list responses report status at each summary’s own `lastSeq`. Earlier protocol 2 running-list responses may omit these fields.

Queue contents update through `queue_update`. `session_state_changed` updates supplied settings. When `compaction_end`, `agent_settled` or `session_state_changed` carries `messages`, the screen installs that history at the event's sequence.

### Live question

This serve event uses the `input` request from the [serve integration test](../../crates/serve/tests/it/serve.rs), emitted by [RPC](../../crates/core/src/modes/rpc/rpc_mode.rs). The Rust bridge moves `session`, `seq` and `key` outside the event body.

```json
{
  "type": "extension_ui_request",
  "session": "s1",
  "seq": 27,
  "key": { "conversationId": "c1", "generation": 1 },
  "id": "q1",
  "method": "input",
  "title": "Finish tool"
}
```

The screen sends `{ expected, requestId, answer }` through `session_request`. An input answer uses `answer: { value: "done" }`. The host broadcasts `extension_ui_resolved` with the origin key, `requestId` and `reason`.

### Snapshot

During a tool run, [serve builds the snapshot](../../crates/serve/src/session.rs) with the [running tool and pending question](../../crates/serve/tests/it/serve.rs) in the following shape. The example shows the response as delivered to the screen and abbreviates the completed history and session state.

```json
{
  "key": { "conversationId": "c1", "generation": 1 },
  "data": {
    "key": { "conversationId": "c1", "generation": 1 },
    "snapshotSeq": 27,
    "messages": [],
    "state": { "isStreaming": true, "thinkingLevel": "off" },
    "activeTurn": {
      "assistant": null,
      "tools": [{
        "toolCallId": "tool-1",
        "toolName": "gated_tool",
        "args": {},
        "partialResult": { "content": [{ "type": "text", "text": "running" }] }
      }]
    },
    "queue": { "steering": [], "followUp": [] },
    "pendingUiRequests": [{
      "key": { "conversationId": "c1", "generation": 1 },
      "requestId": "q1",
      "method": "input",
      "payload": { "title": "Finish tool" }
    }]
  }
}
```

During assistant generation, `activeTurn.assistant` contains the message so far. A tool call block in its content can carry `partialJson` with the arguments received so far. For timed questions, the pending snapshot item can include the absolute `expiresAt` timestamp. Serve owns the deadline.

## Connection states

- `connected`: the client holds a connection.
- `reconnecting`, with `attempt` from 1 to 5: the connection dropped and the client retries, waiting 100 ms, then twice as long each time. On success it reattaches every followed session with the last `seq` it saw and returns to `connected`.
- `closed`: five attempts failed. The bridge sends one `lost` item for every session it followed, then the `closed` item, and forgets those sessions. Nothing reconnects by itself: the screen offers "Reconnect", which calls `connect`.

A `lost` item is sent in three cases: the host answered a re-attach with "unknown session" (it restarted), the connection reached `closed`, or `connect` replaced a closed connection that still held sessions. After `lost`, commands for that session reject with `notAttached` until it is attached again.

## Event delivery

The screen learns the current connection state and protocol metadata from `connect` before its first poll with `after: 0`. Batch IDs start at 1 and increase for the lifetime of the bridge, including across serve reconnects. The last handed-out ID asks for the next batch. The previously handed-out ID asks for a replay of the retained batch, even if a request acknowledging it has already arrived. The bridge retains one batch until it issues the next.

Any other cursor starts recovery from the current connection state and a resync for every followed session. The bridge retains the recovery batch with the cursor that requested it. Repeating that cursor replays the batch. The screen accepts `resetCursor: true` and acknowledges recovery with the returned batch ID. The bridge skips an ID if it would equal the request cursor, so a request one ahead of the bridge still gets a distinct acknowledgment cursor. A resync with `seq: 0` forces a reread regardless of the screen's local session sequence, even if the screen coalesces it with later discarded sequences. Queued and retained control items are summarized as in overflow, and additional recovery markers follow in subsequent batches if they exceed a batch limit. Only the newest request can wait for work. A superseded waiter resolves with `null` immediately without consuming anything. This also lets Tauri's fallback transport re-send the invoke.

An ordinary batch is ready after **16 ms** from the start of the queued work or at **128 items**, whichever comes first. A `connection` or `failure` item makes the queue ready immediately and follows the items queued before it. Overflow and oversized items also make work ready immediately. After **10 seconds**, a poll with no ready work returns an empty numbered batch. Ten seconds keeps idle wakeups to six per minute and puts the **11-second** screen deadline well inside Apple's documented **60-second** default for an idle native URL request. The deadline is a conservative application setting for Tauri IPC across webviews. [Apple URLRequest timeout interval](https://developer.apple.com/documentation/foundation/urlrequest/timeoutinterval)

An IPC rejection retries the same cursor after a delay starting at **100 ms** and doubling to a **2-second** cap. The **11-second** screen deadline records a failure while waiting on the same invoke. After its third missed deadline the screen abandons that invoke and immediately polls again with the same cursor. The screen ignores any reply to an abandoned invoke. Tauri retains two small callbacks per abandoned invoke until it settles, with at most one invoke abandoned per three deadlines while the bridge does not answer. A successful `connect` also replaces a pending poll if the prior connection attempt failed, the poll had reported an error, or the pending invoke had missed a deadline. After three consecutive rejections or missed deadlines in total, the shell shows a connection error. The next batch, including an empty batch, clears the error and resets the backoff. A superseded reply leaves the cursor unchanged and waits **16 ms** before polling again. Stopping the poll on unmount or successful screen quit clears its deadline, retry delay, and error. Starting a new connection also clears those before attempting to connect.

The bridge forwards the event types consumed by the open view, including text, thinking, and tool-call updates inside `message_update`. Unused assistant stream notices and a tool result’s `message_start` become view-safe advances. The result body is delivered in `tool_execution_end` and `message_end`. Rust checks its event, assistant update, and UI method lists against `fixtures/forwarded-events.json`. The screen tests compare the same file with the event types dispatched by the reducers and their accepted UI methods. In the background it forwards agent start and settlement, UI requests and resolutions, conversation changes, closures, and subscription control items. Both paths accept UI requests with the methods `select`, `confirm`, `input`, and `editor`. A background request carries only `type`, `id`, and `method`, a resolution carries `type` and `requestId`, and a settlement omits history. Omitted events become an `advance` range before the next forwarded item for that session. A range made entirely of events unused by either view, including `turn_start`, `turn_end`, `agent_end`, and the other UI methods, carries `viewSafe: true`. A contiguous view-safe range moves the cursor without invalidating a loaded or in-flight snapshot. Other ranges can include events needed by the open view. When a session joins the open set, the bridge flushes that session’s held range. The snapshot covers earlier events, and subsequent unused events start a separate, view-safe range. The screen still checks the start of each range and handles explicit host gaps.

The bridge pending queue and screen frame queue each allow **512 items and 3 MiB** of ordinary item payload. The screen's pending attachment and snapshot queues each have the same limits. The bridge retains one returned batch of up to **128 items and 3 MiB** of ordinary payload, for **6 MiB** of ordinary payload across the bridge queue and retained batch. The budget comes from the host's **50 KiB** [tool text cap](../../crates/core/src/core/tools/truncate.rs). Three parallel capped results carried in `tool_execution_end` and `message_end` use **300 KiB** of text. JSON can use six bytes per input byte, giving **1,800 KiB** and leaving **1,272 KiB** for envelopes, arguments, and other events. The bridge reports the compact UTF-8 JSON size of each item plus one separator byte in `itemBytes`. `byteSize` is their sum and the frame queue uses it to admit batches without serializing received items. The byte budgets cover those reported item sizes.

With auto-resize enabled, the host compares the **base64-encoded length** with the default **4.5 MiB** [image cap](../../crates/core/src/utils/image_resize_core.rs). The bridge caps a serialized item at **5 MiB + 4 KiB**. This allows **4,608 KiB** for base64, **300 KiB** for one 50 KiB text block with six-byte JSON escaping, and **216 KiB** for metadata and headroom. With auto-resize disabled, a larger image can exceed the bridge cap and trigger a session resync.

The pending queue has one over-budget slot alongside its ordinary byte allowance. A matching tool result can use a second pending slot for `message_end` when `tool_execution_end` is already queued and the retained batch contains no over-budget item. The pair shares a session, conversation key, and tool call ID, and its sequence numbers differ by two. The kept batch contains at most one over-budget item, sent alone, so the pending queue and retained batch together hold at most two such items. Their ordinary and over-budget slots together hold at most **6 MiB + 2 × (5 MiB + 4 KiB) = 16 MiB + 8 KiB**. The screen frame, pending attachment, and snapshot queues each allow one over-budget item or the same matching pair, within their existing item-count limits. Earlier ordinary items go first and later items retain their order.

An item above **5 MiB + 4 KiB**, an over-budget item without an available slot, or ordinary items beyond their allowance trigger overflow recovery. Replacement history events in `agent_settled`, `compaction_end`, and `session_state_changed` also share **5 MiB + 4 KiB** across the pending queue and retained batch, including events within the ordinary allowance. If another replacement would exceed that cap, the bridge retains a resync marker for its session. Oversized failure diagnostics use a bounded message.

The next poll acknowledges work after the screen queues the batch, even while a frame is pending. Poll frequency follows the readiness rules above. The screen deduplicates ordinary batch IDs, applies queued changes together in an animation frame, and uses a **250 ms** timer fallback. A hidden window keeps loaded views in the open set and removes locked views from it. The bridge sends background summaries for a removed view. On return to visibility, the screen rejoins the open set before reading a fresh snapshot. If registration fails, the next recovery attempt retries it before reading the snapshot, so full forwarding resumes. Background state and list updates continue while hidden.

A queue over budget summarizes the highest discarded sequence, the latest connection state and failure, and each affected session's closures, replay notices, and lost status. The latest disconnect revision survives overflow and refreshes the stored list once after reconnection. A `resync` marker requests a snapshot for an open session or a running-list read for a background session. A discarded settlement retains the latest key and sequence so the background row can show unread completion after a list read confirms the key. Each serialized recovery marker fits within **4 KiB**. An oversized settlement key produces a keyless resync. Overflow during a snapshot read requires a fresh snapshot.

Batcher tests use Tokio's paused clock for positive timing assertions and inspect pending work directly after an exact-size flush.

## Starting `pixy serve`

0. The app starts connecting when it starts, at the same time as the page loads; the screen's `connect` waits for that attempt, then returns its metadata and current connection state or, if it failed, tries again. Connection changes also enter the event queue. The screen uses the connection revision to ignore notifications older than or equal to the state it already applied.
1. Use `PIXY_CODING_AGENT_DIR` (a leading `~` expands to the home dir) or `<home>/.pixy/agent`. Resolve relative paths against the app's working directory and use `pixy_serve_client::endpoint_in(agent_dir)` for the endpoint.
2. Try to connect. On success, `started: false`.
3. Otherwise use `PIXY_DESKTOP_PIXY`, the bundled sidecar or `pixy` on `PATH`, in that order. Resolve the executable against the app's working directory. If no executable is found, return `serveNotFound`.
4. Spawn `pixy serve` detached from the app with stdin, stdout and stderr set to null. Use the home directory if it exists as a directory and inherit the app's working directory otherwise. Use `process_group(0)` on Unix and `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` on Windows. Pass the absolute agent directory through `PIXY_CODING_AGENT_DIR` and reap the process on a background thread.
5. Retry connecting with backoff up to 10 s total. Still failing: `serveStartFailed`.
6. A `host.hello` that carries another protocol number: `protocolMismatch` with a message telling the user to restart `pixy serve`. A first line that is not a `host.hello`, or one without a protocol number: `protocol`.

## The window

The window is created hidden and shown when the page finished loading, or after 3 seconds if it has not.

## Screen rules

- On connect, publish the screen's open set, read `host.list` and subscribe to each running session at its listed `lastSeq`. The sidebar loads stored metadata separately. Reconnecting refreshes the stored list once in the background. Closing a session backed by a file marks the stored list dirty so the next read refreshes its ordering and message count. Background subscriptions track turn status, the needs-you count and unread settlement. The screen releases a session's transcript, queue, and question details when it leaves the view.
- Link saved rows using `StoredSession.id` and the running conversation's `conversationId`. Refresh the running list before opening a saved row. Stored-list reads run independently of opening. Use its running host if one exists, or create with `--session <path>`. If the host switches during the open, the snapshot's identity must still match the requested conversation.
- Opening a visible view subscribes, adds the session to the open set, then reads one `get_messages` snapshot. A view opened while hidden defers that first read until visibility. Install the transcript, active reply and tools, queue, model state, and questions together. Apply buffered events only when their key equals the snapshot key and their sequence exceeds `snapshotSeq`. Deduplicate by sequence and ignore events whose origin is older than the current generation.
- A switch, gap, or stale reply locks the view until a current snapshot is available. During resync, gap, or reconnect recovery the mounted transcript and draft stay visible for the same conversation. The composer remains locked until recovery. Reconnecting recovers the open view after reattachment. A gap in a background subscription refreshes status through the list. If newer switch or gap evidence supersedes an in-flight snapshot, the view stays locked. A snapshot behind the current sequence floor is retried. Closing or losing a session disables the composer and removes its questions.
- A retained transcript is marked out of date until a current snapshot installs. After a failed read, a new event for the session or a return to visibility requests another read. Automatic rereads wait for the backoff window to expire, starting at **100 ms** and doubling to **2 seconds**. Each trigger schedules at most one read, and a failure alone schedules none. Retry transcript requests a read immediately and also appears on the loading view if the first read for a switched conversation fails. The composer stays locked until the current key's snapshot installs.
- Drafts are keyed by host session and conversation key. Late responses from another generation cannot update the current draft, sent count, model, or questions. Question cards come from the snapshot and request/resolution events. The host owns expiry.
- Batch changes once per animation frame, or after 250 ms while the window is hidden. Components subscribe to individual sessions and messages. Turn durations use live start and settlement events. Reconnect replay events do not provide a measured duration.
