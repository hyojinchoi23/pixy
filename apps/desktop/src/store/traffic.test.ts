import { expect, it, vi } from "vitest"
import { keys } from "./store"
import { BYTE_BUDGET, EVENT_BUDGET, PendingItems } from "./pendingItems"
import { connectedTo, TestHost } from "./testHost"
import { confirmRequest, measuredItems, messageEnd, messageStart, storedSession, textContent, toolEnd, toolResult, userMessage } from "./wireFixtures"

it("seeds background turn and question status from the listed cursor", async () => {
  const host = new TestHost()
  host.run("busy")
  host.keep("busy", { type: "agent_start" }, confirmRequest("question", "Continue?"))
  const { store } = connectedTo(host)

  await store.connect()

  expect(store.turn("busy")).toEqual({ kind: "working", startedAt: null })
  expect(store.needsYou.get("busy")).toBe(1)
  expect(store.requests("busy")).toEqual([])
  expect(host.count("get_messages")).toBe(0)
})

it("counts a background ask whose questions the bridge left out", async () => {
  const host = new TestHost()
  host.run("background")
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  const counted = changed(keys.needsYou, () => store.needsYou.get("background") === 1)
  host.say(...host.keep("background", { type: "extension_ui_request", id: "ask-1", method: "ask" }))
  runFrames()
  await counted
  expect(store.requests("background")).toEqual([])
})

it("recovers an open transcript when a frame receives too many events", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript, changed } = connectedTo(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))

  for (let index = 0; index < 1024; index++) {
    host.say(...host.keep("open", messageEnd(userMessage("old", index))))
  }
  host.remember("open", userMessage("latest", 1025))
  const recovered = changed(keys.routes, () => store.meta("open").loaded)
  runFrames()

  expect(store.meta("open").loaded).toBe(false)
  await recovered
  expect(transcript("open").at(-1)).toBe("user: latest")
})

it("applies a turn with three capped tool results and safe advances without refreshing the transcript", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const id = "open"
  const content = textContent("\x01".repeat(50 * 1024))
  const asAdvance = (seq: number) => ({ kind: "advance" as const, session: id, firstSeq: seq, seq, viewSafe: true })
  const start = host.keep(id, { type: "agent_start" })
  const [turnStart] = host.keep(id, { type: "turn_start" })
  const results = ["one", "two", "three"].flatMap((call) => {
    const result = toolResult(call, "read", content, 1)
    const [execution, start, end] = host.keep(id, toolEnd(call, "read", { content }), messageStart(result), messageEnd(result))
    return [execution, asAdvance(start.seq), end]
  })
  const [end] = host.keep(id, { type: "turn_end" })
  host.say(...start, asAdvance(turnStart.seq), ...results, asAdvance(end.seq), ...host.keep(id, { type: "agent_settled" }))
  runFrames()

  expect(store.meta(id).loaded).toBe(true)
  expect(host.count("get_messages")).toBe(1)
  expect(store.transcriptIds(id).map((row) => store.message(id, row))).toMatchObject(
    ["one", "two", "three"].map((toolCallId) => ({ kind: "tool", toolCallId, status: "done", output: content[0].text })),
  )
  store.stop()
})

it.each([false, true])("receives both oversized image result events without rereading (opening: %s)", async (opening) => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  const release = opening ? host.holdBack("get_messages") : () => {}
  const requested = host.next("get_messages open")
  const opened = store.openSession({ kind: "running", session: "open" })
  await requested
  if (!opening) store.selectSession(await opened)
  const content = [{ type: "image", mimeType: "image/png", data: "A".repeat(4_718_592) }]
  const result = toolResult("image", "read", content, 1)
  const [execution, start, end] = host.keep("open", toolEnd("image", "read", { content }), messageStart(result), messageEnd(result))
  host.say(execution)
  host.say({ kind: "advance", session: "open", firstSeq: start.seq, seq: start.seq, viewSafe: true })
  host.say(end)
  runFrames()
  release()
  if (opening) store.selectSession(await opened)
  expect(store.meta("open").loaded).toBe(true)
  expect(host.count("get_messages open")).toBe(1)
  expect(store.transcriptIds("open").map((id) => store.message("open", id))).toMatchObject([
    { kind: "tool", toolCallId: "image", status: "done" },
  ])
  store.stop()
})

