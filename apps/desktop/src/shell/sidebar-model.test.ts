import { describe, expect, it, vi } from "vitest"
import type { SessionSummary, StoredSession } from "@/bridge/types"
import { buildSidebarModel, searchWorkspaces, visibleEntries, type ModelInput } from "./sidebar-model"

function stored(cwd: string, id: string, firstMessage: string, name: string | null = null): StoredSession {
  return { path: `${cwd}/${id}.jsonl`, id, cwd, name, parentSessionPath: null, created: null, modified: 0, messageCount: 1, firstMessage }
}

function running(session: string, cwd: string): SessionSummary {
  return { session, key: { conversationId: session, generation: 1 }, title: null, sessionFile: null,
    cwd, state: "running", exitCode: null, lastSeq: 0, attached: 1 }
}

const nav = stored("/site", "nav", "Fix the broken nav links.")
const fonts = stored("/site", "fonts", "Why does the build warn?", "Font preload warning")
const pages = stored("/api", "pages", "Add pagination to the list endpoint.")

function input(change: Partial<ModelInput>): ModelInput {
  return {
    sessions: [],
    groups: [
      { cwd: "/site", sessions: [nav, fonts] },
      { cwd: "/api", sessions: [pages] },
    ],
    links: new Map(),
    needsYou: new Map(),
    working: [],
    selected: null,
    unreadDone: new Set(),
    ...change,
  }
}

describe("sidebar model", () => {
  it("shows a session opened from a stored row once, on that row", () => {
    const model = buildSidebarModel(input({ sessions: [running("s1", "/site")], links: new Map([[nav.id, "s1"]]), selected: "s1" }))
    const site = model.workspaces.find((workspace) => workspace.cwd === "/site")
    expect(site?.entries.map((entry) => [entry.key, entry.session, entry.active])).toEqual([
      [`p:${nav.path}`, "s1", true],
      [`p:${fonts.path}`, null, false],
    ])
  })

  it("lists a running session with no known stored row first in its workspace", () => {
    const model = buildSidebarModel(input({ sessions: [running("s2", "/api"), { ...running("s3", "/api"), state: "closed" }] }))
    expect(model.workspaces.map((workspace) => workspace.name)).toEqual(["api", "site"])
    expect(model.workspaces[0].entries.map((entry) => entry.key)).toEqual(["s:s2", `p:${pages.path}`])
    expect(model.workspaces[0].entries[0].target).toEqual({ kind: "running", session: "s2", conversationId: "s2" })
  })

  it("groups many rows in one workspace without repeatedly copying its entries", () => {
    const sessions = Array.from({ length: 512 }, (_, index) => stored("/site", `saved-${index}`, `Session ${index}`))
    const modelInput = input({ groups: [{ cwd: "/site", sessions }] })
    const set = vi.spyOn(Map.prototype, "set")
    try {
      const { workspaces } = buildSidebarModel(modelInput)
      expect(workspaces[0].entries.map((entry) => entry.stored)).toEqual(sessions)
      expect(set.mock.calls.filter(([key, value]) => key === "/site" && Array.isArray(value))).toHaveLength(1)
    } finally {
      set.mockRestore()
    }
  })

  it("puts a session that needs you in that list only, even while its turn runs", () => {
    const model = buildSidebarModel(
      input({
        sessions: [running("s1", "/site"), running("s2", "/api")],
        needsYou: new Map([["s1", 2], ["gone", 1]]),
        working: ["s1", "s2"],
      }),
    )
    expect(model.needs.map(({ entry, count }) => [entry.session, count])).toEqual([["s1", 2]])
    expect(model.working.map((entry) => entry.session)).toEqual(["s2"])
  })

  it("filters stored sessions by name and first message without regard to case", () => {
    const { workspaces } = buildSidebarModel(input({ sessions: [running("s2", "/api")] }))
    expect(searchWorkspaces(workspaces, "  PRELOAD ").flatMap((workspace) => workspace.entries.map((entry) => entry.key))).toEqual([`p:${fonts.path}`])
    expect(searchWorkspaces(workspaces, "pagination").map((workspace) => workspace.name)).toEqual(["api"])
    expect(searchWorkspaces(workspaces, "nothing like this")).toEqual([])
  })

  it("shows five rows per workspace and keeps the open session in view", () => {
    const many = Array.from({ length: 8 }, (_, index) => stored("/site", `s${index}`, `Session ${index}`))
    const { workspaces } = buildSidebarModel(
      input({ groups: [{ cwd: "/site", sessions: many }], sessions: [running("live", "/site")], links: new Map([[many[6].id, "live"]]), selected: "live" }),
    )
    const shown = visibleEntries(workspaces[0].entries, false)
    expect(shown.map((entry) => entry.stored?.id)).toEqual(["s0", "s1", "s2", "s3", "s4", "s6"])
    expect(visibleEntries(workspaces[0].entries, true)).toHaveLength(8)
  })
})
