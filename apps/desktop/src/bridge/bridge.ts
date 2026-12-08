import type { AttachInfo, BridgeBatch, BridgeError, ConnectReply, SessionSummary, StoredSession } from "./types"

export const BRIDGE_POLL_MS = 10_000

export type StoredQuery = { cwd?: string; all?: boolean }

export type CommandFields = Record<string, unknown>

export interface PixyBridge {
  connect(): Promise<ConnectReply>
  nextBatch(after: number): Promise<BridgeBatch | null>
  setOpenSessions(ids: string[]): Promise<void>
  listSessions(): Promise<SessionSummary[]>
  listStored(query: StoredQuery): Promise<StoredSession[]>
  createSession(cwd: string, args?: string[]): Promise<AttachInfo>
  attachSession(session: string, since: number, expectedConversationId?: string): Promise<AttachInfo>
  detachSession(session: string): Promise<void>
  closeSession(session: string): Promise<void>
  request(session: string, kind: string, fields: CommandFields): Promise<unknown>
  quitAndStopSessions(): Promise<void>
  onQuitFailure?(listener: (error: BridgeError) => void): () => void
}

export type Platform = "macos" | "windows" | "linux" | "web"

export interface WindowControls {
  platform: Platform
  minimize(): Promise<void>
  toggleMaximize(): Promise<void>
  isMaximized(): Promise<boolean>
  close(): Promise<void>
  startDragging(): Promise<void>
}