it("ignores the old busy advance after opening and applies the following view-safe range without rereading", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  const [covered] = host.keep("open", messageEnd(userMessage("before opening", 1)))
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const [folded, message] = host.keep("open", { type: "turn_start" }, messageEnd(userMessage("after opening", 2)))
  host.say(
    { kind: "advance", session: "open", firstSeq: covered.seq, seq: covered.seq },
    { kind: "advance", session: "open", firstSeq: folded.seq, seq: folded.seq, viewSafe: true },
    message,
  )
  runFrames()
  expect(store.meta("open").loaded).toBe(true)
  expect(host.count("get_messages open")).toBe(1)
  expect(transcript("open")).toEqual(["user: before opening", "user: after opening"])
  store.stop()
})

it("defers open recovery until visible while refreshing background status", async () => {
  const host = new TestHost()
  host.run("open")
  host.run("background")
  const { store, runFrames, changed, transcript } = connectedTo(host)
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
  try {
    await store.connect()
    store.selectSession(await store.openSession({ kind: "running", session: "open" }))
    hidden.mockReturnValue(true)
    document.dispatchEvent(new Event("visibilitychange"))
    expect(host.calls.filter((call) => call.startsWith("open "))).toEqual(["open ", "open open"])
    const [missed] = host.keep("open", messageEnd(userMessage("latest", 1)))
    const background = host.keep("background", { type: "agent_start" }, confirmRequest("q1", "Continue?"))
    const listed = changed(keys.needsYou, () => store.needsYou.get("background") === 1)
    host.say(
      { kind: "resync", session: "open", seq: missed.seq },
      { kind: "resync", session: "background", seq: background.at(-1)!.seq },
    )
    runFrames()
    await listed
    expect(store.meta("open").loaded).toBe(false)
    expect(store.turn("background").kind).toBe("working")
    expect(host.count("get_messages")).toBe(1)
    expect(host.calls.filter((call) => call.startsWith("open "))).toEqual(["open ", "open open", "open "])

    const loaded = changed(keys.meta("open"), () => store.meta("open").loaded)
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event("visibilitychange"))
    await loaded
    expect(host.calls.filter((call) => call.startsWith("open "))).toEqual(["open ", "open open", "open ", "open open"])
    expect(host.count("get_messages")).toBe(2)
    expect(transcript("open")).toEqual(["user: latest"])
  } finally {
    store.stop()
    hidden.mockRestore()
  }
})

it("rejoins the open set before rereading when the window becomes visible during connect", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, changed } = connectedTo(host)
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
  try {
    await store.connect()
    store.selectSession(await store.openSession({ kind: "running", session: "open" }))
    hidden.mockReturnValue(true)
    const excluded = host.next("open ")
    host.say({ kind: "resync", session: "open", seq: 1 })
    host.keep("open", messageEnd(userMessage("latest", 1)))
    runFrames()
    await excluded

    const start = host.calls.length
    const release = host.holdBack("open")
    const publishing = host.next("open ")
    const connecting = store.connect()
    await publishing
    const loaded = changed(keys.meta("open"), () => store.meta("open").loaded)
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event("visibilitychange"))
    release()
    await Promise.all([connecting, loaded])
    expect(host.calls.slice(start).filter((call) => call.startsWith("open ") || call.startsWith("get_messages ")))
      .toEqual(["open ", "open open", "get_messages open"])
    expect(host.count("get_messages open")).toBe(2)
  } finally {
    store.stop()
    hidden.mockRestore()
  }
})

