import { ArrowUpIcon, CircleAlertIcon, SquareIcon } from "lucide-react"
import { Fragment, useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type JSX, type KeyboardEvent } from "react"
import { Button } from "@/components/ui/button"
import { Kbd } from "@/components/ui/kbd"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import type { ConversationKey } from "@/bridge/types"
import { useConnection, useSessionMeta, useStore, useTurnStatus, type PromptMode } from "@/store"
import { sameKey, viewId } from "@/store/wire"
import { ContextUsage } from "./ContextUsage"
import { failureText } from "./failureText"
import { ModelMenu } from "./ModelMenu"
import { PromptQueue } from "./PromptQueue"

const IME_KEY_CODE = 229
const TEXT_INSET = 8
const BUTTON_GAP = 8
const WRAP_SLACK = 4
const ON_MAC = /Mac|iPhone|iPad/.test(navigator.userAgent)
const MODIFIER_KEY = ON_MAC ? "⌘" : "Ctrl"
const MODIFIER_NAME = ON_MAC ? "Command" : "Control"

type Hint = { keys: readonly string[]; label: string }

const IDLE_HINTS: readonly Hint[] = [
  { keys: ["Enter"], label: "send" },
  { keys: ["⇧", "Enter"], label: "new line" },
]

const WORKING_HINTS: readonly Hint[] = [
  { keys: ["Enter"], label: "queue" },
  { keys: [MODIFIER_KEY, "Enter"], label: "steer" },
  { keys: ["⇧", "Enter"], label: "new line" },
]

const SENT: Record<Exclude<PromptMode, "prompt">, string> = {
  follow_up: "Queued for after this turn.",
  steer: "Sent to steer this turn.",
}

type Notice = { tone: "status" | "error"; text: string }

function Hints({ hints }: { hints: readonly Hint[] }): JSX.Element {
  return (
    <>
      {hints.map((hint, index) => (
        <Fragment key={hint.label}>
          {index > 0 && <span className="mx-1.5">·</span>}
          {hint.keys.map((key) => (
            <Kbd key={key} className="mr-0.5 bg-transparent px-0.5 text-muted-foreground">
              {key}
            </Kbd>
          ))}
          <span className="ml-0.5">{hint.label}</span>
        </Fragment>
      ))}
    </>
  )
}

type ComposerProps = { session: string; disabled?: boolean; onOpenPanel?: () => void }

export function Composer(props: ComposerProps): JSX.Element {
  const { session } = props
  const expected = useSessionMeta(session, (meta) => meta.ended === "closed" ? null : meta.key)
  const loaded = useSessionMeta(session, (meta) => meta.loaded && meta.ended === null)
  const connected = useConnection().status === "connected"
  const draftKey = viewId(session, expected)
  return (
    <ConversationComposer {...props} key={draftKey} expected={expected}
      disabled={props.disabled || !loaded || !connected || expected === null} />
  )
}

