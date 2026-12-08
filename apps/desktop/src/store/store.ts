import { BRIDGE_POLL_MS, type CommandFields, type PixyBridge } from "@/bridge/bridge"
import type { AttachInfo, BridgeBatch, BridgeError, ConversationKey, SessionSummary, StoredSession } from "@/bridge/types"
import { applyItems, itemEffects } from "./items"
import { PendingItems, type BatchItems, type SizedItem } from "./pendingItems"
import { frameOrTimeout } from "./schedule"
import { EMPTY_QUEUE, IDLE, keys, NO_META, NO_REQUESTS, SessionState } from "./session"
import type { Transcript } from "./transcript"
import type {
  ConnectionState,
  ModelInfo,
  PromptMode,
  PromptDisposition,
  SessionMeta,
  SessionTarget,
  StoredGroup,
  TranscriptItem,
  TurnStatus,
  UiAnswer,
  UiAnswerFailure,
  UiRequest,
} from "./types"
import {
  bridgeError, contextUsage, field, isAlreadyResolved, list, modelInfo, readResponse, readSnapshot, sameKey, staleConversation, text,
} from "./wire"

export { keys } from "./session"

export type Scheduler = (flush: () => void) => void

export type StoreOptions = { bridge: PixyBridge; schedule?: Scheduler; now?: () => number }
type ListRefresh = { pending: boolean; work: Promise<void> | null }
type SnapshotRetry = { delay: number; at: number; timer?: ReturnType<typeof setTimeout> }
type PollRequest = { pending: boolean; missed: number; deliver?: (batch: BridgeBatch | null | undefined) => void }

const POLL_MARGIN_MS = 1_000
const POLL_ERROR_THRESHOLD = 3
const POLL_DEADLINE_LIMIT = 3
const SUPERSEDED_POLL_MS = 16
const RETRY_MIN_MS = 100
const RETRY_MAX_MS = 2_000

const NO_IDS: readonly string[] = []
const LOADING: BridgeError = { kind: "command", message: "Pixy is still loading the current conversation." }
const SWITCHED: BridgeError = { kind: "command", message: "The conversation changed while Pixy was opening it. Try again." }
const ANSWER_PENDING: BridgeError = { kind: "command", message: "Pixy is waiting for the previous answer." }

async function readPoll(bridge: PixyBridge, request: PollRequest, after: number): Promise<void> {
  let batch: BridgeBatch | null | undefined
  try {
    batch = await bridge.nextBatch(after)
  } catch {
    batch = undefined
  }
  request.pending = false
  request.deliver?.(batch)
}

function groupStored(sessions: readonly StoredSession[]): StoredGroup[] {
  const groups = new Map<string, StoredSession[]>()
  for (const session of [...sessions].sort((a, b) => b.modified - a.modified)) {
    const group = groups.get(session.cwd)
    if (group === undefined) groups.set(session.cwd, [session])
    else group.push(session)
  }
  return [...groups].map(([cwd, grouped]) => ({ cwd, sessions: grouped }))
}

export class PixyStore {
  connection: ConnectionState = { status: "idle" }
  sessions: readonly SessionSummary[] = []
  storedGroups: readonly StoredGroup[] = []
  storedLoaded = false
  needsYou: ReadonlyMap<string, number> = new Map()
  links: ReadonlyMap<string, string> = new Map()
  loaded: ReadonlySet<string> = new Set()
  unreadDone: ReadonlySet<string> = new Set()
  private readonly records = new Map<string, SessionState>()
  private readonly following = new Map<string, Promise<void>>()
  private readonly snapshots = new Map<string, Promise<void>>()
  private readonly snapshotRetries = new Map<string, SnapshotRetry>()
  private readonly resuming = new Map<string, Promise<SessionState>>()
  private readonly listeners = new Map<string, Set<() => void>>()
  private readonly failureListeners = new Set<(error: BridgeError) => void>()
  private readonly changed = new Set<string>()
  private readonly pendingRows = new Set<Transcript>()
  private selected: string | null = null
  private preview: { session: string; conversationId?: string } | null = null
  private openIntent = 0
  private readonly runningList: ListRefresh = { pending: false, work: null }
  private readonly storedList: ListRefresh = { pending: false, work: null }
  private savedIds = new Set<string>()
  private storedDirty = false
  private listedFollows = Promise.resolve()
  private queue = new PendingItems()
  private readonly openSessions: ListRefresh = { pending: false, work: null }
  private openIds: string[] | null = null
  private scheduled = false
  private lifecycle = 0
  private polling = false
  private pollRequest?: PollRequest
  private pollTimer?: ReturnType<typeof setTimeout>
  private pollFailures = 0
  private pollRetryDelay = RETRY_MIN_MS
  private quitting: Promise<void> | null = null
  private lastQueuedBatch = 0
  private connectionRevision = 0
  private disconnectRevision = 0
  private readonly bridge: PixyBridge
  private readonly schedule: Scheduler
  private readonly now: () => number

