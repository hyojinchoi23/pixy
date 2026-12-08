import { act, cleanup, fireEvent, render, screen } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import { TestHost } from "@/store/testHost"
import { gapItem, sessionReply } from "@/store/wireFixtures"
import { TooltipProvider } from "@/components/ui/tooltip"
import { StoreProvider } from "@/store"
import type { PromptDisposition } from "@/store"
import { Composer } from "./Composer"

const SESSION = "s1"
const DRAFT = "check the build"

class StubResizeObserver {
  observe(): void {}
  unobserve(): void {}
  disconnect(): void {}
}

vi.stubGlobal("ResizeObserver", StubResizeObserver)

async function setup({ working, disposition = "started" }: { working: boolean; disposition?: PromptDisposition }) {
  const host = new TestHost()
  host.run(SESSION, { isStreaming: working })
  if (working) host.keep(SESSION, { type: "agent_start" })
  const store = host.createStore({ schedule: (flush) => flush() })
  await store.connect()
  await store.openSession({ kind: "running", session: SESSION })
  const expected = host.key(SESSION)
  const original = host.request.bind(host)
  const request = vi.spyOn(host, "request").mockImplementation(async (session, kind, fields) => {
    const result = await original(session, kind, fields)
    return kind === "prompt" ? sessionReply(expected, { disposition }) : result
  })
  render(
    <StoreProvider store={store}>
      <TooltipProvider>
        <Composer session={SESSION} />
      </TooltipProvider>
    </StoreProvider>,
  )
  const box = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Message Pixy" })
  fireEvent.change(box, { target: { value: DRAFT } })
  return { request, box, host, expected, store }
}

