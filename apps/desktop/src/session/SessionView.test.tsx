import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import type { ComponentProps } from "react"
import type { Button } from "@/components/ui/button"
import { afterEach, describe, expect, it, vi } from "vitest"
import { StoreProvider } from "@/store"
import { confirmRequest, connectedTo, TestHost, userMessage } from "@/store/testHost"
import { closedEvent, liveRequest } from "@/store/wireFixtures"
import { SessionView } from "./SessionView"

const captured = vi.hoisted(() => ({ submit: undefined as (() => void) | undefined }))

vi.mock("@/components/ui/button", async (original) => {
  const actual = await original<typeof import("@/components/ui/button")>()
  return {
    ...actual,
    Button(props: ComponentProps<typeof Button>) {
      if (props["aria-label"] === "Send" && !props.disabled) captured.submit = props.onClick === undefined ? undefined : () => Reflect.apply(props.onClick!, null, [])
      return <actual.Button {...props} />
    },
  }
})

const SESSION = "s1"

class StubResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", StubResizeObserver)

async function mount(messages: unknown[] = []) {
  const host = new TestHost()
  host.run(SESSION, { sessionFile: "/old.jsonl" })
  host.remember(SESSION, ...messages)
  const store = host.createStore({ schedule: (flush) => flush() })
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: SESSION }))
  render(
    <StoreProvider store={store}>
      <SessionView sessionId={SESSION} />
    </StoreProvider>,
  )
  return { host, store, box: screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" }) }
}

