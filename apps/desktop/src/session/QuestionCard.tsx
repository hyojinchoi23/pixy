import { CheckIcon, PencilLineIcon } from "lucide-react"
import { useEffect, useEffectEvent, useId, useLayoutEffect, useRef, useState, type ChangeEvent, type JSX, type KeyboardEvent, type RefObject } from "react"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"
import { useAnswerLocked, useConnection, useStore, useUiRequests, type UiAnswer, type UiAnswerFailure, type UiRequest } from "@/store"
import { isAlreadyResolved, sameKey } from "@/store/wire"
import { failureText } from "./failureText"

const CONFIRM_OPTIONS = ["Yes", "No"]
const NO_OPTIONS: readonly string[] = []
const RADIO_SELECTOR = 'button[role="radio"]'

export function QuestionDock({ session, dockRef }: { session: string; dockRef: RefObject<HTMLDivElement | null> }): JSX.Element | null {
  const store = useStore()
  const pending = useUiRequests(session)
  const locked = useAnswerLocked(session)
  const connected = useConnection().status === "connected"
  const [failures, setFailures] = useState<ReadonlyMap<UiRequest, string>>()
  const card = useRef<HTMLElement>(null)
  const focusedInCard = useRef(false)
  const request = pending[0]
  const id = request?.id
  const busy = locked || !connected

  useLayoutEffect(() => {
    const section = card.current
    if (section === null) {
      const dock = dockRef.current
      if (focusedInCard.current && dock !== null && dock.ownerDocument.activeElement === dock.ownerDocument.body) {
        dock.querySelector<HTMLTextAreaElement>('[data-slot="composer"] textarea')?.focus()
      }
      focusedInCard.current = false
      return
    }
    const document = section.ownerDocument
    const rememberFocus = (event: FocusEvent) => {
      if (event.target instanceof Node && event.target !== document.body) {
        focusedInCard.current = section.contains(event.target)
      }
    }
    document.addEventListener("focusin", rememberFocus)
    if (!busy && focusedInCard.current && document.activeElement === document.body) {
      section.querySelector<HTMLElement>(`${RADIO_SELECTOR}, input, textarea`)?.focus()
    }
    return () => document.removeEventListener("focusin", rememberFocus)
  }, [request, busy, dockRef])

  useLayoutEffect(() => {
    setFailures((current) => {
      if (current === undefined) return current
      const remaining = new Map<UiRequest, string>()
      for (const request of pending) {
        const failure = current.get(request)
        if (failure !== undefined) remaining.set(request, failure)
      }
      if (remaining.size === current.size) return current
      return remaining.size === 0 ? undefined : remaining
    })
  }, [pending])

  useLayoutEffect(() => {
    if (card.current !== null) return constrainQuestionDock(card.current)
  }, [id])

  if (request === undefined) return null

  const { key, id: requestId } = request
  const respond = async (requests: readonly UiRequest[], submit: () => Promise<void | readonly UiAnswerFailure[]>) => {
    if (store.answerLocked(session) || !store.canCommand(session, key)) return
    setFailures((current) => {
      if (current === undefined) return current
      const remaining = new Map(current)
      for (const request of requests) remaining.delete(request)
      return remaining.size === 0 ? undefined : remaining
    })
    let rejected: void | readonly UiAnswerFailure[]
    try {
      rejected = await submit()
    } catch (error) {
      rejected = [{ requestId, error }]
    }
    if (!rejected?.length || !sameKey(store.meta(session).key, key)) return
    const attempted = new Set(requests)
    const stillPending = new Map(store.requests(session).filter((entry) => attempted.has(entry)).map((entry) => [entry.id, entry]))
    const next = new Map<UiRequest, string>()
    for (const { requestId, error } of rejected) {
      const entry = stillPending.get(requestId)
      if (entry !== undefined && !isAlreadyResolved(error)) next.set(entry, failureText(error))
    }
    if (next.size > 0) setFailures((current) => new Map([...(current ?? []), ...next]))
  }
  const answer = (value: UiAnswer) => {
    if (store.requests(session)[0]?.id !== requestId) return
    void respond([request], () => store.answerUi(request.session, key, requestId, value))
  }
  return (
    <QuestionCard
      key={requestId}
      cardRef={card}
      request={request}
      count={pending.length}
      busy={busy}
      failure={failures?.get(request)}
      onAnswer={answer}
      onDecline={() => { void respond(pending, () => store.cancelUiRequests(session, pending)) }}
    />
  )
}

