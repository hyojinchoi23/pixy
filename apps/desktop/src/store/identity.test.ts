import { expect, it, vi } from "vitest"
import { keys } from "./store"
import { assistantMessage, confirmRequest, connectedTo, TestHost, userMessage } from "./testHost"
import { assistant, messageEnd, messageStart, messageUpdate, sessionReply } from "./wireFixtures"

it("subscribes at each list cursor and reads one snapshot only on open", async () => {
  const host = new TestHost()
  for (const session of ["a", "b", "c"]) {
    host.run(session)
    host.keep(session, messageEnd(userMessage(session, 1)))
  }
  const { store, runFrames, transcript } = connectedTo(host)
  await store.connect()
  expect(host.calls.filter((call) => call.startsWith("attach"))).toEqual(["attach a 1", "attach b 1", "attach c 1"])
  expect(host.count("get_messages")).toBe(0)
  expect(host.count("get_state")).toBe(0)
  expect(host.count("list_stored")).toBe(0)
  host.say(...host.keep("b", messageEnd(userMessage("background", 2))))
  runFrames()
  expect(transcript("b")).toEqual([])
  await store.openSession({ kind: "running", session: "b" })
  expect(host.count("get_messages")).toBe(1)
  expect(transcript("b")).toEqual(["user: b", "user: background"])
  expect(transcript("a")).toEqual([])
  expect(transcript("c")).toEqual([])

  store.selectSession("b")
  store.selectSession(await store.openSession({ kind: "running", session: "c" }))
  expect(transcript("b")).toEqual([])
  host.say(...host.keep("b", messageEnd(userMessage("former view", 3))))
  runFrames()
  expect(transcript("b")).toEqual([])
  expect(host.count("get_messages")).toBe(2)
})

const SESSION = "s1"
const RUNNING = { kind: "running", session: SESSION } as const

async function openA() {
  const host = new TestHost()
  host.run(SESSION, { conversationId: "a", sessionFile: "/a.jsonl" })
  host.remember(SESSION, userMessage("A history", 1))
  const view = connectedTo(host)
  await view.store.connect()
  view.store.selectSession(await view.store.openSession(RUNNING))
  return view
}

it("drops an old-conversation event delivered after the new snapshot", async () => {
  const { host, store, runFrames, changed, transcript } = await openA()
  const a = host.key(SESSION)
  const ready = changed(keys.routes, () => store.loaded.has(SESSION))
  host.say(host.switchTo(SESSION, "b", "/b.jsonl"))
  runFrames()
  await ready

  host.say(host.late(SESSION, a, messageEnd(assistantMessage("Late A", 2))))
  host.say(...host.keep(SESSION, messageEnd(userMessage("B live", 3))))
  runFrames()
  expect(transcript(SESSION)).toEqual(["user: B live"])
  expect(store.meta(SESSION).key).toEqual({ conversationId: "b", generation: 2 })
  expect(host.count("get_messages")).toBe(2)
})

it("rejects the delayed B snapshot and first A generation after A to B to A", async () => {
  const { host, store, runFrames, changed, transcript } = await openA()
  const firstA = host.key(SESSION)
  const release = host.holdBack("get_messages")
  const requested = host.next("get_messages")
  host.say(host.switchTo(SESSION, "b", "/b.jsonl", userMessage("B history", 2)))
  runFrames()
  await requested

  const publications: string[][] = []
  store.subscribe(keys.routes, () => {
    if (store.loaded.has(SESSION)) publications.push(transcript(SESSION))
  })
  const ready = changed(keys.routes, () => store.loaded.has(SESSION))
  host.say(host.switchTo(SESSION, "a", "/a.jsonl", userMessage("A returned", 3)))
  runFrames()
  expect(store.meta(SESSION).loaded).toBe(false)
  release()
  await ready

  host.say(host.late(SESSION, firstA, messageEnd(assistantMessage("First A", 4))))
  runFrames()
  expect(publications).toEqual([["user: A returned"]])
  expect(transcript(SESSION)).toEqual(["user: A returned"])
  expect(store.meta(SESSION).key).toEqual({ conversationId: "a", generation: 3 })
})

it("recovers the new generation's partial reply and pending question after a disconnected switch", async () => {
  const { host, store, runFrames, changed, transcript } = await openA()
  const a = host.key(SESSION)
  host.say({ kind: "connection", state: "reconnecting", attempt: 1 })
  runFrames()
  expect(store.canCommand(SESSION, a)).toBe(false)

  const switched = host.switchTo(SESSION, "b", "/b.jsonl", userMessage("B history", 2))
  const replay = host.keep(SESSION,
    { type: "agent_start" },
    messageStart(assistant([], "pending", 3)),
    messageUpdate("text_start", 0),
    messageUpdate("text_delta", 0, { delta: "B partial" }),
    confirmRequest("open", "B question"),
  )
  const ready = changed(keys.routes, () => store.loaded.has(SESSION))
  host.say({ kind: "replayPending", session: SESSION }, { kind: "connection", state: "connected" })
  runFrames()
  await ready
  host.say(switched, ...replay)
  host.say(host.late(SESSION, a, messageEnd(assistantMessage("Late A", 4))))
  host.say(...host.keep(SESSION, messageUpdate("text_delta", 0, { delta: " reply" })))
  runFrames()

  expect(transcript(SESSION)).toEqual(["user: B history", "assistant: B partial reply"])
  expect(store.turn(SESSION).kind).toBe("working")
  expect(store.requests(SESSION)).toMatchObject([{ id: "open", title: "B question", key: host.key(SESSION) }])
  expect(store.needsYou.get(SESSION)).toBe(1)
})

