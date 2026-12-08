import type { AttachInfo, BridgeError, BridgeItem, ConversationKey, SessionSummary, StoredSession } from "@/bridge/types"
import type { Json, WireEvent } from "./wire"

const utf8 = new TextEncoder()

export function measuredItems(items: BridgeItem[]) {
  const itemBytes = items.map((item) => utf8.encode(JSON.stringify(item)).byteLength + 1)
  return { items, itemBytes, byteSize: itemBytes.reduce((total, bytes) => total + bytes, 0) }
}

export const emptyQueue = () => ({ steering: [] as string[], followUp: [] as string[] })

export function sessionSummary(info: Pick<SessionSummary, "session" | "key" | "sessionFile" | "cwd" | "title" | "lastSeq" | "isStreaming" | "pendingUiRequestCount">): SessionSummary {
  return { ...info, state: "running", exitCode: null, attached: 0 }
}

export function attachment(summary: SessionSummary, firstSeq: number, since: number): AttachInfo {
  const { session, key, title, sessionFile, cwd, state, lastSeq, isStreaming, pendingUiRequestCount } = summary
  return {
    session, key, title, sessionFile, cwd, state, lastSeq, firstSeq, gap: since + 1 < firstSeq,
    isStreaming: isStreaming ?? false, pendingUiRequestCount: pendingUiRequestCount ?? 0,
  }
}

export function storedSession(path: string, cwd: string, firstMessage: string, id = path): StoredSession {
  return { path, id, cwd, name: null, parentSessionPath: null, created: null, modified: 0, messageCount: 1, firstMessage }
}

export const sessionReply = (key: ConversationKey, data: unknown) => ({ key, data })

export function snapshotReply(
  key: ConversationKey,
  snapshotSeq: number,
  messages: readonly unknown[],
  state: Json,
  activeTurn: { assistant: Json | null; tools: Json[] } | null = null,
  queue = emptyQueue(),
  pendingUiRequests: Json[] = [],
) {
  return sessionReply(key, {
    key, snapshotSeq, messages,
    state: { ...state, messageCount: messages.length, pendingMessageCount: queue.steering.length + queue.followUp.length },
    activeTurn, queue, pendingUiRequests,
  })
}

export function staleError(current: ConversationKey): BridgeError {
  return { kind: "command", message: "The conversation changed.", code: "stale_conversation", data: { current } }
}

export function alreadyResolved(requestId: unknown): BridgeError {
  return { kind: "command", message: "The extension UI request has already been resolved", code: "already_resolved", data: { requestId } }
}

export function eventItem(wire: Json & { session: string; seq: number }): WireEvent {
  const { session, seq, key, ...body } = wire
  return { kind: "event", session, seq, ...(key === undefined ? {} : { key }), body }
}

export function gapItem(wire: { type: "host.gap"; session: string; firstSeq: number }) {
  return { kind: "gap", session: wire.session, firstSeq: wire.firstSeq } as const
}

export const stderrEvent = (line: string) => ({ type: "host.stderr", text: line })
export const closedEvent = (exitCode: number) => ({ type: "host.session_closed", exitCode })
export const conversationChanged = (previous: ConversationKey, current: ConversationKey, sessionFile: string | null, reason: string) =>
  ({ type: "host.conversation_changed", previous, current, sessionFile, reason })

export const liveRequest = (id: string, method: string, payload: Json, requestedAt?: number) =>
  ({ type: "extension_ui_request", id, method, ...payload, ...(requestedAt === undefined ? {} : { requestedAt }) })
export const confirmRequest = (id: string, title: string, timing: { timeout?: number; requestedAt?: number } = {}) =>
  liveRequest(id, "confirm", { title, message: "Answer to continue.", ...timing })

export const pendingRequest = (key: ConversationKey, requestId: string, method: string, payload: Json, expiresAt?: number, requestedAt?: number) =>
  ({ key, requestId, method, payload, ...(expiresAt === undefined ? {} : { expiresAt }), ...(requestedAt === undefined ? {} : { requestedAt }) })

export const resolutionEvent = (requestId: string, reason: string) => ({ type: "extension_ui_resolved", requestId, reason })

export const textContent = (text: string) => [{ type: "text", text }]
export const userMessage = (text: string, timestamp: number) => ({ role: "user", content: textContent(text), timestamp })
const emptyUsage = {
  input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
}

export function assistant(content: unknown[], stopReason = "pending", timestamp = 0) {
  return { role: "assistant", content, api: "openai-completions", provider: "mock", model: "mock-1", usage: emptyUsage, stopReason, timestamp }
}

export const assistantMessage = (text: string, timestamp: number) => assistant(textContent(text), "stop", timestamp)
export const messageStart = (message: unknown) => ({ type: "message_start", message })
export const messageEnd = (message: unknown) => ({ type: "message_end", message })
export const messageUpdate = (type: string, contentIndex: number, fields: Json = {}) =>
  ({ type: "message_update", usage: emptyUsage, assistantMessageEvent: { type, contentIndex, ...fields } })

export const toolCall = (id: string, name: string, args: Json = {}) => ({ type: "toolCall", id, name, arguments: args })
export const partialToolCall = (id: string, name: string, partialJson: string) => ({ ...toolCall(id, name), partialJson })
export const toolStart = (toolCallId: string, toolName: string, args: Json = {}) => ({ type: "tool_execution_start", toolCallId, toolName, args })
export const toolUpdate = (toolCallId: string, toolName: string, partialResult: Json, args: Json = {}) =>
  ({ type: "tool_execution_update", toolCallId, toolName, args, partialResult })
export const toolEnd = (toolCallId: string, toolName: string, result: Json, isError = false) =>
  ({ type: "tool_execution_end", toolCallId, toolName, result, isError })
export const toolResult = (toolCallId: string, toolName: string, content: unknown[], timestamp: number, isError = false) =>
  ({ role: "toolResult", toolCallId, toolName, content, timestamp, isError })

export const queueEvent = (steering: string[], followUp: string[]) => ({ type: "queue_update", steering, followUp })
export const stateEvent = (state: Json) => ({ type: "session_state_changed", state })
export const thinkingEvent = (level: string) => ({ type: "thinking_level_changed", level })
export const agentEnd = (messages: unknown[] = [], willRetry = false) => ({ type: "agent_end", messages, willRetry })
export const turnEnd = (message: unknown, toolResults: unknown[]) => ({ type: "turn_end", message, toolResults })
export const settledEvent = (aborted = false, messages?: unknown[]) =>
  ({ type: "agent_settled", aborted, ...(messages === undefined ? {} : { messages }) })
export const bashHistoryEvent = (messages: unknown[]) => ({ type: "session_state_changed", messages })
export const compactionHistoryEvent = (messages: unknown[]) => ({
  type: "compaction_end", reason: "manual", result: { summary: "Compacted", firstKeptEntryId: "a1", tokensBefore: 100 },
  aborted: false, willRetry: false, messages,
})
