import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import MarkdownIt from "markdown-it"
import { afterEach, expect, it, vi } from "vitest"
import { TooltipProvider } from "@/components/ui/tooltip"
import { keys, StoreProvider } from "@/store"
import { TestHost } from "@/store/testHost"
import { assistant, assistantMessage, messageEnd, messageStart, messageUpdate, settledEvent, toolCall, toolEnd, userMessage } from "@/store/wireFixtures"
import { buildRows } from "./rows"
import { SessionView } from "./SessionView"
import { Transcript } from "./Transcript"

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

it("releases render caches and message subscriptions when leaving a conversation", async () => {
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  })
  vi.stubGlobal("IntersectionObserver", class {
    observe() {}
    disconnect() {}
    takeRecords() { return [] }
  })
  const host = new TestHost()
  const question = "A question shared by both conversations"
  const answer = "An **answer** shared by both conversations"
  for (const session of ["a", "b"]) {
    host.run(session)
    host.remember(session, userMessage(question, 1), assistantMessage(answer, 2), userMessage(question, 3), assistantMessage(answer, 4))
  }
  const store = host.createStore({ schedule: (flush) => flush() })
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "a" }))
  const firstKeys = store.transcriptIds("a").map((id) => keys.message("a", id))
  const view = (session: string) => <StoreProvider store={store}><SessionView sessionId={session} /></StoreProvider>
  const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
  const parse = vi.spyOn(MarkdownIt.prototype, "render")
  const parses = (source: string) => parse.mock.calls.filter(([input]) => input === source).length
  try {
    const mounted = render(view("a"))
    expect(screen.getAllByText(question)).toHaveLength(2)
    expect(screen.getAllByText("answer")).toHaveLength(2)
    expect(parses(question)).toBe(1)
    expect(parses(answer)).toBe(1)

    const releaseSnapshot = host.holdBack("get_messages")
    act(() => { host.say({ kind: "gap", session: "a", firstSeq: 1 }) })
    expect(screen.getAllByText(question)).toHaveLength(2)
    await act(async () => { releaseSnapshot() })
    expect(screen.getAllByText(question)).toHaveLength(2)
    expect(parses(question)).toBe(1)
    expect(parses(answer)).toBe(1)
    const listeners: Map<string, unknown> = Reflect.get(store, "listeners")
    expect(firstKeys.some((key) => listeners.has(key))).toBe(true)
    await act(async () => { store.selectSession(await store.openSession({ kind: "running", session: "b" })) })
    mounted.rerender(view("b"))
    expect(store.transcriptIds("a")).toEqual([])
    expect.soft(firstKeys.filter((key) => listeners.has(key))).toEqual([])
    expect.soft(parses(question)).toBe(2)
    expect(parses(answer)).toBe(2)

    await act(async () => { store.selectSession(await store.openSession({ kind: "running", session: "a" })) })
    mounted.rerender(view("a"))
    expect(parses(question)).toBe(3)
    expect(parses(answer)).toBe(3)
  } finally {
    parse.mockRestore()
    height.mockRestore()
  }
})

it("folds tool steps at the first reply text and restores them if another tool follows", async () => {
  const host = new TestHost()
  host.run("s1")
  const store = host.createStore({ schedule: (flush) => flush(), now: () => 100 })
  await store.connect()
  await store.openSession({ kind: "running", session: "s1" })
  const send = (body: Record<string, unknown>) => host.say(...host.keep("s1", body))
  const rows = () => buildRows({
    ids: store.transcriptIds("s1"), item: (id) => store.message("s1", id), turn: store.turn("s1"),
    opened: new Set(), durations: new Map(),
  }).rows
  const update = (type: string, contentIndex: number, payload = {}) =>
    send(messageUpdate(type, contentIndex, payload))

  send({ type: "agent_start" })
  send(toolEnd("first", "bash", { content: [] }))
  send(messageStart(assistant([])))
  update("text_start", 0)
  expect(rows().map((row) => row.kind)).toEqual(["head", "step", "step"])

  update("text_delta", 0, { delta: "A" })
  expect(rows().map((row) => row.kind)).toEqual(["head", "reply"])
  expect(rows()[0]).toMatchObject({ open: false, foldable: true, startedAt: null })
  expect(store.turn("s1").kind).toBe("working")

  update("toolcall_start", 1, { id: "next", toolName: "read" })
  expect(rows().map((row) => row.kind)).toEqual(["head", "step", "step", "step"])
  expect(rows()[0]).toMatchObject({ open: true, startedAt: 100 })
})

