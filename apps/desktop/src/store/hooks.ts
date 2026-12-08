import { createContext, createElement, useCallback, useContext, useSyncExternalStore, type ReactNode } from "react"
import { keys, type PixyStore } from "./store"
import type { ConnectionState, PromptQueue, SessionMeta, StoredGroup, TranscriptItem, TurnStatus, UiRequest } from "./types"
import type { SessionSummary } from "@/bridge/types"

const StoreContext = createContext<PixyStore | null>(null)

export function StoreProvider({ store, children }: { store: PixyStore; children: ReactNode }) {
  return createElement(StoreContext.Provider, { value: store }, children)
}

export function useStore(): PixyStore {
  const store = useContext(StoreContext)
  if (store === null) throw new Error("useStore needs a StoreProvider")
  return store
}

function useKey<T>(key: string, read: (store: PixyStore) => T): T {
  const store = useStore()
  const subscribe = useCallback((listener: () => void) => store.subscribe(key, listener), [store, key])
  return useSyncExternalStore(subscribe, () => read(store))
}

export function useConnection(): ConnectionState {
  return useKey(keys.connection, (store) => store.connection)
}

export function useSessionList(): readonly SessionSummary[] {
  return useKey(keys.sessions, (store) => store.sessions)
}

export function useStoredGroups(): readonly StoredGroup[] {
  return useKey(keys.stored, (store) => store.storedGroups)
}

export function useTranscriptIds(session: string): readonly string[] {
  return useKey(keys.transcript(session), (store) => store.transcriptIds(session))
}

export function useMessage(session: string, id: string): TranscriptItem | undefined {
  return useKey(keys.message(session, id), (store) => store.message(session, id))
}

export function useTurnStatus(session: string): TurnStatus {
  return useKey(keys.turn(session), (store) => store.turn(session))
}

export function useNeedsYou(): ReadonlyMap<string, number> {
  return useKey(keys.needsYou, (store) => store.needsYou)
}

export function useUiRequests(session: string): readonly UiRequest[] {
  return useKey(keys.requests(session), (store) => store.requests(session))
}

export function useAnswerLocked(session: string): boolean {
  return useKey(keys.answer(session), (store) => store.answerLocked(session))
}

export function useSessionLinks(): ReadonlyMap<string, string> {
  return useKey(keys.routes, (store) => store.links)
}

export function useLoadedSessions(): ReadonlySet<string> {
  return useKey(keys.routes, (store) => store.loaded)
}

export function useSessionMeta<T = SessionMeta>(session: string, select?: (meta: SessionMeta) => T): T {
  return useKey(keys.meta(session), (store) => {
    const meta = store.meta(session)
    return select === undefined ? (meta as T) : select(meta)
  })
}

export function usePromptQueue(session: string): PromptQueue {
  return useKey(keys.queue(session), (store) => store.promptQueue(session))
}

export function useSentCount(session: string): number {
  return useKey(keys.sent(session), (store) => store.sent(session))
}

export function useUnreadDone(): ReadonlySet<string> {
  return useKey(keys.unread, (store) => store.unreadDone)
}
