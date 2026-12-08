import * as React from "react"
import { CheckIcon, PencilLineIcon } from "lucide-react"
import { cn } from "@/lib/utils"
import { Button } from "@/components/ui/button"

/*
 * Pixy: requests that wait for the user, docked above the Composer (never in the scrolling
 * transcript). Layout taken from Sphere's QuestionCard and PermissionCard; Pixy look: square,
 * black `border-strong` frame and `elevation-2` (Tailwind `shadow-md`), IBM Plex.
 *
 * Both cards share one frame:
 *   header   amber `needs` square · mono title                         · right: position or kind
 *   lead     what is asked (14px) + one gray line (12px)
 *   body     options (QuestionCard) or the command (PermissionCard)
 *   footer   left: a text-only action · right: secondary, then primary at the end
 */

function RequestCard({ title, meta, className, children, ...props }: React.ComponentProps<"section"> & { title: string; meta?: React.ReactNode }) {
  return (
    <section
      role="dialog"
      aria-label={title}
      data-slot="request-card"
      className={cn("flex min-w-0 flex-col gap-4 border border-border-strong bg-card p-[18px] text-card-foreground shadow-md", className)}
      {...props}
    >
      <header className="flex items-center gap-2">
        <span aria-hidden className="size-1.5 shrink-0 bg-needs" />
        <span className="font-mono text-[15px] leading-[22px] font-semibold">{title}</span>
        {meta != null && <span className="ml-auto font-mono text-xs text-muted-foreground tabular-nums">{meta}</span>}
      </header>
      {children}
    </section>
  )
}

function RequestLead({ text, note }: { text: React.ReactNode; note?: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-0.5">
      <div className="text-sm leading-[22px]">{text}</div>
      {note && <div className="text-xs leading-[18px] text-muted-foreground">{note}</div>}
    </div>
  )
}

function RequestFooter({ children }: { children: React.ReactNode }) {
  return <div className="flex flex-wrap items-center gap-2 pt-0.5">{children}</div>
}

/* ---------------------------------------------------------------- QuestionCard */

type QuestionOption = { label: string; description?: string; recommended?: boolean }
type Question = { question: string; options?: QuestionOption[]; multiple?: boolean }
type QuestionAnswer = { picked: number[]; text?: string }

