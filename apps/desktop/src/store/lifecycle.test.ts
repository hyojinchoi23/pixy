import { expect, it, vi } from "vitest"
import { agentEnd, closedEvent, messageEnd, messageStart, settledEvent } from "./wireFixtures"
import { keys } from "./store"
import { assistantMessage, confirmRequest, connectedTo, storedSession, TestHost, userMessage } from "./testHost"

it("loads saved history on open and preserves a concurrent live message", async () => {
  const host = new TestHost()
  host.run("s1")
  host.remember("s1", userMessage("saved", 1), assistantMessage("answer", 2))
  const requested = host.next("get_messages s1")
  const release = host.holdBack("get_messages")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  const opening = store.openSession({ kind: "running", session: "s1" })
  await Promise.race([requested, opening])
  expect(host.count("get_messages s1")).toBe(1)
  host.say(...host.keep("s1", messageStart(userMessage("live", 3))))
  runFrames()
  release()
  await opening
  expect(host.count("get_state s1")).toBe(0)
  expect(transcript("s1")).toEqual(["user: saved", "assistant: answer", "user: live"])
})

it("keeps working through agent_end and retry, and measures until agent_settled", async () => {
  let now = 100
  const host = new TestHost()
  host.run("s1")
  const store = host.createStore({ now: () => now, schedule: (flush) => flush() })
  await store.connect()
  const send = (body: Record<string, unknown>) => host.say(...host.keep("s1", body))

  send({ type: "agent_start" })
  now = 200
  send(agentEnd([], true))
  send({ type: "agent_start" })
  expect(store.turn("s1")).toEqual({ kind: "working", startedAt: 100 })
  now = 300
  send(agentEnd())
  expect(store.turn("s1")).toEqual({ kind: "working", startedAt: 100 })
  now = 500
  send(settledEvent())
  expect(store.turn("s1")).toEqual({ kind: "done", durationMs: 400 })
})

it("does not measure a turn started and settled by reconnect replay", async () => {
  let now = 100
  const host = new TestHost()
  host.run("s1")
  const store = host.createStore({ now: () => now, schedule: (flush) => flush() })
  await store.connect()
  host.say({ kind: "connection", state: "reconnecting", attempt: 1 })
  const [started, settled] = host.keep("s1", { type: "agent_start" }, settledEvent())
  host.say({ kind: "replayPending", session: "s1" }, started)
  expect(store.turn("s1").kind).toBe("working")
  host.say({ kind: "connection", state: "connected" })
  await store.refreshLists()
  now = 500
  host.say(settled)
  expect(store.turn("s1")).toEqual({ kind: "done", durationMs: null })

  now = 1000
  host.say(...host.keep("s1", { type: "agent_start" }))
  now = 1600
  host.say(...host.keep("s1", settledEvent()))
  expect(store.turn("s1")).toEqual({ kind: "done", durationMs: 600 })
})

it("removes an explicitly expired question without resurrecting it from replay", async () => {
  const host = new TestHost()
  host.run("s1")
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  await store.openSession({ kind: "running", session: "s1" })
  const events = host.keep("s1", confirmRequest("short", "Timed", { timeout: 100 }), confirmRequest("open", "Untimed"))
  host.say(...events)
  runFrames()
  expect(store.requests("s1").map(({ id }) => id)).toEqual(["short", "open"])
  host.say(host.resolving("s1", "short", "expired"), ...events)
  runFrames()
  expect(store.requests("s1").map(({ id }) => id)).toEqual(["open"])
})

it("restores an open question once after reconnect and never restores the expired one", async () => {
  const host = new TestHost()
  host.run("s1")
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "s1" }))
  const replay = host.keep("s1", confirmRequest("short", "Timed", { timeout: 100 }), confirmRequest("open", "Untimed"))
  host.say(...replay)
  runFrames()
  expect(store.requests("s1").map(({ id }) => id)).toEqual(["short", "open"])

  host.say({ kind: "lost", session: "s1" }, { kind: "connection", state: "closed" })
  runFrames()
  expect(store.requests("s1")).toEqual([])
  const expiry = host.resolving("s1", "short", "expired")
  const landed = changed(keys.routes, () => store.loaded.has("s1"))
  await store.connect()
  await landed
  host.say(...replay, expiry)
  runFrames()
  expect(store.requests("s1").map(({ id }) => id)).toEqual(["open"])
  expect(store.needsYou.get("s1")).toBe(1)
})

it("recovers a missing sequence on an initialized session without waiting for a gap item", async () => {
  const host = new TestHost()
  host.run("s1")
  const { store, runFrames, transcript, changed } = connectedTo(host)
  await store.connect()
  await store.openSession({ kind: "running", session: "s1" })
  const dropped = userMessage("missing from channel", 10)
  host.keep("s1", messageEnd(dropped))
  const recovered = changed(keys.routes, () => store.loaded.has("s1"))
  host.say(...host.keep("s1", { type: "turn_start" }))
  runFrames()
  expect(store.loaded.has("s1")).toBe(false)
  await recovered
  expect(transcript("s1")).toEqual(["user: missing from channel"])
})