function ConversationComposer({
  session,
  disabled,
  onOpenPanel,
  expected,
}: ComposerProps & { expected: ConversationKey | null }): JSX.Element {
  const store = useStore()
  const working = useTurnStatus(session).kind === "working"
  const canStop = expected !== null && store.canAbort(session, expected)
  const [draft, setDraft] = useState(() => expected === null ? "" : store.draft(session, expected))
  const editDraft = (value: string) => {
    if (expected !== null) store.editDraft(session, expected, value)
    setDraft(value)
  }
  const [multiline, setMultiline] = useState(false)
  const [stopping, setStopping] = useState(false)
  const [notice, setNotice] = useState<Notice | null>(null)
  const grid = useRef<HTMLDivElement>(null)
  const field = useRef<HTMLTextAreaElement>(null)
  const composing = useRef(false)
  const probe = useRef<HTMLSpanElement>(null)
  const hintId = useId()
  const fail = useCallback((error: unknown) => setNotice({ tone: "error", text: failureText(error) }), [])

  useEffect(() => {
    if (!working) setNotice((current) => (current?.tone === "status" ? null : current))
  }, [working])

  useLayoutEffect(() => {
    const row = grid.current
    const area = field.current
    const mirror = probe.current
    if (row === null || area === null || mirror === null) return
    const measure = () => {
      if (row.clientWidth === 0) return
      const button = row.querySelector<HTMLElement>("[data-composer-button]")
      const room = row.clientWidth - (button?.offsetWidth ?? 0) - BUTTON_GAP - TEXT_INSET - WRAP_SLACK
      const wraps = draft.includes("\n") || mirror.offsetWidth > room
      if (wraps !== multiline) {
        setMultiline(wraps)
        return
      }
      area.style.height = "auto"
      area.style.height = `${area.scrollHeight}px`
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(row)
    return () => observer.disconnect()
  }, [draft, multiline])

  const empty = draft.trim() === ""

  const send = (mode: PromptMode) => {
    if (empty || disabled || expected === null) return
    const revision = store.commandRevision(session, expected)
    if (revision === null) return
    const message = draft.trim()
    editDraft("")
    setNotice(null)
    store.sendPrompt(session, expected, message, mode).then(
      (disposition) => {
        if (store.commandRevision(session, expected) !== revision) return
        if (disposition === "queued") setNotice({ tone: "status", text: SENT[mode === "steer" ? "steer" : "follow_up"] })
        if (disposition === "handled") setNotice({ tone: "status", text: "Handled by an extension." })
      },
      (error: unknown) => {
        const { key, ended } = store.meta(session)
        if (ended === "closed" || !sameKey(expected, key)) return
        if (store.draft(session, expected) === "") editDraft(message)
        fail(error)
      },
    )
  }

  const stop = () => {
    if (stopping || expected === null || !store.canAbort(session, expected)) return
    setStopping(true)
    store
      .abort(session, expected)
      .catch(fail)
      .finally(() => setStopping(false))
  }

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (composing.current || event.nativeEvent.isComposing || event.keyCode === IME_KEY_CODE) return
    if (event.key === "Escape" && working) {
      event.preventDefault()
      stop()
      return
    }
    if (event.key !== "Enter" || event.shiftKey || event.altKey) return
    event.preventDefault()
    if (!working) send("prompt")
    else send(event.metaKey || event.ctrlKey ? "steer" : "follow_up")
  }

  const sendLabel = working ? "Queue" : "Send"
  const hint = working
    ? `Enter queues the message for after this turn. ${MODIFIER_NAME} Enter steers this turn. Shift Enter adds a new line.`
    : "Enter sends the message. Shift Enter adds a new line."

  return (
    <div data-slot="composer" className="flex min-w-0 flex-col gap-2">
      <PromptQueue session={session} expected={disabled ? null : expected} onError={fail} />
      <div className="border border-input bg-card p-2 shadow-raised focus-within:ring-2 focus-within:ring-ring focus-within:ring-offset-2 focus-within:ring-offset-background">
        <div
          ref={grid}
          data-multiline={multiline}
          className={cn("relative grid grid-cols-[minmax(0,1fr)_auto] items-end", multiline && "gap-y-2")}
          style={{ gridTemplateAreas: multiline ? '"text text" ". send"' : '"text send"' }}
        >
          <span aria-hidden className="pointer-events-none invisible absolute size-0 overflow-hidden">
            <span ref={probe} className="text-sm whitespace-pre">
              {draft}
            </span>
          </span>
          {draft === "" && !disabled && (
            <span aria-hidden className="pointer-events-none self-start truncate ps-2 text-sm leading-8 text-muted-foreground [grid-area:text]">
              <Hints hints={working ? WORKING_HINTS : IDLE_HINTS} />
            </span>
          )}
          <span id={hintId} className="sr-only">{hint}</span>
          <textarea
            ref={field}
            rows={1}
            value={draft}
            disabled={disabled}
            aria-label="Message Pixy"
            aria-describedby={hintId}
            onChange={(event) => editDraft(event.target.value)}
            onKeyDown={onKeyDown}
            onCompositionStart={() => { composing.current = true }}
            onCompositionEnd={() => { composing.current = false }}
            onBlur={() => { composing.current = false }}
            className="max-h-38 min-h-8 min-w-0 resize-none overflow-y-auto bg-transparent py-1.5 ps-2 text-sm leading-5 outline-none [grid-area:text] disabled:cursor-not-allowed"
          />
          {working && (empty || disabled) ? (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  data-composer-button="stop"
                  variant="destructive"
                  size="icon-sm"
                  className="ms-2 rounded-full [grid-area:send]"
                  aria-label="Stop (Esc)"
                  disabled={!canStop || stopping}
                  onClick={stop}
                >
                  <SquareIcon className="size-3 fill-current" />
                </Button>
              </TooltipTrigger>
              <TooltipContent>Stop (Esc)</TooltipContent>
            </Tooltip>
          ) : (
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  data-composer-button="send"
                  size="icon-sm"
                  className="ms-2 rounded-full [grid-area:send]"
                  aria-label={sendLabel}
                  disabled={empty || disabled}
                  onClick={() => send(working ? "follow_up" : "prompt")}
                >
                  <ArrowUpIcon />
                </Button>
              </TooltipTrigger>
              <TooltipContent>{working ? "Queue for after this turn" : sendLabel}</TooltipContent>
            </Tooltip>
          )}
        </div>
      </div>

      <div className="flex min-w-0 items-center gap-1 px-1 text-xs whitespace-nowrap text-muted-foreground">
        {notice !== null && (
          <p
            role={notice.tone === "error" ? "alert" : "status"}
            title={notice.text}
            className={cn("flex min-w-0 flex-1 items-center gap-1.5 px-1.5", notice.tone === "error" && "text-destructive")}
          >
            {notice.tone === "error" && <CircleAlertIcon aria-hidden className="size-3.5 shrink-0" />}
            <span className="truncate">{notice.text}</span>
          </p>
        )}
        <div className="ms-auto flex min-w-0 items-center gap-0.5">
          <ContextUsage session={session} onOpenPanel={onOpenPanel} />
          {!disabled && expected !== null && <ModelMenu session={session} expected={expected} onError={fail} />}
        </div>
      </div>
    </div>
  )
}
