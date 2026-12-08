import type { BridgeError, ConnectInfo, ConversationKey, StoredSession } from "@/bridge/types"

export type ConnectionState = (
  | { status: "idle" }
  | { status: "connecting" }
  | { status: "connected"; info: ConnectInfo }
  | { status: "reconnecting"; info: ConnectInfo | null; attempt: number | null }
  | { status: "closed"; info: ConnectInfo | null }
  | { status: "failed"; error: BridgeError }
) & { pollError?: string | null }

export type StoredGroup = { cwd: string; sessions: readonly StoredSession[] }

export type TextPart = { type: "text"; text: string }
export type ThinkingPart = { type: "thinking"; text: string }
export type AssistantPart = TextPart | ThinkingPart

export type UserItem = { kind: "user"; id: string; text: string }

export type AssistantItem = {
  kind: "assistant"
  id: string
  parts: readonly AssistantPart[]
  streaming: boolean
  stopReason: string | null
  errorMessage: string | null
}

export type ToolStatus = "pending" | "running" | "done" | "error" | "notRun"

export type EditDiff = { diff: string; firstChangedLine: number | null }

export type ToolResult = { text: string; details: unknown; ask?: AskResult }

export type ToolItem = {
  kind: "tool"
  id: string
  toolCallId: string
  name: string
  args: Record<string, unknown>
  argsText: string
  status: ToolStatus
  output: string
  result: ToolResult | null
  diff: EditDiff | null
}

export type TranscriptItem = UserItem | AssistantItem | ToolItem

export type TurnStatus =
  | { kind: "idle" }
  | { kind: "working"; startedAt: number | null }
  | { kind: "done"; durationMs: number | null }

export type ModelInfo = {
  id: string
  name: string
  provider: string
  reasoning: boolean
  contextWindow: number
  maxTokens: number
}

export type ContextUsage = { tokens: number | null; contextWindow: number; percent: number | null }

export type SessionEnd = "closed" | "lost"

export type SessionMeta = {
  cwd: string | null
  model: ModelInfo | null
  thinkingLevel: string | null
  steeringMode: string | null
  followUpMode: string | null
  contextUsage: ContextUsage | null
  sessionFile: string | null
  key: ConversationKey | null
  loaded: boolean
  hasTranscript: boolean
  snapshotFailed: boolean
  ended: SessionEnd | null
}

export type UiDialogMethod = "select" | "confirm" | "input" | "editor"

type UiRequestIdentity = {
  session: string
  key: ConversationKey
  id: string
  requestedAt: number | null
  expiresAt: number | null
}

export type UiDialogRequest = UiRequestIdentity & {
  method: UiDialogMethod
  title: string
  message: string | null
  options: readonly string[]
  placeholder: string | null
  prefill: string | null
}

export type AskOption = { label: string; description?: string; recommended?: boolean }
export type AskQuestion = { question: string; options?: readonly AskOption[]; multiple?: boolean }
export type AskAnswer = { picked: readonly number[]; text?: string }
export type AskRequest = UiRequestIdentity & { method: "ask"; questions: readonly AskQuestion[] }
export type AskResult = Pick<AskRequest, "questions"> & ({ answers: readonly AskAnswer[] } | { cancelled: true })
export type UiRequest = UiDialogRequest | AskRequest

export type UiAnswer = { value: string } | { confirmed: boolean } | { cancelled: true } | { answers: readonly AskAnswer[] }
export type UiAnswerFailure = { requestId: string; error: unknown }

export type PromptQueue = { steering: readonly string[]; followUp: readonly string[] }

export type PromptDisposition = "started" | "queued" | "handled"

export type PromptMode = "prompt" | "steer" | "follow_up"

export type SessionTarget = { kind: "running"; session: string; conversationId?: string } | { kind: "stored"; path: string; cwd: string; conversationId: string }
