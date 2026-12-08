import { describe, expect, it, vi } from "vitest"
import type { BridgeError } from "@/bridge/types"
import type { SessionTarget } from "./types"
import { keys } from "./store"
import { agentEnd, assistant, closedEvent, messageEnd, messageStart, messageUpdate, settledEvent, toolStart, turnEnd } from "./wireFixtures"
import { assistantMessage, confirmRequest, connectedTo, storedSession, TestHost, userMessage } from "./testHost"

const FILE = "/agent/sessions/site/one.jsonl"
const OTHER = "/agent/sessions/site/two.jsonl"
const SITE = "/site"
const TIMEOUT: BridgeError = { kind: "timeout", message: "Pixy serve did not answer in time." }

function stored(path: string): SessionTarget {
  return { kind: "stored", path, conversationId: path, cwd: SITE }
}

function hostWithFiles(): TestHost {
  const host = new TestHost()
  host.run("s1", { sessionFile: FILE })
  host.stored = [storedSession(FILE, SITE, "Fix the nav"), storedSession(OTHER, SITE, "Add a footer")]
  return host
}

describe("running sessions after the app or the page starts", () => {
  it("opens a stored row by conversation ID even when the running path differs", async () => {
    const host = hostWithFiles()
    host.run("s1", { conversationId: FILE, sessionFile: "/alias/one.jsonl" })
    const { store } = connectedTo(host)
    await store.connect()

    expect(host.calls).toContain("attach s1 0")
    expect([...store.links]).toEqual([[FILE, "s1"]])
    expect(store.loaded.has("s1")).toBe(false)

    expect(await store.openSession(stored(FILE))).toBe("s1")
    expect(host.count("create")).toBe(0)
    expect(host.count("get_messages s1")).toBe(1)
    expect(store.loaded.has("s1")).toBe(true)
  })

  it("opens a stored row while a saved-list scan is outstanding", async () => {
    const host = hostWithFiles()
    const { store } = connectedTo(host)
    await store.connect()
    let release!: (value: typeof host.stored) => void
    const storedList = vi.spyOn(host, "listStored").mockImplementationOnce(() => new Promise((resolve) => { release = resolve }))
    const refresh = store.refreshLists()
    await Promise.resolve()
    const opening = store.openSession(stored(FILE))
    try {
      const blocked = Symbol()
      const beforeRelease = await Promise.race([opening, new Promise((resolve) => setTimeout(() => resolve(blocked), 0))])
      expect(beforeRelease).toBe("s1")
    } finally {
      release(host.stored)
      await Promise.all([refresh, opening])
    }
    expect(storedList).toHaveBeenCalledTimes(1)
    expect(host.count("create")).toBe(0)
  })

  it("refuses a running row whose rendered conversation changed before its snapshot", async () => {
    const host = hostWithFiles()
    const { store, transcript } = connectedTo(host)
    await store.connect()
    const target = { kind: "running", session: "s1", conversationId: FILE } as const
    host.switchTo("s1", OTHER, OTHER, userMessage("Other conversation", 2))
    await expect(store.openSession(target)).rejects.toMatchObject({ kind: "command" })
    expect(transcript("s1")).toEqual([])
  })

  it("passes the running row's conversation ID when retrying its attach", async () => {
    const host = hostWithFiles()
    const { store } = connectedTo(host)
    host.failing.set("attach", TIMEOUT)
    await store.connect()
    host.failing.delete("attach")
    const attach = vi.spyOn(host, "attachSession")
    await expect(store.openSession({ kind: "running", session: "s1", conversationId: FILE })).resolves.toBe("s1")
    expect(attach).toHaveBeenCalledWith("s1", store.sessions[0].lastSeq, FILE)
  })

  it("updates a running row's identity when a snapshot recovers a missed switch", async () => {
    const host = hostWithFiles()
    const { store, runFrames, changed } = connectedTo(host)
    await store.connect()
    store.selectSession(await store.openSession({ kind: "running", session: "s1", conversationId: FILE }))
    host.switchTo("s1", OTHER, OTHER)
    const ready = changed(keys.routes, () => store.loaded.has("s1"))
    host.say({ kind: "gap", session: "s1", firstSeq: 2 })
    runFrames()
    await ready
    expect(host.calls.filter((call) => call === "list")).toHaveLength(1)
    expect(store.sessions[0].key).toEqual(host.key("s1"))
    await expect(store.openSession({ kind: "running", session: "s1", conversationId: OTHER })).resolves.toBe("s1")
  })

  it("lists an unknown running session before attaching at its current cursor", async () => {
    const host = new TestHost()
    const { store, transcript } = connectedTo(host)
    await store.connect()
    host.run("late")
    host.keep("late", messageEnd(userMessage("from the snapshot", 1)))
    await expect(store.openSession({ kind: "running", session: "late" })).resolves.toBe("late")
    expect(host.calls.filter((call) => call.startsWith("attach"))).toEqual(["attach late 1"])
    expect(transcript("late")).toEqual(["user: from the snapshot"])
  })

  it("starts a session for a stored row only when no running session holds its file", async () => {
    const host = hostWithFiles()
    const { store } = connectedTo(host)
    await store.connect()

    expect(await store.openSession(stored(OTHER))).toBe("created-1")
    expect(host.calls.filter((call) => call.startsWith("create"))).toEqual([`create ${SITE} --session ${OTHER}`])
    expect(store.links.get(OTHER)).toBe("created-1")
    expect(host.count("attach created-1")).toBe(0)

    expect(await store.openSession(stored(OTHER))).toBe("created-1")
    expect(host.count("create")).toBe(1)
  })

  it("refreshes a switched file link and reuses the running session for the new row", async () => {
    const host = hostWithFiles()
    const { store, transcript } = connectedTo(host)
    host.remember("s1", userMessage("old file", 1))
    await store.connect()
    host.switchFile("s1", OTHER, userMessage("new file", 2))

    await store.refreshLists()
    expect([...store.links]).toEqual([[OTHER, "s1"]])
    expect(await store.openSession(stored(OTHER))).toBe("s1")
    expect(host.count("create")).toBe(0)
    expect(transcript("s1")).toEqual(["user: new file"])
  })

  it("refreshes the identity link before resuming the old row", async () => {
    const host = hostWithFiles()
    const { store } = connectedTo(host)
    await store.connect()
    host.switchFile("s1", OTHER)

    expect(await store.openSession(stored(FILE))).toBe("created-1")
    expect(await store.openSession(stored(OTHER))).toBe("s1")
    expect(host.calls.filter((call) => call.startsWith("create"))).toEqual([`create ${SITE} --session ${FILE}`])
  })

  it("refuses to display a different conversation when the stored link changes during open", async () => {
    const host = hostWithFiles()
    const { store, runFrames, transcript } = connectedTo(host)
    await store.connect()
    const requested = host.next("get_messages")
    const release = host.holdBack("get_messages")
    const opening = expect(store.openSession(stored(FILE))).rejects.toMatchObject({ kind: "command" })
    await requested

    host.switchFile("s1", OTHER, userMessage("Other conversation", 2))
    runFrames()
    release()
    await opening

    expect(store.links.has(FILE)).toBe(false)
    expect(store.loaded.has("s1")).toBe(false)
    expect(transcript("s1")).toEqual([])
    expect(host.count("create")).toBe(0)
  })

  it("allows only a keyed abort until the switched snapshot loads", async () => {
    const host = hostWithFiles()
    host.remember("s1", userMessage("old file", 1))
    const { store, runFrames, transcript, changed } = connectedTo(host)
    await store.connect()
    store.selectSession(await store.openSession(stored(FILE)))
    const old = host.key("s1")
    const release = host.holdBack("get_messages")
    const requested = host.next("get_messages")
    host.switchFile("s1", OTHER, userMessage("new file", 2))
    runFrames()
    await requested

    const before = [...host.commands]
    expect(store.loaded.has("s1")).toBe(false)
    for (const expected of [old, host.key("s1")]) {
      const commands = await Promise.allSettled([
        store.sendPrompt("s1", expected, "while loading", "prompt"),
        store.clearQueue("s1", expected),
        store.availableModels("s1", expected),
        store.setModel("s1", expected, "mock", "model"),
        store.setThinkingLevel("s1", expected, "high"),
        store.answerUi("s1", expected, "old request", { confirmed: true }),
      ])
      expect(commands.map(({ status }) => status)).toEqual(Array(6).fill("rejected"))
    }
    await expect(store.abort("s1", old)).rejects.toMatchObject({ kind: "command" })
    expect(host.commands).toEqual(before)
    const current = host.key("s1")
    await expect(store.abort("s1", current)).resolves.toBeUndefined()
    expect(host.commands).toEqual([...before, { session: "s1", kind: "abort", fields: { expected: current } }])

    const ready = changed(keys.routes, () => store.loaded.has("s1"))
    release()
    await ready
    expect(transcript("s1")).toEqual(["user: new file"])
    await expect(store.sendPrompt("s1", host.key("s1"), "from the new view", "prompt")).resolves.toBe("started")
    expect(host.count("prompt s1")).toBe(1)
  })

  it("recovers sequence gaps with one follow-up snapshot while a conversation loads", async () => {
    const host = hostWithFiles()
    const { store, runFrames, transcript, changed } = connectedTo(host)
    await store.connect()
    store.selectSession(await store.openSession(stored(FILE)))
    const requested = host.next("get_messages s1")
    const release = host.holdBack("get_messages")
    host.switchFile("s1", OTHER, userMessage("new file", 1))
    runFrames()
    await requested
    expect(store.meta("s1")).toMatchObject({ sessionFile: OTHER, loaded: false })

    for (const [index, value] of ["first missed message", "second missed message"].entries()) {
      host.keep("s1", messageEnd(userMessage(value, index + 2)))
      host.say(...host.keep("s1", { type: "turn_start" }))
      runFrames()
    }
    host.say(...host.keep("s1",
      messageStart(assistant([], "pending", 4)),
      messageUpdate("text_start", 0),
      messageUpdate("text_delta", 0, { delta: "live reply" }),
    ))
    runFrames()
    expect(host.count("get_messages s1")).toBe(2)
    const ready = changed(keys.routes, () => store.loaded.has("s1"))
    release()
    await ready

    expect(transcript("s1")).toEqual(["user: new file", "user: first missed message", "user: second missed message", "assistant: live reply"])
    expect(host.count("get_messages s1")).toBe(3)
  })

  it.each([
    { action: "creating", read: "get_messages", open: (store: ReturnType<typeof connectedTo>["store"]) => store.newSession(SITE) },
    { action: "resuming", read: "get_messages", open: (store: ReturnType<typeof connectedTo>["store"]) => store.openSession(stored(FILE)) },
  ])("lists a session after $action it even if $read fails", async ({ read, open }) => {
    const host = new TestHost()
    host.stored = [storedSession(FILE, SITE, "Saved conversation")]
    const { store } = connectedTo(host)
    await store.connect()
    host.failing.set(read, TIMEOUT)

    await expect(open(store)).rejects.toEqual(TIMEOUT)
    expect(store.sessions).toMatchObject([{ session: "created-1", cwd: SITE, state: "running" }])

    host.failing.delete(read)
    await expect(store.openSession({ kind: "running", session: "created-1" })).resolves.toBe("created-1")
    expect(store.loaded.has("created-1")).toBe(true)
    expect(host.count("create")).toBe(1)
  })

  it("loads the missing history when reattachment retries a failed snapshot", async () => {
    const host = hostWithFiles()
    host.remember("s1", userMessage("old", 1))
    const { store, transcript, runFrames, changed } = connectedTo(host)
    await store.connect()
    store.selectSession(await store.openSession(stored(FILE)))
    host.say({ kind: "lost", session: "s1" }, { kind: "connection", state: "closed" })
    runFrames()
    const answer = assistantMessage("new", 2)
    host.remember("s1", userMessage("saved while away", 2))
    host.keep("s1", messageEnd(answer))
    host.failing.set("get_messages", TIMEOUT)
    await store.connect()
    runFrames()
    expect(transcript("s1")).toEqual(["user: old"])

    host.failing.delete("get_messages")
    const ready = changed(keys.routes, () => store.loaded.has("s1"))
    await store.refreshLists()
    await ready
    expect(host.count("get_messages s1")).toBe(3)
    expect(transcript("s1")).toEqual(["user: old", "user: saved while away", "assistant: new"])
  })

  it("shows live background turns as working and requests in needsYou", async () => {
    const host = new TestHost()
    host.run("long")
    host.run("asks")
    host.run("idle")
    host.keep("idle", { type: "agent_start" }, agentEnd(), settledEvent())
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    host.say(
      ...host.keep("long", { type: "agent_start" }),
      ...host.keep("asks", { type: "agent_start" }, { type: "turn_start" }, confirmRequest("q1", "Run git push?")),
    )
    runFrames()

    expect(store.turn("long").kind).toBe("working")
    expect(store.turn("asks").kind).toBe("working")
    expect(store.turn("idle").kind).toBe("idle")
    expect([...store.needsYou]).toEqual([["asks", 1]])
    expect(store.requests("asks")).toEqual([])
  })

  it("uses explicit resolution reasons and keeps unresolved requests across turn boundaries", async () => {
    const host = new TestHost()
    host.run("s1", { isStreaming: true })
    host.keep(
      "s1",
      { type: "agent_start" },
      confirmRequest("earlier-turn", "Earlier turn"),
      agentEnd(),
      settledEvent(),
      { type: "agent_start" },
      { type: "turn_start" },
      confirmRequest("answered", "First tool"),
      turnEnd(assistantMessage("Continuing", 2), []),
      { type: "turn_start" },
      messageStart(assistant([])),
      confirmRequest("open", "Second tool"),
      toolStart("c1", "bash"),
    )
    host.resolving("s1", "answered")
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    await store.openSession({ kind: "running", session: "s1" })
    runFrames()
    expect(store.requests("s1").map((request) => request.id)).toEqual(["earlier-turn", "open"])
  })

  it("finds a request that was raised outside a turn", async () => {
    const host = new TestHost()
    host.run("s1")
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    host.say(...host.keep("s1", confirmRequest("q9", "Pick a preset")))
    runFrames()

    expect(store.turn("s1").kind).toBe("idle")
    expect(store.needsYou.get("s1")).toBe(1)
    await store.openSession({ kind: "running", session: "s1" })
    expect(store.requests("s1").map((request) => request.id)).toEqual(["q9"])
  })

  it("forgets a lost session and attaches it again when the same host is back", async () => {
    const host = hostWithFiles()
    host.run("s1", { sessionFile: FILE })
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    host.say(...host.keep("s1", { type: "agent_start" }, confirmRequest("q1", "Run it?")))
    runFrames()
    expect(store.needsYou.size).toBe(1)

    host.say({ kind: "lost", session: "s1" }, { kind: "connection", state: "closed" })
    runFrames()
    expect(store.connection.status).toBe("closed")
    expect(store.meta("s1").ended).toBe("lost")
    expect(store.needsYou.size).toBe(0)
    expect(store.links.size).toBe(0)
    expect(store.turn("s1").kind).toBe("done")
    expect(host.count("attach s1")).toBe(1)

    await store.connect()
    runFrames()
    expect(host.count("attach s1")).toBe(2)
    expect(store.meta("s1").ended).toBeNull()
    expect(store.links.get(FILE)).toBe("s1")
    await store.openSession(stored(FILE))
    expect(store.turn("s1").kind).toBe("working")
    expect(store.needsYou.get("s1")).toBe(1)
  })

  it("attaches a session that appears while the connection comes back", async () => {
    const host = new TestHost()
    const { store, runFrames } = connectedTo(host)
    await store.connect()

    host.run("late", { sessionFile: FILE })
    const attached = host.next("attach late")
    host.say({ kind: "connection", state: "reconnecting", attempt: 1 }, { kind: "connection", state: "connected" })
    runFrames()
    await attached
    expect(store.links.has(FILE)).toBe(true)
    expect(host.count("attach late")).toBe(1)
  })

  it("does not start a second session while a running session could not be read", async () => {
    const host = hostWithFiles()
    host.failing.set("attach", TIMEOUT)
    const { store } = connectedTo(host)
    const failures: BridgeError[] = []
    store.onFailure((failure) => failures.push(failure))
    await store.connect()
    expect(store.connection.status).toBe("connected")
    expect(failures).toEqual([TIMEOUT])

    await expect(store.openSession(stored(FILE))).rejects.toEqual(TIMEOUT)
    expect(host.count("create")).toBe(0)

    host.failing.delete("attach")
    expect(await store.openSession(stored(FILE))).toBe("s1")
    expect(host.count("create")).toBe(0)
  })

  it("shares an attach retry between reopening a running session and refreshing the list", async () => {
    const host = hostWithFiles()
    host.failing.set("attach", TIMEOUT)
    const { store, changed } = connectedTo(host)
    const failures: BridgeError[] = []
    store.onFailure((failure) => failures.push(failure))
    await store.connect()
    expect(failures).toEqual([TIMEOUT])
    expect(store.loaded.has("s1")).toBe(false)

    host.failing.delete("attach")
    const retryStarted = host.next("attach s1")
    const releaseRetry = host.holdBack("attach")
    const opening = store.openSession({ kind: "running", session: "s1" })
    await retryStarted

    const releaseRefreshAttach = host.holdBack("attach")
    const listed = changed(keys.sessions)
    const refreshed = store.refreshLists()
    await listed
    releaseRetry()
    try {
      await expect(opening).resolves.toBe("s1")
    } finally {
      releaseRefreshAttach()
      await refreshed
      expect.soft(store.loaded.has("s1")).toBe(true)
    }

    expect.soft(failures).toEqual([TIMEOUT])
    expect(host.count("attach s1")).toBe(2)
  })

  it("ends a session the host closed and drops what it was waiting for", async () => {
    const host = hostWithFiles()
    host.run("s1", { sessionFile: FILE, isStreaming: true })
    host.keep("s1", { type: "agent_start" }, confirmRequest("q1", "Run it?"))
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    await store.openSession(stored(FILE))
    runFrames()
    expect(store.needsYou.size).toBe(1)

    const closed = host.keep("s1", closedEvent(0))
    host.stop("s1")
    host.say(...closed)
    runFrames()
    expect(store.meta("s1").ended).toBe("closed")
    expect(store.needsYou.size).toBe(0)
    expect(store.turn("s1").kind).toBe("done")
    expect(store.links.size).toBe(0)
    expect(store.loaded.has("s1")).toBe(false)
  })
})
