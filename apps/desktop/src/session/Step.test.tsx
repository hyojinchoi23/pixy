import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, expect, it } from "vitest"
import { StoreProvider } from "@/store"
import { TestHost } from "@/store/testHost"
import { textContent, toolEnd, toolStart, toolUpdate } from "@/store/wireFixtures"
import { RowMemoryProvider } from "./rowMemory"
import { Step } from "./Step"

afterEach(cleanup)

async function setup() {
  const host = new TestHost()
  host.run("s1")
  const store = host.createStore({ schedule: (flush) => flush() })
  await store.connect()
  await store.openSession({ kind: "running", session: "s1" })
  const send = (body: Record<string, unknown>) => act(() => host.say(...host.keep("s1", body)))
  const memory = new Map<string, boolean>()
  const show = () => render(
    <StoreProvider store={store}>
      <RowMemoryProvider value={memory}>
        <Step session="s1" id={store.transcriptIds("s1")[0]} after={null} />
      </RowMemoryProvider>
    </StoreProvider>,
  )
  return { send, show }
}

const running = toolStart("tool", "bash")
const partial = toolUpdate("tool", "bash", { content: textContent("partial") })
const failed = toolEnd("tool", "bash", { content: textContent("build failed") }, true)

it("opens initially failed tool cards and expands a running card as soon as it fails", async () => {
  const { send, show } = await setup()
  send(running)
  const view = show()
  expect(screen.queryByText("build failed")).toBeNull()
  send(failed)
  expect(screen.getByText("build failed")).toBeDefined()
  view.unmount()
  show()
  expect(screen.getByText("build failed")).toBeDefined()
})

it("keeps a tool card the user closed closed across failure and remount", async () => {
  const { send, show } = await setup()
  send(running)
  send(partial)
  const view = show()
  const button = screen.getByRole("button", { name: /bash/i })
  fireEvent.click(button)
  expect(screen.getByText("partial")).toBeDefined()
  fireEvent.click(button)
  send(failed)
  expect(screen.queryByText("build failed")).toBeNull()
  view.unmount()
  show()
  expect(screen.queryByText("build failed")).toBeNull()
})

it("renders only the first sixteen diff lines while counting all additions and removals", async () => {
  const { send, show } = await setup()
  const diff = Array.from({ length: 20 }, (_, i) => `${i < 17 ? "+" : "-"}${i + 1} line ${i + 1}`).join("\n")
  send(toolEnd("edit", "edit", { content: [], details: { diff } }))
  const { container } = show()

  expect(container.querySelectorAll("[data-type]")).toHaveLength(16)
  expect(screen.getByText("line 16")).toBeDefined()
  expect(screen.queryByText("line 17")).toBeNull()
  expect(screen.getByText("+17")).toBeDefined()
  expect(screen.getByText("−3")).toBeDefined()
  fireEvent.click(screen.getByText("Show more"))
  expect(container.querySelectorAll("[data-type]")).toHaveLength(20)
  expect(screen.getByText("line 20")).toBeDefined()
  fireEvent.click(screen.getByText("Show less"))
  expect(container.querySelectorAll("[data-type]")).toHaveLength(16)
})
