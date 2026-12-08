import { createContext, useContext } from "react"

const RowMemoryContext = createContext<Map<string, boolean> | null>(null)

export const RowMemoryProvider = RowMemoryContext.Provider

export function useRowMemory(): Map<string, boolean> | null {
  return useContext(RowMemoryContext)
}