it("updates the header to the full turn duration after a provisional reply becomes a step", async () => {
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  })
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }))
  vi.stubGlobal("IntersectionObserver", class {
    observe() {}
    disconnect() {}
    takeRecords() { return [] }
  })
  const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
  let now = 1000
  const clock = vi.spyOn(Date, "now").mockImplementation(() => now)
  try {
    const host = new TestHost()
    host.run("s1")
    const store = host.createStore({ schedule: (flush) => flush(), now: () => now })
    await store.connect()
    await store.openSession({ kind: "running", session: "s1" })
    const send = (body: Record<string, unknown>) => act(() => host.say(...host.keep("s1", body)))
    const update = (type: string, contentIndex: number, fields = {}) =>
      send(messageUpdate(type, contentIndex, fields))

    render(<TooltipProvider><StoreProvider store={store}><Transcript session="s1" /></StoreProvider></TooltipProvider>)
    send({ type: "agent_start" })
    send(messageStart(userMessage("run it", 1)))
    send(messageStart(assistant([])))
    update("text_start", 0)
    now = 3000
    update("text_delta", 0, { delta: "First candidate" })
    expect(screen.getByText("First candidate")).toBeTruthy()
    update("toolcall_start", 1, { id: "c1", toolName: "bash" })
    expect(screen.getByText("Working")).toBeTruthy()
    send(messageEnd(assistant([toolCall("c1", "bash")], "toolUse", 2)))
    send(toolEnd("c1", "bash", { content: [] }))
    send(messageEnd(assistantMessage("Final answer", 3)))
    now = 10000
    send(settledEvent())
    expect(screen.getByText("Worked for 9s")).toBeTruthy()
  } finally {
    clock.mockRestore()
    height.mockRestore()
  }
})

it("follows new rows at the bottom or after a local send while preserving an older scroll position for incoming messages", async () => {
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  })
  const host = new TestHost()
  host.run("s1")
  const store = host.createStore({ schedule: (flush) => flush() })
  await store.connect()
  await store.openSession({ kind: "running", session: "s1" })
  render(<StoreProvider store={store}><Transcript session="s1" /></StoreProvider>)
  const region = screen.getByRole("region", { name: "Conversation" })
  let height = 1000
  let position = 200
  Object.defineProperties(region, {
    clientHeight: { get: () => 100 },
    scrollHeight: { get: () => height },
    scrollTop: { get: () => position, set: (next) => { position = Math.min(next, height - 100) } },
  })
  const message = (value: string, timestamp: number) =>
    act(() => host.say(...host.keep("s1", messageStart(userMessage(value, timestamp)))))

  fireEvent.scroll(region)
  height = 1100
  message("another client", 1)
  expect(position).toBe(200)

  position = 1000
  fireEvent.scroll(region)
  height = 1200
  message("new row at the bottom", 2)
  expect(position).toBe(1100)

  position = 200
  fireEvent.scroll(region)
  await act(() => store.sendPrompt("s1", host.key("s1"), "from this window", "prompt"))
  expect(position).toBe(1100)
  height = 1300
  message("from this window", 3)
  expect(position).toBe(1200)
})

it("clears measured and cached header durations when the session file changes", async () => {
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    unobserve() {}
    disconnect() {}
  })
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }))
  vi.stubGlobal("IntersectionObserver", class {
    observe() {}
    disconnect() {}
    takeRecords() { return [] }
  })
  const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
  try {
    let now = 1000
    const host = new TestHost()
    host.run("s1", { sessionFile: "/old.jsonl" })
    host.remember("s1", userMessage("Old question", 1), assistantMessage("Old answer", 2))
    const store = host.createStore({ schedule: (flush) => flush(), now: () => now })
    await store.connect()
    await store.openSession({ kind: "running", session: "s1" })
    render(<TooltipProvider><StoreProvider store={store}><Transcript session="s1" /></StoreProvider></TooltipProvider>)

    act(() => host.say(...host.keep("s1", { type: "agent_start" })))
    now = 10000
    act(() => host.say(...host.keep("s1", settledEvent())))
    expect(screen.getByText("Worked for 9s")).toBeTruthy()

    await act(async () => {
      host.switchFile("s1", "/new.jsonl", userMessage("New question", 3), assistantMessage("New answer", 4),
        userMessage("Follow-up", 5), assistantMessage("Another answer", 6))
    })

    expect(screen.getByText("New answer")).toBeTruthy()
    expect.soft(store.turn("s1")).toEqual({ kind: "idle" })
    expect(screen.queryAllByText("Worked for 9s")).toHaveLength(0)
  } finally {
    height.mockRestore()
  }
})
