import { CircleAlertIcon, UnplugIcon } from "lucide-react"
import { useRef, type JSX } from "react"
import { LoadingSkeleton, SkeletonBlock } from "@/components/pixy/loading-skeleton"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { TooltipProvider } from "@/components/ui/tooltip"
import { useSessionMeta, useStore, type SessionEnd } from "@/store"
import { viewId } from "@/store/wire"
import { Composer } from "./Composer"
import { ConversationRenderCache } from "./Markdown"
import { QuestionDock } from "./QuestionCard"
import { Transcript } from "./Transcript"
import "./dock.css"

const ENDED: Record<SessionEnd, string> = {
  closed: "This session was stopped. Open it again from the sidebar to continue.",
  lost: "The host no longer runs this session. Open it again from the sidebar to continue.",
}

function NoSession(): JSX.Element {
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center p-6">
      <div className="flex max-w-xs flex-col gap-2 text-center">
        <h1 className="heading-3">No session open</h1>
        <p className="text-sm text-muted-foreground">Pick a session in the sidebar, or start a new one.</p>
      </div>
    </div>
  )
}

function MessagesSkeleton(): JSX.Element {
  return (
    <div className="mx-auto flex max-w-180 flex-col gap-4">
      <SkeletonBlock className="h-14 w-3/5 self-end" />
      <SkeletonBlock className="mt-4 h-6 w-36" />
      <SkeletonBlock className="h-5 w-full" />
      <SkeletonBlock className="h-5 w-4/5" />
      <SkeletonBlock className="h-9 w-full" />
      <SkeletonBlock className="h-9 w-full" />
      <SkeletonBlock className="h-5 w-2/3" />
    </div>
  )
}

type SessionProps = { session: string; onOpenPanel?: () => void }

function TranscriptPane({ session }: Pick<SessionProps, "session">): JSX.Element {
  const store = useStore()
  const shown = useSessionMeta(session, (meta) => meta.hasTranscript || meta.ended !== null)
  const notice = useSessionMeta(session, (meta) => {
    if (meta.loaded || meta.ended !== null) return null
    if (meta.hasTranscript) return "This transcript is out of date."
    return meta.snapshotFailed ? "Pixy could not load this transcript." : null
  })
  const key = useSessionMeta(session, (meta) => meta.key)
  return (
    <ConversationRenderCache key={viewId(session, key)}>
      {notice !== null && (
        <Alert variant="warning" role="status" className="mx-6 mt-4 flex shrink-0 items-center gap-3 py-2 [&>svg]:translate-y-0">
          <CircleAlertIcon className="shrink-0" />
          <AlertDescription className="flex-1">{notice}</AlertDescription>
          <Button type="button" size="sm" variant="outline" onClick={() => store.retrySnapshot(session)}>Retry transcript</Button>
        </Alert>
      )}
      <LoadingSkeleton
        loading={!shown}
        label="Loading messages"
        skeleton={<MessagesSkeleton />}
        className="min-h-0 flex-1 overflow-hidden px-6 pt-6"
      >
        <Transcript session={session} />
      </LoadingSkeleton>
    </ConversationRenderCache>
  )
}

function Session({ session, onOpenPanel }: SessionProps): JSX.Element {
  const key = useSessionMeta(session, (meta) => meta.key)
  const ended = useSessionMeta(session, (meta) => meta.ended)
  const loaded = useSessionMeta(session, (meta) => meta.loaded)
  const dock = useRef<HTMLDivElement>(null)
  return (
    <>
      <TranscriptPane session={session} />
      <div ref={dock} data-slot="session-dock" className="px-6 pt-2 pb-5">
        <div data-slot="session-dock-content" className="mx-auto flex w-full max-w-180 flex-col">
          {ended !== null && (
            <Alert className="mb-2">
              <UnplugIcon />
              <AlertTitle>Session ended</AlertTitle>
              <AlertDescription>{ENDED[ended]}</AlertDescription>
            </Alert>
          )}
          {loaded && ended === null && <QuestionDock key={viewId(session, key)} session={session} dockRef={dock} />}
          <Composer session={session} disabled={!loaded || ended !== null} onOpenPanel={onOpenPanel} />
        </div>
      </div>
    </>
  )
}

export function SessionView({ sessionId, onOpenPanel }: Omit<SessionProps, "session"> & { sessionId: string | null }): JSX.Element {
  return (
    <TooltipProvider>
      <main className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-background">
        {sessionId === null ? <NoSession /> : <Session key={sessionId} session={sessionId} onOpenPanel={onOpenPanel} />}
      </main>
    </TooltipProvider>
  )
}
