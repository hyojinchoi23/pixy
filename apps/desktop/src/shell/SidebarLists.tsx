import { useEffect, useId, useMemo, useState, type ReactNode } from "react"
import { ActivityIcon, BellIcon, FolderPlusIcon, FoldersIcon, type LucideIcon } from "lucide-react"
import { cn } from "@/lib/utils"
import type { SessionTarget } from "@/store"
import { workspaceName } from "./format"
import { LoadingSkeleton, SkeletonBlock } from "@/components/pixy/loading-skeleton"
import { RailFlyout } from "./RailFlyout"
import { APPEAR, FOCUS_INSET, SessionRow, SideTip, STRIP_ICON, STRIP_LABEL, STRIP_LIST, STRIP_NOTE, STRIP_ROW, STRIP_ROW_OPEN, STRIP_ROW_RAIL } from "./rows"
import { useActivity, type Routing } from "./sessions"
import { searchWorkspaces, type LiveEntry, type NeedsEntry, type SidebarModel } from "./sidebar-model"
import { WorkspaceTree } from "./WorkspaceTree"

export type ListState = "loading" | "ready" | "unavailable"

type ListProps = {
  lists: ListState
  model: SidebarModel
  routing: Routing
  onOpen: (target: SessionTarget) => void
}

type RowProps = Pick<ListProps, "routing" | "onOpen"> & { look: "lines" | "flyout" }

const LIST_NOTE: Record<ListState, string | null> = {
  loading: "Sessions are still loading.",
  ready: null,
  unavailable: "Sessions appear here once Pixy connects.",
}

const SKELETON_SECTIONS = [2, 3, 4]

function useNow(interval: number): number {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), interval)
    return () => window.clearInterval(timer)
  }, [interval])
  return now
}

function WorkingDetail({ entry }: { entry: LiveEntry }) {
  return `${workspaceName(entry.cwd)} · ${useActivity(entry.session)}`
}

function NeedsRows({ needs, look, routing, onOpen }: RowProps & { needs: readonly NeedsEntry[] }) {
  return needs.map(({ entry, count }) => (
    <li key={entry.key}>
      <SessionRow
        entry={entry}
        attached={routing.attached}
        pending={routing.opening === entry.key}
        look={look}
        detail={`${workspaceName(entry.cwd)} · ${count === 1 ? "Waiting for your answer" : `${count} questions`}`}
        onOpen={onOpen}
      />
    </li>
  ))
}

function WorkingRows({ working, look, routing, onOpen }: RowProps & { working: readonly LiveEntry[] }) {
  return working.map((entry) => (
    <li key={entry.key}>
      <SessionRow
        entry={entry}
        attached={routing.attached}
        pending={routing.opening === entry.key}
        look={look}
        detail={<WorkingDetail entry={entry} />}
        onOpen={onOpen}
      />
    </li>
  ))
}

function ListSkeleton() {
  return (
    <div className="flex flex-col gap-1">
      {SKELETON_SECTIONS.map((rows) => (
        <div key={rows} className="flex flex-col gap-1">
          <div className={cn(STRIP_ROW, STRIP_ROW_OPEN)}>
            <span className={STRIP_ICON}>
              <SkeletonBlock className="size-4" />
            </span>
            <SkeletonBlock className="h-3 w-24" />
          </div>
          <div className={cn(STRIP_LIST, "flex flex-col")}>
            {Array.from({ length: rows }, (_, row) => (
              <div key={row} className="flex h-12 flex-col justify-center gap-2 px-2">
                <SkeletonBlock className="h-3 w-3/5" />
                <SkeletonBlock className="h-2.5 w-2/5" />
              </div>
            ))}
          </div>
        </div>
      ))}
    </div>
  )
}

function Section({
  icon: Icon,
  title,
  count = 0,
  action,
  children,
}: {
  icon: LucideIcon
  title: string
  count?: number
  action?: ReactNode
  children: ReactNode
}) {
  const headingId = useId()
  return (
    <section aria-labelledby={headingId} className={cn("flex flex-col gap-1", APPEAR)}>
      <div className={cn(STRIP_ROW, STRIP_ROW_OPEN)}>
        <span className={STRIP_ICON}>
          <Icon className="size-4" />
        </span>
        <h2 id={headingId} className={STRIP_LABEL}>
          {title}
        </h2>
        {count > 0 && <span className="shrink-0 pr-2 font-mono text-[11px] leading-4 text-muted-foreground">{count}</span>}
        {action}
      </div>
      {children}
    </section>
  )
}