  constructor(options: StoreOptions) {
    this.bridge = options.bridge
    this.schedule = options.schedule ?? frameOrTimeout
    this.now = options.now ?? (() => Date.now())
  }

  subscribe(key: string, listener: () => void): () => void {
    const set = this.listeners.get(key) ?? new Set()
    set.add(listener)
    this.listeners.set(key, set)
    return () => {
      if (set.delete(listener) && set.size === 0) this.listeners.delete(key)
    }
  }

  onFailure(listener: (error: BridgeError) => void): () => void {
    this.failureListeners.add(listener)
    const stopQuitFailures = this.bridge.onQuitFailure?.(listener)
    return () => {
      this.failureListeners.delete(listener)
      stopQuitFailures?.()
    }
  }

  transcriptIds(session: string): readonly string[] {
    return this.records.get(session)?.transcript.ids ?? NO_IDS
  }

  message(session: string, id: string): TranscriptItem | undefined {
    return this.records.get(session)?.transcript.get(id)
  }

  turn(session: string): TurnStatus {
    return this.records.get(session)?.turn ?? IDLE
  }

  meta(session: string): SessionMeta {
    return this.records.get(session)?.meta ?? NO_META
  }

  promptQueue(session: string) {
    return this.records.get(session)?.queue ?? EMPTY_QUEUE
  }

  sent(session: string): number {
    return this.records.get(session)?.sent ?? 0
  }

  requests(session: string): readonly UiRequest[] {
    return this.records.get(session)?.requests ?? NO_REQUESTS
  }

  answerLocked(session: string): boolean {
    return this.records.get(session)?.answerLocked ?? false
  }

  selectSession(session: string): void {
    this.openIntent++
    this.update(() => {
      if (this.selected !== null && this.selected !== session) this.dropView(this.selected)
      this.clearPreview(session)
      this.selected = session
      this.clearUnread(session)
    })
    this.background(this.syncOpenSessions())
  }

  private clearPreview(keep = this.selected): void {
    if (this.preview !== null && this.preview.session !== keep && this.preview.session !== this.selected) {
      this.dropView(this.preview.session)
    }
    this.preview = null
  }

  private dropView(session: string): void {
    this.clearSnapshotRetry(session)
    if (this.record(session).dropView() && this.connection.status === "connected") this.background(this.refreshLists(false))
  }

  private beginOpen(): number {
    const intent = ++this.openIntent
    if (this.preview !== null) {
      this.update(() => this.clearPreview())
      this.background(this.syncOpenSessions())
    }
    return intent
  }

  canCommand(session: string, expected: ConversationKey): boolean {
    return this.commandRevision(session, expected) !== null
  }

  commandRevision(session: string, expected: ConversationKey): number | null {
    const record = this.commandTarget(session, expected)
    return record?.meta.loaded ? record.revision : null
  }

  canAbort(session: string, expected: ConversationKey): boolean {
    return this.commandTarget(session, expected)?.viewing === true
  }

  private commandTarget(session: string, expected: ConversationKey): SessionState | undefined {
    const record = this.records.get(session)
    if (this.connection.status === "connected" && record?.attached && record.meta.ended === null && sameKey(expected, record.meta.key)) return record
  }

  draft(session: string, expected: ConversationKey): string {
    const record = this.records.get(session)
    return record !== undefined && sameKey(expected, record.meta.key) ? record.draft : ""
  }

  editDraft(session: string, expected: ConversationKey, draft: string): void {
    const record = this.records.get(session)
    if (record !== undefined && record.meta.ended !== "closed" && sameKey(expected, record.meta.key)) record.draft = draft
  }

  receive = (batch: BatchItems): void => {
    this.queue.pushBatch(batch)
    this.scheduleFlush()
  }

