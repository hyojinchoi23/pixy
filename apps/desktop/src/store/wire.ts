import type { BridgeError, BridgeItem, ConversationKey } from "@/bridge/types"
import { askAnswerFits, trimAskText } from "./ask"
import type { AskAnswer, AskOption, AskQuestion, AskResult, ContextUsage, EditDiff, ModelInfo, PromptQueue, SessionMeta, UiDialogMethod, UiRequest } from "./types"

export type Json = Record<string, unknown>

export function isObject(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

export function text(value: unknown): string | null {
  return typeof value === "string" ? value : null
}

export function num(value: unknown): number | null {
  return typeof value === "number" ? value : null
}

export function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : []
}

export function field(value: unknown, key: string): unknown {
  return isObject(value) ? value[key] : undefined
}

export function contentText(content: unknown): string {
  if (typeof content === "string") return content
  return list(content)
    .filter(isObject)
    .filter((block) => block.type === "text")
    .map((block) => text(block.text) ?? "")
    .join("")
}

export function editDiff(details: unknown): EditDiff | null {
  const diff = text(field(details, "diff"))
  return diff === null ? null : { diff, firstChangedLine: num(field(details, "firstChangedLine")) }
}

export function modelInfo(value: unknown): ModelInfo | null {
  if (!isObject(value)) return null
  const id = text(value.id)
  const provider = text(value.provider)
  if (id === null || provider === null) return null
  return {
    id,
    provider,
    name: text(value.name) ?? id,
    reasoning: value.reasoning === true,
    contextWindow: num(value.contextWindow) ?? 0,
    maxTokens: num(value.maxTokens) ?? 0,
  }
}

export function contextUsage(stats: unknown): ContextUsage | null {
  const usage = field(stats, "contextUsage")
  const window = num(field(usage, "contextWindow"))
  if (window === null) return null
  return { tokens: num(field(usage, "tokens")), contextWindow: window, percent: num(field(usage, "percent")) }
}

const DIALOG_METHODS: readonly UiDialogMethod[] = ["select", "confirm", "input", "editor"]
const UI_METHODS: readonly UiRequest["method"][] = ["ask", "select", "confirm", "input", "editor"]

export function conversationKey(value: unknown): ConversationKey | null {
  const conversationId = text(field(value, "conversationId"))
  const generation = num(field(value, "generation"))
  if (!conversationId || generation === null || !Number.isSafeInteger(generation) || generation < 1) return null
  return { conversationId, generation }
}

export function sameKey(a: ConversationKey | null, b: ConversationKey | null): boolean {
  return a !== null && b !== null && a.conversationId === b.conversationId && a.generation === b.generation
}

export function viewId(session: string, key: ConversationKey | null): string {
  return JSON.stringify([session, key?.conversationId, key?.generation])
}

export type WireEvent = Extract<BridgeItem, { kind: "event" }>
export type ConversationEvent = { seq: number; key: ConversationKey; body: Json }

export function completesToolResult(
  previous: Pick<WireEvent, "body" | "seq" | "key">,
  current: Pick<WireEvent, "body" | "seq" | "key">,
): boolean {
  const { toolCallId } = previous.body
  const message = current.body.message
  return previous.body.type === "tool_execution_end" && current.body.type === "message_end" &&
    field(message, "role") === "toolResult" && typeof toolCallId === "string" &&
    toolCallId === field(message, "toolCallId") && current.seq === previous.seq + 2 &&
    sameKey(conversationKey(previous.key), conversationKey(current.key))
}

export function originEvent(item: WireEvent): ConversationEvent | null {
  const key = conversationKey(item.key)
  return key === null ? null : { seq: item.seq, key, body: item.body }
}

export function changedConversation(body: Json): { key: ConversationKey; sessionFile: string | null } | null {
  if (body.type !== "host.conversation_changed") return null
  const key = conversationKey(body.current)
  return key === null ? null : { key, sessionFile: text(body.sessionFile) }
}