export function OpenLists({
  lists,
  model,
  routing,
  query,
  canCreate,
  onOpen,
  onOpenFolder,
}: ListProps & { query: string; canCreate: boolean; onOpenFolder: () => void }) {
  const now = useNow(60_000)
  const searching = query.trim() !== ""
  const workspaces = useMemo(() => searchWorkspaces(model.workspaces, query), [model.workspaces, query])
  const rows = { routing, onOpen, look: "lines" as const }

  return (
    <LoadingSkeleton loading={lists === "loading"} label="Loading sessions" skeleton={<ListSkeleton />}>
      {lists === "unavailable" ? (
        <p className={STRIP_NOTE}>{LIST_NOTE.unavailable}</p>
      ) : (
        <>
          {!searching && (
            <Section icon={BellIcon} title="Needs you" count={model.needs.length}>
              {model.needs.length > 0 && (
                <ul className={STRIP_LIST}>
                  <NeedsRows needs={model.needs} {...rows} />
                </ul>
              )}
            </Section>
          )}
          {!searching && (
            <Section icon={ActivityIcon} title="Working" count={model.working.length}>
              {model.working.length > 0 && (
                <ul className={STRIP_LIST}>
                  <WorkingRows working={model.working} {...rows} />
                </ul>
              )}
            </Section>
          )}
          <Section
            icon={FoldersIcon}
            title="Workspaces"
            action={
              <SideTip label="Open folder" side="bottom">
                <button
                  type="button"
                  aria-label="Open folder"
                  disabled={!canCreate}
                  onClick={onOpenFolder}
                  className={cn("mr-px flex size-7 shrink-0 items-center justify-center hover:bg-sidebar-accent disabled:pointer-events-none disabled:opacity-50", FOCUS_INSET)}
                >
                  <FolderPlusIcon className="size-4" />
                </button>
              </SideTip>
            }
          >
            {workspaces.length > 0 ? (
              <WorkspaceTree workspaces={workspaces} searching={searching} attached={routing.attached} opening={routing.opening} now={now} onOpen={onOpen} />
            ) : (
              <p className={STRIP_NOTE}>{searching ? `No sessions match “${query.trim()}”.` : "No sessions yet. Start one with New session."}</p>
            )}
          </Section>
        </>
      )}
    </LoadingSkeleton>
  )
}

export function RailLists({ lists, model, routing, onOpen, onExpand }: ListProps & { onExpand: () => void }) {
  const [flyout, setFlyout] = useState<"needs" | "working" | null>(null)
  const rows = {
    routing,
    look: "flyout" as const,
    onOpen: (target: SessionTarget) => {
      setFlyout(null)
      onOpen(target)
    },
  }
  const note = (empty: string, count: number) => LIST_NOTE[lists] ?? (count === 0 ? empty : null)
  const needsNote = note("No session needs you.", model.needs.length)
  const workingNote = note("No session is working.", model.working.length)

  return (
    <>
      <RailFlyout
        icon={BellIcon}
        title="Needs you"
        tone="needs"
        count={model.needs.length}
        open={flyout === "needs"}
        onOpenChange={(next) => setFlyout(next ? "needs" : null)}
      >
        {needsNote === null ? (
          <ul>
            <NeedsRows needs={model.needs} {...rows} />
          </ul>
        ) : (
          <p className="px-2.5 py-1.5 text-sm leading-5 text-muted-foreground">{needsNote}</p>
        )}
      </RailFlyout>
      <RailFlyout
        icon={ActivityIcon}
        title="Working"
        tone="working"
        count={model.working.length}
        open={flyout === "working"}
        onOpenChange={(next) => setFlyout(next ? "working" : null)}
      >
        {workingNote === null ? (
          <ul>
            <WorkingRows working={model.working} {...rows} />
          </ul>
        ) : (
          <p className="px-2.5 py-1.5 text-sm leading-5 text-muted-foreground">{workingNote}</p>
        )}
      </RailFlyout>
      <SideTip label="Workspaces" side="right">
        <button type="button" aria-label="Workspaces" onClick={onExpand} className={cn(STRIP_ROW, STRIP_ROW_RAIL, FOCUS_INSET, "hover:bg-sidebar-accent")}>
          <span className={STRIP_ICON}>
            <FoldersIcon className="size-4" />
          </span>
        </button>
      </SideTip>
    </>
  )
}