  private scheduleFlush(): void {
    if (this.scheduled) return
    this.scheduled = true
    this.schedule(() => this.flush())
  }

  private startPolling(): void {
    if (this.polling) return
    this.polling = true
    document.addEventListener("visibilitychange", this.recoverVisible)
    this.background(this.syncOpenSessions())
    this.poll()
  }

  private stopPolling(): void {
    this.polling = false
    if (this.pollRequest !== undefined) this.pollRequest.deliver = undefined
    clearTimeout(this.pollTimer)
    document.removeEventListener("visibilitychange", this.recoverVisible)
    this.resetPollFailures()
  }

  stop(): void {
    this.lifecycle++
    this.stopPolling()
    for (const session of this.snapshotRetries.keys()) this.clearSnapshotRetry(session)
  }

  private poll(): void {
    if (!this.polling) return
    const request = this.pollRequest ??= { pending: false, missed: 0 }
    request.deliver = this.applyPollReply
    this.watchPollDeadline(request)
    if (request.pending) return
    request.pending = true
    request.missed = 0
    void readPoll(this.bridge, request, this.lastQueuedBatch)
  }

  private readonly applyPollReply = (batch: BridgeBatch | null | undefined): void => {
    clearTimeout(this.pollTimer)
    if (batch === undefined) {
      this.pollTimer = setTimeout(() => this.poll(), this.pollRetryDelay)
      this.pollRetryDelay = Math.min(this.pollRetryDelay * 2, RETRY_MAX_MS)
      this.notePollFailure()
      return
    }
    if (batch === null) {
      this.pollTimer = setTimeout(() => this.poll(), SUPERSEDED_POLL_MS)
      return
    }
    this.resetPollFailures()
    if (batch.resetCursor || batch.batchId > this.lastQueuedBatch) {
      this.lastQueuedBatch = batch.batchId
      if (batch.items.length !== 0) this.receive(batch)
    }
    this.poll()
  }

  private watchPollDeadline(request: PollRequest): void {
    this.pollTimer = setTimeout(() => {
      request.missed++
      this.notePollFailure()
      if (!this.polling || this.pollRequest !== request) return
      if (request.missed < POLL_DEADLINE_LIMIT) {
        this.watchPollDeadline(request)
        return
      }
      this.abandonPoll()
      this.poll()
    }, BRIDGE_POLL_MS + POLL_MARGIN_MS)
  }

  private abandonPoll(): void {
    if (this.pollRequest !== undefined) this.pollRequest.deliver = undefined
    this.pollRequest = undefined
  }

  private notePollFailure(): void {
    if (this.pollFailures < POLL_ERROR_THRESHOLD && ++this.pollFailures === POLL_ERROR_THRESHOLD) {
      this.setPollError("The desktop bridge is not responding. Retrying the connection.")
    }
  }

  private resetPollFailures(): void {
    this.pollFailures = 0
    this.pollRetryDelay = RETRY_MIN_MS
    this.setPollError(null)
  }

  private setPollError(error: string | null): void {
    if ((this.connection.pollError ?? null) === error) return
    this.update(() => this.setConnection(this.connection, error))
  }

  async connect(): Promise<void> {
    const retrying = this.connection.status === "failed" || this.connection.pollError != null
    const regaining = this.storedLoaded || this.connection.status === "closed" || this.connection.status === "reconnecting"
    this.stop()
    const lifecycle = this.lifecycle
    this.update(() => this.setConnection({ status: "connecting" }))
    try {
      this.openIds = null
      const [{ info, connection }] = await Promise.all([this.bridge.connect(), this.syncOpenSessions()])
      if (lifecycle !== this.lifecycle) return
      if (info.protocol !== 2) {
        throw { kind: "protocolMismatch", message: "Restart pixy serve with protocol 2." } satisfies BridgeError
      }
      this.update(() => {
        if (connection.state === "reconnecting") {
          this.setConnection({ status: "reconnecting", info, attempt: connection.attempt ?? null })
        } else if (connection.state === "closed") {
          this.setConnection({ status: "closed", info })
        } else {
          this.setConnection({ status: "connected", info })
        }
      })
      this.apply([[connection, 0]])
      this.drainItems()
      if (this.pollRequest?.pending && (retrying || this.pollRequest.missed > 0)) this.abandonPoll()
      this.startPolling()
      if (regaining) this.storedDirty = true
      this.refreshChangedStoredList()
      if (this.connection.status === "connected") {
        await this.refreshLists(false).catch((error: unknown) => {
          if (lifecycle === this.lifecycle) this.fail(error)
        })
      }
    } catch (error) {
      if (lifecycle === this.lifecycle) this.update(() => this.setConnection({ status: "failed", error: bridgeError(error) }))
    }
  }

