import { renderHook } from "@testing-library/react"
import { describe, expect, it, vi } from "vitest"
import { DEFAULT_PREFS, resolveLayout, setPanel, setSidebar, showSession, useShellLayout, type LayoutState } from "./layout"

const fresh: LayoutState = { prefs: DEFAULT_PREFS, narrowView: "session" }

describe("window layout", () => {
  it.each([
    { width: 879, narrow: true, sidebarOpen: false, panelOpen: false },
    { width: 880, narrow: false, sidebarOpen: true, panelOpen: false },
    { width: 1179, narrow: false, sidebarOpen: true, panelOpen: false },
    { width: 1180, narrow: false, sidebarOpen: true, panelOpen: true },
  ])("uses the specified sidebar and panel defaults at $width px", ({ width, ...expected }) => {
    window.localStorage.clear()
    vi.stubGlobal("matchMedia", (query: string) => {
      const min = /min-width: (\d+)px/.exec(query)
      return { matches: min !== null && width >= Number(min[1]), addEventListener() {}, removeEventListener() {} }
    })
    try {
      const { result, unmount } = renderHook(useShellLayout)
      expect(result.current).toMatchObject(expected)
      unmount()
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it("keeps the side panel as the user left it across widths of 880px and more", () => {
    const closed = setPanel("wide", fresh, false)
    expect(resolveLayout("wide", closed).panelOpen).toBe(false)
    const opened = setPanel("medium", fresh, true)
    expect(resolveLayout("medium", opened).panelOpen).toBe(true)
    expect(resolveLayout("wide", opened).panelOpen).toBe(true)
  })

  it("collapses the sidebar to the rail at 880px and wider only when the user asks", () => {
    const rail = setSidebar("wide", fresh, false)
    expect(resolveLayout("wide", rail).sidebarOpen).toBe(false)
    expect(resolveLayout("medium", rail).sidebarOpen).toBe(false)
  })

  it("covers the session with one part at a time below 880px and leaves the saved choices alone", () => {
    const sidebar = setSidebar("narrow", fresh, true)
    expect(resolveLayout("narrow", sidebar)).toEqual({ narrow: true, sidebarOpen: true, panelOpen: false })
    const panel = setPanel("narrow", sidebar, true)
    expect(resolveLayout("narrow", panel)).toEqual({ narrow: true, sidebarOpen: false, panelOpen: true })
    expect(panel.prefs).toEqual(DEFAULT_PREFS)
    expect(resolveLayout("narrow", showSession(panel))).toEqual({ narrow: true, sidebarOpen: false, panelOpen: false })
  })
})
