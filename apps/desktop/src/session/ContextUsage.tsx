import type { JSX } from "react"
import { Button } from "@/components/ui/button"
import { useSessionMeta } from "@/store"
import { formatPercent } from "./format"

const RING_MASK = "radial-gradient(circle, transparent 4px, #000 4.5px)"

export function ContextUsage({ session, onOpenPanel }: { session: string; onOpenPanel?: () => void }): JSX.Element {
  const percent = useSessionMeta(session, (meta) => meta.contextUsage?.percent ?? null)
  const label = percent === null ? "–" : formatPercent(percent)
  const description = percent === null ? "Context usage unknown" : `Context ${label} used`
  const ring = (
    <>
      <span
        aria-hidden
        className="block size-3.5 rounded-full"
        style={{
          background: `conic-gradient(var(--foreground) ${Math.min(100, percent ?? 0)}%, var(--border) 0)`,
          WebkitMask: RING_MASK,
          mask: RING_MASK,
        }}
      />
      {label}
    </>
  )
  if (onOpenPanel === undefined) {
    return (
      <span role="img" aria-label={description} className="flex h-7 items-center gap-1.5 px-2 font-mono tabular-nums">
        {ring}
      </span>
    )
  }
  return (
    <Button
      variant="ghost"
      size="sm"
      className="h-7 gap-1.5 px-2 font-mono text-xs font-normal text-muted-foreground tabular-nums"
      aria-label={`${description}. Open the side panel`}
      onClick={onOpenPanel}
    >
      {ring}
    </Button>
  )
}