function constrainQuestionDock(card: HTMLElement): (() => void) | undefined {
  const dock = card.closest<HTMLElement>('[data-slot="session-dock"]')
  const composer = dock?.querySelector<HTMLElement>('[data-slot="composer"]')
  const body = card.querySelector<HTMLElement>('[data-slot="question-card-body"]')
  const title = body?.querySelector<HTMLElement>('[data-slot="question-card-title"]')
  const footer = card.querySelector<HTMLElement>('[data-slot="question-card-footer"]')
  if (dock == null || composer == null || body == null || title == null || footer == null) return

  const pixels = (value: string) => Number.parseFloat(value) || 0
  const measure = () => {
    const cardStyle = getComputedStyle(card)
    const bodyStyle = getComputedStyle(body)
    const dockStyle = getComputedStyle(dock)
    const cardBounds = card.getBoundingClientRect()
    const fixedCardHeight = footer.getBoundingClientRect().bottom - cardBounds.top - body.getBoundingClientRect().height
      + pixels(cardStyle.paddingBottom) + pixels(cardStyle.borderBottomWidth)
    const leadLine = pixels(getComputedStyle(title).lineHeight)
    const cardFloor = fixedCardHeight + leadLine + pixels(bodyStyle.paddingTop) + pixels(bodyStyle.paddingBottom)
    const dockFloor = cardFloor + composer.getBoundingClientRect().bottom - cardBounds.bottom
      + pixels(dockStyle.paddingTop) + pixels(dockStyle.paddingBottom)
    card.style.setProperty("--question-card-floor", `${cardFloor}px`)
    dock.style.setProperty("--question-dock-floor", `${dockFloor}px`)
  }
  measure()
  const observer = new ResizeObserver(measure)
  for (const element of [card, body, title, footer, composer]) observer.observe(element)
  return () => {
    observer.disconnect()
    dock.style.removeProperty("--question-dock-floor")
  }
}

