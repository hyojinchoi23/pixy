import type { SessionSummary, StoredSession } from "@/bridge/types"
import type { SessionTarget, StoredGroup } from "@/store"
import { workspaceName } from "./format"

export const WORKSPACE_ROWS = 5

export type SessionStatus = "needs" | "working" | "unreadDone" | "idle"

type EntryBase = { key: string; title?: string | null; target: SessionTarget; cwd: string; status: SessionStatus; active: boolean }

export type SessionEntry = EntryBase & ({ stored: null; session: string } | { stored: StoredSession; session: string | null })

export type LiveEntry = SessionEntry & { session: string }

export type WorkspaceEntry = { cwd: string; name: string; entries: readonly SessionEntry[] }

export type NeedsEntry = { entry: LiveEntry; count: number }

export type SidebarModel = {
  needs: readonly NeedsEntry[]
  working: readonly LiveEntry[]
  workspaces: readonly WorkspaceEntry[]
}

function isLive(entry: SessionEntry): entry is LiveEntry {
  return entry.session !== null
}

export type ModelInput = {
  sessions: readonly SessionSummary[]
  groups: readonly StoredGroup[]
  links: ReadonlyMap<string, string>
  needsYou: ReadonlyMap<string, number>
  working: readonly string[]
  selected: string | null
  unreadDone: ReadonlySet<string>
}

export function buildSidebarModel(input: ModelInput): SidebarModel {
  const running = input.sessions.filter((summary) => summary.state === "running")
  const runningIds = new Set(running.map((summary) => summary.session))
  const storedIds = new Set(input.groups.flatMap((group) => group.sessions.map((stored) => stored.id)))
  const linked = new Map([...input.links].filter(([id, session]) => storedIds.has(id) && runningIds.has(session)))
  const linkedSessions = new Set(linked.values())
  const workingIds = new Set(input.working)

  const statusOf = (session: string | null): SessionStatus => {
    if (session === null) return "idle"
    if (input.needsYou.has(session)) return "needs"
    if (workingIds.has(session)) return "working"
    return input.unreadDone.has(session) ? "unreadDone" : "idle"
  }

  const entries: SessionEntry[] = []
  for (const summary of running) {
    if (linkedSessions.has(summary.session)) continue
    entries.push({
      key: `s:${summary.session}`,
      target: { kind: "running", session: summary.session, conversationId: summary.key.conversationId },
      session: summary.session,
      stored: null,
      title: summary.title,
      cwd: summary.cwd,
      status: statusOf(summary.session),
      active: summary.session === input.selected,
    })
  }
  for (const group of input.groups) {
    for (const stored of group.sessions) {
      const session = linked.get(stored.id) ?? null
      entries.push({
        key: `p:${stored.path}`,
        target: { kind: "stored", path: stored.path, conversationId: stored.id, cwd: stored.cwd },
        session,
        stored,
        cwd: stored.cwd,
        status: statusOf(session),
        active: session !== null && session === input.selected,
      })
    }
  }

  const byCwd = new Map<string, SessionEntry[]>()
  const bySession = new Map<string, LiveEntry>()
  for (const entry of entries) {
    const workspace = byCwd.get(entry.cwd)
    if (workspace === undefined) byCwd.set(entry.cwd, [entry])
    else workspace.push(entry)
    if (isLive(entry)) bySession.set(entry.session, entry)
  }

  return {
    needs: [...input.needsYou].flatMap(([session, count]) => {
      const entry = bySession.get(session)
      return entry === undefined ? [] : [{ entry, count }]
    }),
    working: entries.filter(isLive).filter((entry) => entry.status === "working"),
    workspaces: [...byCwd].map(([cwd, grouped]) => ({ cwd, name: workspaceName(cwd), entries: grouped })),
  }
}

function matches(stored: StoredSession | null, needle: string): boolean {
  if (stored === null) return false
  return (stored.name ?? "").toLocaleLowerCase().includes(needle) || stored.firstMessage.toLocaleLowerCase().includes(needle)
}

export function searchWorkspaces(workspaces: readonly WorkspaceEntry[], query: string): readonly WorkspaceEntry[] {
  const needle = query.trim().toLocaleLowerCase()
  if (needle === "") return workspaces
  return workspaces
    .map((workspace) => ({ ...workspace, entries: workspace.entries.filter((entry) => matches(entry.stored, needle)) }))
    .filter((workspace) => workspace.entries.length > 0)
}

export function visibleEntries(entries: readonly SessionEntry[], all: boolean): readonly SessionEntry[] {
  return all ? entries : entries.filter((entry, index) => index < WORKSPACE_ROWS || entry.active)
}