  async refreshLists(includeStored = true): Promise<void> {
    await Promise.all([
      this.refreshRunningList().then(() => this.listedFollows),
      includeStored ? this.refreshStoredList() : undefined,
    ])
  }

  loadStoredList(): Promise<void> {
    return this.storedList.work ?? this.refreshStoredList()
  }

  refreshStoredList(): Promise<void> {
    this.storedDirty = false
    return this.refreshList(this.storedList, () => this.bridge.listStored({ all: true }), (stored) => {
      this.update(() => {
        this.storedGroups = groupStored(stored)
        this.savedIds = new Set()
        for (const { id } of stored) this.savedIds.add(id)
        this.storedLoaded = true
        this.changed.add(keys.stored)
      })
    })
  }

  private refreshChangedStoredList(): void {
    if (this.storedDirty && this.connection.status === "connected") this.background(this.refreshStoredList())
  }

  private refreshList<T>(state: ListRefresh, read: () => Promise<T>, publish: (value: T) => void): Promise<void> {
    state.pending = true
    state.work ??= Promise.resolve().then(async () => {
      try {
        while (state.pending) {
          state.pending = false
          const value = await read().catch((error: unknown) => {
            if (!state.pending) throw error
          })
          if (!state.pending && value !== undefined) publish(value)
        }
      } finally {
        state.work = null
      }
    })
    return state.work
  }

  private refreshRunningList(): Promise<void> {
    return this.refreshList(this.runningList, () => this.bridge.listSessions(), (sessions) => {
      const running = sessions.filter((summary) => summary.state === "running")
      const ids = new Set(running.map(({ session }) => session))
      this.update(() => {
        for (const { session } of this.sessions) {
          const record = this.records.get(session)
          if (!ids.has(session) && record?.attached) {
            if (record.meta.sessionFile !== null) this.storedDirty = true
            record.end("closed")
          }
        }
        this.sessions = sessions
        for (const summary of running) {
          const record = this.record(summary.session)
          const previous = record.meta.key
          const working = record.turn.kind === "working"
          const settled = record.summarize(summary)
          const switched = !sameKey(previous, record.meta.key)
          if (switched) this.clearUnread(record.id)
          if (settled || (!switched && working && record.turn.kind === "done")) this.markUnread(record)
        }
        this.changed.add(keys.sessions).add(keys.routes)
      })
      this.refreshChangedStoredList()
      this.listedFollows = Promise.all(running.map(async ({ session }) => {
        const record = this.record(session)
        try {
          await this.follow(record)
          if (record.id === this.selected || record.id === this.preview?.session) this.recover(record)
        } catch (error) {
          this.fail(error)
        }
      })).then(() => {})
    })
  }

  async openSession(target: SessionTarget): Promise<string> {
    const intent = this.beginOpen()
    if (target.kind === "running") {
      const record = this.record(target.session)
      if (!record.hasCursor) {
        await this.refreshRunningList()
        if (!record.hasCursor) throw SWITCHED
      }
      await this.follow(record, target.conversationId)
      return this.openView(record, intent, target.conversationId)
    }
    await this.refreshRunningList()
    const found = this.links.get(target.conversationId)
    if (found !== undefined) {
      const record = this.record(found)
      await this.follow(record, target.conversationId)
      return this.openView(record, intent, target.conversationId)
    }

    if (intent !== this.openIntent) throw SWITCHED
    let work = this.resuming.get(target.conversationId)
    if (work === undefined) {
      work = this.bridge.createSession(target.cwd, ["--session", target.path])
        .then((info) => this.registerCreated(info))
        .finally(() => this.resuming.delete(target.conversationId))
      this.resuming.set(target.conversationId, work)
    }
    return this.openView(await work, intent, target.conversationId)
  }

  async newSession(cwd: string): Promise<string> {
    const intent = this.beginOpen()
    const info = await this.bridge.createSession(cwd)
    return this.openView(this.registerCreated(info), intent)
  }

