import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react"
import type { ComponentProps } from "react"
import type { Button } from "@/components/ui/button"
import { afterEach, describe, expect, it, vi } from "vitest"
import { StoreProvider } from "@/store"
import { assistantMessage, confirmRequest, connectedTo, TestHost, userMessage } from "@/store/testHost"
import { field } from "@/store/wire"
import { closedEvent, liveRequest, messageEnd, messageStart, toolEnd } from "@/store/wireFixtures"
import { SessionView } from "./SessionView"

const captured = vi.hoisted(() => ({ submit: undefined as (() => void) | undefined,
  answer: undefined as (() => void) | undefined,
  decline: undefined as (() => void) | undefined, }))

vi.mock("@/components/ui/button", async (original) => {
  const actual = await original<typeof import("@/components/ui/button")>()
  return {
    ...actual,
    Button(props: ComponentProps<typeof Button>) {
      if (!props.disabled && props.onClick !== undefined) {
        const invoke = () => Reflect.apply(props.onClick!, null, [])
        if (props["aria-label"] === "Send") captured.submit = invoke
        if (props.children === "Send answer") captured.answer = invoke
        if (props.children === "Don't answer") captured.decline = invoke
      }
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
vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener() {}, removeEventListener() {} }))
vi.stubGlobal("IntersectionObserver", class {
  observe() {}
  disconnect() {}
  takeRecords() { return [] }
})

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

const question = () => within(screen.getByRole("dialog", { name: "Pixy asks" }))
const answerBox = (name: string) => question().getByRole<HTMLInputElement | HTMLTextAreaElement>("textbox", { name })
const sendAnswer = () => question().getByRole<HTMLButtonElement>("button", { name: "Send answer" })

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
    fireEvent.click(question().getByRole("radio", { name: "Yes" }))
    await act(async () => { fireEvent.click(sendAnswer()) })

    expect(screen.queryByRole("alert")).toBeNull()
    expect(sendAnswer().disabled).toBe(true)

    act(runFrames)
    expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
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

  it.each(["  done  ", "", "   "])("sends the input answer %j with the rendered identity on Enter", async (value) => {
    const { host } = await mount()
    const expected = host.key(SESSION)
    act(() => host.say(...host.keep(SESSION, liveRequest("tool-input", "input", { title: "Finish tool", placeholder: "Result" }))))

    const input = answerBox("Finish tool")
    expect(input.getAttribute("placeholder")).toBe("Result")
    expect(sendAnswer().disabled).toBe(false)
    fireEvent.change(input, { target: { value } })
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response")).toEqual([{
      session: SESSION, kind: "extension_ui_response", fields: { expected, requestId: "tool-input", answer: { value } },
    }])
    expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
  })

  it("sends an emptied editor prefill as an empty string", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, liveRequest("editor", "editor", { title: "Edit plan", prefill: "First\nSecond" }))))
    fireEvent.change(answerBox("Edit plan"), { target: { value: "" } })
    expect(sendAnswer().disabled).toBe(false)
    await act(async () => { fireEvent.click(sendAnswer()) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields.answer)).toEqual([{ value: "" }])
  })

  it("requires nonblank text for the select free-text row", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, liveRequest("select", "select", { title: "Pick a color", options: ["Red"] }))))
    const input = answerBox("Write your own answer")
    fireEvent.change(input, { target: { value: "   " } })
    expect(sendAnswer().disabled).toBe(true)
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }) })
    expect(host.count("extension_ui_response")).toBe(0)
  })

  it("navigates and submits an ask with recommended, typed, and multiple answers", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("ask", "ask", { questions: [
        { question: "Pick a color", options: [{ label: "Red" }, { label: "Blue", description: "Cool shade", recommended: true }] },
        { question: "Pick accents", multiple: true, options: [{ label: "Silver" }, { label: "Gold" }] },
      ] }))))
      const card = question()
      const button = (name: string) => card.getByRole<HTMLButtonElement>("button", { name })
      const input = answerBox("Write your own answer")
      expect(card.getByText("1/2")).toBeTruthy()
      expect(card.getByRole("radio", { name: /Blue/, checked: true })).toBeTruthy()
      expect(card.getByText("Cool shade")).toBeTruthy()
      expect(card.getByText("Recommended")).toBeTruthy()
      expect(card.queryByRole("button", { name: "Back" })).toBeNull()
      expect(button("Next").disabled).toBe(false)
      fireEvent.click(button("Next"))
      expect(card.getByText("2/2")).toBeTruthy()
      expect(card.getByText("Choose one or more")).toBeTruthy()
      expect(button("Send answers").disabled).toBe(true)

      fireEvent.keyDown(window, { key: "2" })
      expect(card.getByRole("checkbox", { name: "Gold", checked: true })).toBeTruthy()
      fireEvent.click(card.getByRole("checkbox", { name: "Silver" }))
      fireEvent.keyDown(window, { key: "2" })
      expect(card.getByRole("checkbox", { name: "Gold", checked: false })).toBeTruthy()
      fireEvent.keyDown(window, { key: "2" })
      fireEvent.change(input, { target: { value: " bronze " } })
      expect(card.getAllByRole("checkbox", { checked: true })).toHaveLength(2)
      fireEvent.click(button("Back"))
      fireEvent.change(input, { target: { value: " indigo " } })
      expect(card.queryByRole("radio", { checked: true })).toBeNull()
      fireEvent.change(input, { target: { value: " \t\u0085 " } })
      expect(button("Next").disabled).toBe(true)
      fireEvent.keyDown(input, { key: "Enter" })
      expect(card.getByText("1/2")).toBeTruthy()
      fireEvent.change(input, { target: { value: " indigo " } })
      fireEvent.keyDown(input, { key: "1" })
      expect(card.queryByRole("radio", { checked: true })).toBeNull()
      fireEvent.keyDown(input, { key: "Enter" })
      expect(card.getByText("2/2")).toBeTruthy()
      expect(input.value).toBe(" bronze ")
      expect(button("Send answers").disabled).toBe(false)
      expect(host.count("extension_ui_response")).toBe(0)

      await act(async () => fireEvent.keyDown(input, { key: "Enter" }))
      expect(host.commands.filter(({ kind }) => kind === "extension_ui_response")).toEqual([
        { session: SESSION, kind: "extension_ui_response", fields: {
          expected: host.key(SESSION), requestId: "ask", answer: { answers: [
            { picked: [], text: "indigo" }, { picked: [0, 1], text: "bronze" },
          ] },
        } },
      ])
      expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
    } finally {
      store.stop()
    }
  })

  it("requires a written answer when an ask has no options", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("ask", "ask", { questions: [{ question: "Why?" }] }))))
      const card = question()
      const input = answerBox("Write your own answer")
      const send = card.getByRole<HTMLButtonElement>("button", { name: "Send answers" })
      expect(card.getByText("Why?")).toBeTruthy()
      expect(card.queryByRole("radiogroup")).toBeNull()
      expect(card.queryByRole("checkbox")).toBeNull()
      expect(send.disabled).toBe(true)
      fireEvent.change(input, { target: { value: "Because" } })
      expect(send.disabled).toBe(false)
      await act(async () => fireEvent.click(send))
      expect(host.commands.find(({ kind }) => kind === "extension_ui_response")?.fields.answer)
        .toEqual({ answers: [{ picked: [], text: "Because" }] })
    } finally {
      store.stop()
    }
  })

  it.each([false, true])("declines only the rendered ask, including an already-resolved race (%s)", async (resolvedElsewhere) => {
    const { host, store } = await mount()
    const release = host.holdBack("accept:extension_ui_response")
    try {
      act(() => host.say(...host.keep(SESSION,
        liveRequest("ask", "ask", { questions: [{ question: "Why?" }] }),
        confirmRequest("other", "Another request"),
      )))
      const decline = question().getByRole<HTMLButtonElement>("button", { name: "Don't answer" })
      fireEvent.click(decline)
      expect(decline.disabled).toBe(true)
      expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields)).toEqual([
        { expected: host.key(SESSION), requestId: "ask", answer: { cancelled: true } },
      ])
      if (resolvedElsewhere) {
        act(() => host.say(host.resolving(SESSION, "ask")))
        expect(question().getByText("Another request")).toBeTruthy()
        expect(sendAnswer().disabled).toBe(true)
      }
      await act(async () => release())
      expect(question().getByText("Another request")).toBeTruthy()
      expect(question().queryByRole("alert")).toBeNull()
      expect(question().getByRole<HTMLButtonElement>("radio", { name: "Yes" }).disabled).toBe(false)
    } finally {
      await act(async () => release())
      store.stop()
    }
  })

  it("presents numbered single-choice rows and advances to the next request after sending", async () => {
    const { host, box } = await mount()
    act(() => host.say(...host.keep(SESSION,
      liveRequest("first", "select", { title: "Pick a color", options: ["Red", "Blue"] }),
      liveRequest("second", "input", { title: "Name this palette" }),
    )))
    const card = question()
    const red = card.getByRole("radio", { name: "Red", checked: false })
    const blue = card.getByRole("radio", { name: "Blue", checked: false })
    const custom = answerBox("Write your own answer")
    expect(red.textContent).toBe("1Red")
    expect(blue.textContent).toBe("2Blue")
    expect(card.getByText("1/2")).toBeTruthy()
    expect(card.queryByText("Name this palette")).toBeNull()
    expect(card.queryByRole("button", { name: /^(Back|Next)$/ })).toBeNull()
    expect(sendAnswer().disabled).toBe(true)

    box.focus()
    fireEvent.keyDown(box, { key: "1" })
    custom.focus()
    fireEvent.keyDown(custom, { key: "1" })
    expect(sendAnswer().disabled).toBe(true)
    red.focus()
    fireEvent.keyDown(red, { key: "1" })
    expect(card.getByRole("radio", { name: "Red", checked: true })).toBe(red)

    fireEvent.click(blue)
    expect(card.getByRole("radio", { name: "Blue", checked: true })).toBe(blue)
    expect(card.getByRole("radio", { name: "Red", checked: false })).toBe(red)
    expect(host.count("extension_ui_response")).toBe(0)
    await act(async () => { fireEvent.click(sendAnswer()) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields)).toEqual([
      { expected: host.key(SESSION), requestId: "first", answer: { value: "Blue" } },
    ])
    expect(question().queryByText("1/2")).toBeNull()
    expect(answerBox("Name this palette").value).toBe("")
    expect(sendAnswer().disabled).toBe(false)
  })

  it.each([
    ["select", "card"],
    ["input", "card"],
    ["select", "composer"],
    ["input", "composer during the lock"],
  ] as const)("handles focus when the next %s unlocks with focus on the %s", async (method, focus) => {
    const { host, store, box } = await mount()
    const release = host.holdBack("extension_ui_response")
    try {
      act(() => host.say(...host.keep(SESSION,
        liveRequest("first", "input", { title: "First question" }),
        liveRequest("next", method, { title: "Next question", options: ["Red", "Blue"] }),
      )))
      const first = answerBox("First question")
      fireEvent.change(first, { target: { value: "First answer" } })
      if (focus === "composer") box.focus()
      else first.focus()
      await act(async () => { fireEvent.keyDown(first, { key: "Enter" }) })
      const next = method === "select"
        ? question().getByText("Red").closest("button")!
        : answerBox("Next question")
      expect(next.disabled).toBe(true)
      expect(document.activeElement).not.toBe(next)
      if (focus === "composer during the lock") box.focus()
      await act(async () => release())
      expect(next.disabled).toBe(false)
      expect(document.activeElement).toBe(focus === "card" ? next : box)
    } finally {
      release()
      store.stop()
    }
  })

  it.each(["during the lock", "after unlock", "after leaving the composer", "after switching conversations"] as const)(
    "returns focus to the composer after the last question closes, then leaves focus alone when another arrives %s",
    async (arrival) => {
      const { host, store, box } = await mount()
      const release = host.holdBack("extension_ui_response")
      try {
        act(() => host.say(...host.keep(SESSION, liveRequest("first", "input", { title: "First question" }))))
        const first = answerBox("First question")
        first.focus()
        await act(async () => { fireEvent.keyDown(first, { key: "Enter" }) })
        expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
        expect(document.activeElement).toBe(box)
        if (arrival === "after leaving the composer") box.blur()
        if (arrival === "after switching conversations") {
          await act(async () => host.switchFile(SESSION, "/new.jsonl"))
        }
        if (arrival === "after unlock") await act(async () => release())
        const expectedFocus = arrival === "during the lock" || arrival === "after unlock" ? box : document.body
        act(() => host.say(...host.keep(SESSION, confirmRequest("next", "Next question"))))
        const next = question().getByRole<HTMLButtonElement>("radio", { name: "Yes" })
        if (arrival === "during the lock" || arrival === "after leaving the composer") expect(next.disabled).toBe(true)
        expect(document.activeElement).toBe(expectedFocus)
        await act(async () => release())
        expect(next.disabled).toBe(false)
        expect(document.activeElement).toBe(expectedFocus)
      } finally {
        release()
        store.stop()
      }
    },
  )

  it("picks the shown card's option from outside the card without moving focus", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION,
        liveRequest("first", "select", { title: "Pick a color", options: ["Red", "Blue"] }),
        confirmRequest("next", "Continue?"),
      )))
      expect(document.activeElement).toBe(document.body)
      expect(fireEvent.keyDown(window, { key: "2" })).toBe(false)
      expect(question().getByRole("radio", { name: "Blue", checked: true })).toBeTruthy()
      expect(document.activeElement).toBe(document.body)
      await act(async () => { fireEvent.click(sendAnswer()) })
      expect(question().queryByRole("radio", { checked: true })).toBeNull()
      expect(fireEvent.keyDown(document.body, { key: "1" })).toBe(false)
      expect(question().getByRole("radio", { name: "Yes", checked: true })).toBeTruthy()
    } finally {
      store.stop()
    }
  })

  it("leaves digits to text fields, editable descendants, and other dialogs and menus", async () => {
    const { host, store, box } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "select", { title: "Pick a color", options: ["Red", "Blue"] }))))
      const other = render(
        <>
          <div contentEditable="plaintext-only"><span>Editable text</span></div>
          <div role="dialog"><button>Dialog action</button></div>
          <div role="menu"><button role="menuitem">Menu action</button></div>
          <div role="listbox"><div role="option">Listbox option</div></div>
        </>,
      )
      for (const target of [
        answerBox("Write your own answer"),
        box,
        other.getByText("Editable text"),
        other.getByRole("button", { name: "Dialog action" }),
        other.getByRole("menuitem", { name: "Menu action" }),
        other.getByRole("option", { name: "Listbox option" }),
      ]) {
        expect(fireEvent.keyDown(target, { key: "2" })).toBe(true)
        expect(question().queryByRole("radio", { checked: true })).toBeNull()
      }
    } finally {
      store.stop()
    }
  })

  it("moves focus to the numbered pick so the next arrow starts from it", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "select", { title: "Pick a color", options: ["Red", "Blue", "Green"] }))))
      const red = question().getByRole("radio", { name: "Red" })
      const blue = question().getByRole("radio", { name: "Blue" })
      const green = question().getByRole("radio", { name: "Green" })
      red.focus()
      expect(fireEvent.keyDown(red, { key: "2" })).toBe(false)
      expect(question().getByRole("radio", { checked: true })).toBe(blue)
      expect(document.activeElement).toBe(blue)
      expect(blue.tabIndex).toBe(0)
      expect(fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" })).toBe(false)
      expect(question().getByRole("radio", { checked: true })).toBe(green)
      expect(document.activeElement).toBe(green)
    } finally {
      store.stop()
    }
  })

  it("keeps focus on Send answer when a digit changes the pick from the footer", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "select", { title: "Pick a color", options: ["Red", "Blue"] }))))
      fireEvent.click(question().getByRole("radio", { name: "Red" }))
      const send = question().getByRole<HTMLButtonElement>("button", { name: "Send answer" })
      send.focus()
      expect(fireEvent.keyDown(send, { key: "2" })).toBe(false)
      expect(question().getByRole("radio", { checked: true })).toBe(question().getByRole("radio", { name: "Blue" }))
      expect(document.activeElement).toBe(send)
      await act(async () => { fireEvent.click(send) })
      expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields)).toEqual([
        { expected: host.key(SESSION), requestId: "q", answer: { value: "Blue" } },
      ])
    } finally {
      store.stop()
    }
  })

  it("selects and moves between radios with arrow keys, wrapping at each end", async () => {
    const { host } = await mount()
    const title = "Pick a color"
    act(() => host.say(...host.keep(SESSION, liveRequest("select", "select", { title, options: ["Red", "Blue", "Green"] }))))
    const group = within(question().getByRole("radiogroup", { name: title }))
    const red = group.getByRole("radio", { name: "Red", checked: false })
    const blue = group.getByRole("radio", { name: "Blue", checked: false })
    const green = group.getByRole("radio", { name: "Green", checked: false })
    expect(red.tabIndex).toBe(0)
    expect(blue.tabIndex).toBe(-1)
    red.focus()
    for (const [from, key, to] of [
      [red, "ArrowLeft", green],
      [green, "ArrowDown", red],
      [red, "ArrowRight", blue],
      [blue, "ArrowUp", red],
    ] as const) {
      expect(fireEvent.keyDown(from, { key })).toBe(false)
      expect(document.activeElement).toBe(to)
      expect(group.getByRole("radio", { checked: true })).toBe(to)
      expect(from.tabIndex).toBe(-1)
      expect(to.tabIndex).toBe(0)
    }
    expect(host.count("extension_ui_response")).toBe(0)
    await act(async () => { fireEvent.click(sendAnswer()) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields.answer)).toEqual([{ value: "Red" }])
  })

  it("clears a select pick when the user types their own answer", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, liveRequest("q", "select", { title: "Pick a color", options: ["Red"] }))))
    fireEvent.click(question().getByRole("radio", { name: "Red" }))
    const input = answerBox("Write your own answer")
    fireEvent.change(input, { target: { value: "A color of my own" } })
    expect(question().getByRole("radio", { name: "Red", checked: false })).toBeTruthy()
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields.answer)).toEqual([
      { value: "A color of my own" },
    ])
  })

  it.each([["Yes", true], ["No", false]] as const)("sends %s as a confirmation", async (label, confirmed) => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, liveRequest("q", "confirm", { title: "Proceed?", message: "This changes the plan." }))))
    const card = question()
    expect(card.getByText("Proceed?")).toBeTruthy()
    expect(card.getByText("This changes the plan.")).toBeTruthy()
    expect(card.queryByRole("textbox")).toBeNull()
    expect(sendAnswer().disabled).toBe(true)
    fireEvent.click(card.getByRole("radio", { name: label }))
    expect(card.getByRole("radio", { name: label, checked: true })).toBeTruthy()
    expect(host.count("extension_ui_response")).toBe(0)
    await act(async () => { fireEvent.click(sendAnswer()) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields.answer)).toEqual([{ confirmed }])
  })

  it("prefills the multiline editor and sends it with Enter", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, liveRequest("q", "editor", { title: "Edit plan", prefill: "First\nSecond" }))))
    const input = answerBox("Edit plan")
    expect(input).toBeInstanceOf(HTMLTextAreaElement)
    expect(input.value).toBe("First\nSecond")
    expect(sendAnswer().disabled).toBe(false)
    expect(fireEvent.keyDown(input, { key: "Enter", shiftKey: true })).toBe(true)
    expect(fireEvent.keyDown(input, { key: "Enter", isComposing: true })).toBe(true)
    expect(host.count("extension_ui_response")).toBe(0)
    fireEvent.change(input, { target: { value: "First\nRevised" } })
    await act(async () => { fireEvent.keyDown(input, { key: "Enter" }) })
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields.answer)).toEqual([
      { value: "First\nRevised" },
    ])
  })

  it("resizes the multiline editor for its prefill and subsequent edits", async () => {
    const { host, store } = await mount()
    let contentHeight = 68
    const scrollHeight = vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(function (this: Element) {
      return this.getAttribute("aria-label") === "Edit plan" ? contentHeight : 0
    })
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "editor", { title: "Edit plan", prefill: "First\nSecond\nThird" }))))
      const input = answerBox("Edit plan")
      expect(input.style.height).toBe("68px")
      contentHeight = 248
      fireEvent.change(input, { target: { value: "Expanded plan\n".repeat(11) } })
      expect(input.style.height).toBe("248px")
      contentHeight = 28
      fireEvent.change(input, { target: { value: "Short plan" } })
      expect(input.style.height).toBe("28px")
    } finally {
      scrollHeight.mockRestore()
      store.stop()
    }
  })

  it("cancels every rendered request, holds the card lock for the batch and leaves later arrivals untouched", async () => {
    const { host, store, box } = await mount()
    const expected = host.key(SESSION)
    const release = host.holdBack("extension_ui_response")
    try {
      act(() => host.say(...host.keep(SESSION,
        confirmRequest("first", "Proceed?"),
        liveRequest("second", "input", { title: "Name this palette" }),
      )))
      fireEvent.change(box, { target: { value: "Unsent prompt" } })
      const decline = captured.decline
      expect(decline).toBeTypeOf("function")
      act(() => host.say(...host.keep(SESSION, confirmRequest("later", "New request"))))
      await act(async () => decline?.())
      expect(question().getByText("New request")).toBeTruthy()
      expect(question().getByRole<HTMLButtonElement>("button", { name: "Don't answer" }).disabled).toBe(true)
      expect(host.commands.filter(({ kind }) => kind === "extension_ui_response")).toEqual([
        { session: SESSION, kind: "extension_ui_response", fields: { expected, requestId: "first", answer: { cancelled: true } } },
        { session: SESSION, kind: "extension_ui_response", fields: { expected, requestId: "second", answer: { cancelled: true } } },
      ])
      await act(async () => release())
      expect(question().getByRole<HTMLButtonElement>("button", { name: "Don't answer" }).disabled).toBe(false)
      expect(box.value).toBe("Unsent prompt")
    } finally {
      await act(async () => release())
      store.stop()
    }
  })

  it("cancels the remaining rendered requests if another client resolves the first", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, confirmRequest("first", "Proceed?"), confirmRequest("second", "Next question"))))
    const decline = captured.decline
    expect(decline).toBeTypeOf("function")
    act(() => host.say(host.resolving(SESSION, "first")))

    await act(async () => decline?.())
    expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields)).toEqual([
      { expected: host.key(SESSION), requestId: "second", answer: { cancelled: true } },
    ])
    expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
  })

  it("reports a rejected cancellation on the remaining question and allows retry", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, confirmRequest("first", "Proceed?"), confirmRequest("second", "Try again?"))))
    const request = host.request.bind(host)
    vi.spyOn(host, "request").mockImplementation((session, kind, fields) =>
      kind === "extension_ui_response" && fields.requestId === "second"
        ? Promise.reject({ kind: "command", message: "Cancellation rejected" })
        : request(session, kind, fields),
    )
    const decline = () => question().getByRole<HTMLButtonElement>("button", { name: "Don't answer" })
    await act(async () => { fireEvent.click(decline()) })
    expect(question().getByText("Try again?")).toBeTruthy()
    expect(question().getByRole("alert").textContent).toBe("Cancellation rejected")
    expect(decline().disabled).toBe(false)
    vi.mocked(host.request).mockRestore()
    await act(async () => { fireEvent.click(decline()) })
    expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
  })

  it.each(["before resolution", "while absent", "after reopening"] as const)(
    "discards a cancellation failure received %s when another client resolves the request",
    async (reply) => {
      const { host, store } = await mount()
      let rejectResponse!: (error: unknown) => void
      const rejected = new Promise<never>((_, reject) => { rejectResponse = reject })
      const send = host.request.bind(host)
      const requests = vi.spyOn(host, "request").mockImplementation((session, kind, fields) =>
        kind === "extension_ui_response" ? rejected : send(session, kind, fields),
      )
      try {
        act(() => host.say(...host.keep(SESSION, confirmRequest("q", "First question"))))
        fireEvent.click(question().getByRole("button", { name: "Don't answer" }))
        const reject = () => act(async () => rejectResponse({ kind: "command", message: "Cancellation rejected" }))
        if (reply === "before resolution") {
          await reject()
          expect(question().getByRole("alert").textContent).toBe("Cancellation rejected")
        }
        act(() => host.say(host.resolving(SESSION, "q")))
        expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
        if (reply === "while absent") await reject()
        act(() => host.say(...host.keep(SESSION, confirmRequest("q", "Reopened question"))))
        if (reply === "after reopening") await reject()
        expect(question().getByText("Reopened question")).toBeTruthy()
        expect(question().queryByRole("alert")).toBeNull()
      } finally {
        requests.mockRestore()
        store.stop()
      }
    },
  )

  it("shows each cancellation failure only on its own request while a successful resolution is delayed", async () => {
    const { host, store } = await mount()
    const request = host.request.bind(host)
    const held: Parameters<TestHost["say"]> = []
    const requests = vi.spyOn(host, "request").mockImplementation((session, kind, fields) => {
      if (kind === "extension_ui_response" && fields.requestId !== "first" && field(fields.answer, "cancelled") === true) {
        return Promise.reject({ kind: "command", message: `Could not cancel ${fields.requestId}` })
      }
      return request(session, kind, fields)
    })
    try {
      act(() => host.say(...host.keep(SESSION,
        confirmRequest("first", "First question"),
        confirmRequest("second", "Second question"),
        confirmRequest("third", "Third question"),
      )))
      const say = vi.spyOn(host, "say").mockImplementation((...items) => { held.push(...items) })
      const decline = () => question().getByRole<HTMLButtonElement>("button", { name: "Don't answer" })
      try {
        await act(async () => { fireEvent.click(decline()) })
      } finally {
        say.mockRestore()
      }
      expect(question().getByText("First question")).toBeTruthy()
      expect.soft(question().queryByRole("alert")).toBeNull()
      expect(decline().disabled).toBe(true)
      act(() => host.say(...held))
      expect(question().getByText("Second question")).toBeTruthy()
      expect(question().getByRole("alert").textContent).toBe("Could not cancel second")
      fireEvent.click(question().getByRole("radio", { name: "Yes" }))
      await act(async () => { fireEvent.click(sendAnswer()) })
      expect(question().getByText("Third question")).toBeTruthy()
      expect(question().getByRole("alert").textContent).toBe("Could not cancel third")
      expect(decline().disabled).toBe(false)
      requests.mockRestore()
      await act(async () => { fireEvent.click(decline()) })
      expect(host.commands.filter(({ kind }) => kind === "extension_ui_response").map(({ fields }) => fields.requestId)).toEqual(["first", "second", "third"])
      expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
    } finally {
      requests.mockRestore()
      store.stop()
    }
  })

  it("retains the answer lock when the next question is reopened before the reply", async () => {
    const host = new TestHost()
    host.run(SESSION)
    host.run("other")
    host.keep(SESSION, liveRequest("q", "input", { title: "Continue?" }), confirmRequest("q2", "Next question"))
    const store = host.createStore({ schedule: (flush) => flush() })
    const open = async (session: string) => store.selectSession(await store.openSession({ kind: "running", session }))
    await store.connect()
    await open(SESSION)
    const view = (sessionId: string) => <StoreProvider store={store}><SessionView sessionId={sessionId} /></StoreProvider>
    const mounted = render(view(SESSION))
    const release = host.holdBack("extension_ui_response")
    try {
      fireEvent.change(answerBox("Continue?"), { target: { value: "My answer" } })
      await act(async () => { fireEvent.click(sendAnswer()) })
      expect(host.count("extension_ui_response")).toBe(1)
      await act(() => open("other"))
      mounted.rerender(view("other"))
      await act(() => open(SESSION))
      mounted.rerender(view(SESSION))
      expect(question().getByText("Next question")).toBeTruthy()
      const yes = question().getByRole<HTMLButtonElement>("radio", { name: "Yes" })
      expect(yes.disabled).toBe(true)
      expect(question().getByRole<HTMLButtonElement>("button", { name: "Don't answer" }).disabled).toBe(true)
      await act(async () => release())
      expect(yes.disabled).toBe(false)
    } finally {
      await act(async () => release())
      store.stop()
    }
  })

  it("blocks a second answer before the host replies, while the composer can still queue a prompt", async () => {
    const { host, store, box } = await mount()
    const release = host.holdBack("accept:extension_ui_response")
    try {
      act(() => host.say(...host.keep(SESSION, { type: "agent_start" }, liveRequest("q", "input", { title: "Continue?" }))))
      const field = answerBox("Continue?")
      fireEvent.change(field, { target: { value: "Card answer" } })
      fireEvent.click(sendAnswer())
      expect(sendAnswer().disabled).toBe(true)
      fireEvent.keyDown(field, { key: "Enter" })
      fireEvent.change(box, { target: { value: "Follow-up" } })
      await act(async () => { fireEvent.keyDown(box, { key: "Enter" }) })
      expect(host.count("extension_ui_response")).toBe(1)
      expect(host.commands.find(({ kind }) => kind === "prompt")?.fields).toMatchObject({ streamingBehavior: "followUp", message: "Follow-up" })
    } finally {
      await act(async () => release())
      store.stop()
    }
  })

  it("keeps an accepted answer locked until the host resolves its question", async () => {
    const { host, store, box } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "input", { title: "Continue?" }))))
      const held: Parameters<TestHost["say"]> = []
      const say = vi.spyOn(host, "say").mockImplementation((...items) => { held.push(...items) })
      fireEvent.change(box, { target: { value: "Unsent prompt" } })
      fireEvent.change(answerBox("Continue?"), { target: { value: "My answer" } })
      await act(async () => { fireEvent.click(sendAnswer()) })
      say.mockRestore()
      expect(sendAnswer().disabled).toBe(true)
      fireEvent.keyDown(answerBox("Continue?"), { key: "Enter" })
      expect(host.count("extension_ui_response")).toBe(1)
      act(() => host.say(...held))
      expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
      expect(box.value).toBe("Unsent prompt")
    } finally {
      store.stop()
    }
  })

  it("unlocks an already-resolved answer after both its event and its delayed rejection", async () => {
    const { host, store } = await mount()
    const release = host.holdBack("accept:extension_ui_response")
    try {
      act(() => host.say(...host.keep(SESSION, confirmRequest("q", "Continue?"), confirmRequest("next", "Next question"))))
      fireEvent.click(question().getByRole("radio", { name: "Yes" }))
      fireEvent.click(sendAnswer())
      act(() => host.say(host.resolving(SESSION, "q")))
      expect(question().getByText("Next question")).toBeTruthy()
      const no = question().getByRole<HTMLButtonElement>("radio", { name: "No" })
      expect(no.disabled).toBe(true)
      await act(async () => release())
      expect(screen.queryByRole("alert")).toBeNull()
      expect(no.disabled).toBe(false)
    } finally {
      await act(async () => release())
      store.stop()
    }
  })

  it("refocuses a rejected card answer after the lock and keeps it available to retry", async () => {
    const { host, store } = await mount()
    const value = "  Keep my answer  "
    let reject: (error: unknown) => void = () => {}
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "input", { title: "Continue?" }))))
      const request = vi.spyOn(host, "request").mockImplementationOnce(() => new Promise((_, fail) => { reject = fail }))
      const input = answerBox("Continue?")
      fireEvent.change(input, { target: { value } })
      input.focus()
      const submit = () => act(async () => { fireEvent.keyDown(input, { key: "Enter" }) })
      await submit()
      expect(input.disabled).toBe(true)
      input.blur()
      expect(document.activeElement).toBe(document.body)
      await act(async () => reject({ kind: "command", message: "Answer rejected" }))
      expect(request).toHaveBeenCalledWith(SESSION, "extension_ui_response", {
        expected: host.key(SESSION), requestId: "q", answer: { value },
      })
      expect(input.value).toBe(value)
      expect(question().getByRole("alert").textContent).toBe("Answer rejected")
      expect(document.activeElement).toBe(input)
      await submit()
      expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
    } finally {
      store.stop()
    }
  })

  it("keeps rendered answer and cancellation handlers from answering a stale key", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, confirmRequest("q", "Question A"))))
      fireEvent.click(question().getByRole("radio", { name: "Yes" }))
      const { answer, decline } = captured
      expect(answer).toBeTypeOf("function")
      expect(decline).toBeTypeOf("function")
      await act(async () => host.switchFile(SESSION, "/new.jsonl"))
      act(() => host.say(...host.keep(SESSION, confirmRequest("q", "Question B"))))
      await act(async () => { answer?.(); decline?.() })
      expect(host.count("extension_ui_response")).toBe(0)
      expect(question().getByText("Question B")).toBeTruthy()
      expect(question().queryByRole("alert")).toBeNull()
    } finally {
      store.stop()
    }
  })

  it.each(["prompt", "follow_up", "steer"] as const)("uses normal composer %s while a select question is open", async (mode) => {
    const { host, box } = await mount()
    act(() => host.say(...host.keep(SESSION, ...(mode === "prompt" ? [] : [{ type: "agent_start" }]),
      liveRequest("q", "select", { title: "Pick a color", options: ["Red"] }),
    )))
    const hint = document.getElementById(box.getAttribute("aria-describedby")!)?.textContent
    expect(hint).toContain(mode === "prompt" ? "Enter sends the message" : "Enter queues the message")
    fireEvent.change(box, { target: { value: "Next task" } })
    await act(async () => { fireEvent.keyDown(box, { key: "Enter", ctrlKey: mode === "steer" }) })
    expect(host.count("extension_ui_response")).toBe(0)
    expect(host.commands.filter(({ kind }) => kind === "prompt").map(({ fields }) => fields)).toEqual([
      { expected: host.key(SESSION), streamingBehavior: mode === "steer" ? "steer" : "followUp", message: "Next task" },
    ])
    expect(question().getByText("Pick a color")).toBeTruthy()
  })

  it("removes the visible question when another client resolves it", async () => {
    const { host } = await mount()
    act(() => host.say(...host.keep(SESSION, confirmRequest("q", "Open question"))))
    expect(question().getByText("Open question")).toBeTruthy()
    await act(() => host.request(SESSION, "extension_ui_response", {
      expected: host.key(SESSION), requestId: "q", answer: { confirmed: true },
    }))
    expect(screen.queryByRole("dialog", { name: "Pixy asks" })).toBeNull()
  })

  it.each([true, false])("shows Waiting for you when requestedAt is present = %s", async (timed) => {
    vi.useFakeTimers()
    const now = 1_700_000_000_000
    vi.setSystemTime(now)
    const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
    const { host, store } = await mount([userMessage("Finished turn", 1), assistantMessage("Done", 2)])
    try {
      act(() => host.say(...host.keep(SESSION, { type: "agent_start" }, messageStart(userMessage("Active turn", 3)),
        confirmRequest("q", "Continue?", timed ? { requestedAt: now - 62_000 } : {}),
      )))

      const transcript = within(screen.getByRole("region", { name: "Conversation" }))
      const header = transcript.getByText("Waiting for you").closest('[role="status"]')!
      expect(header.textContent).toBe(timed ? "Waiting for you1m" : "Waiting for you")
      expect(transcript.queryByText("Working")).toBeNull()
      expect(transcript.getByText("Worked")).toBeTruthy()

      act(() => vi.advanceTimersByTime(60_000))
      expect(header.textContent).toBe(timed ? "Waiting for you2m" : "Waiting for you")

      await act(() => host.request(SESSION, "extension_ui_response", {
        expected: host.key(SESSION), requestId: "q", answer: { confirmed: true },
      }))
      expect(transcript.queryByText("Waiting for you")).toBeNull()
      expect(transcript.getByText("Working")).toBeTruthy()
    } finally {
      cleanup()
      store.stop()
      height.mockRestore()
      vi.useRealTimers()
    }
  })

  it("keeps the waiting status and its time separate from the button that toggles turn steps", async () => {
    vi.useFakeTimers()
    const now = 1_700_000_000_000
    vi.setSystemTime(now)
    const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(500)
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, { type: "agent_start" }, messageStart(userMessage("Run the check", 1)),
        toolEnd("check", "bash", { content: [] }), messageEnd(assistantMessage("Ready for approval", 2)),
        confirmRequest("q", "Continue?", { requestedAt: now - 62_000 }),
      )))
      const transcript = within(screen.getByRole("region", { name: "Conversation" }))
      const status = transcript.getByText("Waiting for you").closest('[role="status"]')!
      expect.soft(status.textContent).toBe("Waiting for you1m")
      expect.soft(status.closest("button")).toBeNull()
      const show = transcript.getByRole("button", { name: "Show turn steps" })
      expect(show.getAttribute("aria-expanded")).toBe("false")
      fireEvent.click(show)
      const hide = transcript.getByRole("button", { name: "Hide turn steps" })
      expect(hide.getAttribute("aria-expanded")).toBe("true")
      expect(transcript.getByText("Waiting for you").closest('[role="status"]')).toBe(status)
    } finally {
      cleanup()
      store.stop()
      height.mockRestore()
      vi.useRealTimers()
    }
  })

  it("shows the question and answer controls inside the dialog", async () => {
    const { host, store } = await mount()
    try {
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "select", { title: "Pick a color", options: ["Red"] }))))
      const card = question()
      expect(card.getByRole("heading", { name: "Pixy asks" })).toBeTruthy()
      expect(card.getByRole("radiogroup", { name: "Pick a color" })).toBeTruthy()
      expect(card.queryByText("Or answer in the composer.")).toBeNull()
    } finally {
      store.stop()
    }
  })

  it("places the question body and footer above the multiline composer", async () => {
    const { host, store, box } = await mount()
    const width = vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(342)
    try {
      const title = "A lengthy question that wraps across many lines. ".repeat(30).trim()
      act(() => host.say(...host.keep(SESSION, liveRequest("q", "select", { title, options: ["Red", "Blue"] }))))
      fireEvent.change(box, { target: { value: Array.from({ length: 12 }, (_, line) => `Draft line ${line}`).join("\n") } })
      expect(box.closest("[data-multiline]")?.getAttribute("data-multiline")).toBe("true")
      const card = screen.getByRole("dialog", { name: "Pixy asks" })
      const composer = box.closest("[data-slot=composer]")!
      const dock = composer.closest("[data-slot=session-dock]")
      expect(dock).not.toBeNull()
      expect(dock!.parentElement).toBe(screen.getByRole("main"))
      expect(card.nextElementSibling).toBe(composer)
      const body = question().getByText(title).closest("[data-slot=question-card-body]")
      expect(body).not.toBeNull()
      const footer = sendAnswer().closest("[data-slot=question-card-footer]")
      expect(footer).not.toBeNull()
      expect(body!.nextElementSibling).toBe(footer)
      expect(within(footer as HTMLElement).getByRole("button", { name: "Don't answer" })).toBeTruthy()
    } finally {
      width.mockRestore()
      store.stop()
    }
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
