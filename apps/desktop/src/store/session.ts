import type { AttachInfo, ConversationKey, SessionSummary } from "@/bridge/types"
import { BYTE_BUDGET, EVENT_BUDGET, MAX_ITEM_BYTES, type PendingItems } from "./pendingItems"
import { Transcript } from "./transcript"
import type { PromptQueue, SessionEnd, SessionMeta, TurnStatus, UiRequest } from "./types"
import {
  completesToolResult, contextUsage, field, isUiRequestEvent, liveUiRequest, promptQueue, resolvedRequest, sameKey, sessionSettings, sessionStateChange, text,
  type ConversationEvent, type Snapshot,
} from "./wire"

export const keys = {
  connection: "connection",
  sessions: "sessions",
  stored: "stored",
  needsYou: "needs-you",
  routes: "routes",
  unread: "unread",
  requests: (session: string) => `requests:${session}`,
  answer: (session: string) => `answer:${session}`,
  sent: (session: string) => `sent:${session}`,
  queue: (session: string) => `queue:${session}`,
  transcript: (session: string) => `transcript:${session}`,
  message: (session: string, id: string) => `message:${session}:${id}`,
  turn: (session: string) => `turn:${session}`,
  meta: (session: string) => `meta:${session}`,
}

export const IDLE: TurnStatus = { kind: "idle" }
export const EMPTY_QUEUE: PromptQueue = { steering: [], followUp: [] }
export const NO_REQUESTS: readonly UiRequest[] = []

const EMPTY_SETTINGS = { model: null, thinkingLevel: null, steeringMode: null, followUpMode: null }

export const NO_META: SessionMeta = {
  cwd: null,
  ...EMPTY_SETTINGS,
  contextUsage: null,
  sessionFile: null,
  key: null,
  loaded: false,
  hasTranscript: false,
  snapshotFailed: false,
  ended: null,
}

type PendingAnswer = {
  key: ConversationKey
  requestId: string
  phase: "sending" | "resolved-before-response" | "waiting-for-resolution"
}

export class SessionState {
  readonly transcript: Transcript
  turn: TurnStatus = IDLE
  meta: SessionMeta = NO_META
  requests: readonly UiRequest[] = NO_REQUESTS
  needsCount = 0
  queue = EMPTY_QUEUE
  sent = 0
  draft = ""
  private readonly pendingAnswers = new Map<string, PendingAnswer>()
  modelRead = 0
  lastSeq = 0
  private statusCursor = 0
  hasCursor = false
  snapshotFloor = 0
  revision = 0
  attaching: PendingItems | null = null
  attached = false
  viewing = false
  replayThrough = 0
  statusUncertain = false
  overflowSettlement: { key: ConversationKey; seq: number } | null = null
  private held: ConversationEvent[] = []
  private heldBytes = 0
  private heldOversized: ConversationEvent | true | null = null

  constructor(readonly id: string, private readonly changed: Set<string>, pendingRows: Set<Transcript>, private readonly now: () => number) {
    this.transcript = new Transcript({
      list: () => {
        pendingRows.add(this.transcript)
        changed.add(keys.transcript(id))
      },
      item: (item) => changed.add(keys.message(id, item)),
    })
  }

  updateKey(key: ConversationKey, sessionFile: string | null): boolean {
    if (this.meta.key !== null && key.generation <= this.meta.key.generation) return false
    this.lock(this.lastSeq)
    this.clearView()
    this.draft = ""
    this.clearPendingAnswers()
    this.statusCursor = 0
    this.setTurn(IDLE)
    this.setNeeds(0)
    this.patchMeta({ key, sessionFile })
    return true
  }

  summarize(summary: SessionSummary): boolean {
    const switched = this.updateKey(summary.key, summary.sessionFile)
    if (!sameKey(summary.key, this.meta.key)) return false
    this.hasCursor = true
    this.patchMeta({ cwd: summary.cwd, sessionFile: summary.sessionFile })
    if (this.replayThrough === Infinity) this.replayThrough = summary.lastSeq
    const settlement = this.overflowSettlement
    const covered = settlement !== null && settlement.seq <= summary.lastSeq
    if (covered) this.overflowSettlement = null
    if (this.attached && (this.viewing || (!switched && !this.statusUncertain))) return false
    if (!this.attached && summary.lastSeq >= this.lastSeq) {
      this.lastSeq = summary.lastSeq
      this.statusUncertain = false
    }
    this.seedStatus(summary)
    return covered && sameKey(settlement.key, summary.key)
  }

