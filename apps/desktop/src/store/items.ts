import type { BridgeError, BridgeItem } from "@/bridge/types"
import type { SizedItem } from "./pendingItems"
import type { SessionState } from "./session"
import type { ConnectionState, SessionMeta } from "./types"
import { changedConversation, conversationKey, originEvent, sameKey } from "./wire"

export type ItemEffects = {
  recover: Set<string>
  switched: Set<string>
  settled: Set<string>
  failures: BridgeError[]
  lists: boolean
  storedDirty: boolean
  savedCandidates: Set<string>
  connection: ConnectionState
  connectionRevision: number
  disconnectRevision: number
}

export function itemEffects(connection: ConnectionState, connectionRevision: number, disconnectRevision: number): ItemEffects {
  return {
    recover: new Set(), switched: new Set(), settled: new Set(), failures: [], lists: false,
    storedDirty: false, savedCandidates: new Set(), connection, connectionRevision, disconnectRevision,
  }
}

function trackSavedCandidate(effects: ItemEffects, { key, sessionFile }: SessionMeta): void {
  if (key !== null && sessionFile !== null) effects.savedCandidates.add(key.conversationId)
}

export function applyItems(
  items: Iterable<SizedItem>,
  record: (session: string) => SessionState,
  records: Iterable<SessionState>,
  effects: ItemEffects,
): void {
  for (const [item, bytes] of items) {
    if ("session" in item) {
      const session = record(item.session)
      if (session.attaching !== null) {
        session.attaching.push(item, bytes)
        continue
      }
      applySessionItem(session, item, bytes, effects)
      continue
    }
    if (item.kind === "failure") {
      effects.failures.push(item.error)
      continue
    }
    if (item.revision !== undefined && item.revision <= effects.connectionRevision) continue
    if (item.revision !== undefined) effects.connectionRevision = item.revision
    if (item.disconnectRevision !== undefined && item.disconnectRevision > effects.disconnectRevision) {
      effects.disconnectRevision = item.disconnectRevision
      effects.storedDirty = true
    }
    if (item.disconnected) effects.storedDirty = true
    const info = "info" in effects.connection ? effects.connection.info : null
    switch (item.state) {
      case "connected":
        if (info === null || effects.connection.status === "connected") break
        effects.connection = { status: "connected", info }
        effects.storedDirty = true
        effects.lists = true
        for (const session of records) if (session.viewing && session.attached) effects.recover.add(session.id)
        break
      case "reconnecting":
        for (const session of records) {
          if (session.viewing) session.lock(session.lastSeq)
        }
        effects.connection = { status: "reconnecting", info, attempt: item.attempt ?? null }
        break
      case "closed":
        for (const session of records) {
          if (session.viewing) session.lock(session.lastSeq)
        }
        effects.connection = { status: "closed", info }
        break
    }
  }
}

function applySessionItem(session: SessionState, item: Extract<BridgeItem, { session: string }>, bytes: number, effects: ItemEffects): void {
  if (item.kind === "lost") {
    trackSavedCandidate(effects, session.meta)
    session.end("lost")
    effects.lists = true
    return
  }
  if (!session.attached || session.meta.ended !== null) return
  if (item.kind === "replayPending") {
    session.replayThrough = Infinity
    if (session.viewing) session.lock(session.lastSeq)
    effects.lists = true
    effects.recover.add(session.id)
    return
  }
  if (item.kind === "gap") {
    requireResync(session, Math.max(session.lastSeq, item.firstSeq - 1), effects)
    return
  }
  if (item.kind === "resync") {
    const settled = item.settled
    if (!session.viewing && settled !== undefined && settled.seq > Math.max(session.lastSeq, session.overflowSettlement?.seq ?? 0)) {
      const key = conversationKey(settled.key)
      if (key !== null) session.overflowSettlement = { key, seq: settled.seq }
    }
    if (!session.meta.loaded || item.force || item.seq === 0 || item.seq > session.lastSeq) {
      session.lastSeq = Math.max(session.lastSeq, item.seq)
      requireResync(session, session.lastSeq, effects)
    }
    return
  }
  if (item.seq <= session.lastSeq) return
  if (session.viewing && !session.meta.loaded) effects.recover.add(session.id)
  if (item.kind === "advance") {
    if (item.firstSeq > session.lastSeq + 1 || (!item.viewSafe && session.meta.loaded)) requireResync(session, item.seq, effects)
    else if (!item.viewSafe && session.viewing) session.snapshotFloor = Math.max(session.snapshotFloor, item.seq)
    session.lastSeq = item.seq
    return
  }
  if (item.body.type === "host.session_closed") {
    if (session.meta.sessionFile !== null) effects.storedDirty = true
    session.end("closed")
    effects.lists = true
    return
  }
  if (item.seq > session.lastSeq + 1) requireResync(session, item.seq - 1, effects)
  session.lastSeq = item.seq
  if (session.statusUncertain && !session.viewing) effects.lists = true
  if (item.body.type === "host.stderr") return
  const change = changedConversation(item.body)
  if (change !== null) {
    const previous = session.meta
    if (session.updateKey(change.key, change.sessionFile)) {
      trackSavedCandidate(effects, previous)
      trackSavedCandidate(effects, session.meta)
      effects.switched.add(session.id)
      effects.settled.delete(session.id)
      effects.recover.add(session.id)
      effects.lists = true
    } else if (sameKey(change.key, session.meta.key)) {
      session.patchMeta({ sessionFile: change.sessionFile })
    }
    return
  }
  const event = originEvent(item)
  if (event === null) {
    requireResync(session, item.seq, effects)
    return
  }
  const previous = session.meta
  if (session.updateKey(event.key, null)) {
    trackSavedCandidate(effects, previous)
    effects.switched.add(session.id)
    effects.settled.delete(session.id)
    effects.recover.add(session.id)
    effects.lists = true
  }
  const accepted = session.accept(event, bytes)
  if (accepted === "overflow") effects.recover.add(session.id)
  else if (accepted) effects.settled.add(session.id)
}

function requireResync(session: SessionState, floor: number, effects: ItemEffects): void {
  session.lock(floor)
  effects.recover.add(session.id)
  if (!session.viewing) {
    session.statusUncertain = true
    effects.lists = true
  }
}
