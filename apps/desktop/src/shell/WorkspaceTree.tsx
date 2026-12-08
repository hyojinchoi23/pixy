import { useId, useState } from "react"
import { ChevronDownIcon, ChevronRightIcon, FolderIcon, FolderOpenIcon } from "lucide-react"
import { cn } from "@/lib/utils"
import type { SessionTarget } from "@/store"
import { relativeAge } from "./format"
import { FOCUS_INSET, SessionRow, STRIP_LIST } from "./rows"
import { visibleEntries, type SessionEntry, type WorkspaceEntry } from "./sidebar-model"

const TREE_ROW = "flex min-h-8 w-full items-center gap-2 px-2 py-1.5 text-left text-sm leading-[18px] text-sidebar-foreground hover:bg-sidebar-accent"

function toggled(set: ReadonlySet<string>, value: string): ReadonlySet<string> {
  const next = new Set(set)
  if (!next.delete(value)) next.add(value)
  return next
}

function Workspace({
  workspace,
  expanded,
  all,
  attached,
  opening,
  now,
  onToggle,
  onShowAll,
  onOpen,
}: {
  workspace: WorkspaceEntry
  expanded: boolean
  all: boolean
  attached: ReadonlySet<string>
  opening: string | null
  now: number
  onToggle: () => void
  onShowAll: () => void
  onOpen: (target: SessionTarget) => void
}) {
  const listId = useId()
  const shown = visibleEntries(workspace.entries, all)
  const hidden = workspace.entries.length - shown.length
  const age = (entry: SessionEntry) => ((entry.status === "idle" || entry.status === "unreadDone") && entry.stored !== null ? relativeAge(entry.stored.modified, now) : undefined)

  return (
    <li>
      <button type="button" aria-expanded={expanded} aria-controls={listId} title={workspace.cwd} onClick={onToggle} className={cn(TREE_ROW, FOCUS_INSET)}>
        {expanded ? <FolderOpenIcon className="size-4 shrink-0" /> : <FolderIcon className="size-4 shrink-0" />}
        <span className="min-w-0 flex-1 truncate">{workspace.name}</span>
        {expanded ? (
          <ChevronDownIcon className="size-4 shrink-0 text-muted-foreground" />
        ) : (
          <ChevronRightIcon className="size-4 shrink-0 text-muted-foreground" />
        )}
      </button>
      {expanded && (
        <ul id={listId} className="mb-1 ml-3.75 border-l border-sidebar-border pl-2">
          {shown.map((entry) => (
            <li key={entry.key}>
              <SessionRow entry={entry} attached={attached} pending={opening === entry.key} look="line" age={age(entry)} onOpen={onOpen} />
            </li>
          ))}
          {hidden > 0 && (
            <li>
              <button
                type="button"
                onClick={onShowAll}
                className={cn("flex min-h-7 w-full items-center px-2 py-1 text-left text-sm leading-[18px] text-muted-foreground hover:bg-sidebar-accent", FOCUS_INSET)}
              >
                Show {hidden} more
              </button>
            </li>
          )}
        </ul>
      )}
    </li>
  )
}

export function WorkspaceTree({
  workspaces,
  searching,
  attached,
  opening,
  now,
  onOpen,
}: {
  workspaces: readonly WorkspaceEntry[]
  searching: boolean
  attached: ReadonlySet<string>
  opening: string | null
  now: number
  onOpen: (target: SessionTarget) => void
}) {
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set())
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set())

  return (
    <ul className={STRIP_LIST}>
      {workspaces.map((workspace) => (
        <Workspace
          key={workspace.cwd}
          workspace={workspace}
          expanded={searching || !collapsed.has(workspace.cwd)}
          all={searching || unfolded.has(workspace.cwd)}
          attached={attached}
          opening={opening}
          now={now}
          onToggle={() => setCollapsed((current) => toggled(current, workspace.cwd))}
          onShowAll={() => setUnfolded((current) => new Set(current).add(workspace.cwd))}
          onOpen={onOpen}
        />
      ))}
    </ul>
  )
}
