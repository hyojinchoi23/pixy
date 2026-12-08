import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, expect, it } from "vitest"
import { StoreProvider } from "@/store"
import { TestHost } from "@/store/testHost"
import { assistant, textContent, toolCall, toolEnd, toolResult, toolStart, toolUpdate } from "@/store/wireFixtures"
import { RowMemoryProvider } from "./rowMemory"
import { Step } from "./Step"

afterEach(cleanup)

async function setup(messages: unknown[] = []) {
  const host = new TestHost()
  host.run("s1")
  host.remember("s1", ...messages)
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

const questions = [
  { question: "Where?", options: [{ label: "Local" }, { label: "Remote" }] },
  { question: "How?", multiple: true, options: [{ label: "Slowly" }, { label: "Carefully" }] },
]
const answers = [{ picked: [1] }, { picked: [0, 1], text: "With a backup" }]

it.each(["live", "snapshot"])("folds answered questions from %s tool result details", async (source) => {
  const content = textContent("Raw ask output")
  const details = { questions, answers }
  const { send, show } = await setup(source === "snapshot" ? [
    assistant([toolCall("ask-call", "ask", { questions })], "toolUse"),
    { ...toolResult("ask-call", "ask", content, 2), details },
  ] : [])
  if (source === "live") send(toolEnd("ask-call", "ask", { content, details }))
  show()

  const fold = screen.getByRole("button", { name: "Answered 2 questions" })
  expect(fold.getAttribute("aria-expanded")).toBe("false")
  expect(screen.queryByText("Where?")).toBeNull()
  fireEvent.click(fold)
  for (const text of ["Where?", "Remote", "How?", "Slowly", "Carefully", "With a backup"]) {
    expect(screen.getByText(text)).toBeTruthy()
  }
  expect(screen.queryByText("Local")).toBeNull()
  expect(screen.queryByText("Raw ask output")).toBeNull()
})

it("leaves a running ask to the question card and shows its folded step once answered", async () => {
  const { send, show } = await setup()
  const asked = [{ question: "Push now?", options: [{ label: "Push" }, { label: "Not yet" }] }]
  send(toolStart("ask-call", "ask"))
  show()
  expect(screen.queryByRole("button", { name: /question/i })).toBeNull()
  send(toolEnd("ask-call", "ask", { content: textContent("Raw ask output"), details: { questions: asked, answers: [{ picked: [1] }] } }))
  expect(screen.getByRole("button", { name: /Answered 1 question/ })).toBeDefined()
})

it("shows the questions left unanswered from cancelled ask details", async () => {
  const { send, show } = await setup()
  send(toolEnd("ask-call", "ask", { content: textContent("Raw decline instructions"), details: { questions, cancelled: true } }))
  show()
  const fold = screen.getByRole("button", { name: "Left 2 questions unanswered" })
  expect(fold.getAttribute("aria-expanded")).toBe("false")
  fireEvent.click(fold)
  expect(screen.getByText("Where?")).toBeTruthy()
  expect(screen.getByText("How?")).toBeTruthy()
  expect(screen.queryByText("Raw decline instructions")).toBeNull()
})