describe("Composer keys", () => {
  afterEach(cleanup)

  it("sends a prompt on Enter while idle", async () => {
    const { request, box, expected } = await setup({ working: false })

    await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })

    expect(request).toHaveBeenCalledTimes(1)
    expect(request).toHaveBeenCalledWith(SESSION, "prompt", { message: DRAFT, expected, streamingBehavior: "followUp" })
    expect(box.value).toBe("")
  })

  it("does not restore an accepted prompt or ask to retry after a gap", async () => {
    const { box, host, store } = await setup({ working: false })
    const releasePrompt = host.holdBack("prompt")
    const releaseSnapshot = host.holdBack("get_messages")
    await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })
    act(() => host.say(gapItem({ type: "host.gap", session: SESSION, firstSeq: 1 })))
    expect(box.disabled).toBe(true)

    await act(async () => { releasePrompt() })
    expect.soft(box.value).toBe("")
    expect.soft(screen.queryByRole("alert")).toBeNull()
    await act(async () => { releaseSnapshot() })
    expect(store.sent(SESSION)).toBe(0)
    expect(host.count("prompt")).toBe(1)
  })

  it.each(["", "a newer draft"])("shows a same-key rejection after a gap with newer draft %j", async (newerDraft) => {
    const { box, host, request, expected, store } = await setup({ working: false })
    let rejectPrompt!: (error: unknown) => void
    request.mockImplementationOnce(() => new Promise((_resolve, reject) => { rejectPrompt = reject }))
    const releaseSnapshot = host.holdBack("get_messages")
    const rejection = { kind: "command", message: "The host rejected this prompt." }
    await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })
    expect(request).toHaveBeenCalledWith(SESSION, "prompt", { message: DRAFT, expected, streamingBehavior: "followUp" })
    if (newerDraft) fireEvent.change(box, { target: { value: newerDraft } })
    act(() => host.say(gapItem({ type: "host.gap", session: SESSION, firstSeq: 1 })))
    expect(box.disabled).toBe(true)

    await act(async () => { rejectPrompt(rejection) })
    expect.soft(box.value).toBe(newerDraft || DRAFT)
    expect.soft(screen.queryByRole("alert")?.textContent ?? "").toContain(rejection.message)
    await act(async () => { releaseSnapshot() })
    expect(store.sent(SESSION)).toBe(0)
    expect(request.mock.calls.filter(([, kind]) => kind === "prompt")).toHaveLength(1)
  })

  it("reports a stale prompt once through the shell after the conversation changes", async () => {
    const { box, host, expected, store } = await setup({ working: false })
    const failure = vi.fn()
    store.onFailure(failure)
    const releasePrompt = host.holdBack("accept:prompt")
    await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })
    await act(async () => { host.switchFile(SESSION, "/new.jsonl") })
    const current = host.key(SESSION)
    expect(current).not.toEqual(expected)
    fireEvent.change(screen.getByRole("textbox", { name: "Message Pixy" }), { target: { value: "new conversation draft" } })

    await act(async () => { releasePrompt() })

    expect(failure).toHaveBeenCalledTimes(1)
    expect(failure).toHaveBeenCalledWith(expect.objectContaining({ kind: "command", code: "stale_conversation" }))
    expect(store.draft(SESSION, current)).toBe("new conversation draft")
    expect(store.sent(SESSION)).toBe(0)
    expect(screen.queryByRole("alert")).toBeNull()
  })

  it("keeps Stop available while the working conversation is locked", async () => {
    const { box, host, expected, request } = await setup({ working: true })
    fireEvent.change(box, { target: { value: "" } })
    const release = host.holdBack("get_messages")
    act(() => host.say(gapItem({ type: "host.gap", session: SESSION, firstSeq: 1 })))
    const stop = screen.getByRole<HTMLButtonElement>("button", { name: "Stop (Esc)" })
    expect(box.disabled).toBe(true)
    expect.soft(stop.disabled).toBe(false)
    await act(async () => { fireEvent.click(stop) })
    expect.soft(request).toHaveBeenCalledWith(SESSION, "abort", { expected })
    await act(async () => { release() })
  })

  it("queues a follow-up on Enter while working", async () => {
    const { request, box, expected } = await setup({ working: true, disposition: "queued" })

    await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })

    expect(request).toHaveBeenCalledTimes(1)
    expect(request).toHaveBeenCalledWith(SESSION, "prompt", { message: DRAFT, expected, streamingBehavior: "followUp" })
    expect(box.value).toBe("")
    expect(screen.getByText("Queued for after this turn.")).toBeTruthy()
  })

  it.each([{ metaKey: true }, { ctrlKey: true }])("steers on Enter with %o while working", async (modifier) => {
    const { request, box, expected } = await setup({ working: true, disposition: "queued" })

    await act(async () => { fireEvent.keyDown(box, { key: "Enter", ...modifier }) })

    expect(request).toHaveBeenCalledTimes(1)
    expect(request).toHaveBeenCalledWith(SESSION, "prompt", { message: DRAFT, expected, streamingBehavior: "steer" })
    expect(screen.getByText("Sent to steer this turn.")).toBeTruthy()
  })

  it.each([{ working: false }, { working: true }])("leaves Shift+Enter to the browser so it adds a new line (%o)", async (state) => {
    const { request, box } = await setup(state)

    const reachedBrowser = fireEvent.keyDown(box, { key: "Enter", shiftKey: true })

    expect(reachedBrowser).toBe(true)
    expect(request).not.toHaveBeenCalled()
    expect(box.value).toBe(DRAFT)
  })

  it("does not send while an input method confirms a composition", async () => {
    const { request, box } = await setup({ working: false })

    fireEvent.keyDown(box, { key: "Enter", isComposing: true })

    expect(request).not.toHaveBeenCalled()
    expect(box.value).toBe(DRAFT)
  })
  it.each(["started", "handled"] as const)("shows the host's %s disposition while the composer still says working", async (disposition) => {
    const { box } = await setup({ working: true, disposition })
    await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })
    expect(screen.queryByText("Queued for after this turn.")).toBeNull()
    if (disposition === "handled") expect(screen.getByRole("status").textContent).toBe("Handled by an extension.")
    else expect(screen.queryByRole("status")).toBeNull()
  })

  it("shows steering and follow-up messages from the host and clears them when the host does", async () => {
    const { host, request, expected } = await setup({ working: true })
    const queue = (steering: string[], followUp: string[]) =>
      act(() => host.say(...host.keep(SESSION, { type: "queue_update", steering, followUp })))
    queue(["keep it brief"], ["write tests", "report results"])
    expect(screen.getByRole("region", { name: "Steering this turn" }).textContent).toContain("keep it brief")
    const after = screen.getByRole("region", { name: "After this turn" })
    expect([...after.querySelectorAll("li")].map((item) => item.textContent)).toEqual(["write tests", "report results"])
    expect(after.querySelector("button")).toBeNull()

    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Clear queue" })))
    expect(request).toHaveBeenCalledWith(SESSION, "clear_queue", { expected })
    expect(screen.queryByRole("region", { name: "After this turn" })).toBeNull()
    expect(screen.queryByRole("region", { name: "Steering this turn" })).toBeNull()
  })

  it.each([{ isComposing: true }, { keyCode: 229 }])("lets Escape cancel an IME composition without stopping (%o)", async (ime) => {
    const { box, request, expected } = await setup({ working: true })
    expect(fireEvent.keyDown(box, { key: "Escape", ...ime })).toBe(true)
    expect(request).not.toHaveBeenCalled()

    await act(async () => { fireEvent.keyDown(box, { key: "Escape" }) })
    expect(request).toHaveBeenCalledWith(SESSION, "abort", { expected })
  })

  it("ignores Escape throughout a composition even when the key event lacks IME flags", async () => {
    const { box, request, expected } = await setup({ working: true })
    fireEvent.compositionStart(box)
    expect(fireEvent.keyDown(box, { key: "Escape" })).toBe(true)
    expect(request).not.toHaveBeenCalled()

    fireEvent.compositionEnd(box)
    await act(async () => { fireEvent.keyDown(box, { key: "Escape" }) })
    expect(request).toHaveBeenCalledWith(SESSION, "abort", { expected })
  })

})
