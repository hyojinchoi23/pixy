import { describe, expect, it } from "vitest"
import {
  bridgeError, changedConversation, contentText, contextUsage, conversationKey, editDiff, isAlreadyResolved, liveUiRequest, modelInfo, originEvent,
  promptQueue, readResponse, readSnapshot, replacementMessages, resolvedRequest, sessionSettings, sessionStateChange, snapshotUiRequest, staleConversation,
} from "./wire"
import * as fixtures from "./wireFixtures"

const session = "s1"
const key = { conversationId: "test-conversation", generation: 1 }

describe("serve v2 wire fixtures", () => {
  it("decodes an active assistant and its partial tool arguments", () => {
    const user = fixtures.userMessage("Check status", 1)
    const assistant = fixtures.assistant([
      ...fixtures.textContent("first"),
      fixtures.partialToolCall("new-tool", "bash", '{"command":"echo'),
    ])
    const state = { isStreaming: true, thinkingLevel: "off" }
    const wire = fixtures.snapshotReply(key, 27, [user], state, { assistant, tools: [] })
    expect(readSnapshot(session, wire)).toMatchObject({
      key, seq: 27, messages: [user], state, assistant, tools: [], requests: [],
    })
  })

  it("decodes a running tool, the queue, and a timed pending request", () => {
    const { type: _, ...running } = fixtures.toolUpdate("tool-1", "gated_tool", { content: fixtures.textContent("running") })
    const state = { isStreaming: true, thinkingLevel: "off" }
    const queue = { steering: ["next"], followUp: [] }
    const pending = fixtures.pendingRequest(key, "q1", "input", { title: "Finish tool", timeout: 100 }, 200)
    const wire = fixtures.snapshotReply(key, 27, [], state, { assistant: null, tools: [running] }, queue, [pending])
    expect(readSnapshot(session, wire)).toMatchObject({
      key, seq: 27, state, assistant: null, tools: [running], queue,
      requests: [{ session, key, id: "q1", method: "input", title: "Finish tool", expiresAt: 200 }],
    })
    expect(readSnapshot(session, fixtures.snapshotReply(key, 0, [], { isStreaming: false }, null, fixtures.emptyQueue()))).toMatchObject({
      assistant: undefined, tools: [], requests: [],
    })
  })

  it.each([
    ["select", { title: "Pick", options: ["a", "b"] }],
    ["confirm", { title: "Confirm", message: "Answer to continue." }],
    ["input", { title: "Finish tool", placeholder: "Your answer" }],
    ["editor", { title: "Edit", prefill: "Before" }],
  ] as const)("normalizes live and pending %s requests to the same card", (method, payload) => {
    const body = method === "confirm" ? fixtures.confirmRequest("q1", payload.title) : fixtures.liveRequest("q1", method, payload)
    const live = liveUiRequest(session, key, body)
    expect(live).toMatchObject({ session, key, id: "q1", method, ...payload, expiresAt: null, requestedAt: null })
    expect(snapshotUiRequest(session, key, fixtures.pendingRequest(key, "q1", method, payload))).toEqual(live)
    expect(snapshotUiRequest(session, key, body)).toBeNull()
    const other = { ...key, generation: 2 }
    expect(snapshotUiRequest(session, key, fixtures.pendingRequest(other, "q1", method, payload))).toBeNull()
  })

  it("decodes the host request time from live events and snapshot entries", () => {
    const requestedAt = 1_700_000_000_000
    const expiresAt = requestedAt + 60_000
    const payload = { title: "Pick", options: ["a", "b"] }
    const body = fixtures.liveRequest("q1", "select", payload, requestedAt)
    const pending = fixtures.pendingRequest(key, "q1", "select", payload, expiresAt, requestedAt)
    const snapshot = fixtures.snapshotReply(key, 27, [], {}, null, fixtures.emptyQueue(), [pending])

    expect.soft(liveUiRequest(session, key, body)).toMatchObject({ requestedAt, expiresAt: null })
    expect(readSnapshot(session, snapshot).requests).toMatchObject([{ requestedAt, expiresAt }])
  })

  it("decodes an ask in live events and snapshot entries", () => {
    const questions = [
      { question: "Which?", options: [{ label: "A", description: "First", recommended: true }, { label: "B" }], multiple: true },
      { question: "Why?" },
    ]
    const payload = { questions }
    const live = { session, key, id: "q1", method: "ask", questions, requestedAt: 123, expiresAt: null }
    expect.soft(liveUiRequest(session, key, fixtures.liveRequest("q1", "ask", payload, 123))).toEqual(live)
    const pending = fixtures.pendingRequest(key, "q1", "ask", payload, 456, 123)
    expect(readSnapshot(session, fixtures.snapshotReply(key, 2, [], {}, null, fixtures.emptyQueue(), [pending])).requests)
      .toEqual([{ ...live, expiresAt: 456 }])
  })

  it.each([
    undefined,
    [],
    [null],
    [{ question: " " }],
    [{ question: "Valid?" }, { question: 42 }],
    [{ question: "Pick", multiple: "true" }],
    [{ question: "Pick", options: {} }],
    [{ question: "Pick", options: [{ label: "" }] }],
    [{ question: "Pick", options: [{ label: "A", description: 3 }] }],
    [{ question: "Pick", options: [{ label: "A", recommended: "yes" }] }],
    [{ question: "Pick", options: [{ label: "A", recommended: true }, { label: "B", recommended: true }] }],
  ].map((questions) => ({ questions })))("drops malformed ask questions ($questions)", (payload) => {
    expect(liveUiRequest(session, key, fixtures.liveRequest("q1", "ask", payload))).toBeNull()
    const pending = fixtures.pendingRequest(key, "q1", "ask", payload)
    expect(readSnapshot(session, fixtures.snapshotReply(key, 2, [], {}, null, fixtures.emptyQueue(), [pending])).requests).toEqual([])
  })

  it("decodes only the history replacement events that serve emits", () => {
    const messages = [fixtures.assistantMessage("replacement", 1)]
    expect(replacementMessages(fixtures.compactionHistoryEvent(messages))).toEqual(messages)
    expect(replacementMessages(fixtures.settledEvent(false, messages))).toEqual(messages)
    expect(replacementMessages(fixtures.bashHistoryEvent([]))).toEqual([])
    expect(replacementMessages(fixtures.settledEvent())).toBeNull()
    expect(replacementMessages(fixtures.agentEnd(messages))).toBeNull()
  })

  it("decodes keyed replies, settings, and the conversation change", () => {
    const model = { id: "mock-1", provider: "mock", name: "Mock 1" }
    const state = { model, thinkingLevel: "off" }
    const stats = { contextUsage: { tokens: 189, contextWindow: 128000, percent: 0.14765625 } }
    for (const data of [state, { models: [model] }, stats, { disposition: "started" }, null]) {
      expect(readResponse(fixtures.sessionReply(key, data))).toEqual({ key, data })
    }
    expect(sessionSettings(state)).toMatchObject({ model: { id: "mock-1", provider: "mock" } })
    expect(modelInfo(model)).toMatchObject({ id: "mock-1", provider: "mock" })
    expect(contextUsage(stats)).toMatchObject({ contextWindow: expect.any(Number) })
    const result = fixtures.toolResult("tool-1", "gated_tool", fixtures.textContent("running"), 1)
    expect(contentText(result.content)).toBe("running")
    const summary = fixtures.sessionSummary({ session, key, sessionFile: null, cwd: "/site", title: null, lastSeq: 27, isStreaming: true, pendingUiRequestCount: 1 })
    expect(conversationKey(summary.key)).toEqual(key)
    expect(fixtures.attachment(summary, 7, 3)).toMatchObject({ session, key, firstSeq: 7, lastSeq: 27, gap: true, isStreaming: true, pendingUiRequestCount: 1 })
    const stored = fixtures.storedSession("/session.jsonl", "/site", "Check status", key.conversationId)
    expect(stored.id).toBe(conversationKey(summary.key)?.conversationId)
    const toolMessage = fixtures.assistant([fixtures.toolCall("call", "bash")], "toolUse")
    const resultBody = { content: result.content }
    for (const body of [fixtures.messageStart(toolMessage), fixtures.messageEnd(result), fixtures.messageUpdate("text_delta", 0, { delta: "second" }),
      fixtures.turnEnd(toolMessage, [result]), fixtures.toolStart("call", "bash"), fixtures.toolEnd("call", "bash", resultBody)]) {
      expect(originEvent(fixtures.eventItem({ ...body, session, seq: 28, key }))).toEqual({ seq: 28, key, body })
    }
    expect(editDiff({ diff: "+new", firstChangedLine: 1 })).toEqual({ diff: "+new", firstChangedLine: 1 })

    const current = { conversationId: "next", generation: 2 }
    const changed = fixtures.eventItem({ ...fixtures.conversationChanged(key, current, "/next.jsonl", "switch_session"), session, seq: 28 })
    expect(conversationKey(current)).toEqual(current)
    expect(originEvent(changed)).toBeNull()
    expect(changedConversation(changed.body)).toEqual({ key: current, sessionFile: "/next.jsonl" })
    expect(promptQueue(fixtures.queueEvent(["next"], ["later"]))).toEqual({ steering: ["next"], followUp: ["later"] })
    expect(sessionStateChange(fixtures.stateEvent({ steeringMode: "all" }))).toEqual({ steeringMode: "all" })
    expect(sessionStateChange(fixtures.thinkingEvent("high"))).toEqual({ thinkingLevel: "high" })
  })

  it("decodes resolution, stale and already-resolved replies and consumes keyless host envelopes", () => {
    expect(resolvedRequest(fixtures.resolutionEvent("q1", "answered"))).toBe("q1")
    expect(staleConversation(bridgeError(fixtures.staleError(key)))).toEqual({ current: key })
    expect(bridgeError(fixtures.alreadyResolved("q1"))).toMatchObject({ code: "already_resolved", data: { requestId: "q1" } })
    expect(fixtures.gapItem({ type: "host.gap", session, firstSeq: 7 })).toEqual({ kind: "gap", session, firstSeq: 7 })
    for (const body of [fixtures.stderrEvent("diagnostic"), fixtures.closedEvent(0)]) {
      const item = fixtures.eventItem({ ...body, session, seq: 28 })
      expect(item).toEqual({ kind: "event", session, seq: 28, body })
      expect(originEvent(item)).toBeNull()
    }
  })

  it("recognizes an already-resolved question by its wire error code", () => {
    const error = bridgeError(fixtures.alreadyResolved("q1"))
    expect(isAlreadyResolved(error)).toBe(true)
    expect(isAlreadyResolved(new Error(error.message))).toBe(false)
    expect(isAlreadyResolved(bridgeError(fixtures.staleError(key)))).toBe(false)
    expect(isAlreadyResolved(null)).toBe(false)
  })
})
