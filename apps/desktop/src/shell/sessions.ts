import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react"
import {
  keys,
  useConnection,
  useLoadedSessions,
  useSessionLinks,
  useStore,
  useTranscriptIds,
  type PixyStore,
  type SessionTarget,
  type TranscriptItem,
} from "@/store"
import { bridgeError } from "@/store/wire"
import { firstLine } from "./format"

export type RouterStore = Pick<PixyStore, "openSession" | "newSession">

export type RouterState = {
  selected: string | null
  opening: string | null
  creating: boolean
  error: string | null
}

export type Routing = RouterState & { links: ReadonlyMap<string, string>; attached: ReadonlySet<string> }

export function errorMessage(error: unknown): string {
  return bridgeError(error).message
}

export function targetKey(target: SessionTarget): string {
  return target.kind === "running" ? `s:${target.session}` : `p:${target.path}`
}

export class SessionRouter {
  private state: RouterState = { selected: null, opening: null, creating: false, error: null }
  private intent = 0
  private creation: Promise<string | null> | null = null
  private pending: { key: string; conversationId?: string; work: Promise<string> } | null = null
  private readonly listeners = new Set<() => void>()

  constructor(private readonly store: RouterStore, private readonly onSelect?: (session: string) => void) {}

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => this.listeners.delete(listener)
  }

  snapshot = (): RouterState => this.state

  async open(target: SessionTarget): Promise<void> {
    const intent = ++this.intent
    const key = targetKey(target)
    this.patch({ opening: key, error: null })
    try {
      const session = await this.attach(target, key)
      if (intent === this.intent) this.patch({ selected: session, opening: null })
    } catch (error) {
      if (intent === this.intent) this.patch({ opening: null, error: errorMessage(error) })
    }
  }

  create(cwd: string): Promise<string | null> {
    if (this.creation !== null) return this.creation
    this.pending = null
    const intent = ++this.intent
    this.patch({ creating: true, opening: null, error: null })
    const creation = this.store
      .newSession(cwd)
      .then(
        (session) => {
          this.patch(intent === this.intent ? { creating: false, selected: session } : { creating: false })
          return null
        },
        (error: unknown) => {
          this.patch({ creating: false })
          return errorMessage(error)
        },
      )
      .finally(() => {
        this.creation = null
      })
    this.creation = creation
    return creation
  }

  report(message: string): void {
    this.patch({ error: message })
  }

  dismissError(): void {
    this.patch({ error: null })
  }

  private attach(target: SessionTarget, key: string): Promise<string> {
    if (this.pending?.key === key && this.pending.conversationId === target.conversationId) return this.pending.work
    const work = this.store.openSession(target).finally(() => {
      if (this.pending?.work === work) this.pending = null
    })
    this.pending = { key, conversationId: target.conversationId, work }
    return work
  }

  private patch(change: Partial<RouterState>): void {
    this.state = { ...this.state, ...change }
    if (change.selected != null) this.onSelect?.(change.selected)
    for (const listener of this.listeners) listener()
  }
}

export function useSessionRouter(): [Routing, SessionRouter] {
  const store = useStore()
  const [router] = useState(() => new SessionRouter(store, (session) => store.selectSession(session)))
  const state = useSyncExternalStore(router.subscribe, router.snapshot)
  const links = useSessionLinks()
  const attached = useLoadedSessions()
  return [useMemo(() => ({ ...state, links, attached }), [state, links, attached]), router]
}

export function useListsLoaded(onFail: (error: unknown) => void): boolean {
  const store = useStore()
  const subscribe = useCallback((listener: () => void) => store.subscribe(keys.stored, listener), [store])
  const loaded = useSyncExternalStore(subscribe, () => store.storedLoaded)
  const connected = useConnection().status === "connected"
  useEffect(() => {
    if (connected && !loaded) store.loadStoredList().catch(onFail)
  }, [connected, loaded, store, onFail])
  return loaded
}

const NO_SESSIONS: readonly string[] = []

export function useWorkingSessions(candidates: readonly string[]): readonly string[] {
  const store = useStore()
  const last = useRef(NO_SESSIONS)
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = candidates.map((session) => store.subscribe(keys.turn(session), listener))
      return () => {
        for (const stop of stops) stop()
      }
    },
    [store, candidates],
  )
  const read = useCallback(() => {
    const working = candidates.filter((session) => store.turn(session).kind === "working")
    const unchanged = working.length === last.current.length && working.every((session, index) => session === last.current[index])
    if (!unchanged) last.current = working
    return last.current
  }, [store, candidates])
  return useSyncExternalStore(subscribe, read)
}

export function activityOf(item: TranscriptItem | undefined): string {
  if (item?.kind !== "tool" || item.status !== "running") return "Thinking"
  const command = item.args.command
  if (typeof command === "string" && command.trim() !== "") return firstLine(command)
  const path = item.args.path
  return typeof path === "string" && path !== "" ? `${item.name} ${path}` : item.name
}

export function useActivity(session: string): string {
  const store = useStore()
  const ids = useTranscriptIds(session)
  const last = ids[ids.length - 1] ?? ""
  const subscribe = useCallback((listener: () => void) => store.subscribe(keys.message(session, last), listener), [store, session, last])
  return useSyncExternalStore(subscribe, () => activityOf(store.message(session, last)))
}

function firstUserText(store: PixyStore, session: string): string | null {
  for (const id of store.transcriptIds(session)) {
    const item = store.message(session, id)
    if (item?.kind === "user") return item.text
  }
  return null
}

export function useFirstUserText(session: string): string | null {
  const store = useStore()
  const subscribe = useCallback((listener: () => void) => store.subscribe(keys.transcript(session), listener), [store, session])
  return useSyncExternalStore(subscribe, () => firstUserText(store, session))
}