it("refreshes only the running list for saved switches and gaps, then refreshes stored rows after a new saved conversation", async () => {
  const host = new TestHost()
  host.run("s1", { sessionFile: "/original" })
  host.stored = [storedSession("/original", "/site", "original"), storedSession("/existing", "/site", "existing")]
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  await store.refreshLists()
  const stored = vi.spyOn(host, "listStored")
  const switched = changed(keys.sessions)
  host.switchFile("s1", "/existing")
  runFrames()
  await switched
  expect.soft(stored).not.toHaveBeenCalled()

  const gap = changed(keys.sessions)
  host.say({ kind: "gap", session: "s1", firstSeq: 2 })
  runFrames()
  await gap
  expect.soft(stored).not.toHaveBeenCalled()

  host.stored.push(storedSession("/fork", "/site", "fork"))
  const saved = changed(keys.stored)
  await host.request("s1", "fork", { expected: host.key("s1"), conversationId: "/fork", sessionFile: "/fork" })
  runFrames()
  await saved
  expect.soft(stored).toHaveBeenCalledTimes(1)
  expect(store.storedGroups[0].sessions.map(({ id }) => id)).toContain("/fork")
})

it("reads the stored list once when a saved session closes and another is lost in one flush", async () => {
  const host = new TestHost()
  host.run("a", { sessionFile: "/a" })
  host.run("b", { sessionFile: "/b" })
  const stored = vi.spyOn(host, "listStored")
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  const refreshed = changed(keys.stored)
  const closed = host.keep("a", closedEvent(0))
  host.stop("a")
  host.stop("b")
  host.stored = [storedSession("/a", "/site", "saved"), storedSession("/b", "/site", "also saved")]
  host.say(...closed, { kind: "lost", session: "b" })
  runFrames()
  await refreshed
  await store.refreshLists()
  expect(stored).toHaveBeenCalledTimes(2)
  expect(store.storedGroups[0].sessions.map(({ id }) => id)).toEqual(["/a", "/b"])
})

it("refreshes only the running list when sessions without files close or are lost", async () => {
  const host = new TestHost()
  host.run("a")
  host.run("b")
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  const refreshed = changed(keys.sessions)
  const closed = host.keep("a", closedEvent(0))
  host.stop("a")
  host.stop("b")
  host.say(...closed, { kind: "lost", session: "b" })
  runFrames()
  await refreshed
  expect(host.count("list_stored")).toBe(0)
  expect(store.sessions).toEqual([])
})

it("checks for an unsurveyed saved row after reconnecting from a loss", async () => {
  const host = new TestHost()
  host.run("a", { sessionFile: "/a" })
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  host.stop("a")
  host.stored = [storedSession("/a", "/site", "saved before disconnect")]
  host.say({ kind: "lost", session: "a" }, { kind: "connection", state: "closed" })
  runFrames()
  expect(host.count("list_stored")).toBe(0)
  const refreshed = changed(keys.stored)
  await store.connect()
  await refreshed
  expect(host.count("list_stored")).toBe(1)
  expect(store.storedGroups[0].sessions.map(({ id }) => id)).toEqual(["/a"])
})

it("groups many saved rows by accumulating each workspace once", async () => {
  const host = new TestHost()
  host.stored = Array.from({ length: 512 }, (_, index) => ({ ...storedSession(`/saved-${index}`, "/site", "saved"), modified: index }))
  const { store } = connectedTo(host)
  await store.connect()
  const set = vi.spyOn(Map.prototype, "set")
  try {
    await store.refreshLists()
    expect(store.storedGroups[0].sessions).toEqual([...host.stored].reverse())
    expect(set.mock.calls.filter(([key, value]) => key === "/site" && Array.isArray(value))).toHaveLength(1)
  } finally {
    set.mockRestore()
  }
})

it("does not publish a superseded list result", async () => {
  const host = new TestHost()
  const { store } = connectedTo(host)
  await store.connect()
  let release!: (value: ReturnType<typeof storedSession>[]) => void
  vi.spyOn(host, "listStored")
    .mockImplementationOnce(() => new Promise((resolve) => { release = resolve }))
    .mockResolvedValueOnce([storedSession("/new", "/site", "new")])
  const paths: string[] = []
  store.subscribe(keys.stored, () => paths.push(...store.storedGroups.flatMap((group) => group.sessions.map((session) => session.path))))
  const older = store.refreshLists()
  await Promise.resolve()
  const newer = store.refreshLists()
  release([storedSession("/old", "/site", "old")])
  await Promise.all([older, newer])
  expect(paths).toEqual(["/new"])
})

