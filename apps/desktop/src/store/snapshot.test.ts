import { describe, expect, it } from "vitest"
import type { BridgeError } from "@/bridge/types"
import { keys } from "./store"
import {
  assistant, bashHistoryEvent, compactionHistoryEvent, gapItem, messageEnd, messageStart, messageUpdate, queueEvent,
  settledEvent, stateEvent, stderrEvent, textContent, toolCall, toolEnd, toolResult, toolStart, toolUpdate,
} from "./wireFixtures"
import { assistantMessage, connectedTo, TestHost, userMessage } from "./testHost"

const SESSION = "s1"
const FIRST = ["user: first", "assistant: one"]
const BOTH = [...FIRST, "user: second", "assistant: two"]

function secondTurn(): Record<string, unknown>[] {
  return [
    messageStart(userMessage("second", 200)),
    messageEnd(userMessage("second", 200)),
    messageStart(assistant([], "pending", 210)),
    messageUpdate("text_start", 0),
    messageUpdate("text_delta", 0, { delta: "two" }),
    messageEnd(assistantMessage("two", 210)),
  ]
}

async function opened() {
  const host = new TestHost()
  host.run(SESSION)
  host.remember(SESSION, userMessage("first", 100), assistantMessage("one", 110))
  const view = connectedTo(host)
  await view.store.connect()
  await view.store.openSession({ kind: "running", session: SESSION })
  expect(view.transcript(SESSION)).toEqual(FIRST)
  return view
}

