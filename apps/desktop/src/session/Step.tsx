import { useMemo, useState, type JSX } from "react"
import { Diff } from "@/components/pixy/diff"
import { ToolCall, type ToolStatus } from "@/components/pixy/tool-call"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"
import { useMessage, type ToolItem } from "@/store"
import { Clipped } from "./Clipped"
import { AssistantText } from "./Messages"
import { parseDiff } from "./parseDiff"
import { useRowMemory } from "./rowMemory"
import { isCard } from "./rows"
import { formatArgs, summarizeArgs } from "./toolArgs"
import { useItemValue } from "./useItemValue"

const LONG_DIFF_LINES = 16

function ToolBody({ item, status, output }: { item: ToolItem; status: ToolStatus; output: string }): JSX.Element {
  const args = formatArgs(item)
  return (
    <>
      {args !== "" && (
        <span role="group" aria-label="Arguments" className="block text-foreground">
          <Clipped id={`${item.id}:args`} text={args} anchor="start" />
        </span>
      )}
      <span role="group" aria-label="Output" className={cn("block", args !== "" && "-mx-3 mt-2.5 border-t px-3 pt-2.5")}>
        {output === "" ? (
          <span className="font-sans text-xs">No output</span>
        ) : (
          <Clipped id={`${item.id}:output`} text={output} anchor={status === "done" ? "start" : "end"} />
        )}
      </span>
    </>
  )
}

function ToolCard({ item }: { item: ToolItem }): JSX.Element {
  const memory = useRowMemory()
  const status: ToolStatus = item.status === "error" ? "failed" : item.status
  const output = item.output.trimEnd()
  const slot = `card:${item.id}`

  return (
    <ToolCall
      tool={item.name}
      args={summarizeArgs(item)}
      status={status}
      defaultOpen={memory?.get(slot)}
      onToggleOpen={(open) => memory?.set(slot, open)}
    >
      {status !== "running" || output !== "" ? <ToolBody item={item} status={status} output={output} /> : null}
    </ToolCall>
  )
}

function EditDiff({ item, diff }: { item: ToolItem; diff: string }): JSX.Element {
  const memory = useRowMemory()
  const slot = `more:${item.id}:diff`
  const [full, setFull] = useState(() => memory?.get(slot) === true)
  const { lines, added, removed } = useMemo(() => {
    const lines = parseDiff(diff)
    return { lines, added: lines.filter((line) => line.type === "add").length, removed: lines.filter((line) => line.type === "remove").length }
  }, [diff])
  const long = lines.length > LONG_DIFF_LINES
  const toggle = () => {
    memory?.set(slot, !full)
    setFull(!full)
  }
  return (
    <div className="flex flex-col items-start gap-1">
      <Diff path={summarizeArgs(item)} lines={full ? lines : lines.slice(0, LONG_DIFF_LINES)} added={added} removed={removed} className="w-full" />
      {long && (
        <Button variant="link" size="xs" className="px-0" aria-expanded={full} onClick={toggle}>
          {full ? "Show less" : "Show more"}
        </Button>
      )}
    </div>
  )
}

export function Step({ session, id, after }: { session: string; id: string; after: string | null }): JSX.Element | null {
  const item = useMessage(session, id)
  const follows = useItemValue(session, after, isCard)
  if (item === undefined || item.kind === "user") return null
  if (item.kind === "assistant") return <AssistantText item={item} thinking />
  if (item.diff !== null && item.status === "done") return <EditDiff item={item} diff={item.diff.diff} />
  return (
    <div className={cn(follows && "-mt-2")}>
      <ToolCard item={item} />
    </div>
  )
}
