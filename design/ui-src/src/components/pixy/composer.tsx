"use client"

// Pixy: the prompt box. Layout follows onIt's SessionComposer:
// one quiet line (attach · hints · round send) that grows upward into a full
// text area once the draft wraps, and a details row under the box
// (workspace, permission, context ring, model, thinking).
import * as React from "react"
import { ArrowUpIcon, FolderIcon, PaperclipIcon, ShieldAlertIcon, ShieldCheckIcon, EyeIcon, SquareIcon, XIcon } from "lucide-react"

import { cn } from "@/lib/utils"
import { Button } from "@/components/ui/button"
import { Kbd } from "@/components/ui/kbd"

const permissions = {
  "read-only": { label: "Read only", icon: EyeIcon },
  "workspace-write": { label: "Workspace", icon: ShieldCheckIcon },
  "full-access": { label: "Full access", icon: ShieldAlertIcon },
} as const

type Permission = keyof typeof permissions

let measureCtx: CanvasRenderingContext2D | null = null

function ContextRing({ used }: { used: number }) {
  const pct = Math.max(0, Math.min(1, used))
  return (
    <span
      aria-hidden
      className="block size-3.5 rounded-full"
      style={{
        background: `conic-gradient(var(--foreground) ${pct * 100}%, var(--border) 0)`,
        WebkitMask: "radial-gradient(circle, transparent 4px, #000 4.5px)",
        mask: "radial-gradient(circle, transparent 4px, #000 4.5px)",
      }}
    />
  )
}

function Hints({ running }: { running: boolean }) {
  const items: [string[], string][] = running
    ? [[["Enter"], "queue"], [["⌘", "Enter"], "steer"], [["⇧", "Enter"], "new line"]]
    : [[["Enter"], "send"], [["⇧", "Enter"], "new line"]]
  return (
    <>
      {items.map(([keys, label], i) => (
        <React.Fragment key={label}>
          {i > 0 && <span className="mx-1.5">·</span>}
          {keys.map((k) => (
            <Kbd key={k} className="mr-0.5 bg-transparent px-0.5 text-muted-foreground">{k}</Kbd>
          ))}
          <span className="ml-0.5">{label}</span>
        </React.Fragment>
      ))}
    </>
  )
}