  seedStatus(info: SessionSummary | AttachInfo): void {
    const { key, lastSeq, isStreaming, pendingUiRequestCount } = info
    if (!sameKey(key, this.meta.key) || lastSeq < Math.max(this.lastSeq, this.statusCursor) ||
        isStreaming === undefined || pendingUiRequestCount === undefined) return
    this.statusCursor = lastSeq
    this.statusUncertain = false
    if (isStreaming && this.turn.kind !== "working") this.setTurn({ kind: "working", startedAt: null })
    else if (!isStreaming) this.finishTurn(true)
    this.setNeeds(pendingUiRequestCount)
  }

  lock(floor = this.snapshotFloor): void {
    this.snapshotFloor = Math.max(this.snapshotFloor, floor)
    this.revision++
    this.held = []
    this.heldBytes = 0
    this.heldOversized = null
    if (this.meta.loaded) this.patchMeta({ loaded: false })
  }

  startView(): void {
    this.viewing = true
    this.lock(this.lastSeq)
  }

  dropView(): boolean {
    if (this.attached && !this.meta.loaded) this.statusUncertain = true
    this.viewing = false
    this.lock()
    this.clearView()
    return this.attached && this.statusUncertain
  }

  private clearView(): void {
    if (!this.transcript.empty) this.transcript.reset([])
    if (this.requests.length !== 0) this.setRequests(NO_REQUESTS)
    if (this.queue !== EMPTY_QUEUE) this.setQueue(EMPTY_QUEUE)
    if (this.sent !== 0) {
      this.sent = 0
      this.changed.add(keys.sent(this.id))
    }
    this.patchMeta({ ...EMPTY_SETTINGS, contextUsage: null, hasTranscript: false, snapshotFailed: false })
  }

  accept(event: ConversationEvent, bytes: number): boolean | "overflow" {
    if (!sameKey(event.key, this.meta.key)) return false
    if (this.viewing && !this.meta.loaded) {
      const oversized = bytes > BYTE_BUDGET
      const fits = oversized
        ? this.heldOversized === null || (this.heldOversized !== true && completesToolResult(this.heldOversized, event))
        : this.heldBytes + bytes <= BYTE_BUDGET
      if (bytes > MAX_ITEM_BYTES || this.held.length >= EVENT_BUDGET || !fits) {
        this.lock(event.seq)
        return "overflow"
      }
      this.held.push(event)
      if (oversized) this.heldOversized = this.heldOversized === null ? event : true
      else this.heldBytes += bytes
      return false
    }
    return this.reduce(event)
  }

  install(snapshot: Snapshot): boolean {
    const events = this.held
    this.updateKey(snapshot.key, text(field(snapshot.state, "sessionFile")))
    this.transcript.reset(snapshot.messages)
    this.transcript.restoreActive(snapshot.seq, snapshot.assistant, snapshot.tools)
    this.setQueue(snapshot.queue)
    const requests = [...new Map(snapshot.requests.map((request) => [request.id, request])).values()]
    this.setRequests(requests)
    const requestIds = new Set(requests.map(({ id }) => id))
    for (const id of this.pendingAnswers.keys()) {
      if (!requestIds.has(id)) this.resolveAnswer(snapshot.key, id)
    }
    this.setNeeds(requests.length)
    if (field(snapshot.state, "isStreaming") === true) this.setTurn({ kind: "working", startedAt: null })
    else this.finishTurn(true)
    this.statusUncertain = false
    this.statusCursor = snapshot.seq
    const sessionFile = field(snapshot.state, "sessionFile")
    this.patchMeta({
      loaded: true,
      hasTranscript: true,
      snapshotFailed: false,
      sessionFile: sessionFile === null || typeof sessionFile === "string" ? sessionFile : this.meta.sessionFile,
      ...EMPTY_SETTINGS,
      ...sessionSettings(snapshot.state),
      contextUsage: contextUsage(snapshot.state),
    })
    this.lastSeq = Math.max(this.lastSeq, snapshot.seq)
    this.snapshotFloor = snapshot.seq
    this.held = []
    this.heldBytes = 0
    this.heldOversized = null
    let settled = false
    for (const event of events) {
      if (event.seq <= snapshot.seq || !sameKey(event.key, snapshot.key)) continue
      settled = this.reduce(event) || settled
    }
    return settled
  }

  end(reason: SessionEnd): void {
    if (this.meta.ended === "closed") return
    this.attached = false
    if (reason === "closed") this.draft = ""
    this.clearPendingAnswers()
    this.lock()
    this.overflowSettlement = null
    this.replayThrough = 0
    this.finishTurn(true)
    this.setRequests(NO_REQUESTS)
    this.setNeeds(0)
    this.setQueue(EMPTY_QUEUE)
    this.patchMeta({ ended: reason })
  }

