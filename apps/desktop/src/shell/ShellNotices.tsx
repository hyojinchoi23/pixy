import type { ReactNode } from "react"
import { CircleAlertIcon } from "lucide-react"
import { Alert, AlertDescription } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"
import type { ConnectionState } from "@/store"
import { FOCUS_RING } from "./rows"

function Notice({ tone, live, action, children }: { tone: "destructive" | "warning"; live: "alert" | "status"; action?: ReactNode; children: ReactNode }) {
  return (
    <Alert
      variant={tone}
      role={live}
      className="flex shrink-0 items-center gap-3 rounded-none border-x-0 border-t-0 px-3 py-2 [&>svg]:translate-y-0"
    >
      <CircleAlertIcon className="shrink-0" />
      <AlertDescription className="min-w-0 flex-1">{children}</AlertDescription>
      {action}
    </Alert>
  )
}

function NoticeAction({ onPress, children }: { onPress: () => void; children: ReactNode }) {
  return (
    <Button type="button" variant="outline" size="sm" onClick={onPress} className={cn("text-foreground", FOCUS_RING)}>
      {children}
    </Button>
  )
}

function ConnectionNotice({ connection, onConnect }: { connection: ConnectionState; onConnect: () => void }) {
  switch (connection.status) {
    case "idle":
    case "connecting":
    case "connected":
      return null
    case "failed":
      return (
        <Notice tone="destructive" live="alert" action={<NoticeAction onPress={onConnect}>Try again</NoticeAction>}>
          Pixy could not connect. {connection.error.message}
        </Notice>
      )
    case "closed":
      return (
        <Notice tone="destructive" live="alert" action={<NoticeAction onPress={onConnect}>Reconnect</NoticeAction>}>
          The connection to pixy serve closed.
        </Notice>
      )
    case "reconnecting":
      return (
        <Notice tone="warning" live="status">
          {connection.attempt === null ? "Reconnecting to pixy serve." : `Reconnecting to pixy serve, attempt ${connection.attempt}.`}
        </Notice>
      )
  }
}

export function ShellNotices({
  connection,
  error,
  onConnect,
  onDismiss,
}: {
  connection: ConnectionState
  error: string | null
  onConnect: () => void
  onDismiss: () => void
}) {
  const { pollError } = connection
  return (
    <>
      <ConnectionNotice connection={connection} onConnect={onConnect} />
      {pollError != null && <Notice tone="destructive" live="alert">{pollError}</Notice>}
      {error !== null && (
        <Notice tone="destructive" live="alert" action={<NoticeAction onPress={onDismiss}>Dismiss</NoticeAction>}>
          {error}
        </Notice>
      )}
    </>
  )
}
