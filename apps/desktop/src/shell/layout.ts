import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from "react"

export const WINDOW_WIDE = 880
export const WINDOW_PANEL = 1180

export type WidthClass = "narrow" | "medium" | "wide"

export type NarrowView = "session" | "sidebar" | "panel"

export type LayoutPrefs = { sidebarOpen: boolean; panelOpen: boolean | null }

export type LayoutState = { prefs: LayoutPrefs; narrowView: NarrowView }

export type Layout = { narrow: boolean; sidebarOpen: boolean; panelOpen: boolean }

export const DEFAULT_PREFS: LayoutPrefs = { sidebarOpen: true, panelOpen: null }

export function resolveLayout(width: WidthClass, state: LayoutState): Layout {
  if (width === "narrow") {
    return { narrow: true, sidebarOpen: state.narrowView === "sidebar", panelOpen: state.narrowView === "panel" }
  }
  return { narrow: false, sidebarOpen: state.prefs.sidebarOpen, panelOpen: state.prefs.panelOpen ?? width === "wide" }
}

export function setSidebar(width: WidthClass, state: LayoutState, open: boolean): LayoutState {
  if (width === "narrow") return { ...state, narrowView: open ? "sidebar" : "session" }
  return { ...state, prefs: { ...state.prefs, sidebarOpen: open } }
}

export function setPanel(width: WidthClass, state: LayoutState, open: boolean): LayoutState {
  if (width === "narrow") return { ...state, narrowView: open ? "panel" : "session" }
  return { ...state, prefs: { ...state.prefs, panelOpen: open } }
}

export function showSession(state: LayoutState): LayoutState {
  return state.narrowView === "session" ? state : { ...state, narrowView: "session" }
}

const SIDEBAR_KEY = "pixy.shell.sidebar"
const PANEL_KEY = "pixy.shell.panel"

function readPrefs(): LayoutPrefs {
  try {
    const sidebar = window.localStorage.getItem(SIDEBAR_KEY)
    const panel = window.localStorage.getItem(PANEL_KEY)
    return {
      sidebarOpen: sidebar === null ? DEFAULT_PREFS.sidebarOpen : sidebar === "open",
      panelOpen: panel === "open" ? true : panel === "closed" ? false : null,
    }
  } catch (error) {
    console.warn("Pixy could not read the saved window layout.", error)
    return DEFAULT_PREFS
  }
}

function writePrefs(prefs: LayoutPrefs): void {
  try {
    window.localStorage.setItem(SIDEBAR_KEY, prefs.sidebarOpen ? "open" : "rail")
    if (prefs.panelOpen === null) window.localStorage.removeItem(PANEL_KEY)
    else window.localStorage.setItem(PANEL_KEY, prefs.panelOpen ? "open" : "closed")
  } catch (error) {
    console.warn("Pixy could not save the window layout.", error)
  }
}

function widthQueries(): MediaQueryList[] {
  return [window.matchMedia(`(min-width: ${WINDOW_WIDE}px)`), window.matchMedia(`(min-width: ${WINDOW_PANEL}px)`)]
}

function subscribeWidth(listener: () => void): () => void {
  const queries = widthQueries()
  for (const query of queries) query.addEventListener("change", listener)
  return () => {
    for (const query of queries) query.removeEventListener("change", listener)
  }
}

function readWidth(): WidthClass {
  const [wide, panel] = widthQueries()
  if (panel.matches) return "wide"
  return wide.matches ? "medium" : "narrow"
}

export function useWidthClass(): WidthClass {
  return useSyncExternalStore(subscribeWidth, readWidth)
}

export type ShellLayout = Layout & {
  setSidebar: (open: boolean) => void
  setPanel: (open: boolean) => void
  showSession: () => void
}

export function useShellLayout(): ShellLayout {
  const width = useWidthClass()
  const [state, setState] = useState<LayoutState>(() => ({ prefs: readPrefs(), narrowView: "session" }))
  const { prefs } = state

  useEffect(() => {
    if (width !== "narrow") setState(showSession)
  }, [width])

  useEffect(() => writePrefs(prefs), [prefs])

  const openSidebar = useCallback((open: boolean) => setState((current) => setSidebar(width, current, open)), [width])
  const openPanel = useCallback((open: boolean) => setState((current) => setPanel(width, current, open)), [width])
  const returnToSession = useCallback(() => setState(showSession), [])

  return useMemo(
    () => ({ ...resolveLayout(width, state), setSidebar: openSidebar, setPanel: openPanel, showSession: returnToSession }),
    [width, state, openSidebar, openPanel, returnToSession],
  )
}
