import { expect, it } from "vitest"
import { field } from "@/store/wire"
import { FixtureBridge } from "./fixture"

it("settles the waiting demo session exactly once after both demo questions are answered", async () => {
  const bridge = new FixtureBridge({ itemDelayMs: 0 })
  const session = "demo-waiting"
  const summary = async () => (await bridge.listSessions()).find((entry) => entry.session === session)
  const waiting = await summary()
  expect(waiting).toMatchObject({ isStreaming: true, pendingUiRequestCount: 2 })
  const reply = { expected: waiting!.key, requestId: "demo-push", answer: { value: "Not yet" } }
  await bridge.request(session, "extension_ui_response", reply)
  await expect(bridge.request(session, "extension_ui_response", reply)).rejects.toMatchObject({ code: "already_resolved" })

  expect(await summary()).toMatchObject({ isStreaming: true, pendingUiRequestCount: 1 })
  await bridge.request(session, "extension_ui_response", { ...reply, requestId: "demo-summary", answer: { value: "Refresh the token earlier" } })

  const batch = await bridge.nextBatch(0)
  expect(batch?.items.map((item) => item.kind === "event" ? [item.session, field(item.body, "type")] : item.kind)).toEqual([
    [session, "extension_ui_resolved"],
    [session, "extension_ui_resolved"],
    [session, "agent_settled"],
  ])
  expect(await summary()).toMatchObject({ isStreaming: false, pendingUiRequestCount: 0 })
})
