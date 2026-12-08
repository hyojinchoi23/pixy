"use client"

// Pixy: shadcn has no tool-call block, so this composes shadcn Collapsible.
import * as React from "react"
import { ChevronDownIcon, ChevronRightIcon, FilePenIcon, FileTextIcon, MessageCircleQuestionMarkIcon, TerminalIcon, XIcon } from "lucide-react"

import { cn } from "@/lib/utils"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible"

type ToolStatus = "running" | "done" | "failed" | "pending" | "notRun"
const ICONS: Record<string, React.ComponentType<{ className?: string }>> = { ask: MessageCircleQuestionMarkIcon, bash: TerminalIcon, read: FileTextIcon, write: FilePenIcon, edit: FilePenIcon }

function ToolCall({
  className,
  tool,
  label,
  args,
  status = "done",
  defaultOpen,
  onToggleOpen,
  children,
  ...props
}: React.ComponentProps<"div"> & { tool: string; label?: string; args?: React.ReactNode; status?: ToolStatus; defaultOpen?: boolean; onToggleOpen?: (open: boolean) => void }) {
  const [choice, setChoice] = React.useState(defaultOpen)
  const open = choice ?? status === "failed"
  const Icon = ICONS[tool] ?? TerminalIcon
  const hasBody = children != null
  const Chevron = open ? ChevronDownIcon : ChevronRightIcon
  return (
    <Collapsible
      open={open}
      onOpenChange={(next) => {
        setChoice(next)
        onToggleOpen?.(next)
      }}
      disabled={!hasBody}
      data-slot="tool-call"
      data-status={status}
      className={cn("border bg-card", className)}
      {...props}
    >
      <CollapsibleTrigger className="flex min-h-9 w-full items-center gap-2 px-3 text-left outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 enabled:cursor-pointer">
        {/* Pixy: quiet success. The tool icon stays; only a failure swaps it for a red X,
            and a running call shimmers its text instead of adding a mark. */}
        <span className="flex size-4 shrink-0 items-center justify-center">
          {status === "failed" ? (
            <XIcon aria-label="Failed" className="size-3.5 text-destructive" />
          ) : (
            <Icon aria-label={status === "running" ? "Running" : status === "notRun" ? "Not run" : status === "pending" ? "Preparing" : undefined} className="size-4 text-muted-foreground" />
          )}
        </span>
        {label === undefined ? (
          <>
            <span className={cn("font-mono text-[11px] leading-4 font-medium tracking-[0.06em] uppercase", status === "running" && "pixy-shimmer")}>{tool}</span>
            <span className={cn("min-w-0 flex-1 truncate font-mono text-[13px] text-muted-foreground", status === "running" && "pixy-shimmer")}>{args}</span>
          </>
        ) : (
          <span className={cn("min-w-0 flex-1 font-mono text-[13px] wrap-anywhere", status === "running" && "pixy-shimmer")}>{label}</span>
        )}
        {status === "notRun" && <span className="text-xs text-muted-foreground">Not run</span>}
        {hasBody && <Chevron className="size-4 shrink-0 text-muted-foreground" />}
      </CollapsibleTrigger>
      <CollapsibleContent>
        <pre
          className={cn(
            "m-0 overflow-x-auto border-t bg-background px-3 py-2.5 font-mono text-[13px] leading-5 whitespace-pre-wrap text-muted-foreground",
            status === "failed" && "border-destructive bg-destructive-bg text-foreground"
          )}
        >
          {children}
        </pre>
      </CollapsibleContent>
    </Collapsible>
  )
}

export { ToolCall, type ToolStatus }
