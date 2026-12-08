import { expect, it } from "vitest"
import { field, readSnapshot } from "@/store/wire"
import { FixtureBridge } from "./fixture"

it.each([
  { answers: [{ picked: [1] }, { picked: [0, 1], text: "Mention both tests" }] },
  { cancelled: true },
])("settles the waiting demo exactly once with an ask result", async (answer) => {
  const bridge = new FixtureBridge({ itemDelayMs: 0 })
  const session = "demo-waiting"
  const summary = async () => (await bridge.listSessions()).find((entry) => entry.session === session)
  const waiting = await summary()
  expect(waiting).toMatchObject({ isStreaming: true, pendingUiRequestCount: 1 })
  const snapshot = async () => readSnapshot(session, await bridge.request(session, "get_messages", {}))
  const [ask] = (await snapshot()).requests
  expect(ask).toMatchObject({ method: "ask", questions: [
    { options: [{ description: expect.any(String) }, { description: expect.any(String), recommended: true }] },
    { multiple: true },
  ] })
  const reply = { expected: waiting!.key, requestId: ask.id, answer }
  await bridge.request(session, "extension_ui_response", reply)
  await expect(bridge.request(session, "extension_ui_response", reply)).rejects.toMatchObject({ code: "already_resolved" })

  const batch = await bridge.nextBatch(0)
  expect(batch?.items.map((item) => item.kind === "event" ? [item.session, field(item.body, "type")] : item.kind)).toEqual([
    [session, "extension_ui_resolved"],
    [session, "tool_execution_end"],
    [session, "message_end"],
    [session, "agent_settled"],
  ])
  expect(await summary()).toMatchObject({ isStreaming: false, pendingUiRequestCount: 0 })
  const result = (await snapshot()).messages.at(-1)
  expect(result).toMatchObject({ role: "toolResult", toolName: "ask", details: answer })
  expect(field(result, "details")).toHaveProperty("questions")
})

it("keeps an extension select demo available", async () => {
  const bridge = new FixtureBridge({ itemDelayMs: 0 })
  const session = "demo-select"
  const snapshot = readSnapshot(session, await bridge.request(session, "get_messages", {}))
  const [select] = snapshot.requests
  expect(select).toMatchObject({ method: "select", options: ["Push", "Not yet"] })
  await bridge.request(session, "extension_ui_response", {
    expected: snapshot.key, requestId: select.id, answer: { value: "Not yet" },
  })
  expect((await bridge.listSessions()).find((entry) => entry.session === session))
    .toMatchObject({ isStreaming: false, pendingUiRequestCount: 0 })
})