describe("SessionView", () => {
  afterEach(cleanup)

  it.each(["event", "visibility", "retry button"] as const)("recovers an out-of-date transcript after a failed reread via %s", async (trigger) => {
    vi.useFakeTimers()
    const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false)
    const { host, store, box } = await mount([userMessage("previous transcript", 1)])
    try {
      fireEvent.change(box, { target: { value: "draft to keep" } })
      host.failing.set("get_messages", { kind: "io", message: "snapshot unavailable" })
      host.remember(SESSION, userMessage("recovered transcript", 2))
      await act(async () => host.say({ kind: "resync", session: SESSION, seq: 0 }))
      expect(screen.getByText("This transcript is out of date.")).toBeTruthy()
      expect(screen.getByText("previous transcript")).toBeTruthy()
      expect(box.value).toBe("draft to keep")
      expect(box.disabled).toBe(true)
      expect(host.count("get_messages")).toBe(2)
      if (trigger !== "retry button") await act(() => vi.advanceTimersByTimeAsync(5000))
      expect(host.count("get_messages")).toBe(2)

      if (trigger === "event") {
        await act(async () => host.say(...host.keep(SESSION, { type: "agent_start" })))
        expect(host.count("get_messages")).toBe(3)
        await act(async () => host.say(...host.keep(SESSION, { type: "agent_settled" })))
        expect(host.count("get_messages")).toBe(3)
      }
      if (trigger === "visibility") {
        hidden.mockReturnValue(true)
        await act(async () => host.say(...host.keep(SESSION, { type: "agent_settled" })))
        expect(host.count("get_messages")).toBe(2)
        hidden.mockReturnValue(false)
      }

      host.failing.delete("get_messages")
      if (trigger === "event") await act(() => vi.advanceTimersByTimeAsync(2000))
      if (trigger === "visibility") await act(async () => { document.dispatchEvent(new Event("visibilitychange")) })
      if (trigger === "retry button") await act(async () => fireEvent.click(screen.getByRole("button", { name: "Retry transcript" })))
      expect(screen.queryByText("This transcript is out of date.")).toBeNull()
      expect(screen.getByText("recovered transcript")).toBeTruthy()
      expect(box.value).toBe("draft to keep")
      expect(box.disabled).toBe(false)
      expect(host.count("get_messages")).toBe(trigger === "event" ? 4 : 3)
    } finally {
      store.stop()
      hidden.mockRestore()
      height.mockRestore()
      vi.useRealTimers()
    }
  })

  it.each(["resync", "gap", "reconnect"] as const)("keeps the mounted transcript and draft during %s recovery", async (reason) => {
    const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
    const { host, store, box } = await mount([userMessage("previous transcript", 1)])
    const original = screen.getByText("previous transcript")
    fireEvent.change(box, { target: { value: "draft to keep" } })
    const release = host.holdBack("get_messages")
    const requested = host.next("get_messages")
    host.remember(SESSION, userMessage("recovered transcript", 2))

    await act(async () => {
      if (reason === "reconnect") {
        host.say({ kind: "connection", state: "reconnecting" })
        expect(store.meta(SESSION).loaded).toBe(false)
        host.say({ kind: "connection", state: "connected" })
      } else if (reason === "gap") {
        host.say({ kind: "gap", session: SESSION, firstSeq: 1 })
      } else {
        host.say({ kind: "resync", session: SESSION, seq: 0 })
      }
      await requested
    })
    expect(store.canCommand(SESSION, host.key(SESSION))).toBe(false)
    expect(screen.getByText("previous transcript")).toBe(original)
    expect(screen.getByRole("textbox", { name: "Message Pixy" })).toBe(box)
    expect(box.value).toBe("draft to keep")

    await act(async () => release())
    expect(screen.getByText("recovered transcript")).toBeTruthy()
    expect(box.value).toBe("draft to keep")
    expect(store.canCommand(SESSION, host.key(SESSION))).toBe(true)
    store.stop()
    height.mockRestore()
  })

  it("keeps a question answered by another client locked without an error until its resolution arrives", async () => {
    const host = new TestHost()
    host.run(SESSION, { sessionFile: "/old.jsonl" })
    const { store, runFrames } = connectedTo(host)
    await store.connect()
    store.selectSession(await store.openSession({ kind: "running", session: SESSION }))
    runFrames()
    render(
      <StoreProvider store={store}>
        <SessionView sessionId={SESSION} />
      </StoreProvider>,
    )
    const expected = host.key(SESSION)
    host.say(...host.keep(SESSION, confirmRequest("q1", "Run git push?")))
    act(runFrames)

    await host.request(SESSION, "extension_ui_response", { expected, requestId: "q1", answer: { confirmed: true } })
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Confirm" })) })

    expect(screen.queryByRole("alert")).toBeNull()
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Confirm" }).disabled).toBe(true)

    act(runFrames)
    expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull()
  })

  it("keeps a rendered A submit handler from sending or editing B after a switch", async () => {
    const { host, store, box } = await mount()
    fireEvent.change(box, { target: { value: "draft for A" } })
    const submitA = captured.submit
    expect(submitA).toBeTypeOf("function")

    await act(async () => host.switchFile(SESSION, "/new.jsonl", userMessage("B history", 2)))
    const boxB = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" })
    expect(boxB.disabled).toBe(false)
    expect(boxB.value).toBe("")
    fireEvent.change(boxB, { target: { value: "draft for B" } })

    await act(async () => submitA?.())
    expect(host.count("prompt")).toBe(0)
    expect(store.sent(SESSION)).toBe(0)
    expect(boxB.value).toBe("draft for B")
    expect(boxB.disabled).toBe(false)
  })

  it("discards an obsolete draft while another session is on screen", async () => {
    const host = new TestHost()
    host.run(SESSION, { conversationId: "a" })
    host.run("other")
    const store = host.createStore({ schedule: (flush) => flush() })
    await store.connect()
    store.selectSession(await store.openSession({ kind: "running", session: SESSION }))
    const view = (sessionId: string) => <StoreProvider store={store}><SessionView sessionId={sessionId} /></StoreProvider>
    const mounted = render(view(SESSION))
    const draft = "discard this draft after the background generation changes"
    fireEvent.change(screen.getByRole("textbox", { name: "Message Pixy" }), { target: { value: draft } })
    const records: Map<string, { draft: string }> = Reflect.get(store, "records")
    expect(records.get(SESSION)?.draft).toBe(draft)
    await act(async () => { store.selectSession(await store.openSession({ kind: "running", session: "other" })) })
    mounted.rerender(view("other"))
    await act(async () => { store.selectSession(await store.openSession({ kind: "running", session: SESSION })) })
    mounted.rerender(view(SESSION))
    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" }).value).toBe(draft)
    await act(async () => { store.selectSession(await store.openSession({ kind: "running", session: "other" })) })
    mounted.rerender(view("other"))
    await act(async () => host.switchFile(SESSION, "/new.jsonl"))
    expect(records.get(SESSION)?.draft).toBe("")
  })

  it("shows a live input request and sends the rendered key, request id and answer", async () => {
    const { host } = await mount()
    const expected = host.key(SESSION)
    act(() => host.say(...host.keep(SESSION, liveRequest("tool-input", "input", { title: "Finish tool" }))))

    const input = screen.getByRole("textbox", { name: "Finish tool" })
    fireEvent.change(input, { target: { value: "done" } })
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send answer" })))
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response")).toEqual([{
      session: SESSION, kind: "extension_ui_response", fields: { expected, requestId: "tool-input", answer: { value: "done" } },
    }])
    expect(screen.queryByRole("group", { name: "Finish tool" })).toBeNull()
  })

  it("removes the visible question when another client resolves it", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, confirmRequest("q", "Open question"))))
    expect(screen.getAllByRole("button", { name: "Confirm" })).toHaveLength(1)
    await act(() => host.request(SESSION, "extension_ui_response", {
      expected: host.key(SESSION), requestId: "q", answer: { confirmed: true },
    }))
    expect(screen.queryByRole("button", { name: "Confirm" })).toBeNull()
  })

  it("disables the composer while a switched file snapshot is unavailable", async () => {
    vi.useFakeTimers()
    const { host, store, box } = await mount()
    try {
      expect(box.disabled).toBe(false)
      host.failing.set("get_messages", { kind: "timeout", message: "Snapshot unavailable" })

      await act(async () => host.switchFile(SESSION, "/new.jsonl", userMessage("New conversation", 1)))
      expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" }).disabled).toBe(true)

      host.failing.delete("get_messages")
      await act(() => store.refreshLists())
      await act(() => vi.advanceTimersByTimeAsync(100))
      expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" }).disabled).toBe(false)
    } finally {
      store.stop()
      vi.useRealTimers()
    }
  })

  it("offers Retry transcript on the switched key's loading view and locks input until it installs", async () => {
    const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
    const { host, store, box } = await mount([userMessage("Previous conversation", 1)])
    try {
      fireEvent.change(box, { target: { value: "previous draft" } })
      host.failing.set("get_messages", { kind: "io", message: "Snapshot unavailable" })
      await act(async () => host.switchFile(SESSION, "/new.jsonl", userMessage("Current conversation", 2)))
      const input = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" })
      expect(input.value).toBe("")
      expect(input.disabled).toBe(true)
      expect(screen.queryByText("Previous conversation")).toBeNull()
      expect(screen.getByLabelText("Loading messages")).toBeTruthy()
      expect(host.count("get_messages")).toBe(2)
      const retry = screen.getByRole("button", { name: "Retry transcript" })

      host.failing.delete("get_messages")
      const release = host.holdBack("get_messages")
      await act(async () => { fireEvent.click(retry) })
      expect(host.count("get_messages")).toBe(3)
      expect(store.canCommand(SESSION, host.key(SESSION))).toBe(false)
      expect(input.disabled).toBe(true)
      await act(async () => { release() })
      expect(screen.getByText("Current conversation")).toBeTruthy()
      expect(screen.queryByRole("button", { name: "Retry transcript" })).toBeNull()
      expect(store.canCommand(SESSION, host.key(SESSION))).toBe(true)
      expect(input.disabled).toBe(false)
    } finally {
      store.stop()
      height.mockRestore()
    }
  })

  it("disables the composer and says the session ended once the host closed it", async () => {
    const { host, store, box } = await mount()
    expect(box.disabled).toBe(false)
    expect(screen.queryByRole("alert")).toBeNull()

    const closed = host.keep(SESSION, closedEvent(0))
    host.stop(SESSION)
    act(() => host.say(...closed))

    expect(screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" }).disabled).toBe(true)
    expect(screen.getByRole("alert")).toBeDefined()
    expect(store.meta(SESSION).ended).toBe("closed")
  })

  it("says the host lost the session when the bridge reports it lost", async () => {
    const { host, store, box } = await mount()
    host.stop(SESSION)
    act(() => host.say({ kind: "lost", session: SESSION }))

    expect(box.disabled).toBe(true)
    expect(screen.getByRole("alert")).toBeDefined()
    expect(store.meta(SESSION).ended).toBe("lost")
  })
})
