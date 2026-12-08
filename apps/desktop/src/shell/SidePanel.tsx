import { useId } from "react"
import { cn } from "@/lib/utils"
import { useSessionMeta, type ContextUsage } from "@/store"
import { formatPercent, formatTokens } from "./format"
import { LoadingSkeleton, SkeletonBlock } from "@/components/pixy/loading-skeleton"
import { APPEAR } from "./rows"
import { PANEL_ID } from "./TitleBar"

const LABEL = "font-mono text-[11px] leading-4 font-medium tracking-[0.06em] text-muted-foreground uppercase"
const FIGURE = "font-mono text-xs leading-4 text-muted-foreground tabular-nums"

function ContextSkeleton() {
  return (
    <div className="flex flex-col gap-2">
      <SkeletonBlock className="h-2 w-full" />
      <div className="flex h-4 items-center">
        <SkeletonBlock className="h-3 w-32" />
      </div>
    </div>
  )
}

function ContextFigures({ usage }: { usage: ContextUsage }) {
  const window = formatTokens(usage.contextWindow)
  if (usage.tokens === null || usage.percent === null) {
    return (
      <>
        <div className="h-2 bg-muted" />
        <p className={FIGURE}>Not measured yet. The window holds {window} tokens.</p>
      </>
    )
  }
  const share = Math.min(100, Math.max(0, usage.percent))
  const used = formatTokens(usage.tokens)
  return (
    <>
      <div
        role="meter"
        aria-label="Context used"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={share}
        aria-valuetext={`${formatPercent(usage.percent)} used, ${used} of ${window} tokens`}
        className="h-2 overflow-hidden bg-muted"
      >
        <div className={cn("h-2 bg-foreground", share > 0 && "min-w-0.5")} style={{ width: `${share}%` }} />
      </div>
      <p className={FIGURE}>
        <span className="font-semibold text-foreground">{used}</span> of {window} tokens
      </p>
    </>
  )
}

function ContextCard({ session, headingId }: { session: string; headingId: string }) {
  const usage = useSessionMeta(session, (meta) => meta.contextUsage)
  const percent = usage !== null && usage.tokens !== null ? usage.percent : null
  return (
    <>
      <div className="flex min-h-4.5 items-center gap-2">
        <h2 id={headingId} className={LABEL}>
          Context
        </h2>
        {percent !== null && <span className={cn(FIGURE, "ml-auto")}>{formatPercent(percent)} used</span>}
      </div>
      <LoadingSkeleton loading={usage === null} label="Loading context use" skeleton={<ContextSkeleton />}>
        {usage !== null && <ContextFigures usage={usage} />}
      </LoadingSkeleton>
    </>
  )
}

export function SidePanel({ session, className }: { session: string | null; className?: string }) {
  const headingId = useId()
  return (
    <aside
      id={PANEL_ID}
      data-slot="side-panel"
      aria-label="Details"
      className={cn("flex h-full flex-col gap-6 overflow-y-auto bg-(--panel) p-4 [scrollbar-width:thin]", APPEAR, className)}
    >
      <section aria-labelledby={headingId} className="flex flex-col gap-2 border border-border bg-card p-3">
        {session === null ? (
          <>
            <h2 id={headingId} className={LABEL}>
              Context
            </h2>
            <p className="text-xs leading-4 text-muted-foreground">Open a session to see its context use.</p>
          </>
        ) : (
          <ContextCard session={session} headingId={headingId} />
        )}
      </section>
    </aside>
  )
}
