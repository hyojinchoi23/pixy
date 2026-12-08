import { describe, expect, it, vi } from "vitest"
import { FixtureBridge } from "@/bridge/fixture"
import { assistant, eventItem, measuredItems, messageStart, messageUpdate, userMessage } from "./wireFixtures"
import { connectedTo, TestHost } from "./testHost"
import { keys, PixyStore } from "./store"

const CWD = "/tmp/pixy-ui-fixture/work"

function setup() {
  const bridge = new FixtureBridge({ itemDelayMs: 0 })
  const frames: (() => void)[] = []
  const store = new PixyStore({ bridge, schedule: (flush) => frames.push(flush) })
  const runFrames = () => {
    for (let flush = frames.shift(); flush !== undefined; flush = frames.shift()) flush()
  }
  return { bridge, store, frames, runFrames }
}

async function opened() {
  const host = new TestHost()
  host.run("s")
  const { store, runFrames, frames } = connectedTo(host)
  await store.connect()
  await store.openSession({ kind: "running", session: "s" })
  return { store, runFrames, frames }
}

function event(session: string, seq: number, body: Record<string, unknown>) {
  return eventItem({ ...body, session, seq, key: { conversationId: "s", generation: 1 } })
}

const textDelta = (delta: string) => messageUpdate("text_delta", 0, { delta })

describe("PixyStore", () => {
  it("reduces the demo turn into a transcript", async () => {
    const { bridge, store, runFrames } = setup()
    await store.connect()
    const session = await store.newSession(CWD)
    expect(store.transcriptIds(session)).toEqual([])
    await store.sendPrompt(session, store.meta(session).key!, "Run echo hi and tell me the result.", "prompt")
    await bridge.whenReplayed()
    runFrames()

    const items = store.transcriptIds(session).map((id) => store.message(session, id))
    expect(items.map((item) => item?.kind)).toEqual(["user", "tool", "assistant"])
    expect(items[0]).toMatchObject({ kind: "user", text: "Run echo hi and tell me the result." })
    expect(items[1]).toMatchObject({
      kind: "tool",
      name: "bash",
      args: { command: "echo pixy-tool-ok turn0=13535ffcd958" },
      status: "done",
      output: "pixy-tool-ok turn0=13535ffcd958\n",
    })
    expect(items[2]).toMatchObject({
      kind: "assistant",
      streaming: false,
      stopReason: "stop",
      parts: [{ type: "text", text: "The command printed its output. digest=3b802d019242" }],
    })
    expect(store.turn(session).kind).toBe("done")
  })

  it("applies several batches inside one frame with one notification", async () => {
    const { store, frames, runFrames } = await opened()
    const listener = vi.fn()
    store.subscribe(keys.transcript("s"), listener)

    store.receive(measuredItems([event("s", 1, messageStart(userMessage("hi", 1)))]))
    store.receive(measuredItems([event("s", 2, messageStart(assistant([])))]))
    store.receive(measuredItems([event("s", 3, messageUpdate("text_start", 0))]))
    store.receive(measuredItems([event("s", 4, textDelta("hello"))]))
    expect(frames).toHaveLength(1)
    runFrames()

    expect(listener).toHaveBeenCalledTimes(1)
    expect(store.transcriptIds("s")).toHaveLength(2)
  })

  it("notifies only the message a delta belongs to", async () => {
    const { store, runFrames } = await opened()
    store.receive(measuredItems([
      event("s", 1, messageStart(userMessage("hi", 1))),
      event("s", 2, messageStart(assistant([]))),
      event("s", 3, messageUpdate("text_start", 0)),
    ]))
    runFrames()
    const [userId, assistantId] = store.transcriptIds("s")
    const userListener = vi.fn()
    const assistantListener = vi.fn()
    const listListener = vi.fn()
    store.subscribe(keys.message("s", userId ?? ""), userListener)
    store.subscribe(keys.message("s", assistantId ?? ""), assistantListener)
    store.subscribe(keys.transcript("s"), listListener)

    store.receive(measuredItems([event("s", 4, textDelta("hel")), event("s", 5, textDelta("lo"))]))
    runFrames()

    expect(assistantListener).toHaveBeenCalledTimes(1)
    expect(userListener).not.toHaveBeenCalled()
    expect(listListener).not.toHaveBeenCalled()
    expect(store.message("s", assistantId ?? "")).toMatchObject({ parts: [{ type: "text", text: "hello" }] })
  })

  it("re-reads one conversation snapshot after a gap", async () => {
    const { bridge, store, runFrames } = setup()
    const session = bridge.demoSession
    await store.connect()
    await store.openSession({ kind: "running", session })
    const request = vi.spyOn(bridge, "request")
    const rebuilt = new Promise<void>((resolve) => store.subscribe(keys.transcript(session), resolve))

    store.receive(measuredItems([{ kind: "gap", session, firstSeq: 10 }]))
    runFrames()
    await rebuilt

    const kinds = request.mock.calls.filter(([target]) => target === session).map(([, kind]) => kind)
    expect(kinds.filter((kind) => kind !== "get_session_stats")).toEqual(["get_messages"])
    const items = store.transcriptIds(session).map((id) => store.message(session, id))
    expect(items.map((item) => item?.kind)).toEqual(["user", "tool", "assistant"])
    expect(store.meta(session).model).toMatchObject({ id: "mock-1", provider: "mock" })
  })
})