describe("events around a snapshot", () => {
  it("applies conversation state changes without clearing omitted settings or queued prompts", async () => {
    const { host, store, runFrames } = await opened()
    const model = { id: "mock-2", provider: "mock", reasoning: true }
    host.say(...host.keep(SESSION,
      queueEvent(["next"], []),
      stateEvent({ model, thinkingLevel: "high" }),
      stateEvent({ steeringMode: "all" }),
      stateEvent({ followUpMode: "one-at-a-time" }),
    ))
    runFrames()
    expect(store.meta(SESSION)).toMatchObject({ model, thinkingLevel: "high", steeringMode: "all", followUpMode: "one-at-a-time" })
    expect(store.promptQueue(SESSION)).toEqual({ steering: ["next"], followUp: [] })

    host.say(...host.keep(SESSION, stateEvent({ model: null }), queueEvent([], ["later"])))
    runFrames()
    expect(store.meta(SESSION)).toMatchObject({ model: null, thinkingLevel: "high", steeringMode: "all" })
    expect(store.promptQueue(SESSION)).toEqual({ steering: [], followUp: ["later"] })
  })

  it.each([
    ["compaction_end", compactionHistoryEvent],
    ["agent_settled", (messages: unknown[]) => settledEvent(false, messages)],
    ["session_state_changed", bashHistoryEvent],
  ] as const)("replaces the current transcript on %s with messages", async (_type, replacement) => {
    const { host, store, runFrames, transcript } = await opened()
    const oldKey = { conversationId: "earlier", generation: 1 }
    host.say(host.late(SESSION, oldKey, replacement([userMessage("wrong conversation", 1)])))
    runFrames()
    expect(transcript(SESSION)).toEqual(FIRST)

    host.say(...host.keep(SESSION, replacement([userMessage("replacement", 2)]), messageEnd(assistantMessage("later", 3))))
    runFrames()
    expect(transcript(SESSION)).toEqual(["user: replacement", "assistant: later"])
    expect(store.loaded.has(SESSION)).toBe(true)
    expect(host.count("get_messages")).toBe(1)
  })

  it("consumes sequenced stderr in the open and background sessions without refreshing either", async () => {
    const { host, store, runFrames, transcript } = await opened()
    host.run("background")
    await store.refreshLists()
    const listCalls = host.count("list")
    host.say(...host.keep(SESSION, stderrEvent("diagnostic"), messageEnd(assistantMessage("next", 3))))
    host.say(...host.keep("background", stderrEvent("diagnostic"), { type: "agent_start" }))
    runFrames()

    expect.soft(store.loaded.has(SESSION)).toBe(true)
    expect.soft(transcript(SESSION)).toEqual([...FIRST, "assistant: next"])
    expect.soft(store.turn("background").kind).toBe("working")
    await Promise.resolve()
    expect(host.count("get_messages")).toBe(1)
    expect(host.count("list")).toBe(listCalls)
  })

  it("recovers a missing sequence even when the next event is stderr", async () => {
    const { host, store, runFrames, changed, transcript } = await opened()
    host.keep(SESSION, messageEnd(assistantMessage("missed", 3)))
    const landed = changed(keys.routes, () => store.loaded.has(SESSION))
    host.say(...host.keep(SESSION, stderrEvent("diagnostic")))
    runFrames()

    expect(store.loaded.has(SESSION)).toBe(false)
    await landed
    expect(transcript(SESSION)).toEqual([...FIRST, "assistant: missed"])
    expect(host.count("get_messages")).toBe(2)
  })

  it("restores running tool output from activeTurn before live updates", async () => {
    const host = new TestHost()
    host.run(SESSION, { isStreaming: true })
    const calls = ["done", "running", "pending"].map((id) => toolCall(id, "bash"))
    const message = assistant(calls, "toolUse", 2)
    host.remember(SESSION, userMessage("run", 1))
    host.keep(SESSION, { type: "agent_start" }, messageEnd(message),
      toolStart("done", "bash"),
      toolUpdate("done", "bash", { content: textContent("obsolete") }),
      toolEnd("done", "bash", { content: textContent("final") }),
      messageEnd(toolResult("done", "bash", textContent("final"), 3)),
      toolStart("running", "bash"),
      toolUpdate("running", "bash", { content: textContent("progress") }))
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    await store.openSession({ kind: "running", session: SESSION })
    runFrames()
    const tools = () => store.transcriptIds(SESSION).map((id) => store.message(SESSION, id)).filter((item) => item?.kind === "tool")
    expect(tools()).toMatchObject([
      { toolCallId: "done", status: "done", output: "final" },
      { toolCallId: "running", status: "running", output: "progress" },
      { toolCallId: "pending", status: "pending", output: "" },
    ])
    host.say(...host.keep(SESSION, toolUpdate("running", "bash", { content: textContent("new progress") })))
    runFrames()
    expect(tools()[1]).toMatchObject({ status: "running", output: "new progress" })
  })

  it("restores an assistant reply whose message end has not been emitted", async () => {
    const host = new TestHost()
    host.run(SESSION, { isStreaming: true })
    host.remember(SESSION, userMessage("question", 1))
    host.keep(SESSION, { type: "agent_start" }, ...secondTurn().slice(2, -1))
    const { store, runFrames, transcript } = connectedTo(host)
    await store.connect()
    await store.openSession({ kind: "running", session: SESSION })
    runFrames()
    expect(transcript(SESSION)).toEqual(["user: question", "assistant: two"])
    host.say(...host.keep(SESSION, messageEnd(assistantMessage("finished", 210))))
    runFrames()
    expect(transcript(SESSION)).toEqual(["user: question", "assistant: finished"])
  })

  it.each(["open", "reconnect", "host.gap"] as const)("continues snapshot text and tool arguments after %s", async (path) => {
    const host = new TestHost()
    host.run(SESSION)
    const { store, runFrames, changed, transcript } = connectedTo(host)
    if (path !== "open") {
      await store.connect()
      store.selectSession(await store.openSession({ kind: "running", session: SESSION }))
    }
    const base = host.keep(SESSION, { type: "agent_start" },
      messageStart(assistant([], "pending", 2)),
      messageUpdate("text_start", 0),
      messageUpdate("text_delta", 0, { delta: "first" }),
      messageUpdate("toolcall_start", 1, { id: "bash-1", toolName: "bash" }),
      messageUpdate("toolcall_delta", 1, { delta: '{"command":"echo' }),
    )
    if (path === "open") await store.connect()
    const release = host.holdBack("get_messages")
    const requested = host.next(`get_messages ${SESSION}`)
    const landed = changed(keys.routes, () => store.loaded.has(SESSION))
    const opening = path === "open" ? store.openSession({ kind: "running", session: SESSION }) : undefined
    if (path === "reconnect") {
      host.say({ kind: "connection", state: "reconnecting", attempt: 1 }, { kind: "replayPending", session: SESSION },
        ...base, { kind: "connection", state: "connected" })
    } else if (path === "host.gap") {
      const firstRetained = base.at(-1)!
      host.say(gapItem({ type: "host.gap", session: SESSION, firstSeq: firstRetained.seq }), firstRetained)
    }
    runFrames()
    expect(store.loaded.has(SESSION)).toBe(false)
    await requested

    host.say(...host.keep(SESSION, messageUpdate("text_delta", 0, { delta: " second" })))
    runFrames()
    release()
    await landed
    await opening
    const [textRow, toolRow] = store.transcriptIds(SESSION)
    expect.soft(transcript(SESSION)).toEqual(["assistant: first second", "tool"])
    expect.soft(store.message(SESSION, toolRow)).toMatchObject({ toolCallId: "bash-1", argsText: '{"command":"echo', status: "pending" })

    host.say(...host.keep(SESSION, messageUpdate("toolcall_delta", 1, { delta: ' ok"}' })))
    runFrames()
    expect(store.transcriptIds(SESSION)).toEqual([textRow, toolRow])
    expect(transcript(SESSION)).toEqual(["assistant: first second", "tool"])
    expect(store.message(SESSION, toolRow)).toMatchObject({ toolCallId: "bash-1", args: { command: "echo ok" } })
    expect(host.count("get_messages")).toBe(path === "open" ? 1 : 2)
  })

  it("marks unfinished snapshot calls running from activeTurn and live updates without a start event", async () => {
    const host = new TestHost()
    host.run(SESSION, { isStreaming: true })
    const update = (toolCallId: string, text: string) => toolUpdate(toolCallId, "bash", { content: textContent(text) })
    host.remember(SESSION, assistant([toolCall("replayed", "bash"), toolCall("live", "bash")], "toolUse", 2))
    host.keep(SESSION, update("replayed", "previous progress"))
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    await store.openSession({ kind: "running", session: SESSION })
    runFrames()
    const tools = () => store.transcriptIds(SESSION).map((id) => store.message(SESSION, id))
    expect.soft(tools()).toMatchObject([
      { toolCallId: "replayed", status: "running", output: "previous progress", result: null },
      { toolCallId: "live", status: "pending", output: "", result: null },
    ])

    host.say(...host.keep(SESSION, update("live", "current progress")))
    runFrames()
    expect(tools()[1]).toMatchObject({ toolCallId: "live", status: "running", output: "current progress", result: null })
  })

  it("keeps the events that arrive while the snapshot after a gap is on its way", async () => {
    const { host, runFrames, changed, transcript } = await opened()
    const release = host.holdBack("get_messages")
    const requested = host.next(`get_messages ${SESSION}`)
    host.say({ kind: "gap", session: SESSION, firstSeq: 0 })
    runFrames()
    await requested

    host.say(...host.keep(SESSION, ...secondTurn()))
    runFrames()
    expect(transcript(SESSION)).toEqual(FIRST)

    const landed = changed(keys.transcript(SESSION))
    release()
    await landed
    expect(transcript(SESSION)).toEqual(BOTH)
  })

  it("does not apply events already included in the snapshot", async () => {
    const { host, store, runFrames, changed, transcript } = await opened()
    const included = host.keep(SESSION, ...secondTurn())
    const release = host.holdBack("get_messages")
    const requested = host.next(`get_messages ${SESSION}`)
    host.say({ kind: "gap", session: SESSION, firstSeq: 0 })
    runFrames()
    await requested

    host.say(...included)
    runFrames()
    const landed = changed(keys.routes, () => store.loaded.has(SESSION))
    release()
    await landed
    expect(transcript(SESSION)).toEqual(BOTH)
  })

  it("ignores an event the host sends twice", async () => {
    const { host, runFrames, transcript } = await opened()
    const turn = host.keep(SESSION, ...secondTurn())
    host.say(...turn)
    host.say(...turn)
    runFrames()
    expect(transcript(SESSION)).toEqual(BOTH)
  })

  it("keeps a turn that started after an older state answer was taken", async () => {
    const { host, store, runFrames } = await opened()
    const release = host.holdBack("get_state")
    const requested = host.next(`get_state ${SESSION}`)
    const level = store.setThinkingLevel(SESSION, host.key(SESSION), "high")
    await requested

    host.say(...host.keep(SESSION, { type: "agent_start" }))
    runFrames()
    release()
    await level
    expect(store.turn(SESSION).kind).toBe("working")
  })

  it("ends a turn when a gap snapshot includes its missing settlement", async () => {
    const { host, store, runFrames, changed } = await opened()
    host.say(...host.keep(SESSION, { type: "agent_start" }))
    runFrames()
    expect(store.turn(SESSION).kind).toBe("working")

    const landed = changed(keys.transcript(SESSION))
    host.keep(SESSION, settledEvent())
    host.say({ kind: "gap", session: SESSION, firstSeq: 0 })
    runFrames()
    await landed
    expect(store.turn(SESSION).kind).toBe("done")
  })
})

describe("failures outside a user action", () => {
  const DOWN: BridgeError = { kind: "disconnected", message: "The connection to pixy serve is down and reconnecting." }
  const LATE: BridgeError = { kind: "timeout", message: "Pixy serve did not stop the sessions in time, so Pixy stayed open." }

  it("reports a background read that failed", async () => {
    const { host, store, runFrames } = await opened()
    const failed = new Promise<BridgeError>((resolve) => store.onFailure(resolve))
    host.failing.set("get_session_stats", DOWN)
    host.say(...host.keep(SESSION, settledEvent()))
    runFrames()
    expect(await failed).toEqual(DOWN)
  })

  it("reports a failure the bridge sends on the event channel", async () => {
    const { host, store, runFrames } = await opened()
    const failures: BridgeError[] = []
    store.onFailure((failure) => failures.push(failure))
    host.say({ kind: "failure", error: LATE })
    runFrames()
    expect(failures).toEqual([LATE])
  })
})
