import { FakeConversation } from "@/bridge/fakeConversation"
import type { CommandFields, PixyBridge, StoredQuery } from "@/bridge/bridge"
import type { AttachInfo, BridgeBatch, BridgeError, BridgeItem, ConnectReply, ConversationKey, SessionSummary, StoredSession } from "@/bridge/types"
import { PixyStore, type StoreOptions } from "./store"
import { text, type Json, type WireEvent } from "./wire"
import { gapItem, measuredItems } from "./wireFixtures"

export { assistantMessage, confirmRequest, storedSession, userMessage } from "./wireFixtures"

export class TestHost implements PixyBridge {
  readonly calls: string[] = []
  readonly commands: { session: string; kind: string; fields: CommandFields }[] = []
  readonly failing = new Map<string, BridgeError>()
  stored: StoredSession[] = []
  models: unknown[] = []
  private readonly hosted = new Map<string, FakeConversation>()
  private readonly gates = new Map<string, Promise<void>>()
  private waiting: { call: string; resolve: () => void }[] = []
  private listener: ((batch: Omit<BridgeBatch, "batchId">) => void) | null = null

  run(session: string, state: Json = {}, cwd = "/site"): void {
    const { sessionFile, conversationId, ...settings } = state
    const file = text(sessionFile)
    this.hosted.set(session, new FakeConversation(session, cwd, text(conversationId) ?? file ?? session, file, settings))
  }

  stop(session: string): void {
    this.hosted.delete(session)
  }

  key(session: string): ConversationKey {
    return this.session(session).key
  }

  switchFile(session: string, path: string, ...messages: unknown[]): void {
    this.say(this.switchTo(session, path, path, ...messages))
  }

  switchTo(session: string, conversationId: string, sessionFile: string | null, ...messages: unknown[]): WireEvent {
    return this.session(session).switchTo(conversationId, sessionFile, messages)
  }

  resolving(session: string, requestId: string, reason = "answered"): WireEvent {
    return this.session(session).resolve(requestId, reason)
  }

  keep(session: string, ...bodies: Json[]): WireEvent[] {
    return bodies.map((body) => this.session(session).keep(body))
  }

  late(session: string, key: ConversationKey, body: Json): WireEvent {
    return this.session(session).keep(body, key)
  }

  remember(session: string, ...messages: unknown[]): void {
    this.session(session).messages.push(...messages)
  }

  say(...items: BridgeItem[]): void {
    this.listener?.(measuredItems(items))
  }

  holdBack(kind: string): () => void {
    let release = () => {}
    this.gates.set(kind, new Promise((resolve) => (release = resolve)))
    return () => {
      this.gates.delete(kind)
      release()
    }
  }

  count(call: string): number {
    return this.calls.filter((made) => made.startsWith(call)).length
  }

  next(call: string): Promise<void> {
    return new Promise((resolve) => this.waiting.push({ call, resolve }))
  }

  private note(call: string): void {
    this.calls.push(call)
    const reached = this.waiting.filter((waiter) => call.startsWith(waiter.call))
    this.waiting = this.waiting.filter((waiter) => !reached.includes(waiter))
    for (const waiter of reached) waiter.resolve()
  }

  async connect(): Promise<ConnectReply> {
    return {
      info: { agentDir: "/agent", endpoint: "/agent/serve.sock", started: false, protocol: 2 },
      connection: { kind: "connection", state: "connected" },
    }
  }

  nextBatch(): Promise<BridgeBatch | null> {
    return new Promise(() => {})
  }

  createStore(options: Omit<StoreOptions, "bridge"> = {}): PixyStore {
    const store = new PixyStore({ ...options, bridge: this })
    this.listener = store.receive
    return store
  }

  async setOpenSessions(ids: string[]): Promise<void> {
    this.note(`open ${ids.join(" ")}`)
    await this.pass("open")
  }

  async listSessions(): Promise<SessionSummary[]> {
    this.note("list")
    return [...this.hosted.values()].map(({ summary }) => summary)
  }

  async listStored(_query: StoredQuery): Promise<StoredSession[]> {
    this.note("list_stored")
    return this.stored
  }

  async createSession(cwd: string, args: string[] = []): Promise<AttachInfo> {
    this.note(["create", cwd, ...args].join(" "))
    await this.pass("create")
    const session = `created-${this.count("create")}`
    const opened = args.indexOf("--session")
    const file = opened < 0 ? null : args[opened + 1]
    this.run(session, { sessionFile: file, conversationId: this.stored.find(({ path }) => path === file)?.id ?? file }, cwd)
    return this.session(session).attached(0)
  }

  async attachSession(session: string, since: number, expectedConversationId?: string): Promise<AttachInfo> {
    this.note(`attach ${session} ${since}`)
    await this.pass("attach")
    const hosted = this.session(session)
    const info = hosted.attached(since, expectedConversationId)
    const replay: BridgeItem[] = hosted.kept.filter((item) => item.seq > since)
    if (info.gap) replay.unshift(gapItem({ type: "host.gap", session, firstSeq: info.firstSeq }))
    if (replay.length > 0) this.say(...replay)
    return info
  }

  async detachSession(_session: string): Promise<void> {}

  async closeSession(_session: string): Promise<void> {}

  async request(session: string, kind: string, fields: CommandFields): Promise<unknown> {
    this.commands.push({ session, kind, fields })
    this.note(`${kind} ${session}`)
    const acceptance = this.gates.get(`accept:${kind}`)
    if (acceptance !== undefined) await acceptance
    const answer = this.session(session).answer(kind, fields, (item) => this.say(item), this.models)
    await this.pass(kind)
    return answer
  }

  async quitAndStopSessions(): Promise<void> {}

  private async pass(kind: string): Promise<void> {
    const failure = this.failing.get(kind)
    if (failure !== undefined) throw failure
    await this.gates.get(kind)
  }

  private session(session: string): FakeConversation {
    const hosted = this.hosted.get(session)
    if (hosted !== undefined) return hosted
    const unknown: BridgeError = { kind: "command", message: `Unknown session: ${session}` }
    throw unknown
  }
}

export function connectedTo(host: TestHost) {
  const frames: (() => void)[] = []
  const store = host.createStore({ schedule: (flush) => frames.push(flush), now: () => 1000 })
  const runFrames = () => {
    for (let flush = frames.shift(); flush !== undefined; flush = frames.shift()) flush()
  }
  const changed = (key: string, ready: () => boolean = () => true) =>
    new Promise<void>((resolve) => {
      const stop = store.subscribe(key, () => {
        if (!ready()) return
        stop()
        resolve()
      })
    })
  const transcript = (session: string) =>
    store.transcriptIds(session).map((id) => {
      const item = store.message(session, id)
      if (item?.kind === "user") return `user: ${item.text}`
      if (item?.kind === "assistant") return `assistant: ${item.parts.map((part) => part.text).join("")}`
      return `${item?.kind}`
    })
  return { host, store, runFrames, changed, transcript, frames }
}
