import type { AttachInfo, BridgeError, ConversationKey, SessionSummary } from "./types"
import type { CommandFields } from "./bridge"
import { askAnswers, conversationKey, field, isObject, list, num, sameKey, snapshotUiRequest, text, type Json, type WireEvent } from "@/store/wire"
import {
  alreadyResolved, attachment, conversationChanged, emptyQueue, eventItem, partialToolCall, pendingRequest,
  queueEvent, resolutionEvent, sessionReply, sessionSummary, snapshotReply, staleError,
} from "@/store/wireFixtures"

const SCOPED = new Set([
  "prompt", "steer", "follow_up", "abort", "clear_queue", "set_steering_mode", "set_follow_up_mode",
  "set_model", "cycle_model", "set_thinking_level", "cycle_thinking_level", "extension_ui_response",
  "switch_session", "new_session", "fork", "clone", "navigate_tree",
])

export class FakeConversation {
  key: ConversationKey
  lastSeq = 0
  messages: unknown[] = []
  kept: WireEvent[] = []
  state: Json
  switching = false
  private assistant: Json | null = null
  private readonly tools = new Map<string, Json>()
  private readonly requests = new Map<string, Json>()
  private queue = emptyQueue()

  constructor(
    readonly session: string,
    readonly cwd: string,
    conversationId: string,
    public sessionFile: string | null,
    state: Json = {},
  ) {
    this.key = { conversationId, generation: 1 }
    this.state = {
      isStreaming: false, isCompacting: false, thinkingLevel: "off",
      steeringMode: "one-at-a-time", followUpMode: "one-at-a-time", autoCompactionEnabled: true, ...state,
    }
  }

  get summary(): SessionSummary {
    return sessionSummary({
      session: this.session, key: this.key, sessionFile: this.sessionFile, cwd: this.cwd,
      title: text(this.state.sessionName), lastSeq: this.lastSeq,
      isStreaming: this.state.isStreaming === true, pendingUiRequestCount: this.requests.size,
    })
  }

  attached(since: number, expectedConversationId?: string): AttachInfo {
    if (expectedConversationId !== undefined && expectedConversationId !== this.key.conversationId) throw staleError(this.key)
    return attachment(this.summary, this.kept[0]?.seq ?? this.lastSeq + 1, since)
  }

  switchTo(conversationId: string, sessionFile: string | null, messages: unknown[] = [], reason = "switch_session"): WireEvent {
    const previous = this.key
    this.key = { conversationId, generation: previous.generation + 1 }
    this.sessionFile = sessionFile
    this.messages = messages
    this.state = { ...this.state, isStreaming: false }
    this.requests.clear()
    this.tools.clear()
    this.assistant = null
    this.queue = emptyQueue()
    this.switching = false
    return this.keep(conversationChanged(previous, this.key, sessionFile, reason))
  }

  keep(body: Json, key = this.key): WireEvent {
    const hostEvent = typeof body.type === "string" && body.type.startsWith("host.")
    const item = eventItem({ ...body, session: this.session, seq: ++this.lastSeq, ...(hostEvent ? {} : { key }) })
    this.kept.push(item)
    if (!hostEvent && sameKey(key, this.key)) this.reduce(body)
    return item
  }

  resolve(requestId: string, reason: string): WireEvent {
    return this.keep(resolutionEvent(requestId, reason))
  }

  snapshot() {
    const activeTurn = this.state.isStreaming === true || this.assistant !== null || this.tools.size > 0
      ? { assistant: this.assistant, tools: [...this.tools.values()] }
      : null
    const requests = [...this.requests.values()].sort((a, b) => String(a.requestId).localeCompare(String(b.requestId)))
    return snapshotReply(this.key, this.lastSeq, [...this.messages], this.readState(), activeTurn, this.queue, requests)
  }

  private readState(): Json {
    return {
      ...this.state, sessionId: this.key.conversationId, ...(this.sessionFile === null ? {} : { sessionFile: this.sessionFile }),
      messageCount: this.messages.length, pendingMessageCount: this.queue.steering.length + this.queue.followUp.length,
    }
  }

  check(kind: string, fields: CommandFields): void {
    if (SCOPED.has(kind) && (this.switching || !sameKey(this.key, conversationKey(fields.expected)))) {
      throw staleError(this.key)
    }
  }

  answer(kind: string, fields: CommandFields, emit: (item: WireEvent) => void, models: readonly unknown[] = []) {
    this.check(kind, fields)
    const key = this.key
    let data: unknown = null
    switch (kind) {
      case "get_messages":
        return this.snapshot()
      case "get_state":
        data = this.readState()
        break
      case "get_available_models":
        data = { models }
        break
      case "prompt":
        data = { disposition: this.state.isStreaming === true ? "queued" : "started" }
        if (this.state.isStreaming === true) {
          const next = text(fields.message) ?? ""
          const queue = fields.streamingBehavior === "steer"
            ? { ...this.queue, steering: [...this.queue.steering, next] }
            : { ...this.queue, followUp: [...this.queue.followUp, next] }
          emit(this.keep(queueEvent(queue.steering, queue.followUp)))
        }
        break
      case "clear_queue":
        data = this.queue
        emit(this.keep(queueEvent([], [])))
        break
      case "set_model":
        data = models.find((model) => field(model, "id") === fields.modelId && field(model, "provider") === fields.provider) ?? null
        this.state = { ...this.state, model: data }
        break
      case "set_thinking_level":
        this.state = { ...this.state, thinkingLevel: fields.level }
        break
      case "extension_ui_response": {
        const requestId = text(fields.requestId)
        const request = requestId === null ? undefined : this.requests.get(requestId)
        if (requestId === null || request === undefined) throw alreadyResolved(fields.requestId)
        const answer = fields.answer
        const cancelled = field(answer, "cancelled") === true
        if (!this.acceptsAnswer(request, answer, cancelled)) {
          throw { kind: "command", message: "Invalid answer for the extension UI request" } satisfies BridgeError
        }
        emit(this.resolve(requestId, cancelled ? "cancelled" : "answered"))
        break
      }
      case "new_session":
      case "switch_session":
      case "fork":
      case "clone":
      case "navigate_tree": {
        const conversationId = text(fields.conversationId) ?? (kind === "navigate_tree" ? key.conversationId : `${this.session}-${key.generation + 1}`)
        emit(this.switchTo(conversationId, text(fields.sessionFile), [], kind))
        data = { current: this.key }
        break
      }
    }
    return sessionReply(key, data)
  }

