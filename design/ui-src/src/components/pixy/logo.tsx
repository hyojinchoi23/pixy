import * as React from "react"
import { cn } from "@/lib/utils"
import { WINGS, WORDMARK_GLYPHS, WORDMARK_VIEWBOX } from "./logo-paths"

/** The butterfly-X mark. Inherits currentColor; size with className (default 24px). */
function PixyMark({ className, title = "Pixy", ...props }: React.ComponentProps<"svg"> & { title?: string }) {
  return (
    <svg viewBox="0 0 24 24" role="img" aria-label={title} data-slot="pixy-mark" className={cn("size-6 shrink-0", className)} {...props}>
      <g fill="currentColor" stroke="currentColor" strokeWidth={0.6} strokeLinejoin="round">
        {WINGS.map((d) => <path key={d} d={d} />)}
      </g>
    </svg>
  )
}

/** "pixy" set in IBM Plex Mono SemiBold, as outlines. Height via className (default 18px). */
function PixyWordmark({ className, ...props }: React.ComponentProps<"svg">) {
  const [, top, w, h] = WORDMARK_VIEWBOX.split(" ").map(Number)
  return (
    <svg viewBox={WORDMARK_VIEWBOX} role="img" aria-label="Pixy" data-slot="pixy-wordmark" className={cn("h-[18px] w-auto shrink-0", className)} style={{ aspectRatio: `${w} / ${h}` }} {...props}>
      <g fill="currentColor">
        {WORDMARK_GLYPHS.map(([x, d]) => <path key={x} transform={`translate(${x} 0) scale(1 -1)`} d={d} />)}
      </g>
    </svg>
  )
}

/** Mark + wordmark lockup. */
function PixyLogo({ className, size = 24, ...props }: React.ComponentProps<"span"> & { size?: number }) {
  return (
    <span data-slot="pixy-logo" className={cn("inline-flex items-center text-foreground", className)} style={{ gap: size * 0.28 }} {...props}>
      <PixyMark style={{ width: size, height: size }} title="" aria-hidden />
      <PixyWordmark style={{ height: size * 0.95 }} />
    </span>
  )
}

export { PixyMark, PixyWordmark, PixyLogo }
