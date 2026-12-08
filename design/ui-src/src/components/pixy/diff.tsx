// Pixy: shadcn has no diff view, so this is built from plain elements on Pixy tokens.
import * as React from "react"
import { cn } from "@/lib/utils"

type DiffLine = { type: "add" | "remove" | "context"; no?: number; text: string }

function Diff({ className, path, lines, ...props }: React.ComponentProps<"div"> & { path: string; lines: DiffLine[] }) {
  const added = lines.filter((l) => l.type === "add").length
  const removed = lines.filter((l) => l.type === "remove").length
  return (
    <div data-slot="diff" className={cn("overflow-hidden border bg-card font-mono text-[13px] leading-5", className)} {...props}>
      <div className="flex h-9 items-center gap-2 border-b px-3">
        <span className="min-w-0 flex-1 truncate">{path}</span>
        <span className="text-success">+{added}</span>
        <span className="text-destructive">−{removed}</span>
      </div>
      <div className="overflow-x-auto py-1">
        {lines.map((l, i) => (
          <div
            key={i}
            data-type={l.type}
            className={cn(
              "grid grid-cols-[3rem_1.25rem_1fr] whitespace-pre text-muted-foreground",
              l.type === "add" && "bg-diff-add text-foreground",
              l.type === "remove" && "bg-diff-remove text-foreground"
            )}
          >
            <span className="pr-2 text-right select-none">{l.no ?? ""}</span>
            <span className={cn("select-none", l.type === "add" && "text-success", l.type === "remove" && "text-destructive")}>
              {l.type === "add" ? "+" : l.type === "remove" ? "−" : " "}
            </span>
            <span>{l.text}</span>
          </div>
        ))}
      </div>
    </div>
  )
}

export { Diff, type DiffLine }
