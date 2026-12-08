export type ConversationKey = Readonly<{ conversationId: string; generation: number }>

export type ConnectInfo = {
  agentDir: string
  endpoint: string
  started: boolean
  protocol: number
}

export type SessionSummary = {
  session: string
  key: ConversationKey
  title: string | null
  sessionFile: string | null
  isStreaming?: boolean
  pendingUiRequestCount?: number
  cwd: string
  state: "running" | "closed"
  exitCode: number | null
  lastSeq: number
  attached: number
}

export type StoredSession = {
  path: string
  id: string
  cwd: string
  name: string | null
  parentSessionPath: string | null
  created: number | null
  modified: number
  messageCount: number
  firstMessage: string
}

export type AttachInfo = {
  session: string
  key: ConversationKey
  title: string | null
  sessionFile: string | null
  cwd: string
  state: "running" | "closed"
  firstSeq: number
  lastSeq: number
  gap: boolean
  isStreaming: boolean
  pendingUiRequestCount: number
}

export type BridgeError = {
  kind:
    | "serveNotFound"
    | "serveStartFailed"
    | "protocolMismatch"
    | "disconnected"
    | "timeout"
    | "command"
    | "notAttached"
    | "alreadyAttached"
    | "io"
    | "protocol"
  message: string
  code?: string
  data?: unknown
}

export type BridgeBatch = {
  batchId: number
  resetCursor?: boolean
  byteSize: number
  itemBytes: number[]
  items: BridgeItem[]
}

export type ConnectionItem = {
  kind: "connection"
  state: "connected" | "reconnecting" | "closed"
  attempt?: number
  revision?: number
  disconnectRevision?: number
  disconnected?: boolean
}

export type ConnectReply = { info: ConnectInfo; connection: ConnectionItem }

export type BridgeItem =
  | { kind: "event"; session: string; seq: number; key?: unknown; body: Record<string, unknown> }
  | { kind: "advance"; session: string; firstSeq: number; seq: number; viewSafe?: boolean }
  | { kind: "resync"; session: string; seq: number; settled?: { key: unknown; seq: number }; force?: true }
  | { kind: "replayPending"; session: string }
  | { kind: "gap"; session: string; firstSeq: number }
  | { kind: "lost"; session: string }
  | ConnectionItem
  | { kind: "failure"; error: BridgeError }
