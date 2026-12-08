import type { ComponentProps } from "react"
import { EllipsisIcon, PanelLeftIcon, PanelRightIcon } from "lucide-react"
import type { WindowControls } from "@/bridge"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import type { Layout } from "./layout"
import { FOCUS_RING, StatusDot } from "./rows"
import type { SessionStatus } from "./sidebar-model"
import { useMaximized, WindowButtons } from "./WindowButtons"

export const SIDEBAR_ID = "pixy-sidebar"
export const PANEL_ID = "pixy-side-panel"

export type TitleBarTitle = { open: boolean; workspace: string | null; name: string; status: Exclude<SessionStatus, "unreadDone"> }

function BarButton({ label, className, children, ...props }: ComponentProps<typeof Button> & { label: string }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button type="button" variant="ghost" size="icon-sm" aria-label={label} className={cn(FOCUS_RING, "focus-visible:outline-offset-1", className)} {...props}>
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent side="bottom">{label}</TooltipContent>
    </Tooltip>
  )
}

function SessionMenu({
  controls,
  appMenu,
  maximized,
  onQuitAndStop,
  onFail,
}: {
  controls: WindowControls
  appMenu: boolean
  maximized: boolean
  onQuitAndStop: () => void
  onFail: (error: unknown) => void
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <BarButton label="Session menu">
          <EllipsisIcon />
        </BarButton>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-56">
        {appMenu && (
          <>
            <DropdownMenuItem onSelect={() => void controls.minimize().catch(onFail)}>Minimize</DropdownMenuItem>
            <DropdownMenuItem onSelect={() => void controls.toggleMaximize().catch(onFail)}>
              {maximized ? "Restore" : "Maximize"}
            </DropdownMenuItem>
            <DropdownMenuItem onSelect={() => void controls.close().catch(onFail)}>Quit Pixy</DropdownMenuItem>
            <DropdownMenuSeparator />
          </>
        )}
        <DropdownMenuItem variant="destructive" onSelect={onQuitAndStop}>
          Quit Pixy and stop sessions
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

const TITLE_TEXT = "font-mono text-[13px] leading-5"

export function TitleBar({
  controls,
  layout,
  title,
  onToggleSidebar,
  onTogglePanel,
  onQuitAndStop,
  onFail,
}: {
  controls: WindowControls
  layout: Layout
  title: TitleBarTitle
  onToggleSidebar: () => void
  onTogglePanel: () => void
  onQuitAndStop: () => void
  onFail: (error: unknown) => void
}) {
  const { narrow, sidebarOpen, panelOpen } = layout
  const reservesLights = controls.platform === "macos"
  const drawsButtons = controls.platform === "windows" || controls.platform === "linux"
  const maximized = useMaximized(controls, drawsButtons)
  const sidebarColumn = sidebarOpen && !narrow
  const panelColumn = panelOpen && !narrow
  const leftRule = !narrow && (sidebarOpen || !reservesLights)
  const Name = title.open ? "h1" : "div"

  return (
    <header
      data-slot="title-bar"
      data-theme="dark"
      data-tauri-drag-region
      className="flex h-(--shell-title-bar) shrink-0 items-stretch border-b border-border bg-(--title-bar) text-foreground select-none"
    >
      <div data-tauri-drag-region className={cn("flex shrink-0 items-center gap-0.5 px-2", sidebarColumn && "w-(--shell-sidebar)")}>
        {reservesLights && <div data-tauri-drag-region aria-hidden="true" className="w-18 shrink-0 self-stretch" />}
        <BarButton label="Toggle sidebar" aria-expanded={sidebarOpen} aria-controls={SIDEBAR_ID} onClick={onToggleSidebar}>
          <PanelLeftIcon />
        </BarButton>
      </div>
      <div
        data-tauri-drag-region
        className={cn(
          "flex min-w-0 flex-1 items-center gap-2 border-x pr-2",
          narrow ? "pl-1" : "pl-5",
          !leftRule && "border-l-transparent",
          !panelColumn && "border-r-transparent",
        )}
      >
        <StatusDot status={title.status} needsLabel="Waiting for you" />
        {title.workspace !== null && !narrow && (
          <>
            <span data-tauri-drag-region className={cn(TITLE_TEXT, "shrink-0 text-muted-foreground")}>
              {title.workspace}
            </span>
            <span data-tauri-drag-region aria-hidden="true" className={cn(TITLE_TEXT, "shrink-0 text-muted-foreground")}>
              /
            </span>
          </>
        )}
        <Name data-tauri-drag-region className={cn(TITLE_TEXT, "min-w-0 truncate font-medium")}>
          {title.name}
        </Name>
        <div data-tauri-drag-region className="flex-1 self-stretch" />
        <SessionMenu controls={controls} appMenu={drawsButtons} maximized={maximized} onQuitAndStop={onQuitAndStop} onFail={onFail} />
      </div>
      <div data-tauri-drag-region className={cn("flex shrink-0 items-center justify-end gap-0.5 pl-2", panelColumn && "w-(--shell-side-panel)")}>
        <BarButton label="Toggle details panel" aria-expanded={panelOpen} aria-controls={PANEL_ID} onClick={onTogglePanel}>
          <PanelRightIcon />
        </BarButton>
        {drawsButtons ? <WindowButtons controls={controls} maximized={maximized} onFail={onFail} /> : <span aria-hidden="true" className="w-2" />}
      </div>
    </header>
  )
}
