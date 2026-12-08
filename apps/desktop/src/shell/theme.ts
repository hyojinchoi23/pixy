import { useLayoutEffect, useSyncExternalStore } from "react"

export type Theme = "light" | "dark"

const DARK_QUERY = "(prefers-color-scheme: dark)"

function subscribe(listener: () => void): () => void {
  const query = window.matchMedia(DARK_QUERY)
  query.addEventListener("change", listener)
  return () => query.removeEventListener("change", listener)
}

function read(): Theme {
  return window.matchMedia(DARK_QUERY).matches ? "dark" : "light"
}

export function useSystemTheme(): Theme {
  const theme = useSyncExternalStore(subscribe, read)
  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme
  }, [theme])
  return theme
}
