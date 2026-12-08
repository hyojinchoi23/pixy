import "./shell.css"
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react"
import type { WindowControls } from "@/bridge"
import type { StoredSession } from "@/bridge/types"
import { cn } from "@/lib/utils"
import {
  useConnection,
  useNeedsYou,
  useSessionList,
  useSessionMeta,
  useStore,
  useStoredGroups,
  useTurnStatus,
  useUnreadDone,
  type SessionTarget,
} from "@/store"
import { firstLine, storedTitle, workspaceName } from "./format"
import { useShellLayout } from "./layout"
import { OpenFolderDialog } from "./OpenFolderDialog"
import { errorMessage, useFirstUserText, useListsLoaded, useSessionRouter, useWorkingSessions } from "./sessions"
import { ShellNotices } from "./ShellNotices"
import { Sidebar } from "./Sidebar"
import { buildSidebarModel } from "./sidebar-model"
import type { ListState } from "./SidebarLists"
import { SidePanel } from "./SidePanel"
import { TitleBar, type TitleBarTitle } from "./TitleBar"
import { useSystemTheme } from "./theme"

const NO_SESSION = ""

function useSelected(selected: string | null, stored: StoredSession | null, waiting: boolean): { cwd: string | null; title: TitleBarTitle } {
  const session = selected ?? NO_SESSION
  const cwd = useSessionMeta(session, (meta) => meta.cwd)
  const turn = useTurnStatus(session)
  const asked = useFirstUserText(session)
  if (selected === null) return { cwd: null, title: { open: false, workspace: null, name: "Pixy", status: "idle" } }
  const name = stored !== null ? storedTitle(stored) : firstLine(asked ?? "") || "New session"
  const status = waiting ? "needs" : turn.kind === "working" ? "working" : "idle"
  return { cwd, title: { open: true, workspace: cwd === null ? null : workspaceName(cwd), name, status } }
}

export function Shell({
  windowControls,
  renderSession,
}: {
  windowControls: WindowControls
  renderSession: (sessionId: string | null, openPanel: () => void) => ReactNode
}) {
  useSystemTheme()
  const store = useStore()
  const layout = useShellLayout()
  const [routing, router] = useSessionRouter()
  const fail = useCallback((error: unknown) => router.report(errorMessage(error)), [router])
  useEffect(() => store.onFailure(fail), [store, fail])
  const connection = useConnection()
  const listsLoaded = useListsLoaded(fail)
  const sessions = useSessionList()
  const groups = useStoredGroups()
  const needsYou = useNeedsYou()
  const unreadDone = useUnreadDone()
  const [folderOpen, setFolderOpen] = useState(false)
  const [searchRequest, setSearchRequest] = useState(0)

  const candidates = useMemo(() => sessions.filter((summary) => summary.state === "running").map((summary) => summary.session), [sessions])
  const working = useWorkingSessions(candidates)
  const model = useMemo(
    () => buildSidebarModel({ sessions, groups, links: routing.links, needsYou, working, unreadDone, selected: routing.selected }),
    [sessions, groups, routing.links, needsYou, working, unreadDone, routing.selected],
  )
  const selectedStored = useMemo(() => {
    for (const workspace of model.workspaces) {
      for (const entry of workspace.entries) if (entry.active) return entry.stored
    }
    return null
  }, [model])
  const { cwd, title } = useSelected(routing.selected, selectedStored, routing.selected !== null && needsYou.has(routing.selected))

  const { platform } = windowControls
  const commandKey = platform === "macos" || (platform === "web" && /Mac/i.test(navigator.userAgent))
  const connected = connection.status === "connected"
  const disconnected = connection.status === "failed" || connection.status === "closed" || connection.status === "reconnecting"
  const lists: ListState = listsLoaded ? "ready" : disconnected ? "unavailable" : "loading"
  const covered = layout.narrow && (layout.sidebarOpen || layout.panelOpen)
  const { setSidebar, setPanel, showSession } = layout

  const openPanel = useCallback(() => setPanel(true), [setPanel])
  const expandSidebar = useCallback(() => setSidebar(true), [setSidebar])
  const requestSearch = useCallback(() => {
    setSidebar(true)
    setSearchRequest((request) => request + 1)
  }, [setSidebar])
  const openSession = useCallback(
    (target: SessionTarget) => {
      showSession()
      void router.open(target)
    },
    [router, showSession],
  )
  const createIn = useCallback(
    async (folder: string) => {
      const message = await router.create(folder)
      if (message === null) showSession()
      return message
    },
    [router, showSession],
  )
  const newSession = useCallback(async () => {
    if (cwd === null) {
      setFolderOpen(true)
      return
    }
    const message = await createIn(cwd)
    if (message !== null) router.report(message)
  }, [cwd, createIn, router])

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return
      if (event.key === "Escape") {
        if (covered) showSession()
        return
      }
      if (event.key.toLowerCase() !== "k" || event.altKey || event.shiftKey) return
      if (commandKey ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey) return
      event.preventDefault()
      requestSearch()
    }
    window.addEventListener("keydown", onKeyDown)
    return () => window.removeEventListener("keydown", onKeyDown)
  }, [covered, commandKey, requestSearch, showSession])

  return (
    <div
      data-slot="shell"
      data-platform={platform}
      className="flex h-dvh min-w-(--shell-min) flex-col overflow-hidden bg-background font-sans text-foreground"
    >
      <TitleBar
        controls={windowControls}
        layout={layout}
        title={title}
        onToggleSidebar={() => setSidebar(!layout.sidebarOpen)}
        onTogglePanel={() => setPanel(!layout.panelOpen)}
        onQuitAndStop={() => void store.quitAndStopSessions().catch(fail)}
        onFail={fail}
      />
      <ShellNotices connection={connection} error={routing.error} onConnect={() => void store.connect()} onDismiss={() => router.dismissError()} />
      <div className="relative flex min-h-0 flex-1">
        <div aria-hidden="true" className={cn("shrink-0", layout.sidebarOpen && !layout.narrow ? "w-(--shell-sidebar)" : "w-(--shell-rail)")} />
        <Sidebar
          open={layout.sidebarOpen}
          covers={covered && layout.sidebarOpen}
          commandKey={commandKey}
          lists={lists}
          model={model}
          routing={routing}
          canCreate={connected}
          searchRequest={searchRequest}
          onOpen={openSession}
          onNewSession={() => void newSession()}
          onOpenFolder={() => setFolderOpen(true)}
          onExpand={expandSidebar}
          onSearch={requestSearch}
        />
        <div data-slot="session-column" inert={covered} className="flex h-full min-w-0 flex-1 flex-col">
          {renderSession(routing.selected, openPanel)}
        </div>
        {layout.panelOpen && !layout.narrow && (
          <SidePanel session={routing.selected} className="w-(--shell-side-panel) shrink-0 border-l border-border" />
        )}
        {layout.panelOpen && layout.narrow && (
          <div className="absolute inset-y-0 right-0 left-(--shell-rail) z-10 flex border-l border-sidebar-border">
            <SidePanel session={routing.selected} className="w-full" />
          </div>
        )}
      </div>
      <OpenFolderDialog open={folderOpen} onOpenChange={setFolderOpen} onCreate={createIn} />
    </div>
  )
}
