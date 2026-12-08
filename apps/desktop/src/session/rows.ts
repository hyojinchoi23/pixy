import type { TranscriptItem, TurnStatus, UiRequest } from "@/store"

export type Gap = 0 | 16 | 32

type Edge = { top: Gap; bottom: Gap }

type UserDraft = { kind: "user"; key: string; id: string }

type HeadDraft = {
  kind: "head"
  key: string
  turn: string
  working: boolean
  waitingFor: Pick<UiRequest, "requestedAt"> | undefined
  startedAt: number | null
  durationMs: number | null
  tools: number
  foldable: boolean
  open: boolean
  last: string | null
}

type StepDraft = { kind: "step"; key: string; id: string; after: string | null }

type ReplyDraft = { kind: "reply"; key: string; id: string; thinking: boolean }

type Draft = UserDraft | HeadDraft | StepDraft | ReplyDraft

export type HeadRow = HeadDraft & Edge
export type Row = (UserDraft & Edge) | HeadRow | (StepDraft & Edge) | (ReplyDraft & Edge)

export type RowInput = {
  ids: readonly string[]
  item: (id: string) => TranscriptItem | undefined
  turn: TurnStatus
  question?: HeadDraft["waitingFor"]
  opened: ReadonlySet<string>
  durations: ReadonlyMap<string, number>
}

export type RowModel = { rows: readonly Row[]; sticky: number; settled: string | null }

type Group = { key: string; user: string | null; members: string[] }

export function isReply(item: TranscriptItem | undefined): boolean {
  return item?.kind === "assistant" && (!item.streaming || item.parts.some((part) => part.type === "text" && part.text !== ""))
}

export function isCard(item: TranscriptItem | undefined): boolean {
  return item?.kind === "tool" && (item.diff === null || item.status !== "done")
}

function groupByTurn(ids: readonly string[], item: RowInput["item"]): Group[] {
  const groups: Group[] = []
  for (const id of ids) {
    if (item(id)?.kind === "user") {
      groups.push({ key: id, user: id, members: [] })
      continue
    }
    const current = groups[groups.length - 1]
    if (current === undefined) groups.push({ key: id, user: null, members: [id] })
    else current.members.push(id)
  }
  return groups
}

function gapBefore(previous: Draft | undefined, row: Draft): Gap {
  if (previous === undefined) return 0
  switch (row.kind) {
    case "user":
      return previous.kind === "step" || previous.kind === "head" ? 32 : 16
    case "head":
      return 32
    case "step":
      return 16
    case "reply":
      return previous.kind === "user" ? 32 : 16
  }
}

function withEdges(drafts: readonly Draft[]): Row[] {
  return drafts.map((row, index) => {
    const next = drafts[index + 1]
    return {
      ...row,
      top: row.kind === "head" ? 0 : gapBefore(drafts[index - 1], row),
      bottom: next?.kind === "head" ? gapBefore(row, next) : 0,
    }
  })
}

export function buildRows({ ids, item, turn, question, opened, durations }: RowInput): RowModel {
  const groups = groupByTurn(ids, item)
  if (groups.length === 0 && question !== undefined) groups.push({ key: "", user: null, members: [] })
  const drafts: Draft[] = []
  let sticky = -1
  let settled: string | null = null
  groups.forEach((group, index) => {
    const isLast = index === groups.length - 1
    if (group.user !== null) {
      drafts.push({ kind: "user", key: group.user, id: group.user })
    }
    const last = group.members[group.members.length - 1] ?? null
    const reply = last !== null && isReply(item(last)) ? last : null
    const working = isLast && turn.kind === "working" && reply === null
    const waitingFor = isLast ? question : undefined
    const startedAt = working ? turn.startedAt : null
    if (group.members.length === 0 && !working && waitingFor === undefined) return
    if (isLast && turn.kind === "done") settled = group.key
    const steps = reply === null ? group.members : group.members.slice(0, -1)
    const durationMs = isLast && turn.kind === "done" ? turn.durationMs : durations.get(group.key) ?? null
    const open = reply === null || opened.has(group.key)
    if (working || waitingFor !== undefined || steps.length > 0 || reply !== null || durationMs !== null) {
      if (working) sticky = drafts.length
      drafts.push({
        kind: "head",
        key: `head:${group.key}`,
        turn: group.key,
        working,
        waitingFor,
        startedAt,
        durationMs,
        tools: group.members.filter((id) => item(id)?.kind === "tool").length,
        foldable: reply !== null && steps.length > 0,
        open,
        last,
      })
    }
    if (open) steps.forEach((id, at) => drafts.push({ kind: "step", key: id, id, after: at === 0 ? null : steps[at - 1] }))
    if (reply !== null) drafts.push({ kind: "reply", key: reply, id: reply, thinking: open })
  })
  return { rows: withEdges(drafts), sticky, settled }
}

export function sameRow(before: Row, after: Row): boolean {
  return before.kind === after.kind && Object.entries(before).every(([name, value]) => Object.is(value, Reflect.get(after, name)))
}
