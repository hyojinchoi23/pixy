import { useEffect, useRef, useState, type KeyboardEvent } from "react"
import { PlusIcon, SearchIcon } from "lucide-react"
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group"
import { cn } from "@/lib/utils"
import type { SessionTarget } from "@/store"
import { APPEAR, FOCUS_INSET, SideTip, STRIP_ICON, STRIP_LABEL, STRIP_ROW, STRIP_ROW_OPEN, STRIP_ROW_RAIL } from "./rows"
import type { Routing } from "./sessions"
import type { SidebarModel } from "./sidebar-model"
import { OpenLists, RailLists, type ListState } from "./SidebarLists"
import { SIDEBAR_ID } from "./TitleBar"

export function Sidebar({
  open,
  covers,
  commandKey,
  lists,
  model,
  routing,
  canCreate,
  searchRequest,
  onOpen,
  onNewSession,
  onOpenFolder,
  onExpand,
  onSearch,
}: {
  open: boolean
  covers: boolean
  commandKey: boolean
  lists: ListState
  model: SidebarModel
  routing: Routing
  canCreate: boolean
  searchRequest: number
  onOpen: (target: SessionTarget) => void
  onNewSession: () => void
  onOpenFolder: () => void
  onExpand: () => void
  onSearch: () => void
}) {
  const [query, setQuery] = useState("")
  const input = useRef<HTMLInputElement>(null)
  const handled = useRef(searchRequest)
  const shortcut = commandKey ? "⌘K" : "Ctrl K"

  useEffect(() => {
    if (!open || handled.current === searchRequest) return
    handled.current = searchRequest
    input.current?.focus()
    input.current?.select()
  }, [open, searchRequest])

  const clearOnEscape = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key !== "Escape" || query === "") return
    event.preventDefault()
    setQuery("")
  }

  const newSession = (
    <button
      type="button"
      aria-label="New session"
      aria-busy={routing.creating || undefined}
      disabled={!canCreate || routing.creating}
      onClick={onNewSession}
      className={cn(
        STRIP_ROW,
        FOCUS_INSET,
        "border-dashed border-input hover:border-solid hover:bg-sidebar-accent disabled:pointer-events-none disabled:opacity-50",
        open ? STRIP_ROW_OPEN : STRIP_ROW_RAIL,
      )}
    >
      <span className={STRIP_ICON}>
        <PlusIcon className="size-4" />
      </span>
      {open && <span className={cn(STRIP_LABEL, APPEAR)}>New session</span>}
    </button>
  )

  return (
    <nav
      id={SIDEBAR_ID}
      data-slot="sidebar"
      data-open={open}
      aria-label="Sessions"
      className={cn(
        "absolute inset-y-0 left-0 flex flex-col gap-1 overflow-hidden border-r border-sidebar-border bg-sidebar py-2 text-sidebar-foreground",
        covers ? "z-10 w-full" : open ? "z-5 w-(--shell-sidebar)" : "z-5 w-(--shell-rail)",
      )}
    >
      {open ? (
        newSession
      ) : (
        <SideTip label="New session" side="right">
          {newSession}
        </SideTip>
      )}
      {open ? (
        <InputGroup className={cn("h-8 w-auto shrink-0 bg-background dark:bg-background", STRIP_ROW_OPEN)}>
          <InputGroupAddon className="size-7.5 p-0 text-sidebar-foreground">
            <SearchIcon className="size-4" />
          </InputGroupAddon>
          <InputGroupInput
            ref={input}
            type="text"
            role="searchbox"
            aria-label="Search sessions"
            aria-keyshortcuts={commandKey ? "Meta+K" : "Control+K"}
            placeholder="Search sessions"
            autoComplete="off"
            spellCheck={false}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={clearOnEscape}
            className="h-full pr-2 pl-0! text-sm"
          />
          <InputGroupAddon align="inline-end" aria-hidden="true" className="p-0 pr-2 font-mono text-[11px] leading-4 font-normal">
            {shortcut}
          </InputGroupAddon>
        </InputGroup>
      ) : (
        <SideTip label={`Search sessions (${shortcut})`} side="right">
          <button type="button" aria-label="Search sessions" onClick={onSearch} className={cn(STRIP_ROW, STRIP_ROW_RAIL, FOCUS_INSET, "hover:bg-sidebar-accent")}>
            <span className={STRIP_ICON}>
              <SearchIcon className="size-4" />
            </span>
          </button>
        </SideTip>
      )}
      <div role="separator" className={cn("my-1 h-px shrink-0 bg-sidebar-border", open ? "mx-3" : "ml-3 w-6")} />
      <div data-slot="sidebar-scroll" className="flex min-h-0 flex-1 flex-col gap-1 overflow-x-hidden overflow-y-auto [scrollbar-width:thin]">
        {open ? (
          <OpenLists lists={lists} model={model} routing={routing} query={query} canCreate={canCreate} onOpen={onOpen} onOpenFolder={onOpenFolder} />
        ) : (
          <RailLists lists={lists} model={model} routing={routing} onOpen={onOpen} onExpand={onExpand} />
        )}
      </div>
    </nav>
  )
}