export function readResponse(value: unknown): { key: ConversationKey; data: unknown } {
  const key = conversationKey(field(value, "key"))
  if (key === null) throw { kind: "protocol", message: "Session response is missing its conversation key." } satisfies BridgeError
  return { key, data: field(value, "data") }
}

export function staleConversation(error: unknown): { current: ConversationKey | null } | null {
  if (field(error, "code") !== "stale_conversation") return null
  return { current: conversationKey(field(field(error, "data"), "current")) }
}

export function isAlreadyResolved(error: unknown): boolean {
  return field(error, "code") === "already_resolved"
}

function askOption(value: unknown, fromResult: boolean): AskOption | null {
  if (!isObject(value)) return null
  const { label, description, recommended } = value
  if (typeof label !== "string" || trimAskText(label) === "" ||
      (description !== undefined && typeof description !== "string" && !(fromResult && description === null)) ||
      (recommended !== undefined && typeof recommended !== "boolean")) return null
  return {
    label,
    ...(typeof description === "string" ? { description } : {}),
    ...(recommended === undefined ? {} : { recommended }),
  }
}

function askQuestions(value: unknown, fromResult = false): AskQuestion[] | null {
  if (!Array.isArray(value) || value.length === 0) return null
  const questions: AskQuestion[] = []
  for (const item of value) {
    if (!isObject(item)) return null
    const { question, options, multiple } = item
    if (typeof question !== "string" || trimAskText(question) === "" ||
        (multiple !== undefined && typeof multiple !== "boolean") ||
        (options !== undefined && !Array.isArray(options))) return null
    const decoded: AskOption[] = []
    for (const value of options ?? []) {
      const option = askOption(value, fromResult)
      if (option === null) return null
      decoded.push(option)
    }
    if (decoded.filter((option) => option.recommended).length > 1) return null
    questions.push({
      question,
      ...(options === undefined ? {} : { options: decoded }),
      ...(multiple === undefined ? {} : { multiple }),
    })
  }
  return questions
}

export function askAnswers(questions: readonly AskQuestion[], value: unknown): AskAnswer[] | null {
  if (!Array.isArray(value) || value.length !== questions.length) return null
  const answers: AskAnswer[] = []
  for (const [index, entry] of value.entries()) {
    if (!isObject(entry) || !Array.isArray(entry.picked) ||
        !entry.picked.every((pick): pick is number => typeof pick === "number") ||
        ("text" in entry && typeof entry.text !== "string") ||
        Object.keys(entry).some((key) => key !== "picked" && key !== "text")) return null
    const answer = { picked: entry.picked, ...(typeof entry.text === "string" ? { text: entry.text } : {}) }
    if (!askAnswerFits(questions[index], answer)) return null
    answers.push(answer)
  }
  return answers
}

export function askResult(details: unknown): AskResult | null {
  const questions = askQuestions(field(details, "questions"), true)
  if (questions === null) return null
  if (field(details, "cancelled") === true) return { questions, cancelled: true }
  const answers = askAnswers(questions, field(details, "answers"))
  return answers === null ? null : { questions, answers }
}

function uiRequest(
  session: string, key: ConversationKey, id: string | null, kind: unknown, payload: unknown,
  timing: Pick<UiRequest, "requestedAt" | "expiresAt">,
): UiRequest | null {
  if (id === null) return null
  const identity = { session, key, id, ...timing }
  if (kind === "ask") {
    const questions = askQuestions(field(payload, "questions"))
    return questions === null ? null : { ...identity, method: "ask", questions }
  }
  const method = DIALOG_METHODS.find((candidate) => candidate === kind)
  if (method === undefined) return null
  return {
    ...identity,
    method,
    title: text(field(payload, "title")) ?? "",
    message: text(field(payload, "message")),
    options: list(field(payload, "options")).filter((option): option is string => typeof option === "string"),
    placeholder: text(field(payload, "placeholder")),
    prefill: text(field(payload, "prefill")),
  }
}

export function isUiRequestEvent(body: Json): boolean {
  return body.type === "extension_ui_request" && text(body.id) !== null &&
    UI_METHODS.some((method) => method === body.method)
}

