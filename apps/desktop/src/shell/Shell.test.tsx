import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import { FixtureBridge, fixtureWindowControls } from "@/bridge/fixture"
import { TooltipProvider } from "@/components/ui/tooltip"
import { SessionView } from "@/session/SessionView"
import { keys, PixyStore, StoreProvider } from "@/store"
import { confirmRequest, TestHost, userMessage } from "@/store/testHost"
import { measuredItems } from "@/store/wireFixtures"
import { Shell } from "./Shell"

function stubWindowWidth(width: number) {
  vi.stubGlobal("matchMedia", (query: string) => {
    const min = /min-width: (\d+)px/.exec(query)
    return { matches: min !== null && width >= Number(min[1]), media: query, addEventListener: () => {}, removeEventListener: () => {} }
  })
}

async function mount(width: number, connectedBeforeMount = false) {
  stubWindowWidth(width)
  window.localStorage.clear()
  const bridge = new FixtureBridge({ itemDelayMs: 0 })
  const listSessions = vi.spyOn(bridge, "listSessions")
  const listStored = vi.spyOn(bridge, "listStored")
  const store = new PixyStore({ bridge, schedule: (flush) => flush() })
  if (connectedBeforeMount) await store.connect()
  const listed = new Promise<void>((resolve) => {
    const stop = store.subscribe(keys.stored, () => {
      stop()
      resolve()
    })
  })
  render(
    <StoreProvider store={store}>
      <TooltipProvider>
        <Shell windowControls={fixtureWindowControls} renderSession={(sessionId) => <output data-testid="session">{sessionId ?? "none"}</output>} />
      </TooltipProvider>
    </StoreProvider>,
  )
  await act(() => connectedBeforeMount ? listed : store.connect())
  return { bridge, store, listSessions, listStored }
}