it("retries failed visibility registration before reading the snapshot and receiving full events", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript } = connectedTo(host)
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
  const setOpenSessions = host.setOpenSessions.bind(host)
  let accepted: string[] = []
  vi.spyOn(host, "setOpenSessions").mockImplementation(async (ids) => {
    await setOpenSessions(ids)
    accepted = ids
  })
  try {
    await store.connect()
    store.selectSession(await store.openSession({ kind: "running", session: "open" }))
    expect(accepted).toEqual(["open"])
    hidden.mockReturnValue(true)
    document.dispatchEvent(new Event("visibilitychange"))
    const [missed] = host.keep("open", messageEnd(userMessage("latest", 1)))
    host.say({ kind: "resync", session: "open", seq: missed.seq })
    runFrames()
    await vi.advanceTimersByTimeAsync(0)
    expect(accepted).toEqual([])
    expect(store.meta("open").loaded).toBe(false)

    host.failing.set("open", { kind: "io", message: "registration unavailable" })
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event("visibilitychange"))
    await vi.advanceTimersByTimeAsync(0)
    expect(host.count("get_messages open")).toBe(1)
    expect(accepted).toEqual([])

    const start = host.calls.length
    host.failing.delete("open")
    const releaseRegistration = host.holdBack("open")
    store.retrySnapshot("open")
    await vi.advanceTimersByTimeAsync(0)
    expect(host.count("get_messages open")).toBe(1)
    expect(accepted).toEqual([])
    releaseRegistration()
    await vi.advanceTimersByTimeAsync(0)
    expect(store.meta("open").loaded).toBe(true)
    expect(host.calls.slice(start, start + 2)).toEqual(["open open", "get_messages open"])
    expect(accepted).toEqual(["open"])
    expect(transcript("open")).toEqual(["user: latest"])

    const [question] = host.keep("open", confirmRequest("q1", "Continue with full detail?"))
    if (accepted.includes("open")) host.say(question)
    runFrames()
    expect(store.requests("open")).toMatchObject([{ id: "q1", title: "Continue with full detail?" }])
  } finally {
    store.stop()
    hidden.mockRestore()
    vi.restoreAllMocks()
    vi.useRealTimers()
  }
})

it("recovers background status when leaving a view still waiting on its snapshot", async () => {
  const host = new TestHost()
  host.run("a")
  host.run("b")
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "b" }))
  const releaseSnapshot = host.holdBack("get_messages")
  const requested = host.next("get_messages a")
  const opening = store.openSession({ kind: "running", session: "a" }).catch((error: unknown) => error)
  await requested
  host.say(...host.keep("a", confirmRequest("question", "Continue?"), { type: "agent_start" }))
  runFrames()
  expect(store.needsYou.has("a")).toBe(false)

  store.selectSession(await store.openSession({ kind: "running", session: "b" }))
  await vi.waitFor(() => {
    expect(store.turn("a")).toEqual({ kind: "working", startedAt: null })
    expect(store.needsYou.get("a")).toBe(1)
  })
  expect(host.count("list")).toBe(2)
  expect(store.requests("a")).toEqual([])
  releaseSnapshot()
  expect(await opening).toMatchObject({ kind: "command" })
})

it.each([false, true])("recovers an overflowed background settlement when the key still matches (switched: %s)", async (switched) => {
  const host = new TestHost()
  host.run("background")
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  for (let index = 0; index < EVENT_BUDGET; index++) {
    host.say(...host.keep("background", { type: "turn_start" }))
  }
  host.say(...host.keep("background", { type: "agent_start" }, { type: "agent_settled" }))
  if (switched) host.say(host.switchTo("background", "different", null))
  const listed = changed(keys.sessions)
  runFrames()
  expect(store.unreadDone.has("background")).toBe(false)
  await listed

  expect(store.unreadDone.has("background")).toBe(!switched)
  expect(host.count("list")).toBe(2)
  expect(host.count("get_messages")).toBe(0)
})

