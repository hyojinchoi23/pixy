import { measuredItems } from "./wireFixtures"
import { readFileSync } from "node:fs"
import { expect, it, vi } from "vitest"
import type { AttachInfo, BridgeItem, ConnectInfo, SessionSummary } from "@/bridge/types"
import { connectedTo, TestHost } from "./testHost"
import { conversationKey, liveUiRequest, originEvent, readSnapshot, resolvedRequest, type WireEvent } from "./wire"

type RecordingLine =
  | { kind: "connect"; value: ConnectInfo }
  | { kind: "create"; value: AttachInfo }
  | { kind: "host.list"; phase: "idle" | "waiting"; value: SessionSummary[] }
  | { kind: "snapshot"; phase: "idle" | "assistant" | "tool"; value: unknown }
  | Extract<BridgeItem, { kind: "advance" }>
  | WireEvent

it("decodes and applies the live protocol 2 exchange recorded through the bridge", async () => {
  const recording = readFileSync("fixtures/serve-v2.jsonl", "utf8")
  const lines: RecordingLine[] = recording.trim().split("\n").map((line) => JSON.parse(line))
  const host = new TestHost()
  const { store, runFrames } = connectedTo(host)
  const rows = () => store.transcriptIds("s1").map((id) => store.message("s1", id))
  let info: ConnectInfo | undefined
  let created: AttachInfo | undefined
  let idle: SessionSummary[] | undefined
  let snapshot: unknown
  vi.spyOn(host, "request").mockImplementation(async (_session, kind) =>
    kind === "get_messages" ? snapshot : { key: created?.key, data: null })
  const key = { conversationId: "c1", generation: 1 }
  const question = { session: "s1", key, id: "q1", method: "input", title: "Finish tool", placeholder: "Your answer" }
  const checkpoints = new Set<string>()

  for (const line of lines) {
    switch (line.kind) {
      case "connect":
        info = line.value
        expect(info.protocol).toBe(2)
        vi.spyOn(host, "connect").mockResolvedValue({ info, connection: { kind: "connection", state: "connected" } })
        break
      case "create":
        created = line.value
        expect(created.session).toBe("s1")
        expect(conversationKey(created.key)).toEqual(key)
        vi.spyOn(host, "attachSession").mockResolvedValue(created)
        break
      case "host.list": {
        const summary = line.value.find(({ session }) => session === "s1")
        expect(conversationKey(summary?.key)).toEqual(key)
        if (line.phase === "idle") {
          idle = line.value
          expect(summary).toMatchObject({ state: "running", isStreaming: false, pendingUiRequestCount: 0 })
          vi.spyOn(host, "listSessions").mockResolvedValue(idle)
        } else {
          expect(summary).toMatchObject({ state: "running", isStreaming: true, pendingUiRequestCount: 1 })
          expect(info).toBeDefined()
          expect(created).toBeDefined()
          const backgroundHost = new TestHost()
          vi.spyOn(backgroundHost, "connect").mockResolvedValue({ info: info!, connection: { kind: "connection", state: "connected" } })
          vi.spyOn(backgroundHost, "listSessions").mockResolvedValue(line.value)
          vi.spyOn(backgroundHost, "attachSession").mockResolvedValue(created!)
          const { store: background } = connectedTo(backgroundHost)
          await background.connect()
          expect(background.turn("s1").kind).toBe("working")
          expect(background.needsYou.get("s1")).toBe(1)
          expect(background.requests("s1")).toEqual([])
          checkpoints.add("list")
        }
        break
      }
      case "snapshot": {
        snapshot = line.value
        const decoded = readSnapshot("s1", snapshot)
        expect(decoded.key).toEqual(key)
        if (line.phase === "idle") {
          expect(idle).toBeDefined()
          await store.connect()
          store.selectSession(await store.openSession({ kind: "running", session: "s1" }))
          expect(store.meta("s1").loaded).toBe(true)
          break
        }

        store.receive(measuredItems([{ kind: "gap", session: "s1", firstSeq: decoded.seq + 1 }]))
        runFrames()
        expect(store.meta("s1").loaded).toBe(false)
        await vi.waitFor(() => expect(store.meta("s1").loaded).toBe(true))
        if (line.phase === "assistant") {
          expect(decoded.assistant).toMatchObject({
            role: "assistant",
            content: [{ type: "text", text: "Starting tool." }, { type: "toolCall", id: "tool-1", partialJson: '{"label":' }],
          })
          expect(rows()).toContainEqual(expect.objectContaining({
            kind: "assistant", streaming: true, parts: [{ type: "text", text: "Starting tool." }],
          }))
          expect(rows()).toContainEqual(expect.objectContaining({ kind: "tool", argsText: '{"label":' }))
          checkpoints.add("assistant")
        } else {
          expect(decoded.tools).toMatchObject([{ toolCallId: "tool-1", toolName: "gated_tool", args: { label: "ready" } }])
          const pending = { ...question, expiresAt: 1 }
          expect(decoded.requests).toMatchObject([pending])
          expect(store.requests("s1")).toMatchObject([pending])
          expect(rows()).toContainEqual(expect.objectContaining({ kind: "tool", name: "gated_tool", status: "running", output: "ready" }))
          checkpoints.add("tool")
        }
        break
      }
      case "advance":
        expect(line.session).toBe("s1")
        expect(line.viewSafe).toBe(true)
        store.receive(measuredItems([line]))
        runFrames()
        expect(store.meta("s1").loaded).toBe(true)
        checkpoints.add("advance")
        break
      case "event": {
        expect(line.session).toBe("s1")
        expect(Number.isSafeInteger(line.seq)).toBe(true)
        const event = originEvent(line)
        if (typeof line.body.type === "string" && !line.body.type.startsWith("host.")) expect(event?.key).toEqual(key)
        store.receive(measuredItems([line]))
        runFrames()
        switch (line.body.type) {
          case "message_update":
            checkpoints.add("message delta")
            break
          case "tool_execution_update":
            expect(rows()).toContainEqual(expect.objectContaining({ kind: "tool", output: "ready" }))
            checkpoints.add("tool delta")
            break
          case "extension_ui_request":
            expect(liveUiRequest("s1", key, line.body)).toMatchObject({ ...question, expiresAt: null })
            expect(store.requests("s1")).toMatchObject([{ ...question, expiresAt: null }])
            checkpoints.add("question")
            break
          case "extension_ui_resolved":
            expect(resolvedRequest(line.body)).toBe("q1")
            expect(store.requests("s1")).toEqual([])
            checkpoints.add("resolution")
            break
          case "agent_settled":
            expect(store.turn("s1").kind).toBe("done")
            expect(rows()).toContainEqual(expect.objectContaining({
              kind: "assistant", streaming: false, parts: [{ type: "text", text: "hello back" }],
            }))
            checkpoints.add("settled")
            break
        }
        break
      }
      default:
        throw new Error(`Unknown recording entry: ${JSON.stringify(line)}`)
    }
  }

  expect(checkpoints).toEqual(new Set(["advance", "list", "assistant", "tool", "message delta", "tool delta", "question", "resolution", "settled"]))
})