it("rereads a list that started before a running session was registered", async () => {
  const host = new TestHost()
  const { store } = connectedTo(host)
  await store.connect()
  let release!: (value: Awaited<ReturnType<TestHost["listSessions"]>>) => void
  const listed = vi.spyOn(host, "listSessions").mockImplementationOnce(() => new Promise((resolve) => { release = resolve }))

  const older = store.refreshLists()
  await Promise.resolve()
  expect(listed).toHaveBeenCalledTimes(1)
  const session = await store.newSession("/site")
  store.selectSession(session)
  expect(store.meta(session)).toMatchObject({ loaded: true, ended: null })

  release([])
  await older
  expect.soft(store.meta(session)).toMatchObject({ loaded: true, ended: null })
  expect(store.sessions.map((item) => item.session)).toContain(session)
  expect(listed).toHaveBeenCalledTimes(2)
})

it("applies a close event after the create reply captured the session still running", async () => {
  const host = new TestHost()
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  const create = host.createSession.bind(host)
  const list = host.listSessions.bind(host)
  let closed!: ReturnType<TestHost["keep"]>[number]
  vi.spyOn(host, "createSession").mockImplementation(async (cwd) => {
    const info = await create(cwd)
    closed = host.keep(info.session, { type: "host.session_closed", exitCode: 0 })[0]
    return info
  })
  vi.spyOn(host, "listSessions").mockImplementation(async () =>
    (await list()).map((summary) => ({ ...summary, state: "closed", exitCode: 0 })))
  const session = "created-1"
  const releaseSnapshot = host.holdBack("get_messages")
  const snapshotRequested = host.next(`get_messages ${session}`)
  const opening = store.newSession("/site")
  await snapshotRequested
  expect(store.sessions).toMatchObject([{ session, state: "running", lastSeq: 0 }])
  const [summary] = await host.listSessions()
  expect(summary).toMatchObject({ state: "closed", lastSeq: 1 })

  host.say(closed)
  runFrames()
  expect.soft(store.meta(session).ended).toBe("closed")
  releaseSnapshot()
  expect(await opening).toBe(session)
  await store.refreshLists(false)
  expect(store.sessions).toMatchObject([{ session, state: "closed", lastSeq: 1 }])
})

it("merges queued list refreshes into one follow-up RPC pair", async () => {
  const host = new TestHost()
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  let release!: (value: ReturnType<typeof storedSession>[]) => void
  const listed = vi.spyOn(host, "listSessions")
  const stored = vi.spyOn(host, "listStored").mockImplementationOnce(() => new Promise((resolve) => { release = resolve }))
  const first = store.refreshLists()
  const merged = store.refreshLists()
  await Promise.resolve()
  for (const session of ["a", "b", "c"]) {
    host.say({ kind: "lost", session })
    runFrames()
  }
  const last = store.refreshLists()
  expect(listed).toHaveBeenCalledTimes(1)
  expect(stored).toHaveBeenCalledTimes(1)
  release([])
  await Promise.all([first, merged, last])
  expect(listed).toHaveBeenCalledTimes(2)
  expect(stored).toHaveBeenCalledTimes(2)
})

it("refreshes saved rows once after reconnect without holding up a saved row open", async () => {
  const host = new TestHost()
  const saved = storedSession("/a", "/site", "already saved")
  host.stored = [saved]
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  await store.refreshStoredList()

  host.say({ kind: "connection", state: "reconnecting", attempt: 1 })
  runFrames()
  const missed = storedSession("/missed", "/site", "saved during the outage")
  host.stored = [missed, saved]
  let release!: (rows: typeof host.stored) => void
  const read = vi.spyOn(host, "listStored").mockImplementationOnce(() => new Promise((resolve) => { release = resolve }))
  host.say({ kind: "connection", state: "connected" }, { kind: "connection", state: "connected" })
  runFrames()

  expect(await store.openSession({ kind: "stored", conversationId: saved.id, path: saved.path, cwd: saved.cwd })).toBe("created-1")
  expect(read).toHaveBeenCalledTimes(1)
  expect(store.storedGroups[0].sessions.map(({ id }) => id)).toEqual([saved.id])
  release(host.stored)
  await vi.waitFor(() => expect(store.storedGroups[0].sessions.map(({ id }) => id)).toEqual([missed.id, saved.id]))
  expect(read).toHaveBeenCalledTimes(1)
})

it("refreshes the position and message count of a closing session already in the saved list", async () => {
  const host = new TestHost()
  host.run("a", { sessionFile: "/a" })
  const saved = storedSession("/a", "/site", "saved earlier")
  const newer = { ...storedSession("/b", "/site", "other conversation"), modified: 10 }
  host.stored = [newer, saved]
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  await store.refreshStoredList()

  const closed = host.keep("a", closedEvent(0))
  host.stop("a")
  host.stored = [{ ...saved, messageCount: 5, modified: 20 }, newer]
  host.say(...closed)
  runFrames()

  await vi.waitFor(() => expect(store.storedGroups[0].sessions).toEqual(host.stored))
  expect(host.count("list_stored")).toBe(2)
})