it("advances a background cursor without a list refresh and waits for full forwarding before taking a snapshot", async () => {
  const host = new TestHost()
  host.run("one")
  host.run("two")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  const baseline = host.count("list")
  host.keep("one", messageEnd(userMessage("while away", 1)))
  host.say({ kind: "advance", session: "one", firstSeq: 1, seq: 1 },
    ...host.keep("one", { type: "agent_start" }))
  runFrames()
  await Promise.resolve()

  expect(store.turn("one").kind).toBe("working")
  expect(transcript("one")).toEqual([])
  expect(host.count("list")).toBe(baseline)
  expect(host.count("get_messages")).toBe(0)

  const release = host.holdBack("open")
  const promoted = host.next("open one")
  const opening = store.openSession({ kind: "running", session: "one" })
  await promoted
  expect(host.count("get_messages")).toBe(0)
  release()
  store.selectSession(await opening)
  expect(transcript("one")).toEqual(["user: while away"])

  await store.openSession({ kind: "running", session: "two" })
  const demoted = host.next("open two")
  store.selectSession("two")
  await demoted
  expect(host.calls.filter((call) => call.startsWith("open "))).toEqual(["open ", "open one", "open one two", "open two"])
})

it("refreshes the running list when an advance starts after a missing sequence", async () => {
  const host = new TestHost()
  host.run("background")
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  host.keep("background", confirmRequest("missing", "Continue?"), { type: "message_update" })
  const recovered = changed(keys.needsYou, () => store.needsYou.has("background"))
  host.say({ kind: "advance", session: "background", firstSeq: 2, seq: 2 })
  runFrames()
  await recovered

  expect(store.needsYou.get("background")).toBe(1)
  expect(host.count("list")).toBe(2)
  expect(host.count("get_messages")).toBe(0)
})

it("recovers background status after overflowing while the attachment is pending", async () => {
  const host = new TestHost()
  host.run("background")
  const attach = host.attachSession.bind(host)
  let release = () => {}
  const gate = new Promise<void>((resolve) => (release = resolve))
  vi.spyOn(host, "attachSession").mockImplementation(async (...args) => {
    const info = await attach(...args)
    await gate
    return info
  })
  const { store, runFrames, changed } = connectedTo(host)
  const attaching = host.next("attach background")
  const connected = store.connect()
  await attaching

  for (let index = 0; index < 600; index++) {
    host.say(...host.keep("background", { type: "turn_start" }))
    runFrames()
  }
  host.say(...host.keep("background", { type: "agent_start" }, confirmRequest("question", "Continue?")))
  runFrames()
  const ready = changed(keys.needsYou, () => store.needsYou.has("background"))
  release()
  await connected
  await ready

  expect(store.turn("background")).toEqual({ kind: "working", startedAt: null })
  expect(store.needsYou.get("background")).toBe(1)
  expect(host.count("list")).toBe(2)
  expect(host.count("get_messages")).toBe(0)
})

it("replaces a snapshot when more events arrive than the held budget can retain", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  const release = host.holdBack("get_messages")
  const requested = host.next("get_messages open")
  const opening = store.openSession({ kind: "running", session: "open" })
  await requested
  for (let index = 0; index < 600; index++) {
    host.say(...host.keep("open", messageEnd(userMessage(index === 599 ? "latest" : "prior", index))))
    runFrames()
  }
  release()
  await opening

  expect(host.count("get_messages open")).toBe(2)
  expect(transcript("open")).toHaveLength(600)
  expect(transcript("open").at(-1)).toBe("user: latest")
})

it("recovers when a few multibyte events exceed the frame queue's byte budget", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))

  const text = "한".repeat(Math.floor(BYTE_BUDGET / 6) + 1)
  host.say(...host.keep("open", messageEnd(userMessage(text, 1)), messageEnd(userMessage(text, 2))))
  runFrames()

  expect(store.meta("open").loaded).toBe(false)
  await vi.waitFor(() => expect(store.meta("open").loaded).toBe(true))
  expect(host.count("get_messages open")).toBe(2)
  expect(transcript("open")).toEqual([`user: ${text}`, `user: ${text}`])
})

it("recovers a pending attachment when separate frames exceed its byte budget", async () => {
  const host = new TestHost()
  host.run("background")
  const release = host.holdBack("attach")
  const { store, runFrames } = connectedTo(host)
  const requested = host.next("attach background")
  const connecting = store.connect()
  await requested

  for (let seq = 1; seq <= 2; seq++) {
    host.say(...host.keep("background", messageEnd(userMessage("한".repeat(Math.floor(BYTE_BUDGET / 6) + 1), seq))))
    runFrames()
  }
  release()
  await connecting

  await vi.waitFor(() => expect(host.calls.filter((call) => call === "list")).toHaveLength(2))
  expect(host.count("get_messages")).toBe(0)
})

