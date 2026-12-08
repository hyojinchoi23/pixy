import { ChevronDownIcon, ChevronRightIcon } from "lucide-react"
import { useEffect, useState, type JSX } from "react"
import { StatusGlyph, type Activity } from "@/components/pixy/status-glyph"
import type { TranscriptItem } from "@/store"
import { formatDuration, formatElapsed } from "./format"
import type { HeadRow } from "./rows"
import { useItemValue } from "./useItemValue"

const TICK_MS = 1000
const SEARCH_TOOLS = new Set(["read", "grep", "find", "ls", "webfetch"])
const WRITE_TOOLS = new Set(["edit", "write"])

function activityOf(item: TranscriptItem | undefined): Activity {
  if (item?.kind !== "tool" || item.status !== "running") return "thinking"
  if (SEARCH_TOOLS.has(item.name)) return "searching"
  if (WRITE_TOOLS.has(item.name)) return "writing"
  return "running"
}

function workedLabel(row: HeadRow): string {
  if (row.durationMs !== null) return `Worked for ${formatDuration(row.durationMs)}`
  if (row.tools === 0) return "Worked"
  return row.tools === 1 ? "Ran 1 tool" : `Ran ${row.tools} tools`
}

function Working({ session, startedAt, last }: { session: string; startedAt: number | null; last: string | null }): JSX.Element {
  const activity = useItemValue(session, last, activityOf)
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (startedAt === null) return
    const timer = setInterval(() => setNow(Date.now()), TICK_MS)
    return () => clearInterval(timer)
  }, [startedAt])
  return (
    <div className="flex min-h-6 items-center gap-2 text-sm">
      <StatusGlyph activity={activity} className="text-foreground" />
      <span role="status" className="pixy-shimmer">
        Working
      </span>
      {startedAt !== null && <span className="font-mono text-xs text-muted-foreground tabular-nums">{formatElapsed(now - startedAt)}</span>}
    </div>
  )
}

export function TurnHead({ session, row, onToggle }: { session: string; row: HeadRow; onToggle: (turn: string) => void }): JSX.Element {
  const Chevron = row.open ? ChevronDownIcon : ChevronRightIcon
  return (
    <div className="-mx-6 flex flex-col bg-background px-6">
      {row.working ? (
        <Working session={session} startedAt={row.startedAt} last={row.last} />
      ) : row.foldable ? (
        <button
          type="button"
          aria-expanded={row.open}
          onClick={() => onToggle(row.turn)}
          className="flex min-h-6 items-center gap-1 self-start text-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        >
          <span>{workedLabel(row)}</span>
          <Chevron aria-hidden className="size-4" />
        </button>
      ) : (
        <p className="flex min-h-6 items-center text-sm text-muted-foreground">{workedLabel(row)}</p>
      )}
      <div className="mt-2 border-t" />
    </div>
  )
}