  private acceptsAnswer(request: Json, answer: unknown, cancelled: boolean): boolean {
    if (request.method === "ask") {
      if (!isObject(answer) || Object.keys(answer).length !== 1) return false
      if (cancelled) return true
      const ask = snapshotUiRequest(this.session, this.key, request)
      return ask?.method === "ask" && askAnswers(ask.questions, answer.answers) !== null
    }
    return cancelled || (request.method === "confirm"
      ? typeof field(answer, "confirmed") === "boolean"
      : typeof field(answer, "value") === "string")
  }

  private reduce(body: Json): void {
    if (["agent_settled", "compaction_end", "session_state_changed"].includes(String(body.type)) && Array.isArray(body.messages)) {
      this.messages = [...body.messages]
    }
    switch (body.type) {
      case "agent_start":
        this.state = { ...this.state, isStreaming: true }
        break
      case "agent_settled":
        this.state = { ...this.state, isStreaming: false }
        this.assistant = null
        this.tools.clear()
        break
      case "message_start":
        if (isObject(body.message) && body.message.role === "assistant") this.assistant = body.message
        break
      case "message_update":
        this.updatePartial(body.assistantMessageEvent, body.usage)
        break
      case "message_end":
        if (field(body.message, "role") === "assistant") this.assistant = null
        this.messages.push(body.message)
        break
      case "tool_execution_start":
      case "tool_execution_update": {
        const { toolCallId, toolName, args, parentToolCallId, partialResult } = body
        if (typeof toolCallId === "string") this.tools.set(toolCallId, {
          toolCallId, toolName, args,
          ...(parentToolCallId === undefined ? {} : { parentToolCallId }),
          ...(partialResult === undefined ? {} : { partialResult }),
        })
        break
      }
      case "tool_execution_end": {
        const id = text(body.toolCallId)
        if (id !== null) this.tools.delete(id)
        break
      }
      case "queue_update":
        this.queue = { steering: list(body.steering).filter((item) => typeof item === "string"), followUp: list(body.followUp).filter((item) => typeof item === "string") }
        break
      case "compaction_start":
      case "compaction_end":
        this.state = { ...this.state, isCompacting: body.type === "compaction_start" }
        break
      case "session_state_changed":
        if (isObject(body.state)) this.state = { ...this.state, ...body.state }
        break
      case "thinking_level_changed":
        this.state = { ...this.state, thinkingLevel: body.level }
        break
      case "extension_ui_request": {
        const { type: _, id, method, requestedAt, ...payload } = body
        if (typeof id === "string" && typeof method === "string" && ["select", "confirm", "input", "editor", "ask"].includes(method)) {
          const timeout = num(payload.timeout)
          const expiresAt = timeout !== null && timeout > 0 ? Date.now() + timeout : undefined
          this.requests.set(id, {
            ...pendingRequest(this.key, id, method, payload, expiresAt),
            ...(requestedAt === undefined ? {} : { requestedAt }),
          })
        }
        break
      }
      case "extension_ui_resolved": {
        if (typeof body.requestId === "string") this.requests.delete(body.requestId)
        break
      }
    }
  }

  private updatePartial(event: unknown, usage: unknown): void {
    if (this.assistant === null || !isObject(event)) return
    const content = [...list(this.assistant.content)]
    const index = num(event.contentIndex) ?? 0
    switch (event.type) {
      case "text_start":
        content[index] = { type: "text", text: "" }
        break
      case "thinking_start":
        content[index] = { type: "thinking", thinking: "" }
        break
      case "text_delta":
        content[index] = { type: "text", text: (text(field(content[index], "text")) ?? "") + (text(event.delta) ?? "") }
        break
      case "thinking_delta":
        content[index] = { type: "thinking", thinking: (text(field(content[index], "thinking")) ?? "") + (text(event.delta) ?? "") }
        break
      case "text_end":
        content[index] = { type: "text", text: event.content }
        break
      case "thinking_end":
        content[index] = { type: "thinking", thinking: event.content }
        break
      case "toolcall_start":
        content[index] = partialToolCall(text(event.id) ?? "", text(event.toolName) ?? "", "")
        break
      case "toolcall_delta": {
        const block = content[index]
        if (isObject(block)) content[index] = { ...block, partialJson: (text(block.partialJson) ?? "") + (text(event.delta) ?? "") }
        break
      }
      case "toolcall_end":
        if (isObject(event.toolCall)) content[index] = { ...event.toolCall, type: "toolCall" }
        break
      case "done":
      case "error": {
        const message = event.type === "done" ? event.message : event.error
        if (isObject(message)) this.assistant = message
        return
      }
    }
    this.assistant = { ...this.assistant, content, usage }
  }
}