  async sendPrompt(session: string, expected: ConversationKey, message: string, mode: PromptMode): Promise<PromptDisposition> {
    const record = this.record(session)
    const revision = record.revision
    let data
    try {
      data = await this.command(record, expected, "prompt", {
        message, streamingBehavior: mode === "steer" ? "steer" : "followUp",
      })
    } catch (error) {
      if (!sameKey(expected, record.meta.key) && staleConversation(error) !== null) this.fail(error)
      throw error
    }
    if (this.commandRevision(session, expected) === revision) this.update(() => record.markSent())
    const disposition = field(data, "disposition")
    return disposition === "queued" || disposition === "handled" ? disposition : "started"
  }

  async abort(session: string, expected: ConversationKey): Promise<void> {
    await this.command(this.record(session), expected, "abort", {})
  }

  async clearQueue(session: string, expected: ConversationKey): Promise<void> {
    await this.command(this.record(session), expected, "clear_queue", {})
  }

  async availableModels(session: string, expected: ConversationKey): Promise<ModelInfo[]> {
    const data = await this.command(this.record(session), expected, "get_available_models", {})
    return list(field(data, "models")).map(modelInfo).filter((model) => model !== null)
  }

  async setModel(session: string, expected: ConversationKey, provider: string, modelId: string): Promise<void> {
    const record = this.record(session)
    const revision = record.revision
    await this.command(record, expected, "set_model", { provider, modelId })
    await this.readModel(record, expected, revision)
  }

  async setThinkingLevel(session: string, expected: ConversationKey, level: string): Promise<void> {
    const record = this.record(session)
    const revision = record.revision
    await this.command(record, expected, "set_thinking_level", { level })
    await this.readModel(record, expected, revision)
  }

  async answerUi(session: string, expected: ConversationKey, requestId: string, answer: UiAnswer): Promise<void> {
    const [failure] = await this.answerRequests(session, [{ key: expected, id: requestId }], answer)
    if (failure !== undefined) throw failure.error
  }

  cancelUiRequests(session: string, rendered: readonly UiRequest[]): Promise<UiAnswerFailure[]> {
    const pending = new Set(this.requests(session).map(({ id }) => id))
    return this.answerRequests(session, rendered.filter(({ id }) => pending.has(id)), { cancelled: true })
  }

  private async answerRequests(session: string, requests: readonly Pick<UiRequest, "id" | "key">[], answer: UiAnswer): Promise<UiAnswerFailure[]> {
    if (requests.length === 0) return []
    if (requests.some(({ key }) => !this.canCommand(session, key))) throw LOADING
    const record = this.record(session)
    if (record.answerLocked) throw ANSWER_PENDING
    const pending = this.update(() => requests.map(({ key, id }) => record.startAnswer(key, id)))
    const results = await Promise.all(pending.map(async (response) => {
      try {
        await this.command(record, response.key, "extension_ui_response", { requestId: response.requestId, answer })
      } catch (error) {
        this.update(() => record.finishAnswer(response, isAlreadyResolved(error) ? "already-resolved" : "rejected"))
        return { requestId: response.requestId, error }
      }
      this.update(() => record.finishAnswer(response, "accepted"))
      return null
    }))
    return results.filter((failure) => failure !== null)
  }

  private async command(record: SessionState, expected: ConversationKey, kind: string, fields: CommandFields): Promise<unknown> {
    if (!(kind === "abort" ? this.canAbort(record.id, expected) : this.canCommand(record.id, expected))) throw LOADING
    try {
      const { key, data } = readResponse(await this.bridge.request(record.id, kind, { ...fields, expected }))
      if (!sameKey(key, expected)) {
        if (key.generation > expected.generation) this.reconcileKey(record, expected, key)
        throw SWITCHED
      }
      return data
    } catch (error) {
      const stale = staleConversation(error)
      if (stale !== null) this.reconcileKey(record, expected, stale.current)
      throw error
    }
  }

  private reconcileKey(record: SessionState, expected: ConversationKey, current: ConversationKey | null): void {
    const known = record.meta.key
    const newer = current !== null && current.generation > (known?.generation ?? 0)
    if (!newer && (!sameKey(expected, known) || (current !== null && !sameKey(current, known)))) return
    this.update(() => {
      if (newer && record.updateKey(current, null)) this.clearUnread(record.id)
      record.lock(record.lastSeq)
    })
    this.recover(record)
  }

