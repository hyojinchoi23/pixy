import * as React from "react"
import { cn } from "@/lib/utils"

/** The one "running now" marker: a small brand-colored square that blinks (still under reduced motion). */
function LiveDot({ className, blink = true, ...props }: React.ComponentProps<"span"> & { blink?: boolean }) {
  return (
    <span
      data-slot="live-dot"
      role="status"
      aria-label="Running"
      className={cn("inline-block size-1.5 shrink-0 bg-brand", blink && "animate-blink motion-reduce:animate-none", className)}
      {...props}
    />
  )
}

export { LiveDot }
