import { useCallback, useSyncExternalStore } from "react"
import { keys, useStore, type TranscriptItem } from "@/store"

const unsubscribed = () => {}

export function useItemValue<T>(session: string, id: string | null, select: (item: TranscriptItem | undefined) => T): T {
  const store = useStore()
  const subscribe = useCallback(
    (listener: () => void) => (id === null ? unsubscribed : store.subscribe(keys.message(session, id), listener)),
    [store, session, id],
  )
  return useSyncExternalStore(subscribe, () => select(id === null ? undefined : store.message(session, id)))
}