function QuestionCard({
  questions,
  agent = "Pixy",
  initialIndex = 0,
  initialPicked,
  onAnswer,
  onDecline,
  answerAction,
  declineAction,
  className,
}: {
  questions: Question[]
  agent?: string
  initialIndex?: number
  /** Picked option indices per question. Defaults to each question's recommended option. */
  initialPicked?: number[][]
  onAnswer?: (answers: QuestionAnswer[]) => void
  onDecline?: () => void
  /** Same as onAnswer / onDecline, for hosts that only pass non-`on*` callback props. */
  answerAction?: (answers: QuestionAnswer[]) => void
  declineAction?: () => void
  className?: string
}) {
  const [index, setIndex] = React.useState(Math.min(initialIndex, questions.length - 1))
  const [picked, setPicked] = React.useState<number[][]>(
    () => initialPicked ?? questions.map((q) => {
      const r = (q.options ?? []).findIndex((o) => o.recommended)
      return r >= 0 ? [r] : []
    }),
  )
  const [text, setText] = React.useState<string[]>(() => questions.map(() => ""))
  const q = questions[index]
  const options = q.options ?? []
  const sel = picked[index] ?? []
  const answered = (i: number) => (picked[i] ?? []).length > 0 || (text[i] ?? "").trim().length > 0
  const last = index === questions.length - 1
  const ready = last ? questions.every((_, i) => answered(i)) : answered(index)

  const choose = (o: number) => {
    setPicked((all) => all.map((p, i) => {
      if (i !== index) return p
      if (questions[i].multiple) return p.includes(o) ? p.filter((x) => x !== o) : [...p, o].sort()
      return [o]
    }))
    if (!questions[index].multiple) setText((all) => all.map((t, i) => (i === index ? "" : t)))
  }

  React.useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.ctrlKey || event.metaKey || event.altKey || !/^[1-9]$/.test(event.key)) return
      const target = event.target
      if (target instanceof HTMLElement && target.closest("textarea, input, [contenteditable=true]")) return
      const o = Number(event.key) - 1
      if (!options[o]) return
      event.preventDefault()
      choose(o)
    }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  })

  const send = () => {
    const answers = questions.map((_, i) => ({ picked: picked[i] ?? [], text: (text[i] ?? "").trim() || undefined }))
    ;(onAnswer ?? answerAction)?.(answers)
  }

  return (
    <RequestCard title={`${agent} asks`} meta={questions.length > 1 ? `${index + 1}/${questions.length}` : undefined} className={className} data-slot="question-card">
      <RequestLead text={q.question} note={q.multiple ? "Choose one or more" : undefined} />
      <div className="flex flex-col gap-1" role={q.multiple ? "group" : "radiogroup"} aria-label={q.question}>
        {options.map((o, i) => {
          const on = sel.includes(i)
          return (
            <button
              key={o.label}
              type="button"
              role={q.multiple ? "checkbox" : "radio"}
              aria-checked={on}
              onClick={() => choose(i)}
              className={cn("flex w-full items-start gap-3 p-2.5 text-left outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring", on && "bg-accent")}
            >
              <span
                aria-hidden
                className={cn(
                  "mt-px flex size-5 shrink-0 items-center justify-center font-mono text-xs tabular-nums",
                  on ? "bg-foreground text-background" : "border border-input text-muted-foreground",
                )}
              >
                {on ? <CheckIcon className="size-3" strokeWidth={2.5} /> : i + 1}
              </span>
              <span className="flex min-w-0 flex-1 flex-col gap-[3px]">
                <span className="flex flex-wrap items-center gap-2 text-sm leading-5">
                  {o.label}
                  {o.recommended && <span className="bg-success-bg px-1.5 text-xs leading-[18px] text-success">Recommended</span>}
                </span>
                {o.description && <span className="text-xs leading-[18px] text-muted-foreground">{o.description}</span>}
              </span>
            </button>
          )
        })}
        <label className={cn("flex items-center gap-3 px-2.5 py-1.5", (text[index] ?? "").trim() && "bg-accent")}>
          <span aria-hidden className="flex size-5 shrink-0 items-center justify-center text-muted-foreground">
            <PencilLineIcon className="size-3.5" strokeWidth={1.75} />
          </span>
          <input
            value={text[index] ?? ""}
            onChange={(e) => {
              const v = e.target.value
              setText((all) => all.map((t, i) => (i === index ? v : t)))
              if (!q.multiple && v.trim()) setPicked((all) => all.map((p, i) => (i === index ? [] : p)))
            }}
            placeholder="Write your own"
            aria-label="Write your own answer"
            className="h-7 min-w-0 flex-1 bg-transparent text-sm outline-none placeholder:text-input"
          />
        </label>
      </div>
      <RequestFooter>
        <Button variant="ghost" size="sm" className="px-1 text-muted-foreground" onClick={() => (onDecline ?? declineAction)?.()}>
          Don't answer
        </Button>
        <span className="flex-1" />
        {index > 0 && (
          <Button variant="secondary" size="sm" onClick={() => setIndex(index - 1)}>
            Back
          </Button>
        )}
        <Button size="sm" disabled={!ready} onClick={() => (last ? send() : setIndex(index + 1))}>
          {last ? (questions.length > 1 ? "Send answers" : "Send answer") : "Next"}
        </Button>
      </RequestFooter>
    </RequestCard>
  )
}

/* -------------------------------------------------------------- PermissionCard */

type PermissionDecision = "once" | "session" | "deny"

function PermissionCard({
  request,
  reason,
  command,
  kind,
  agent = "Pixy",
  onDecide,
  decideAction,
  className,
}: {
  /** What the agent wants to do, as a question: "Run this command with network access?" */
  request: string
  /** Why, in one line. */
  reason?: string
  /** The exact command or path the approval covers. */
  command?: string
  /** What the request widens, shown top right: "network", "write", "unconfined". */
  kind?: string
  agent?: string
  onDecide?: (decision: PermissionDecision) => void
  /** Same as onDecide, for hosts that only pass non-`on*` callback props. */
  decideAction?: (decision: PermissionDecision) => void
  className?: string
}) {
  const decide = (d: PermissionDecision) => (onDecide ?? decideAction)?.(d)
  return (
    <RequestCard title={`${agent} needs permission`} meta={kind} className={className} data-slot="permission-card">
      <RequestLead text={request} note={reason} />
      {command && <pre className="m-0 overflow-x-auto bg-muted px-3 py-2.5 font-mono text-[13px] leading-5 whitespace-pre">{command}</pre>}
      <RequestFooter>
        <Button variant="ghost" size="sm" className="px-1 text-destructive hover:text-destructive" onClick={() => decide("deny")}>
          Deny
        </Button>
        <span className="flex-1" />
        <Button variant="secondary" size="sm" onClick={() => decide("session")}>
          Allow for session
        </Button>
        <Button size="sm" onClick={() => decide("once")}>
          Allow once
        </Button>
      </RequestFooter>
    </RequestCard>
  )
}

export { RequestCard, QuestionCard, PermissionCard }
export type { Question, QuestionOption, QuestionAnswer, PermissionDecision }