  private async readModel(record: SessionState, expected: ConversationKey, revision: number): Promise<void> {
    if (this.commandRevision(record.id, expected) !== revision) return
    const read = ++record.modelRead
    let state: unknown
    try {
      state = await this.command(record, expected, "get_state", {})
    } catch (error) {
      if (this.commandRevision(record.id, expected) !== revision) return
      throw error
    }
    if (read !== record.modelRead || this.commandRevision(record.id, expected) !== revision) return
    this.update(() => record.patchMeta({
      model: modelInfo(field(state, "model")),
      thinkingLevel: text(field(state, "thinkingLevel")),
    }))
  }

  quitAndStopSessions(): Promise<void> {
    const lifecycle = this.lifecycle
    this.quitting ??= this.bridge.quitAndStopSessions().then(() => {
      if (lifecycle === this.lifecycle) this.stop()
    }).finally(() => { this.quitting = null })
    return this.quitting
  }

  flush(): void {
    this.scheduled = false
    this.drainItems()
  }

  private drainItems(): void {
    if (this.queue.empty) return
    const queue = this.queue
    this.queue = new PendingItems()
    this.apply(queue.values())
  }

  private apply(items: Iterable<SizedItem>): void {
    const effects = itemEffects(this.connection, this.connectionRevision, this.disconnectRevision)
    this.update(() => {
      applyItems(items, (session) => this.record(session), this.records.values(), effects)
      this.connectionRevision = effects.connectionRevision
      this.disconnectRevision = effects.disconnectRevision
      for (const session of effects.switched) {
        this.clearUnread(session)
        this.clearSnapshotRetry(session)
      }
      for (const session of effects.settled) this.markUnread(this.record(session))
      if (effects.connection !== this.connection) this.setConnection(effects.connection)
    })
    for (const failure of effects.failures) this.fail(failure)
    for (const session of effects.recover) this.recover(this.record(session))
    for (const session of effects.settled) this.readStats(this.record(session))
    this.storedDirty ||= effects.storedDirty
    if (!this.storedDirty) {
      for (const id of effects.savedCandidates) {
        if (this.savedIds.has(id)) continue
        this.storedDirty = true
        break
      }
    }
    if (effects.lists && this.connection.status === "connected") this.background(this.refreshLists(false))
    this.refreshChangedStoredList()
  }

  private follow(record: SessionState, expectedConversationId?: string): Promise<void> | undefined {
    const pending = this.following.get(record.id)
    if (pending !== undefined || record.attached) return pending
    const attempt = Promise.resolve().then(() => this.attach(record, expectedConversationId)).finally(() => {
      this.following.delete(record.id)
    })
    this.following.set(record.id, attempt)
    return attempt
  }

  private async attach(record: SessionState, expectedConversationId?: string): Promise<void> {
    if (expectedConversationId !== undefined && record.meta.key?.conversationId !== expectedConversationId) throw SWITCHED
    record.attaching = new PendingItems()
    try {
      const info = await this.bridge.attachSession(record.id, record.lastSeq, expectedConversationId)
      this.update(() => {
        if (info.state === "closed") {
          if (info.sessionFile !== null) this.storedDirty = true
          record.end("closed")
          return
        }
        if (record.updateKey(info.key, info.sessionFile)) this.clearUnread(record.id)
        record.attached = true
        record.patchMeta({ cwd: info.cwd, ended: null })
        if (info.gap) {
          record.lock(info.firstSeq - 1)
          record.statusUncertain = true
        }
        if (record.statusUncertain && !record.viewing) record.seedStatus(info)
        record.replayThrough = info.lastSeq
      })
      this.refreshChangedStoredList()
      if (record.statusUncertain && !record.viewing && this.connection.status === "connected") this.background(this.refreshLists(false))
    } finally {
      const early = record.attaching
      record.attaching = null
      if (!early.empty) this.apply(early.values())
    }
  }

  private registerCreated(info: AttachInfo): SessionState {
    const record = this.record(info.session)
    this.update(() => {
      record.updateKey(info.key, info.sessionFile)
      record.hasCursor = true
      record.seedStatus(info)
      record.lastSeq = Math.max(record.lastSeq, info.lastSeq)
      record.attached = info.state === "running"
      record.patchMeta({ cwd: info.cwd, ended: record.attached ? null : "closed" })
      if (this.sessions.some(({ session }) => session === info.session)) return
      this.sessions = [...this.sessions, { ...info, exitCode: null, attached: 1 }]
      if (this.runningList.work !== null) this.runningList.pending = true
      this.changed.add(keys.sessions).add(keys.routes)
    })
    return record
  }

