import { useId, useState, type FormEvent, type JSX, type KeyboardEvent } from "react"
import { Button } from "@/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import { useUiRequests, useStore, type UiAnswer, type UiRequest } from "@/store"
import { field, viewId } from "@/store/wire"
import { failureText } from "./failureText"

function RequestCard({ request, onAnswer }: { request: UiRequest; onAnswer: (answer: UiAnswer) => Promise<void> }): JSX.Element {
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const [value, setValue] = useState(request.prefill ?? "")
  const titleId = useId()

  const answer = (next: UiAnswer) => {
    if (busy) return
    setBusy(true)
    setFailure(null)
    onAnswer(next).catch((error: unknown) => {
      if (field(error, "code") === "already_resolved") return
      setBusy(false)
      setFailure(failureText(error))
    })
  }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    answer({ value })
  }
  const submitOnModifier = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || !(event.metaKey || event.ctrlKey)) return
    event.preventDefault()
    answer({ value })
  }
  const dismiss = (
    <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => answer({ cancelled: true })}>
      Dismiss
    </Button>
  )

  const controls = (): JSX.Element => {
    switch (request.method) {
      case "select":
        return (
          <div className="flex flex-wrap gap-2">
            {request.options.map((option, index) => (
              <Button key={`${index}:${option}`} variant="outline" size="sm" disabled={busy} onClick={() => answer({ value: option })}>
                {option}
              </Button>
            ))}
            {dismiss}
          </div>
        )
      case "confirm":
        return (
          <div className="flex flex-wrap gap-2">
            <Button size="sm" disabled={busy} onClick={() => answer({ confirmed: true })}>
              Confirm
            </Button>
            <Button variant="outline" size="sm" disabled={busy} onClick={() => answer({ confirmed: false })}>
              Decline
            </Button>
          </div>
        )
      case "input":
        return (
          <form className="flex flex-wrap gap-2" onSubmit={submit}>
            <Input
              aria-labelledby={titleId}
              className="h-8 min-w-40 flex-1"
              value={value}
              placeholder={request.placeholder ?? undefined}
              disabled={busy}
              onChange={(event) => setValue(event.target.value)}
            />
            <Button type="submit" size="sm" disabled={busy}>
              Send answer
            </Button>
            {dismiss}
          </form>
        )
      case "editor":
        return (
          <form className="flex flex-col gap-2" onSubmit={submit}>
            <Textarea
              aria-labelledby={titleId}
              className="max-h-48 font-mono"
              value={value}
              disabled={busy}
              onChange={(event) => setValue(event.target.value)}
              onKeyDown={submitOnModifier}
            />
            <div className="flex flex-wrap gap-2">
              <Button type="submit" size="sm" disabled={busy}>
                Send answer
              </Button>
              {dismiss}
            </div>
          </form>
        )
    }
  }

  return (
    <Card role="group" aria-labelledby={titleId} className="gap-3 py-3">
      <CardHeader className="gap-1 px-3">
        <CardTitle id={titleId} className="heading-3">
          {request.title === "" ? "Answer needed" : request.title}
        </CardTitle>
        {request.message !== null && <CardDescription className="text-sm whitespace-pre-wrap">{request.message}</CardDescription>}
      </CardHeader>
      <CardContent className="px-3">
        {controls()}
        {failure !== null && (
          <p role="alert" className="mt-2 text-xs text-destructive">
            {failure}
          </p>
        )}
      </CardContent>
    </Card>
  )
}

export function UiRequests({ session }: { session: string }): JSX.Element {
  const store = useStore()
  const pending = useUiRequests(session)
  const first = pending[0]
  return (
    <div aria-live="polite" className="flex flex-col gap-1 not-empty:mb-2">
      {first !== undefined && (
        <>
          <RequestCard key={JSON.stringify([viewId(session, first.key), first.id])}
            request={first} onAnswer={(answer) => store.answerUi(session, first.key, first.id, answer)} />
          {pending.length > 1 && <p className="px-1 text-xs text-muted-foreground">{pending.length - 1} more waiting for your answer</p>}
        </>
      )}
    </div>
  )
}