it("retries a pending snapshot when separate frames exceed its byte budget", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  const release = host.holdBack("get_messages")
  const requested = host.next("get_messages open")
  const opening = store.openSession({ kind: "running", session: "open" })
  await requested

  const text = "한".repeat(Math.floor(BYTE_BUDGET / 6) + 1)
  for (let seq = 1; seq <= 2; seq++) {
    host.say(...host.keep("open", messageEnd(userMessage(text, seq))))
    runFrames()
  }
  release()
  await opening

  expect(host.count("get_messages open")).toBe(2)
  expect(transcript("open")).toEqual([`user: ${text}`, `user: ${text}`])
})

it("retries a snapshot behind the floor raised by an advance while opening", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  const release = host.holdBack("get_messages")
  const requested = host.next("get_messages open")
  const opening = store.openSession({ kind: "running", session: "open" })
  await requested

  host.keep("open", messageEnd(userMessage("covered by the retry", 1)))
  host.say({ kind: "advance", session: "open", firstSeq: 1, seq: 1 })
  runFrames()
  release()

  expect(await opening).toBe("open")
  expect(host.count("get_messages open")).toBe(2)
  expect(transcript("open")).toEqual(["user: covered by the retry"])
})

it("keeps a forced cursor reset when overflow also records a newer sequence", async () => {
  const host = new TestHost()
  host.run("open")
  const [prior] = host.keep("open", messageEnd(userMessage("previous", 1)))
  const { store, runFrames, changed } = connectedTo(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))

  for (let seq = 1; seq <= EVENT_BUDGET; seq++) {
    host.say({ kind: "advance", session: "other", firstSeq: seq, seq })
  }
  host.say({ kind: "resync", session: "open", seq: 0 }, prior)
  const recovered = changed(keys.meta("open"), () => store.meta("open").loaded)
  runFrames()
  expect(store.meta("open").loaded).toBe(false)
  await recovered
  expect(host.count("get_messages")).toBe(2)
  store.stop()
})

it("refreshes saved rows once when both connection transitions overflow a frame", async () => {
  const host = new TestHost()
  host.run("s")
  const { store, runFrames } = connectedTo(host)
  await store.connect()
  await store.refreshStoredList()
  for (let index = 0; index < EVENT_BUDGET; index++) {
    host.say(...host.keep("s", { type: "host.stderr" }))
  }
  const saved = storedSession("/missed", "/site", "saved during the outage")
  host.stored = [saved]
  host.say({ kind: "connection", state: "reconnecting", attempt: 1 }, { kind: "connection", state: "connected" })

  const published = new Promise<void>((resolve) => store.subscribe(keys.stored, resolve))
  runFrames()
  await Promise.resolve()
  expect(host.count("list_stored")).toBe(2)
  await published
  expect(store.storedGroups.flatMap((group) => group.sessions)).toEqual([saved])
  expect(host.count("list_stored")).toBe(2)
})

it.each([3000, 256 * 1024])("drops an oversized settlement key of %i characters from a frame recovery marker", (length) => {
  const pending = new PendingItems()
  for (let seq = 1; seq <= EVENT_BUDGET; seq++) {
    pending.push({ kind: "advance", session: "other", firstSeq: seq, seq }, 100)
  }
  pending.pushBatch(measuredItems([{
    kind: "event", session: "s1", seq: 3,
    key: { conversationId: "\\".repeat(length), generation: 1 },
    body: { type: "agent_settled", text: "x".repeat(256 * 1024) },
  }]))
  const marker = [...pending.values()].at(-1)?.[0]
  expect(JSON.stringify(marker).length).toBeLessThan(4096)
  expect(marker).toEqual({ kind: "resync", session: "s1", seq: 3 })
})