  private async openView(record: SessionState, intent: number, conversationId?: string): Promise<string> {
    if (intent !== this.openIntent || (conversationId !== undefined && record.meta.key?.conversationId !== conversationId)) throw SWITCHED
    this.update(() => {
      this.preview = { session: record.id, conversationId }
      if (!record.viewing) record.startView()
    })
    try {
      await this.syncOpenSessions()
      if (intent !== this.openIntent) throw SWITCHED
      if (record.attached && !record.meta.loaded) await this.snapshot(record)
      if (intent !== this.openIntent || (conversationId !== undefined && record.meta.key?.conversationId !== conversationId)) throw SWITCHED
      return record.id
    } catch (error) {
      if (intent === this.openIntent && this.preview?.session === record.id) {
        this.update(() => this.clearPreview())
        this.background(this.syncOpenSessions())
      }
      throw error
    }
  }

  private syncOpenSessions(): Promise<void> | null {
    let ids = this.selected === null ? [] : [this.selected]
    if (this.preview !== null && this.preview.session !== this.selected) ids.push(this.preview.session)
    if (document.hidden) {
      ids = ids.filter((id) => {
        const record = this.records.get(id)
        if (record?.meta.loaded) return true
        if (record !== undefined && this.openIds?.includes(id)) record.lock(record.lastSeq)
        return false
      })
    }
    if (ids.length === this.openIds?.length && ids.every((id, index) => id === this.openIds?.[index])) {
      return this.openSessions.work
    }
    this.openIds = ids
    return this.refreshList(this.openSessions, async () => {
      try {
        await this.bridge.setOpenSessions(this.openIds ?? [])
      } catch (error) {
        if (!this.openSessions.pending) this.openIds = null
        throw error
      }
    }, () => {})
  }

  private readonly recoverVisible = (): void => {
    this.background(this.syncOpenSessions())
    if (!document.hidden) {
      for (const record of this.records.values()) this.recover(record)
    }
  }

  retrySnapshot(session: string): void {
    const record = this.records.get(session)
    if (record !== undefined) this.recover(record, true)
  }

  private recover(record: SessionState, immediate = false): void {
    if (document.hidden || !record.viewing || !record.attached || record.meta.loaded || this.connection.status !== "connected" ||
        this.snapshots.has(record.id)) return
    const retry = this.snapshotRetries.get(record.id)
    if (retry !== undefined) {
      const remaining = retry.at - performance.now()
      if (!immediate && remaining > 0) {
        retry.timer ??= setTimeout(() => {
          retry.timer = undefined
          this.recover(record)
        }, Math.ceil(remaining))
        return
      }
      clearTimeout(retry.timer)
      retry.timer = undefined
    }
    const lifecycle = this.lifecycle
    this.background(this.snapshot(record).catch((error: unknown) => {
      if (lifecycle === this.lifecycle && record.viewing && record.attached && !record.meta.loaded) {
        const delay = retry === undefined ? RETRY_MIN_MS : Math.min(retry.delay * 2, RETRY_MAX_MS)
        this.snapshotRetries.set(record.id, { delay, at: performance.now() + delay })
        if (!record.meta.snapshotFailed) this.update(() => record.patchMeta({ snapshotFailed: true }))
      }
      throw error
    }))
  }

  private clearSnapshotRetry(session: string): void {
    clearTimeout(this.snapshotRetries.get(session)?.timer)
    this.snapshotRetries.delete(session)
  }

