import { describe, expect, it } from "vitest"
import { FixtureBridge } from "@/bridge/fixture"
import { PixyStore } from "@/store"
import { connectedTo, TestHost } from "@/store/testHost"
import { loadModelChoices } from "./modelChoices"

function model(id: string, reasoning = false) {
  return { id, name: id, api: "openai-completions", provider: "mock", reasoning, contextWindow: 128000, maxTokens: 4096 }
}

async function choicesWith(offered: unknown[]) {
  const host = new TestHost()
  host.run("s1", { model: model("mock-1") })
  host.models = offered
  const { store } = connectedTo(host)
  await store.connect()
  await store.openSession({ kind: "running", session: "s1" })
  const { model: current, thinkingLevel } = store.meta("s1")
  return loadModelChoices(store, "s1", host.key("s1"), current, thinkingLevel)
}

describe("model choices", () => {
  it("lists every model the host offers, not only the current one", async () => {
    const choices = await choicesWith([model("mock-1"), model("mock-2", true), model("mock-3")])
    expect(choices.models.map((offered) => offered.id)).toEqual(["mock-1", "mock-2", "mock-3"])
  })

  it("keeps the current model in the list when the host does not offer it", async () => {
    const choices = await choicesWith([model("mock-2")])
    expect(choices.models.map((offered) => offered.id)).toEqual(["mock-1", "mock-2"])
  })

  it("reads the demo get_available_models answer", async () => {
    const bridge = new FixtureBridge({ itemDelayMs: 0 })
    const store = new PixyStore({ bridge, schedule: (flush) => flush() })
    await store.connect()
    const session = bridge.demoSession
    await store.openSession({ kind: "running", session })
    const { key, model, thinkingLevel } = store.meta(session)
    expect(key).not.toBeNull()
    const choices = await loadModelChoices(store, session, key!, model, thinkingLevel)
    expect(choices.models).toEqual([{ id: "mock-1", name: "Mock 1", provider: "mock", reasoning: false, contextWindow: 128000, maxTokens: 4096 }])
    expect(choices.levels).toEqual(["off"])
  })
})
