import type { ReactNode } from "react"
import { LiveDot } from "@/components/pixy/live-dot"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import type { SessionTarget } from "@/store"
import { firstLine, storedTitle } from "./format"
import { useFirstUserText } from "./sessions"
import type { SessionEntry, SessionStatus } from "./sidebar-model"

export const FOCUS_INSET = "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
export const FOCUS_RING = "focus-visible:ring-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring focus-visible:outline-solid"
export const APPEAR = "animate-in fade-in-0 duration-(--shell-panel-open) ease-out motion-reduce:animate-none"
export const STRIP_ROW = "relative flex h-8 shrink-0 items-center border border-transparent text-sidebar-foreground"
export const STRIP_ROW_OPEN = "mx-2"
export const STRIP_ROW_RAIL = "ml-2 w-8 self-start"
export const STRIP_ICON = "relative flex size-7.5 shrink-0 items-center justify-center"
export const STRIP_LABEL = "min-w-0 flex-1 truncate pr-2 text-left text-sm leading-5 font-normal"
export const STRIP_LIST = "pr-2 pb-2.5 pl-10"
export const STRIP_NOTE = "py-1.5 pr-4 pl-12 text-xs leading-4 text-muted-foreground"

export function SideTip({ label, side, children }: { label: string; side: "right" | "bottom"; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>{children}</TooltipTrigger>
      <TooltipContent side={side}>{label}</TooltipContent>
    </Tooltip>
  )
}

export function StatusDot({ status, needsLabel = "Needs you" }: { status: SessionStatus; needsLabel?: string }) {
  if (status === "working") return <LiveDot />
  if (status === "needs") return <span data-slot="needs-dot" role="img" aria-label={needsLabel} className="size-1.5 shrink-0 bg-(--needs)" />
  if (status === "unreadDone") return <span role="img" aria-label="Finished, unread" className="size-1.5 shrink-0 bg-foreground" />
  return null
}

function LiveTitle({ session, title, attached }: { session: string; title?: string | null; attached: boolean }) {
  const firstUserText = useFirstUserText(session)
  const asked = firstLine(title ?? firstUserText ?? "")
  if (asked !== "") return asked
  return attached ? "New session" : "Running session"
}

export function EntryTitle({ entry, attached }: { entry: SessionEntry; attached: ReadonlySet<string> }) {
  if (entry.stored !== null) return storedTitle(entry.stored)
  return <LiveTitle session={entry.session} title={entry.title} attached={attached.has(entry.session)} />
}

const ROW_LOOK = {
  lines: "min-h-8 gap-2 px-2 py-1.5 leading-[18px] hover:bg-sidebar-accent data-[active=true]:bg-sidebar-accent data-[pending=true]:bg-sidebar-accent",
  line: "min-h-7 gap-2 px-2 py-1 leading-[18px] hover:bg-sidebar-accent data-[active=true]:bg-sidebar-accent data-[pending=true]:bg-sidebar-accent",
  flyout: "gap-2.5 px-2.5 py-1.5 leading-5 hover:bg-accent data-[active=true]:bg-accent data-[pending=true]:bg-accent",
}

export function SessionRow({
  entry,
  attached,
  pending,
  look,
  detail,
  age,
  onOpen,
}: {
  entry: SessionEntry
  attached: ReadonlySet<string>
  pending: boolean
  look: keyof typeof ROW_LOOK
  detail?: ReactNode
  age?: string
  onOpen: (target: SessionTarget) => void
}) {
  return (
    <button
      type="button"
      data-slot="session-row"
      data-active={entry.active}
      data-pending={pending}
      aria-current={entry.active ? "true" : undefined}
      aria-busy={pending || undefined}
      onClick={() => onOpen(entry.target)}
      className={cn("flex w-full items-center text-left text-sm text-sidebar-foreground data-[active=true]:font-medium", ROW_LOOK[look], FOCUS_INSET)}
    >
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="truncate">
          <EntryTitle entry={entry} attached={attached} />
        </span>
        {detail !== undefined && <span className="truncate text-xs leading-4 font-normal text-muted-foreground">{detail}</span>}
      </span>
      {age !== undefined && <span className="shrink-0 text-xs leading-4 font-normal text-muted-foreground tabular-nums">{age}</span>}
      <StatusDot status={entry.status} />
    </button>
  )
}