  private snapshot(record: SessionState): Promise<void> {
    const pending = this.snapshots.get(record.id)
    if (pending !== undefined) return pending
    const work = Promise.resolve().then(async () => {
      while (record.viewing && record.attached && !record.meta.loaded && this.connection.status === "connected") {
        if (document.hidden) return
        const registration = this.syncOpenSessions()
        if (registration !== null) {
          await registration
          continue
        }
        const conversationId = this.preview?.session === record.id && this.selected !== record.id
          ? this.preview.conversationId
          : undefined
        if (conversationId !== undefined && record.meta.key?.conversationId !== conversationId) throw SWITCHED
        const revision = record.revision
        let snapshot
        try {
          snapshot = readSnapshot(record.id, await this.bridge.request(record.id, "get_messages", {}))
        } catch (error) {
          if (revision !== record.revision) continue
          throw error
        }
        this.drainItems()
        if (revision !== record.revision) continue
        if (snapshot.seq < record.snapshotFloor) continue
        if (record.meta.key !== null && snapshot.key.generation <= record.meta.key.generation && !sameKey(snapshot.key, record.meta.key)) {
          throw { kind: "protocol", message: "The snapshot is older than the current conversation." } satisfies BridgeError
        }
        if (conversationId !== undefined && snapshot.key.conversationId !== conversationId) throw SWITCHED
        this.clearSnapshotRetry(record.id)
        this.update(() => {
          if (!sameKey(snapshot.key, record.meta.key)) this.clearUnread(record.id)
          if (record.install(snapshot)) this.markUnread(record)
        })
        this.readStats(record)
      }
    }).finally(() => this.snapshots.delete(record.id))
    this.snapshots.set(record.id, work)
    return work
  }

  private readStats(record: SessionState): void {
    const expected = record.meta.key
    if (expected === null || !this.canCommand(record.id, expected)) return
    const revision = record.revision
    this.background(this.bridge.request(record.id, "get_session_stats", { expected }).then((value) => {
      const { key, data } = readResponse(value)
      if (key.generation > expected.generation) this.reconcileKey(record, expected, key)
      if (revision !== record.revision || !sameKey(key, expected) || !this.canCommand(record.id, expected)) return
      this.update(() => record.patchMeta({ contextUsage: contextUsage(data) }))
    }))
  }

  private markUnread(record: SessionState): void {
    if (record.id === this.selected || record.meta.ended !== null || this.unreadDone.has(record.id)) return
    this.unreadDone = new Set(this.unreadDone).add(record.id)
    this.changed.add(keys.unread)
  }

  private clearUnread(session: string): void {
    if (!this.unreadDone.has(session)) return
    const next = new Set(this.unreadDone)
    next.delete(session)
    this.unreadDone = next
    this.changed.add(keys.unread)
  }

  private background(work: Promise<unknown> | null): void {
    work?.catch((error: unknown) => this.fail(error))
  }

  private fail(error: unknown): void {
    const failure = bridgeError(error)
    for (const listener of this.failureListeners) listener(failure)
  }

  private record(session: string): SessionState {
    const existing = this.records.get(session)
    if (existing !== undefined) return existing
    const created = new SessionState(session, this.changed, this.pendingRows, this.now)
    this.records.set(session, created)
    return created
  }

  private setConnection(connection: ConnectionState, pollError = this.connection.pollError ?? null): void {
    this.connection = { ...connection, pollError }
    this.changed.add(keys.connection)
  }

  private rebuildRoutes(): void {
    const links = new Map<string, string>()
    const loaded = new Set<string>()
    let sessions: SessionSummary[] | undefined
    for (const [index, summary] of this.sessions.entries()) {
      const { session, state } = summary
      const record = this.records.get(session)
      if (state !== "running" || record === undefined || record.meta.ended !== null) continue
      const { key, sessionFile } = record.meta
      if (key !== null) {
        if (!sameKey(key, summary.key)) {
          sessions ??= [...this.sessions]
          sessions[index] = { ...summary, key, sessionFile }
        }
        if (!links.has(key.conversationId)) links.set(key.conversationId, session)
      }
      if (record.meta.loaded) loaded.add(session)
    }
    if (sessions !== undefined) {
      this.sessions = sessions
      this.changed.add(keys.sessions)
    }
    this.links = links
    this.loaded = loaded
  }

  private update<T>(mutate: () => T): T {
    const result = mutate()
    for (const transcript of this.pendingRows) transcript.publishRows()
    this.pendingRows.clear()
    if (this.changed.has(keys.needsYou)) {
      this.needsYou = new Map([...this.records.values()].filter((record) => record.needsCount > 0)
        .map((record) => [record.id, record.needsCount]))
    }
    if (this.changed.has(keys.routes)) {
      this.rebuildRoutes()
      if (document.hidden) this.background(this.syncOpenSessions())
    }
    const changed = [...this.changed]
    this.changed.clear()
    for (const key of changed) for (const listener of this.listeners.get(key) ?? []) listener()
    return result
  }
}
