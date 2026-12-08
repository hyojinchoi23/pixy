import { useEffect, useState } from "react"
import { createBridge } from "@/bridge"
import { TooltipProvider } from "@/components/ui/tooltip"
import { openMarkdownLinksWith } from "@/session/externalLinks"
import { SessionView } from "@/session/SessionView"
import { Shell } from "@/shell/Shell"
import { PixyStore, StoreProvider } from "@/store"

function renderSession(sessionId: string | null, onOpenPanel: () => void) {
  return <SessionView sessionId={sessionId} onOpenPanel={onOpenPanel} />
}

export function App() {
  const [kit] = useState(createBridge)
  const [store] = useState(() => new PixyStore({ bridge: kit.bridge }))

  useEffect(() => {
    void store.connect()
    return () => store.stop()
  }, [store])

  useEffect(() => openMarkdownLinksWith(document, kit.openUrl), [kit])

  return (
    <StoreProvider store={store}>
      <TooltipProvider>
        <Shell windowControls={kit.windowControls} renderSession={renderSession} />
      </TooltipProvider>
    </StoreProvider>
  )
}