it("locks and refreshes on stale acceptance without retrying the prompt", async () => {
  const { host, store, changed, transcript } = await openA()
  const a = host.key(SESSION)
  const accepting = host.next("prompt")
  const accept = host.holdBack("accept:prompt")
  const submitted = store.sendPrompt(SESSION, a, "A only", "prompt")
  const rejected = expect(submitted).rejects.toMatchObject({ code: "stale_conversation", data: { current: { conversationId: "b" } } })
  await accepting
  host.switchTo(SESSION, "b", "/b.jsonl", userMessage("B history", 2))

  const reading = host.next("get_messages")
  const release = host.holdBack("get_messages")
  accept()
  await rejected
  await reading
  expect(store.meta(SESSION).loaded).toBe(false)
  const ready = changed(keys.routes, () => store.loaded.has(SESSION))
  release()
  await ready

  expect(host.commands.filter(({ kind }) => kind === "prompt")).toEqual([{
    kind: "prompt", session: SESSION, fields: { expected: a, message: "A only", streamingBehavior: "followUp" },
  }])
  expect(transcript(SESSION)).toEqual(["user: B history"])
  expect(store.sent(SESSION)).toBe(0)
})

it("acknowledges late successes without applying local effects to a superseded generation", async () => {
  const { host, store, runFrames, changed } = await openA()
  const a = host.key(SESSION)
  const releasePrompt = host.holdBack("prompt")
  const releaseModel = host.holdBack("get_state")
  const reading = host.next("get_state")
  const prompting = expect(store.sendPrompt(SESSION, a, "A only", "prompt")).resolves.toBe("started")
  const modeling = expect(store.setThinkingLevel(SESSION, a, "high")).resolves.toBeUndefined()
  await reading
  const ready = changed(keys.routes, () => store.loaded.has(SESSION))
  const switched = host.switchTo(SESSION, "b", "/b.jsonl")
  await host.request(SESSION, "set_thinking_level", { expected: host.key(SESSION), level: "off" })
  host.say(switched, ...host.keep(SESSION, confirmRequest("b", "B question")))
  runFrames()
  await ready
  releasePrompt()
  releaseModel()
  await Promise.all([prompting, modeling])
  expect(store.sent(SESSION)).toBe(0)
  expect(store.meta(SESSION).thinkingLevel).toBe("off")
  expect(store.requests(SESSION).map(({ id }) => id)).toEqual(["b"])
})

it("does not start a model read after a same-key snapshot supersedes the settings command", async () => {
  const { host, store, runFrames, changed } = await openA()
  const expected = host.key(SESSION)
  const release = host.holdBack("set_model")
  const setting = store.setModel(SESSION, expected, "mock", "mock-2")
  const ready = changed(keys.routes, () => store.loaded.has(SESSION))
  host.say({ kind: "gap", session: SESSION, firstSeq: 1 })
  runFrames()
  await ready
  release()
  await expect(setting).resolves.toBeUndefined()
  expect(host.count("get_state")).toBe(0)
})

it("removes a question on another client's resolution and refuses a second answer", async () => {
  const { host, store, runFrames } = await openA()
  const expected = host.key(SESSION)
  const raised = host.keep(SESSION, confirmRequest("open", "B question"))
  host.say(...raised)
  runFrames()
  expect(store.requests(SESSION).map(({ id }) => id)).toEqual(["open"])

  await host.request(SESSION, "extension_ui_response", { expected, requestId: "open", answer: { confirmed: true } })
  await expect(store.answerUi(SESSION, expected, "open", { confirmed: false })).rejects.toMatchObject({ code: "already_resolved" })
  expect(store.requests(SESSION)).toHaveLength(1)
  runFrames()
  host.say(...raised)
  runFrames()
  expect(store.requests(SESSION)).toEqual([])
  expect(store.needsYou.has(SESSION)).toBe(false)
})

it("rejects a response with the wrong origin even while the rendered key remains current", async () => {
  const { host, store } = await openA()
  const expected = host.key(SESSION)
  vi.spyOn(host, "request").mockResolvedValueOnce(sessionReply({ conversationId: "other", generation: 1 }, { disposition: "started" }))
  await expect(store.sendPrompt(SESSION, expected, "A only", "prompt")).rejects.toMatchObject({ kind: "command" })
  expect(store.meta(SESSION).key).toEqual(expected)
  expect(store.sent(SESSION)).toBe(0)
})

it("keeps the newer model settings when a previous settings read returns late", async () => {
  const { host, store } = await openA()
  const expected = host.key(SESSION)
  const reading = host.next("get_state")
  const release = host.holdBack("get_state")
  const older = store.setThinkingLevel(SESSION, expected, "high")
  await reading
  const original = host.request.bind(host)
  vi.spyOn(host, "request").mockImplementation((session, kind, fields) => {
    if (kind !== "get_state") return original(session, kind, fields)
    return Promise.resolve(sessionReply(expected, { thinkingLevel: "off" }))
  })
  await store.setThinkingLevel(SESSION, expected, "off")
  release()
  await older
  expect(store.meta(SESSION).thinkingLevel).toBe("off")
})
