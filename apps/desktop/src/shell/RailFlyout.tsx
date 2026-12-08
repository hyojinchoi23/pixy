import type { ReactNode } from "react"
import type { LucideIcon } from "lucide-react"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import { FOCUS_INSET, STRIP_ICON, STRIP_ROW, STRIP_ROW_RAIL } from "./rows"

const COUNT_TONE = {
  needs: "bg-(--needs) text-(--needs-foreground)",
  working: "bg-brand text-brand-foreground",
}

export function RailFlyout({
  icon: Icon,
  title,
  tone,
  count,
  open,
  onOpenChange,
  children,
}: {
  icon: LucideIcon
  title: string
  tone: keyof typeof COUNT_TONE
  count: number
  open: boolean
  onOpenChange: (open: boolean) => void
  children: ReactNode
}) {
  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <Tooltip>
        <PopoverTrigger asChild>
          <TooltipTrigger asChild>
            <button
              type="button"
              data-on={open}
              aria-label={count > 0 ? `${title}, ${count}` : title}
              className={cn(STRIP_ROW, STRIP_ROW_RAIL, FOCUS_INSET, "hover:bg-sidebar-accent data-[on=true]:bg-sidebar-accent")}
            >
              <span className={STRIP_ICON}>
                <Icon className="size-4" />
                {count > 0 && (
                  <span
                    aria-hidden="true"
                    className={cn(
                      "absolute top-0 -right-px flex h-3.5 min-w-3.5 items-center justify-center px-0.75 font-mono text-[10px] leading-none font-semibold",
                      COUNT_TONE[tone],
                    )}
                  >
                    {count}
                  </span>
                )}
              </span>
            </button>
          </TooltipTrigger>
        </PopoverTrigger>
        <TooltipContent side="right">{title}</TooltipContent>
      </Tooltip>
      <PopoverContent side="right" align="start" sideOffset={12} alignOffset={-47} className="w-75 p-0 pb-1.5 shadow-lg">
        <h2 className="px-2.5 pt-2 pb-1 font-mono text-[11px] leading-4 font-medium tracking-[0.06em] text-muted-foreground uppercase">{title}</h2>
        {children}
      </PopoverContent>
    </Popover>
  )
}