function Composer({
  className,
  model = "gpt-6-luna",
  thinking = "medium",
  running = false,
  workspace,
  permission = "workspace-write",
  contextUsed = 0.19,
  queue = [],
  details = true,
  onContextClick,
  contextAction,
  onSend,
  onStop,
}: {
  className?: string
  model?: string
  thinking?: string
  running?: boolean
  /** Shown in the details row only when given; the title bar already shows the workspace. */
  workspace?: string
  permission?: Permission
  contextUsed?: number
  queue?: string[]
  details?: boolean
  onContextClick?: () => void
  /** Same as onContextClick, for hosts that only pass non-`on*` callback props. */
  contextAction?: () => void
  placeholder?: string
  onSend?: (text: string) => void
  onStop?: () => void
}) {
  const [text, setText] = React.useState("")
  const [queued, setQueued] = React.useState<string[]>(queue)
  const [multiline, setMultiline] = React.useState(false)
  const row = React.useRef<HTMLDivElement>(null)
  const area = React.useRef<HTMLTextAreaElement>(null)

  React.useLayoutEffect(() => {
    const r = row.current
    const t = area.current
    if (!r || !t) return
    const measure = () => {
      const style = getComputedStyle(t)
      let next = text.includes("\n")
      if (text && !next) {
        measureCtx ??= document.createElement("canvas").getContext("2d")
        if (measureCtx) {
          measureCtx.font = style.font
          const buttons = [...r.querySelectorAll<HTMLElement>(":scope > [data-composer-button]")].reduce((w, b) => w + b.offsetWidth + 8, 0)
          next = measureCtx.measureText(text).width > r.clientWidth - buttons - 4
        }
      }
      if (next !== multiline) {
        setMultiline(next)
        return
      }
      t.style.height = "auto"
      const max = 7 * parseFloat(style.lineHeight)
      t.style.height = `${Math.min(t.scrollHeight, max)}px`
      t.style.overflowY = t.scrollHeight > max ? "auto" : "hidden"
    }
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(r)
    return () => ro.disconnect()
  }, [text, multiline])

  const send = () => {
    const v = text.trim()
    if (!v) return
    if (running) setQueued((q) => [...q, v])
    else onSend?.(v)
    setText("")
  }
  const showStop = running && !text.trim()
  const perm = permissions[permission]
  const PermIcon = perm.icon

  return (
    <div data-slot="composer" className={cn("flex min-w-0 flex-col gap-2", className)}>
      {queued.length > 0 && (
        <section aria-label="Queued for after this turn" className="border border-border bg-card px-2 py-1.5">
          <p className="px-1 font-mono text-[11px] leading-4 tracking-[0.06em] text-muted-foreground uppercase">After this turn</p>
          <ul className="divide-y divide-border">
            {queued.map((q, i) => (
              <li key={i} className="flex min-w-0 items-center justify-between gap-2 py-0.5 ps-1">
                <span className="truncate text-sm" title={q}>{q}</span>
                <Button variant="ghost" size="icon-xs" aria-label={`Cancel queued message ${i + 1}`}
                  onClick={() => setQueued((list) => list.filter((_, j) => j !== i))}>
                  <XIcon />
                </Button>
              </li>
            ))}
          </ul>
        </section>
      )}

      <div className="border border-input bg-card p-2 shadow-raised focus-within:ring-2 focus-within:ring-ring focus-within:ring-offset-2 focus-within:ring-offset-background">
        <div
          ref={row}
          data-multiline={multiline}
          style={{
            display: "grid",
            gridTemplateColumns: "auto minmax(0, 1fr) auto",
            gridTemplateAreas: multiline ? '"text text text" "attach . send"' : '"attach text send"',
            alignItems: "end",
            rowGap: multiline ? 8 : 0,
          }}
        >
          <Button data-composer-button="attach" variant="secondary" size="icon-sm" aria-label="Attach" className="mr-2 rounded-full text-muted-foreground hover:text-foreground" style={{ gridArea: "attach" }}>
            <PaperclipIcon />
          </Button>
          {!text && (
            <span aria-hidden className="pointer-events-none truncate text-sm leading-8 text-muted-foreground" style={{ gridArea: "text", alignSelf: "start" }}>
              <Hints running={running} />
            </span>
          )}
          <textarea
            ref={area}
            rows={1}
            value={text}
            aria-label="Message Pixy"
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault()
                send()
              }
              if (e.key === "Escape" && running) onStop?.()
            }}
            className="min-h-8 min-w-0 resize-none bg-transparent py-1.5 text-sm leading-5 outline-none"
            style={{ gridArea: "text" }}
          />
          {showStop ? (
            <Button data-composer-button="send" size="icon-sm" variant="destructive" className="ml-2 rounded-full" aria-label="Stop (Esc)" onClick={onStop} style={{ gridArea: "send" }}>
              <SquareIcon className="size-3 fill-current" />
            </Button>
          ) : (
            <Button data-composer-button="send" size="icon-sm" className="ml-2 rounded-full" aria-label={running ? "Queue" : "Send"} disabled={!text.trim()} onClick={send} style={{ gridArea: "send" }}>
              <ArrowUpIcon />
            </Button>
          )}
        </div>
      </div>

      {details && (
        <div className="flex min-w-0 flex-wrap items-center gap-1 px-1 text-xs whitespace-nowrap text-muted-foreground">
          {workspace && (
            <span className="flex h-7 min-w-0 items-center gap-1.5 px-1.5" title={workspace}>
              <FolderIcon className="size-3.5 shrink-0" />
              <span className="truncate font-mono">{workspace}</span>
            </span>
          )}
          <span className={cn("flex h-7 items-center gap-1.5 px-1.5", permission === "full-access" && "text-destructive")}>
            <PermIcon className="size-3.5" />
            {perm.label}
          </span>
          <div className="ms-auto flex items-center gap-0.5">
            <Button variant="ghost" size="sm" className="h-7 gap-1.5 px-2 font-mono text-xs font-normal text-muted-foreground" aria-label={`Context ${Math.round(contextUsed * 100)}% used`} onClick={onContextClick ?? contextAction}>
              <ContextRing used={contextUsed} />
              {Math.round(contextUsed * 100)}%
            </Button>
            <Button variant="ghost" size="sm" className="h-7 gap-1.5 px-2 text-xs font-normal" aria-label={`Model ${model}, thinking ${thinking}`}>
              <span className="font-mono">{model}</span>
              <span aria-hidden className="text-muted-foreground">·</span>
              <span className="text-muted-foreground">{thinking}</span>
            </Button>
          </div>
        </div>
      )}
    </div>
  )
}

export { Composer }
