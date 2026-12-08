import { ChevronDownIcon, ChevronRightIcon } from "lucide-react"
import { useEffect, useState, type JSX } from "react"
import { StatusGlyph, type Activity } from "@/components/pixy/status-glyph"
import { relativeAge } from "@/shell/format"
import type { TranscriptItem } from "@/store"
import { formatDuration, formatElapsed } from "./format"
import type { HeadRow } from "./rows"
import { useItemValue } from "./useItemValue"

const TICK_MS = 1000
const WAITED_TICK_MS = 15_000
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

function Elapsed({ since }: { since: number }): JSX.Element {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), TICK_MS)
    return () => clearInterval(timer)
  }, [])
  return <span className="font-mono text-xs text-muted-foreground tabular-nums">{formatElapsed(now - since)}</span>
}

function Waited({ since }: { since: number }): JSX.Element {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), WAITED_TICK_MS)
    return () => clearInterval(timer)
  }, [])
  const waited = now - since
  return <span aria-live="off" className="font-mono text-xs text-muted-foreground tabular-nums">{waited < 60_000 ? "<1m" : relativeAge(since, now)}</span>
}

function Working({ session, startedAt, last }: { session: string; startedAt: number | null; last: string | null }): JSX.Element {
  const activity = useItemValue(session, last, activityOf)
  return (
    <div className="flex min-h-6 items-center gap-2 text-sm">
      <StatusGlyph activity={activity} className="text-foreground" />
      <span role="status" className="pixy-shimmer">
        Working
      </span>
      {startedAt !== null && <Elapsed key={startedAt} since={startedAt} />}
    </div>
  )
}

export function TurnHead({ session, row, onToggle }: { session: string; row: HeadRow; onToggle: (turn: string) => void }): JSX.Element {
  const Chevron = row.open ? ChevronDownIcon : ChevronRightIcon
  const waiting = row.waitingFor === undefined ? null : (
    <span role="status" aria-atomic="false" className="flex min-h-6 items-center gap-2 text-sm text-foreground">
      <span aria-hidden="true" className="size-1.5 shrink-0 bg-(--needs)" />
      <span>Waiting for you</span>
      {row.waitingFor.requestedAt !== null && <Waited key={row.waitingFor.requestedAt} since={row.waitingFor.requestedAt} />}
    </span>
  )
  const fold = row.open ? "Hide turn steps" : "Show turn steps"
  return (
    <div className="-mx-6 flex flex-col bg-background px-6">
      {row.working && waiting === null ? (
        <Working session={session} startedAt={row.startedAt} last={row.last} />
      ) : (
        <div className="flex items-center gap-1">
          {waiting}
          {row.foldable ? (
            <button
              type="button"
              aria-label={waiting === null ? `${fold} (${workedLabel(row)})` : fold}
              aria-expanded={row.open}
              onClick={() => onToggle(row.turn)}
              className="flex min-h-6 items-center gap-1 text-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
            >
              {waiting === null && <span>{workedLabel(row)}</span>}
              <Chevron aria-hidden className="size-4" />
            </button>
          ) : waiting === null && (
            <p className="flex min-h-6 items-center text-sm text-muted-foreground">{workedLabel(row)}</p>
          )}
        </div>
      )}
      <div className="mt-2 border-t" />
    </div>
  )
}