export function liveUiRequest(session: string, key: ConversationKey, body: Json): UiRequest | null {
  if (body.type !== "extension_ui_request") return null
  return uiRequest(session, key, text(body.id), body.method, body, {
    requestedAt: num(body.requestedAt), expiresAt: null,
  })
}

export function snapshotUiRequest(session: string, key: ConversationKey, item: unknown): UiRequest | null {
  if (!sameKey(key, conversationKey(field(item, "key")))) return null
  return uiRequest(session, key, text(field(item, "requestId")), field(item, "method"), field(item, "payload"), {
    requestedAt: num(field(item, "requestedAt")), expiresAt: num(field(item, "expiresAt")),
  })
}

export function resolvedRequest(body: Json): string | null {
  return body.type === "extension_ui_resolved" ? text(body.requestId) : null
}

export function promptQueue(value: unknown): PromptQueue {
  const strings = (items: unknown) => list(items).filter((item): item is string => typeof item === "string")
  return { steering: strings(field(value, "steering")), followUp: strings(field(value, "followUp")) }
}

type SessionSettings = Partial<Pick<SessionMeta, "model" | "thinkingLevel" | "steeringMode" | "followUpMode">>

export function sessionSettings(value: unknown): SessionSettings {
  if (!isObject(value)) return {}
  const settings: SessionSettings = {}
  if ("model" in value) settings.model = modelInfo(value.model)
  for (const name of ["thinkingLevel", "steeringMode", "followUpMode"] as const) {
    if (name in value) settings[name] = text(value[name])
  }
  return settings
}

export function sessionStateChange(body: Json): SessionSettings {
  if (body.type === "thinking_level_changed") return sessionSettings({ thinkingLevel: body.level })
  return sessionSettings(body.state)
}

export function replacementMessages(body: Json): unknown[] | null {
  switch (body.type) {
    case "compaction_end":
    case "agent_settled":
    case "session_state_changed":
      return Array.isArray(body.messages) ? body.messages : null
    default:
      return null
  }
}

export type Snapshot = {
  key: ConversationKey
  seq: number
  messages: unknown[]
  state: unknown
  assistant: unknown
  tools: Json[]
  queue: PromptQueue
  requests: UiRequest[]
}

export function readSnapshot(session: string, value: unknown): Snapshot {
  const { key, data } = readResponse(value)
  const seq = num(field(data, "snapshotSeq"))
  if (seq === null || !Number.isSafeInteger(seq) || seq < 0 ||
      !sameKey(key, conversationKey(field(data, "key"))) || !Array.isArray(field(data, "messages")) ||
      !isObject(field(data, "state")) || !isObject(field(data, "queue")) || !Array.isArray(field(data, "pendingUiRequests"))) {
    throw { kind: "protocol", message: "Invalid conversation snapshot." } satisfies BridgeError
  }
  const activeTurn = field(data, "activeTurn")
  const requests = list(field(data, "pendingUiRequests")).flatMap((item) => {
    const request = snapshotUiRequest(session, key, item)
    return request === null ? [] : [request]
  })
  return {
    key, seq, messages: list(field(data, "messages")), state: field(data, "state"),
    assistant: field(activeTurn, "assistant"), tools: list(field(activeTurn, "tools")).filter(isObject),
    queue: promptQueue(field(data, "queue")), requests,
  }
}

const ERROR_KINDS: readonly BridgeError["kind"][] = [
  "serveNotFound",
  "serveStartFailed",
  "protocolMismatch",
  "disconnected",
  "timeout",
  "command",
  "notAttached",
  "alreadyAttached",
  "io",
  "protocol",
]

export function bridgeError(error: unknown): BridgeError {
  const kind = ERROR_KINDS.find((candidate) => candidate === field(error, "kind"))
  const message = text(field(error, "message"))
  if (kind !== undefined && message !== null) {
    const code = text(field(error, "code"))
    return code === null ? { kind, message } : { kind, message, code, data: field(error, "data") }
  }
  return { kind: "io", message: error instanceof Error ? error.message : String(error) }
}