  markSent(): void {
    this.sent++
    this.changed.add(keys.sent(this.id))
  }

  patchMeta(patch: Partial<SessionMeta>): void {
    this.meta = { ...this.meta, ...patch }
    this.changed.add(keys.meta(this.id))
    if ("key" in patch || "loaded" in patch || "ended" in patch) this.changed.add(keys.routes)
  }

  private reduce({ seq, body, key }: ConversationEvent): boolean {
    const replayed = seq <= this.replayThrough
    const updateStatus = seq > this.statusCursor
    switch (body.type) {
      case "agent_start":
        if (updateStatus && this.turn.kind !== "working") this.setTurn({ kind: "working", startedAt: replayed ? null : this.now() })
        break
      case "agent_settled":
        if (updateStatus) this.finishTurn(replayed)
        break
      case "queue_update":
        if (this.viewing) this.setQueue(promptQueue(body))
        break
      case "session_state_changed":
      case "thinking_level_changed": {
        if (!this.viewing) break
        const settings = sessionStateChange(body)
        if (Object.keys(settings).length !== 0) this.patchMeta(settings)
        if ("model" in settings || "thinkingLevel" in settings) this.modelRead++
        break
      }
      case "extension_ui_request": {
        if (!isUiRequestEvent(body)) break
        if (this.viewing) {
          const request = liveUiRequest(this.id, key, body)
          if (request === null) break
          if (this.requests.some(({ id }) => id === request.id)) break
          this.setRequests([...this.requests, request])
        }
        if (updateStatus) this.setNeeds(this.needsCount + 1)
        break
      }
      case "extension_ui_resolved": {
        const id = resolvedRequest(body)
        if (id === null) break
        this.resolveAnswer(key, id)
        if (this.viewing) {
          const requests = this.requests.filter((request) => request.id !== id)
          if (requests.length === this.requests.length) break
          this.setRequests(requests)
        }
        if (updateStatus) this.setNeeds(Math.max(0, this.needsCount - 1))
        break
      }
    }
    if (this.viewing) this.transcript.apply(seq, body)
    return body.type === "agent_settled"
  }

  private setQueue(queue: PromptQueue): void {
    this.queue = queue
    this.changed.add(keys.queue(this.id))
  }

  private setRequests(requests: readonly UiRequest[]): void {
    this.requests = requests
    this.changed.add(keys.requests(this.id))
  }

  get answerLocked(): boolean {
    return this.pendingAnswers.size > 0
  }

  startAnswer(key: ConversationKey, requestId: string): PendingAnswer {
    const answer: PendingAnswer = {
      key, requestId,
      phase: this.requests.some(({ id }) => id === requestId) ? "sending" : "resolved-before-response",
    }
    if (!this.answerLocked) this.changed.add(keys.answer(this.id))
    this.pendingAnswers.set(requestId, answer)
    return answer
  }

  finishAnswer(answer: PendingAnswer, outcome: "accepted" | "rejected" | "already-resolved"): void {
    if (this.pendingAnswers.get(answer.requestId) !== answer) return
    if (outcome !== "rejected" && answer.phase === "sending") {
      answer.phase = "waiting-for-resolution"
      return
    }
    this.removePendingAnswer(answer.requestId)
  }

  private resolveAnswer(key: ConversationKey, requestId: string): void {
    const answer = this.pendingAnswers.get(requestId)
    if (answer === undefined || !sameKey(key, answer.key)) return
    if (answer.phase === "waiting-for-resolution") this.removePendingAnswer(requestId)
    else answer.phase = "resolved-before-response"
  }

  private removePendingAnswer(requestId: string): void {
    this.pendingAnswers.delete(requestId)
    if (!this.answerLocked) this.changed.add(keys.answer(this.id))
  }

  private clearPendingAnswers(): void {
    if (!this.answerLocked) return
    this.pendingAnswers.clear()
    this.changed.add(keys.answer(this.id))
  }

  private setNeeds(count: number): void {
    if (count === this.needsCount) return
    this.needsCount = count
    this.changed.add(keys.needsYou)
  }

  private finishTurn(replayed: boolean): void {
    if (this.turn.kind !== "working") return
    const startedAt = this.turn.startedAt
    this.setTurn({ kind: "done", durationMs: replayed || startedAt === null ? null : this.now() - startedAt })
  }

  private setTurn(turn: TurnStatus): void {
    this.turn = turn
    this.changed.add(keys.turn(this.id))
  }
}
