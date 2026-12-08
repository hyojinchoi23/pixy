import { useEffect, useState, type ReactNode } from "react"
import type { WindowControls } from "@/bridge"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"

export function useMaximized(controls: WindowControls, enabled: boolean): boolean {
  const [maximized, setMaximized] = useState(false)

  useEffect(() => {
    if (!enabled) return
    let live = true
    const sync = () => {
      controls.isMaximized().then(
        (value) => {
          if (live) setMaximized(value)
        },
        (error: unknown) => console.error("Pixy could not read the window state.", error),
      )
    }
    sync()
    window.addEventListener("resize", sync)
    return () => {
      live = false
      window.removeEventListener("resize", sync)
    }
  }, [controls, enabled])

  return maximized
}

function Glyph({ crisp = true, children }: { crisp?: boolean; children: ReactNode }) {
  return (
    <svg
      aria-hidden="true"
      width="10"
      height="10"
      viewBox="0 0 10 10"
      fill="none"
      stroke="currentColor"
      strokeWidth="1"
      shapeRendering={crisp ? "crispEdges" : undefined}
    >
      {children}
    </svg>
  )
}

function WindowButton({ label, close = false, onPress, children }: { label: string; close?: boolean; onPress: () => void; children: ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          aria-label={label}
          onClick={onPress}
          className={cn(
            "flex h-(--shell-title-bar) w-11.5 shrink-0 items-center justify-center text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring",
            close ? "hover:bg-(--window-close-hover) hover:text-(--window-close-hover-foreground)" : "hover:bg-foreground/10",
          )}
        >
          {children}
        </button>
      </TooltipTrigger>
      <TooltipContent side="bottom">{label}</TooltipContent>
    </Tooltip>
  )
}

export function WindowButtons({
  controls,
  maximized,
  onFail,
}: {
  controls: WindowControls
  maximized: boolean
  onFail: (error: unknown) => void
}) {
  return (
    <div data-slot="window-buttons" className="flex shrink-0">
      <WindowButton label="Minimize" onPress={() => void controls.minimize().catch(onFail)}>
        <Glyph>
          <path d="M0 5.5H10" />
        </Glyph>
      </WindowButton>
      <WindowButton label={maximized ? "Restore" : "Maximize"} onPress={() => void controls.toggleMaximize().catch(onFail)}>
        <Glyph>
          {maximized ? (
            <>
              <path d="M2.5 2.5V0.5H9.5V7.5H7.5" />
              <rect x="0.5" y="2.5" width="7" height="7" />
            </>
          ) : (
            <rect x="0.5" y="0.5" width="9" height="9" />
          )}
        </Glyph>
      </WindowButton>
      <WindowButton label="Close" close onPress={() => void controls.close().catch(onFail)}>
        <Glyph crisp={false}>
          <path d="M0.5 0.5L9.5 9.5M9.5 0.5L0.5 9.5" />
        </Glyph>
      </WindowButton>
    </div>
  )
}