function QuestionCard({ cardRef, request, count, busy, failure, onAnswer, onDecline }: {
  cardRef: RefObject<HTMLElement | null>
  request: UiRequest
  count: number
  busy: boolean
  failure?: string
  onAnswer: (answer: UiAnswer) => void
  onDecline: () => void
}): JSX.Element {
  const [picked, setPicked] = useState<number | null>(null)
  const [value, setValue] = useState(request.prefill ?? "")
  const editor = useRef<HTMLTextAreaElement>(null)
  const leadId = useId()
  const { method } = request
  const title = request.title || "Answer needed"
  const options = method === "confirm" ? CONFIRM_OPTIONS : method === "select" ? request.options : NO_OPTIONS

  useLayoutEffect(() => {
    const area = editor.current
    if (area === null) return
    const resize = () => {
      area.style.height = "auto"
      area.style.height = `${area.scrollHeight}px`
    }
    resize()
    const observer = new ResizeObserver(resize)
    observer.observe(area)
    return () => observer.disconnect()
  }, [value])

  const choose = (index: number) => {
    setPicked(index)
    setValue("")
  }
  const option = picked === null ? undefined : options[picked]
  let answer: UiAnswer | null = null
  if (option !== undefined) {
    answer = method === "confirm" ? { confirmed: picked === 0 } : { value: option }
  } else if (method === "input" || method === "editor" || (method === "select" && value.trim() !== "")) {
    answer = { value }
  }

  const send = () => {
    if (!busy && answer !== null) onAnswer(answer)
  }

  const onDigit = useEffectEvent((event: globalThis.KeyboardEvent) => {
    if (busy || event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey || event.isComposing || !/^[1-9]$/.test(event.key)) return
    const index = Number(event.key) - 1
    if (index >= options.length) return
    const section = cardRef.current
    if (section === null) return
    const target = event.target instanceof Element ? event.target : null
    const dialog = target?.closest('[role="dialog"]')
    if (dialog != null && dialog !== section) return
    if (target?.closest('input, textarea, [contenteditable], [role="menu"], [role="listbox"]')) return
    event.preventDefault()
    choose(index)
    if (target?.matches(RADIO_SELECTOR) && section.contains(target)) {
      section.querySelectorAll<HTMLButtonElement>(RADIO_SELECTOR)[index]?.focus()
    }
  })

  const hasOptions = options.length > 0
  useEffect(() => {
    if (!hasOptions) return
    const handleDigit = (event: globalThis.KeyboardEvent) => onDigit(event)
    window.addEventListener("keydown", handleDigit)
    return () => window.removeEventListener("keydown", handleDigit)
  }, [hasOptions])

  const onRadioKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (busy || event.ctrlKey || event.metaKey || event.altKey || event.nativeEvent.isComposing) return
    let direction: number
    switch (event.key) {
      case "ArrowUp":
      case "ArrowLeft":
        direction = -1
        break
      case "ArrowDown":
      case "ArrowRight":
        direction = 1
        break
      default:
        return
    }
    event.preventDefault()
    const next = (index + direction + options.length) % options.length
    choose(next)
    event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>(RADIO_SELECTOR)[next]?.focus()
  }

  const textbox = {
    "aria-label": method === "select" ? "Write your own answer" : title,
    placeholder: method === "select" ? "Write your own" : request.placeholder ?? "Write your own",
    value,
    disabled: busy,
    onChange: (event: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => {
      setValue(event.target.value)
      setPicked(null)
    },
    onKeyDown: (event: KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => {
      if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || event.keyCode === 229) return
      event.preventDefault()
      send()
    },
    className: "min-w-0 flex-1 bg-transparent text-sm leading-5 outline-none placeholder:text-input",
  }

  return (
    <section
      ref={cardRef}
      role="dialog"
      aria-label="Pixy asks"
      aria-describedby={leadId}
      data-slot="question-card"
      className="mr-1 mb-[14px] flex min-w-0 flex-col gap-4 border border-border-strong bg-card p-[18px] text-card-foreground shadow-md"
    >
      <header className="flex shrink-0 items-center gap-2">
        <span aria-hidden className="size-1.5 shrink-0 bg-(--needs)" />
        <h2 className="heading-3">Pixy asks</h2>
        {count > 1 && <span className="ml-auto font-mono text-xs text-muted-foreground tabular-nums">1/{count}</span>}
      </header>
      <div data-slot="question-card-body" className="-m-0.5 flex flex-col gap-4 p-0.5">
        <div id={leadId} className="flex flex-col gap-0.5">
          <p data-slot="question-card-title" className="text-sm leading-[22px] wrap-anywhere">{title}</p>
          {method === "confirm" && request.message && (
            <p className="text-xs leading-[18px] wrap-anywhere whitespace-pre-wrap text-muted-foreground">{request.message}</p>
          )}
        </div>
        <div className="flex flex-col gap-1">
          {options.length > 0 && (
            <div className="flex flex-col gap-1" role="radiogroup" aria-label={title}>
              {options.map((label, index) => {
                const selected = picked === index
                return (
                  <button
                    key={index}
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    tabIndex={(picked ?? 0) === index ? 0 : -1}
                    disabled={busy}
                    onClick={() => choose(index)}
                    onKeyDown={(event) => onRadioKeyDown(event, index)}
                    className={cn("flex w-full items-start gap-3 p-2.5 text-left outline-none enabled:hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring", selected && "bg-accent")}
                  >
                    <span aria-hidden className={cn(
                      "mt-px flex size-5 shrink-0 items-center justify-center font-mono text-xs tabular-nums",
                      selected ? "bg-foreground text-background" : "border border-input text-muted-foreground",
                    )}>
                      {selected ? <CheckIcon className="size-3" strokeWidth={2.5} /> : index < 9 ? index + 1 : null}
                    </span>
                    <span className="min-w-0 text-sm leading-5 wrap-anywhere">{label}</span>
                  </button>
                )
              })}
            </div>
          )}
          {method !== "confirm" && (
            <label className={cn(
              "flex gap-3 px-2.5 py-1.5 focus-within:ring-2 focus-within:ring-ring",
              method === "editor" ? "items-start" : "items-center",
              value.trim() !== "" && "bg-accent",
            )}>
              <span aria-hidden className="flex h-7 w-5 shrink-0 items-center justify-center text-muted-foreground">
                <PencilLineIcon className="size-3.5" strokeWidth={1.75} />
              </span>
              {method === "editor"
                ? <textarea {...textbox} ref={editor} rows={1} className={cn(textbox.className, "max-h-48 resize-none overflow-y-auto py-1")} />
                : <input {...textbox} type="text" className={cn(textbox.className, "h-7")} />}
            </label>
          )}
        </div>
        {failure !== undefined && <p role="alert" className="text-xs text-destructive">{failure}</p>}
      </div>
      <div data-slot="question-card-footer" className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
        <Button type="button" variant="ghost" size="sm" className="px-1 text-muted-foreground" disabled={busy} onClick={onDecline}>
          Don't answer
        </Button>
        <Button type="button" size="sm" disabled={busy || answer === null} onClick={send}>
          Send answer
        </Button>
      </div>
    </section>
  )
}