describe("Shell", () => {
  afterEach(() => {
    cleanup()
    vi.unstubAllGlobals()
  })

  it("lists the stored sessions and opens the pressed one in the session column", async () => {
    const { bridge } = await mount(1440)
    expect(screen.getByTestId("session").textContent).toBe("none")

    const row = screen.getByText("Fix the broken nav links on the docs page.").closest("button")!
    await act(async () => { fireEvent.click(row) })

    expect(screen.getByRole("heading", { level: 1 }).textContent).toContain("Fix the broken nav links on the docs page.")
    expect(bridge.createdSessions).toHaveLength(1)
    expect(screen.getByTestId("session").textContent).toBe(bridge.createdSessions[0])
    expect(row.getAttribute("aria-current")).toBe("true")
    expect(screen.getByRole("meter", { name: "Context used" }).getAttribute("aria-valuetext")).toBe("<1% used, 189 of 128k tokens")
  })

  it.each([false, true])("loads each list once when connected before Shell mount is %s", async (beforeMount) => {
    const { listSessions, listStored } = await mount(1440, beforeMount)
    expect(listSessions).toHaveBeenCalledTimes(1)
    expect(listStored).toHaveBeenCalledTimes(1)
    expect(screen.getByText("Run echo hi and tell me the result.")).toBeTruthy()
  })

  it("shows a session that was already running once, on its stored row, and opens it without starting another", async () => {
    const { bridge } = await mount(1440)
    const rows = screen.getAllByText("Run echo hi and tell me the result.")
    expect(rows).toHaveLength(1)
    expect(screen.queryByText("Running session")).toBeNull()

    await act(async () => { fireEvent.click(rows[0]) })

    expect(screen.getByRole("heading", { level: 1 }).textContent).toContain("Run echo hi and tell me the result.")
    expect(screen.getByTestId("session").textContent).toBe(bridge.demoSession)
    expect(bridge.createdSessions).toEqual([])
  })

  it("shows a failure the bridge reports outside a user action, such as a quit that could not stop the sessions", async () => {
    const { store } = await mount(1440)
    const message = "Pixy serve did not stop the sessions in time, so Pixy stayed open."

    act(() => store.receive(measuredItems([{ kind: "failure", error: { kind: "timeout", message } }])))

    expect(screen.getByRole("alert").textContent).toContain(message)
  })

  it("lists the sessions when the store connected before the window mounted", async () => {
    await mount(1440, true)
    expect(screen.getByText("Fix the broken nav links on the docs page.").closest("button")).not.toBeNull()
    expect(screen.queryByRole("status", { name: "Loading sessions" })).toBeNull()
  })

  it("covers the session with the sidebar below 880px and returns to it on Escape", async () => {
    await mount(480)
    const sidebar = screen.getByRole("navigation", { name: "Sessions" })
    const column = document.querySelector("[data-slot=session-column]")
    expect(sidebar.getAttribute("data-open")).toBe("false")
    expect(column?.hasAttribute("inert")).toBe(false)

    fireEvent.click(screen.getByRole("button", { name: "Toggle sidebar" }))
    expect(sidebar.getAttribute("data-open")).toBe("true")
    expect(column?.hasAttribute("inert")).toBe(true)

    fireEvent.keyDown(window, { key: "Escape" })
    expect(sidebar.getAttribute("data-open")).toBe("false")
    expect(column?.hasAttribute("inert")).toBe(false)
  })
  it("marks a background session unread on settlement, then clears the mark when opened", async () => {
    const { bridge } = await mount(1440)
    const session = bridge.demoSession
    const row = screen.getByText("Run echo hi and tell me the result.").closest("button")!
    expect(row.querySelector('[aria-label="Finished, unread"]')).toBeNull()

    await act(async () => {
      bridge.publish(session, { type: "agent_start" }, { type: "agent_settled" })
    })
    expect(row.querySelector('[aria-label="Finished, unread"]')).not.toBeNull()

    await act(async () => { fireEvent.click(row) })
    expect(screen.getByTestId("session").textContent).toBe(session)
    expect(row.querySelector('[aria-label="Finished, unread"]')).toBeNull()
    await act(async () => {
      bridge.publish(session, { type: "agent_settled" })
    })
    expect(row.querySelector('[aria-label="Finished, unread"]')).toBeNull()
  })

  it("closes the Working flyout on an outside click or when a session opens", async () => {
    vi.useFakeTimers()
    const { bridge, store } = await mount(480)
    try {
      await act(async () => bridge.publish(bridge.demoSession, { type: "agent_start" }))
      const trigger = screen.getByRole("button", { name: "Working, 1" })
      fireEvent.click(trigger)
      expect(screen.getByRole("dialog")).toBeTruthy()
      act(() => vi.advanceTimersByTime(0))
      await act(async () => {
        fireEvent.pointerDown(document.body, { button: 0 })
        fireEvent.click(document.body)
      })
      expect(screen.queryByRole("dialog")).toBeNull()

      fireEvent.click(trigger)
      const row = within(screen.getByRole("dialog")).getByRole("button", { name: /Run echo hi/ })
      await act(async () => { fireEvent.click(row) })
      expect(screen.getByTestId("session").textContent).toBe(bridge.demoSession)
      expect(screen.queryByRole("dialog")).toBeNull()
    } finally {
      cleanup()
      store.stop()
      vi.useRealTimers()
    }
  })

  it.each(["rail flyout", "Needs you", "Workspaces"])("docks the pending question when opened from %s", async (source) => {
    stubWindowWidth(source === "rail flyout" ? 480 : 1440)
    window.localStorage.clear()
    vi.stubGlobal("ResizeObserver", class {
      observe() {}
      unobserve() {}
      disconnect() {}
    })
    const host = new TestHost()
    host.run("ask", { sessionName: "Question session" })
    host.remember("ask", ...Array.from({ length: 50 }, (_, index) => userMessage(`Message ${index}`, index + 1)))
    host.keep("ask", confirmRequest("q1", "Proceed?"))
    const store = host.createStore({ schedule: (flush) => flush() })
    const positions = new WeakMap<HTMLElement, number>()
    const viewport = 300
    const historyHeight = 3500
    const height = vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(viewport)
    const extent = vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.getAttribute("aria-label") === "Conversation" ? historyHeight : 0
    })
    const top = vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: HTMLElement) {
      return positions.get(this) ?? 0
    })
    const scroll = vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: HTMLElement, position) {
      positions.set(this, Math.min(position, Math.max(0, this.scrollHeight - this.clientHeight)))
    })
    try {
      await store.connect()
      await act(async () => render(
        <StoreProvider store={store}>
          <TooltipProvider>
            <Shell windowControls={fixtureWindowControls} renderSession={(sessionId, onOpenPanel) => (
              <SessionView sessionId={sessionId} onOpenPanel={onOpenPanel} />
            )} />
          </TooltipProvider>
        </StoreProvider>,
      ))
      const open = async () => {
        if (source === "rail flyout") fireEvent.click(screen.getByRole("button", { name: "Needs you, 1" }))
        const list = source === "rail flyout" ? screen.getByRole("dialog", { name: "" }) : screen.getByRole("region", { name: source })
        await act(async () => { fireEvent.click(within(list).getByRole("button", { name: /Question session/ })) })
      }

      await open()
      const transcript = screen.getByRole("region", { name: "Conversation" })
      const card = screen.getByRole("dialog", { name: "Pixy asks" })
      const composer = screen.getByRole("textbox", { name: "Message Pixy" }).closest('[data-slot="composer"]')
      expect(card.textContent).toContain("Proceed?")
      expect(card.nextElementSibling).toBe(composer)
      expect(transcript.contains(card)).toBe(false)
      expect(screen.getAllByRole("dialog")).toEqual([card])
      expect(transcript.scrollTop).toBe(historyHeight - viewport)

      fireEvent.scroll(transcript)
      act(() => host.say(...host.keep("ask", confirmRequest("q2", "Another question"))))
      expect(transcript.scrollTop).toBe(historyHeight - viewport)
      expect(within(card).getByText("1/2")).toBeTruthy()

      transcript.scrollTop = 100
      fireEvent.scroll(transcript)
      act(() => host.say(...host.keep("ask", confirmRequest("q3", "Third question"))))
      expect(within(card).getByText("1/3")).toBeTruthy()
      await open()
      expect(transcript.scrollTop).toBe(100)
    } finally {
      cleanup()
      store.stop()
      height.mockRestore()
      extent.mockRestore()
      top.mockRestore()
      scroll.mockRestore()
    }
  })

  it("shows the selected session as waiting in the title bar while the host is still running it", async () => {
    const { store } = await mount(1440)
    try {
      const list = screen.getByRole("region", { name: "Needs you" })
      await act(async () => { fireEvent.click(within(list).getByRole("button", { name: /Wire Codex OAuth refresh/ })) })
      expect(store.turn("demo-waiting").kind).toBe("working")
      const titleBar = within(screen.getByRole("banner"))
      expect(titleBar.getByLabelText("Waiting for you")).toBeTruthy()
      expect(titleBar.queryByLabelText("Running")).toBeNull()
    } finally {
      store.stop()
    }
  })

})
