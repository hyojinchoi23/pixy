import type { BridgeBatch, BridgeItem } from "@/bridge/types"
import { completesToolResult, conversationKey } from "./wire"

export const EVENT_BUDGET = 512
export const BYTE_BUDGET = 3 * 1024 * 1024
export const MAX_ITEM_BYTES = 5 * 1024 * 1024 + 4 * 1024
const RECOVERY_ITEM_BYTES = 4 * 1024

export type BatchItems = Pick<BridgeBatch, "items" | "byteSize" | "itemBytes">
export type SizedItem = readonly [item: BridgeItem, bytes: number]

const utf8 = new TextEncoder()

function recoveryBytes(item: BridgeItem): number {
  return utf8.encode(JSON.stringify(item)).byteLength + 1
}

type Dropped = {
  seq: number
  force?: true
  settlementSeq?: number
  settled?: { key: unknown; seq: number }
  closed?: BridgeItem
  lost?: boolean
  replay?: boolean
}

export class PendingItems {
  private readonly items: SizedItem[] = []
  private readonly dropped = new Map<string, Dropped>()
  private bytes = 0
  private oversized: BridgeItem | true | null = null
  private overflowing = false
  private connection?: readonly [Extract<BridgeItem, { kind: "connection" }>, number]
  private failure?: SizedItem

  pushBatch({ items, byteSize, itemBytes }: BatchItems): void {
    if (!this.overflowing && this.bytes + byteSize <= BYTE_BUDGET && this.items.length + items.length <= EVENT_BUDGET) {
      for (let i = 0; i < items.length; i++) this.items.push([items[i], itemBytes[i]])
      this.bytes += byteSize
      return
    }
    for (let i = 0; i < items.length; i++) this.push(items[i], itemBytes[i])
  }

  push(item: BridgeItem, bytes: number): void {
    const oversized = bytes > BYTE_BUDGET
    if (!this.overflowing && this.items.length < EVENT_BUDGET && bytes <= MAX_ITEM_BYTES &&
        (oversized ? this.acceptsOversized(item) : this.bytes + bytes <= BYTE_BUDGET)) {
      this.items.push([item, bytes])
      if (oversized) this.oversized = this.oversized === null ? item : true
      else this.bytes += bytes
      return
    }
    this.overflowing = true

    if (item.kind === "connection") {
      const previous = this.connection?.[0]
      if (previous?.revision !== undefined && item.revision !== undefined && item.revision < previous.revision) return
      const disconnected = previous?.disconnected || item.disconnected ||
        (item.disconnectRevision === undefined && item.state !== "connected")
      const summary = disconnected && !item.disconnected ? { ...item, disconnected: true } : item
      this.connection = [summary, summary === item ? bytes : recoveryBytes(summary)]
      return
    }
    if (item.kind === "failure") {
      if (bytes <= BYTE_BUDGET) {
        this.failure = [item, bytes]
      } else {
        const failure: BridgeItem = {
          kind: "failure",
          error: { kind: item.error.kind, message: "The background error exceeded the event queue budget." },
        }
        this.failure = [failure, recoveryBytes(failure)]
      }
      return
    }

    const dropped = this.dropped.get(item.session) ?? { seq: 0 }
    if ("seq" in item) dropped.seq = Math.max(dropped.seq, item.seq)
    if (item.kind === "gap") dropped.seq = Math.max(dropped.seq, item.firstSeq - 1)
    if (item.kind === "resync" && (item.seq === 0 || item.force)) dropped.force = true
    if (item.kind === "lost") dropped.lost = true
    if (item.kind === "replayPending") dropped.replay = true
    if (item.kind === "event" && item.body.type === "host.session_closed") {
      const exitCode = typeof item.body.exitCode === "number" ? item.body.exitCode : null
      dropped.closed = { kind: item.kind, session: item.session, seq: item.seq, body: { type: item.body.type, exitCode } }
    }
    const settled = item.kind === "resync" ? item.settled : item.kind === "event" && item.body.type === "agent_settled" ? item : undefined
    if (settled !== undefined && settled.seq > (dropped.settlementSeq ?? 0)) {
      dropped.settlementSeq = settled.seq
      const key = conversationKey(settled.key)
      const candidate = key === null || key.conversationId.length >= RECOVERY_ITEM_BYTES
        ? undefined : { key, seq: settled.seq }
      dropped.settled = candidate !== undefined &&
        recoveryBytes({ kind: "resync", session: item.session, seq: Number.MAX_SAFE_INTEGER, settled: candidate }) <= RECOVERY_ITEM_BYTES
        ? candidate : undefined
    }
    this.dropped.set(item.session, dropped)
  }

  private acceptsOversized(item: BridgeItem): boolean {
    return this.oversized === null ? item.kind !== "failure"
      : this.oversized !== true && this.oversized.kind === "event" && item.kind === "event" &&
        this.oversized.session === item.session && completesToolResult(this.oversized, item)
  }

  *values(): IterableIterator<SizedItem> {
    yield* this.items
    for (const [session, { seq, force, settled, closed, replay, lost }] of this.dropped) {
      if (closed !== undefined) yield [closed, recoveryBytes(closed)]
      const resync: BridgeItem = {
        kind: "resync", session, seq,
        ...(force && seq !== 0 ? { force } : {}),
        ...(settled === undefined ? {} : { settled }),
      }
      yield [resync, recoveryBytes(resync)]
      if (replay) {
        const item: BridgeItem = { kind: "replayPending", session }
        yield [item, recoveryBytes(item)]
      }
      if (lost) {
        const item: BridgeItem = { kind: "lost", session }
        yield [item, recoveryBytes(item)]
      }
    }
    if (this.connection !== undefined) yield this.connection
    if (this.failure !== undefined) yield this.failure
  }

  get empty(): boolean {
    return this.items.length === 0 && !this.overflowing
  }
}
