import { defaultRangeExtractor, useVirtualizer, type Range } from "@tanstack/react-virtual"
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type JSX, type MouseEvent, type WheelEvent } from "react"
import { cn } from "@/lib/utils"
import { useSentCount, useSessionMeta, useStore, useTranscriptIds, useTurnStatus, useUiRequests } from "@/store"
import { viewId } from "@/store/wire"
import { Reply, UserMessage } from "./Messages"
import { RowMemoryProvider } from "./rowMemory"
import { buildRows, isReply, sameRow, type Gap, type Row } from "./rows"
import { Step } from "./Step"
import { TurnHead } from "./TurnHead"
import { useItemValue } from "./useItemValue"

const EDGE = 24
const AT_END_WITHIN = 2
const OVERSCAN = 6
const ESTIMATE: Record<Row["kind"], number> = { user: 70, head: 33, step: 52, reply: 96 }
const TOP: Record<Gap, string> = { 0: "", 16: "pt-4", 32: "pt-8" }
const BOTTOM: Record<Gap, string> = { 0: "", 16: "pb-4", 32: "pb-8" }
const NO_TURNS: ReadonlySet<string> = new Set()
const NO_DURATIONS: ReadonlyMap<string, number> = new Map()

type RowProps = { session: string; row: Row; onToggle: (turn: string) => void }

function rowContent({ session, row, onToggle }: RowProps): JSX.Element {
  switch (row.kind) {
    case "user":
      return <UserMessage session={session} id={row.id} />
    case "head":
      return <TurnHead session={session} row={row} onToggle={onToggle} />
    case "step":
      return <Step session={session} id={row.id} after={row.after} />
    case "reply":
      return <Reply session={session} id={row.id} thinking={row.thinking} />
  }
}

const TranscriptRow = memo(
  function TranscriptRow(props: RowProps): JSX.Element {
    return <div className={cn(TOP[props.row.top], BOTTOM[props.row.bottom])}>{rowContent(props)}</div>
  },
  (before, after) => before.session === after.session && before.onToggle === after.onToggle && sameRow(before.row, after.row),
)

function atEnd(element: HTMLElement): boolean {
  return element.scrollHeight - element.scrollTop - element.clientHeight <= AT_END_WITHIN
}

type TranscriptProps = { session: string }

export function Transcript({ session }: TranscriptProps): JSX.Element {
  const key = useSessionMeta(session, (meta) => meta.key)
  return <TranscriptContent key={viewId(session, key)} session={session} />
}

function TranscriptContent({ session }: TranscriptProps): JSX.Element {
  const store = useStore()
  const ids = useTranscriptIds(session)
  const turn = useTurnStatus(session)
  const pending = useUiRequests(session)
  const loaded = useSessionMeta(session, (meta) => meta.loaded)
  const question = loaded ? pending[0] : undefined
  const sent = useSentCount(session)
  const lastSent = useRef(sent)
  const lastReply = useItemValue(session, ids[ids.length - 1] ?? null, isReply)
  const [opened, setOpened] = useState(NO_TURNS)
  const [durations, setDurations] = useState(NO_DURATIONS)
  const [memory] = useState(() => new Map<string, boolean>())
  const scroller = useRef<HTMLDivElement>(null)
  const content = useRef<HTMLDivElement>(null)
  const stuck = useRef(false)
  const pinned = useRef(true)
  const holding = useRef(0)

  const { rows, sticky, settled } = useMemo(
    () => buildRows({ ids, item: (id) => store.message(session, id), turn, question, opened, durations }),
    [store, session, ids, turn, question, opened, durations, lastReply],
  )

  useEffect(() => {
    if (settled === null || turn.kind !== "done" || turn.durationMs === null) return
    const duration = turn.durationMs
    setDurations((known) => (known.get(settled) === duration ? known : new Map(known).set(settled, duration)))
  }, [turn, settled])

  const rangeExtractor = useCallback(
    (range: Range) => {
      const indexes = defaultRangeExtractor(range)
      stuck.current = sticky >= 0 && range.startIndex >= sticky
      return stuck.current && !indexes.includes(sticky) ? [sticky, ...indexes] : indexes
    },
    [sticky],
  )

  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scroller.current,
    estimateSize: (index) => ESTIMATE[rows[index].kind],
    getItemKey: (index) => rows[index].key,
    rangeExtractor,
    overscan: OVERSCAN,
    paddingStart: EDGE,
    paddingEnd: EDGE,
  })

  const scrollToEnd = useCallback(() => {
    const element = scroller.current
    if (element !== null && pinned.current) element.scrollTop = element.scrollHeight
  }, [])

  useLayoutEffect(() => {
    if (lastSent.current !== sent) pinned.current = true
    lastSent.current = sent
    scrollToEnd()
  })

  useLayoutEffect(() => {
    if (content.current === null) return
    const observer = new ResizeObserver(scrollToEnd)
    observer.observe(content.current)
    return () => observer.disconnect()
  }, [scrollToEnd])

  useEffect(() => () => cancelAnimationFrame(holding.current), [])

  const follow = useCallback(() => {
    const element = scroller.current
    if (element === null || holding.current !== 0) return
    pinned.current = atEnd(element)
  }, [])

  const release = useCallback((event: WheelEvent<HTMLElement>) => {
    if (event.deltaY < 0 && event.currentTarget.scrollTop > 0) pinned.current = false
  }, [])

  const holdStill = useCallback((event: MouseEvent<HTMLElement>) => {
    const element = scroller.current
    if (element === null || !(event.target instanceof Element) || event.target.closest("button") === null) return
    pinned.current = false
    cancelAnimationFrame(holding.current)
    holding.current = requestAnimationFrame(() => {
      holding.current = requestAnimationFrame(() => {
        holding.current = 0
        pinned.current = atEnd(element)
      })
    })
  }, [])

  const toggle = useCallback((turnKey: string) => {
    setOpened((current) => {
      const next = new Set(current)
      if (!next.delete(turnKey)) next.add(turnKey)
      return next
    })
  }, [])

  return (
    <RowMemoryProvider value={memory}>
      <div
        ref={scroller}
        role="region"
        aria-label="Conversation"
        tabIndex={0}
        onScroll={follow}
        onWheel={release}
        className="min-h-0 flex-1 scroll-pt-12 overflow-y-auto px-6 [overflow-anchor:none] focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
      >
        <div ref={content} className="mx-auto w-full max-w-180">
          <div className="relative flow-root" style={{ height: virtualizer.getTotalSize() }} onClickCapture={holdStill}>
            {virtualizer.getVirtualItems().map((item) => {
              const pinnedHead = stuck.current && item.index === sticky
              return (
                <div
                  key={item.key}
                  ref={virtualizer.measureElement}
                  data-index={item.index}
                  className={cn("left-0 w-full", pinnedHead ? "sticky top-0 z-10 mt-6 shadow-raised" : "absolute top-0")}
                  style={pinnedHead ? undefined : { transform: `translateY(${item.start}px)` }}
                >
                  <TranscriptRow session={session} row={rows[item.index]} onToggle={toggle} />
                </div>
              )
            })}
          </div>
        </div>
      </div>
    </RowMemoryProvider>
  )
}
