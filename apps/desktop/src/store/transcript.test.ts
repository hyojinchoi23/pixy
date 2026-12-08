import { describe, expect, it } from "vitest"
import { Transcript } from "./transcript"
import {
  assistant as assistantFixture, messageEnd as end, messageStart as start, messageUpdate, textContent,
  toolCall, toolEnd, toolResult, toolStart, toolUpdate, userMessage,
} from "./wireFixtures"

const call = (id: string, command = "echo ok") => toolCall(id, "bash", { command })
const update = (type: string, fields: Record<string, unknown> = {}, index = 0) => messageUpdate(type, index, fields)
const assistant = (content: unknown[], stopReason = "toolUse") => assistantFixture(content, stopReason)
const result = (output: string) => ({ content: textContent(output) })

function setup() {
  const transcript = new Transcript({ list() {}, item() {} })
  let seq = 0
  const send = (...events: Record<string, unknown>[]) => events.forEach((event) => transcript.apply(++seq, event))
  const items = () => transcript.ids.map((id) => transcript.get(id))
  return { transcript, send, items }
}

describe("transcript events", () => {
  it("publishes row ids once for a long history and once for a batch of appended rows", () => {
    let changes = 0
    const transcript = new Transcript({ list: () => { changes++ }, item() {} })
    const messages = Array.from({ length: 512 }, (_, index) => [
      userMessage(`Question ${index}`, index), assistant([textContent(`Reply ${index}`)[0]], "stop"),
    ]).flat()
    transcript.reset(messages)
    const saved = transcript.ids
    expect.soft(changes).toBe(1)
    expect(saved).toHaveLength(messages.length)
    for (const [index, message] of messages.entries()) transcript.apply(index + 1, end(message))
    const appended = transcript.ids
    expect.soft(changes).toBe(2)
    expect(appended).toHaveLength(2 * messages.length)
    expect(appended.slice(0, saved.length)).toEqual(saved)
    expect(saved).toHaveLength(messages.length)
  })

  it("keeps results of equal call ids in separate assistant messages, live and in a snapshot", () => {
    const { transcript, send, items } = setup()
    const snapshot = []
    for (const line of ["first", "second"]) {
      const message = assistant([call("same", line)])
      const reply = toolResult("same", "bash", textContent(line), 1)
      send(start(assistant([])), end(message), toolStart("same", "bash", { command: line }), end(reply))
      snapshot.push(message, reply)
    }
    const expected = ["first", "second"].map((line) => ({ kind: "tool", toolCallId: "same", output: line, args: { command: line } }))
    expect(items()).toMatchObject(expected)
    expect(new Set(transcript.ids).size).toBe(2)
    transcript.reset(snapshot)
    expect(items()).toMatchObject(expected)
  })

  it("uses the same row when a provider fills an initially empty call id", () => {
    const { send, items } = setup()
    send(start(assistant([])), update("toolcall_start", { id: "", toolName: "bash" }))
    const id = items()[0]?.id
    send(update("toolcall_end", { toolCall: call("late") }), end(assistant([call("late")])),
      toolStart("late", "bash"), toolEnd("late", "bash", result("ok")))
    expect(items()).toMatchObject([{ id, toolCallId: "late", status: "done", output: "ok" }])
  })

  it.each(["aborted", "error"])("marks calls that never started as not run on %s", (reason) => {
    const { send, items } = setup()
    send(start(assistant([])), update("toolcall_start", { id: "pending", toolName: "bash" }))
    expect(items()).toMatchObject([{ status: "pending" }])
    send(end(assistant([call("pending")], reason)))
    expect(items()).toMatchObject([{ status: "notRun" }])
  })

  it("marks a pending call running at execution start", () => {
    const { send, items } = setup()
    send(start(assistant([])), end(assistant([call("ready")])))
    expect(items()).toMatchObject([{ status: "pending" }])
    send(toolStart("ready", "bash"))
    expect(items()).toMatchObject([{ status: "running" }])
  })

  it("renders final user text and assistant blocks in place of the streamed versions", () => {
    const { send, items } = setup()
    send(start(userMessage("original", 1)), end(userMessage("replacement", 1)), start(assistant([])),
      update("text_start"), update("text_delta", { delta: "old text" }),
      update("toolcall_start", { id: "removed", toolName: "bash" }, 1),
      end(assistant([{ type: "thinking", thinking: "replacement reasoning" }, { type: "text", text: "reply" }], "stop")))
    expect(items()).toMatchObject([
      { kind: "user", text: "replacement" },
      { kind: "assistant", streaming: false, parts: [{ type: "thinking", text: "replacement reasoning" }, { type: "text", text: "reply" }] },
    ])
  })

  it("uses final tool output and diff and preserves execution arguments", () => {
    const { send, items } = setup()
    send(start(assistant([])), end(assistant([call("edit")])), toolStart("edit", "bash", { path: "a" }),
      toolUpdate("edit", "bash", result("partial"), { path: "a" }),
      toolEnd("edit", "bash", { ...result("before extension"), details: { diff: "old" } }),
      end({ ...toolResult("edit", "bash", textContent(""), 3), details: { diff: "final" } }))
    expect(items()).toMatchObject([{ args: { path: "a" }, status: "done", output: "", diff: { diff: "final" } }])
  })

  it("keeps new messages with the same timestamp as a snapshot message", () => {
    const { transcript, send, items } = setup()
    transcript.reset([userMessage("saved user", 1)])
    const [savedId] = transcript.ids
    send(start(userMessage("next user", 1)), end(userMessage("confirmed user", 1)))
    expect(transcript.ids[0]).toBe(savedId)
    expect(items()).toMatchObject([
      { kind: "user", text: "saved user" },
      { kind: "user", text: "confirmed user" },
    ])
  })

  it("clears omitted fields when a confirmed result follows a provisional tool result", () => {
    const { transcript, send, items } = setup()
    const identity = toolResult("edit", "bash", [], 3)
    transcript.reset([assistant([call("edit")])])
    send(toolEnd("edit", "bash", { ...result("old output"), details: { diff: "old diff" } }, true))
    const ids = transcript.ids

    send(end({ ...identity, ...result("confirmed output") }))

    expect(transcript.ids).toEqual(ids)
    expect(items()).toMatchObject([{ status: "done", output: "confirmed output", result: { text: "confirmed output", details: undefined }, diff: null }])

    send(end(identity))
    expect(items()).toMatchObject([{ status: "done", output: "", result: { text: "", details: undefined }, diff: null }])
  })

  it("keeps active tool execution results with their call ids when confirmed blocks reorder", () => {
    const { transcript, send, items } = setup()
    const message = { ...assistant([call("a", "first"), call("b", "second")]), timestamp: 2 }
    const a = toolResult("a", "bash", textContent("output a"), 3)
    const b = toolResult("b", "bash", textContent("output b"), 4, true)
    transcript.restoreActive(0, message, [])
    send(toolEnd("a", "bash", a), toolEnd("b", "bash", b, true))

    send(end({ ...message, content: [call("b", "new second"), call("a", "new first")] }))
    expect.soft(items()).toMatchObject([
      { toolCallId: "b", args: { command: "new second" }, output: "output b", status: "error" },
      { toolCallId: "a", args: { command: "new first" }, output: "output a", status: "done" },
    ])

    send(end({ ...a, ...result("confirmed a") }))
    expect(items()).toMatchObject([{ toolCallId: "b", output: "output b" }, { toolCallId: "a", output: "confirmed a" }])
  })
})
