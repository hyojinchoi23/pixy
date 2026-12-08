import { CheckIcon, CircleAlertIcon, CopyIcon, XIcon } from "lucide-react"
import { useEffect, useState, type JSX } from "react"
import { Bubble, BubbleContent } from "@/components/ui/bubble"
import { Button } from "@/components/ui/button"
import { Message, MessageContent } from "@/components/ui/message"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"
import { useMessage, type AssistantItem } from "@/store"
import { Clipped } from "./Clipped"
import { Markdown, PlainText } from "./Markdown"

const COPY_FEEDBACK_MS = 2000

type CopyState = "idle" | "copied" | "failed"

const COPY_LABEL: Record<CopyState, string> = { idle: "Copy reply", copied: "Copied", failed: "Copy failed" }

export function UserMessage({ session, id }: { session: string; id: string }): JSX.Element | null {
  const item = useMessage(session, id)
  if (item?.kind !== "user") return null
  return (
    <Message align="end">
      <MessageContent>
        <Bubble variant="outline" align="end">
          <BubbleContent className="border-transparent! bg-accent!">
            <PlainText text={item.text} />
          </BubbleContent>
        </Bubble>
      </MessageContent>
    </Message>
  )
}

export function AssistantText({ item, thinking, flush = false }: { item: AssistantItem; thinking: boolean; flush?: boolean }): JSX.Element {
  return (
    <Message>
      <MessageContent>
        <Bubble variant="ghost">
          <BubbleContent className={cn("flex flex-col gap-3", flush && "border-0")}>
            {item.parts.map((part, index) => {
              if (part.text.trim() === "") return null
              if (part.type === "text") return <Markdown key={index} text={part.text} streaming={item.streaming} />
              if (!thinking) return null
              return (
                <div key={index} role="note" aria-label="Thinking" className="border-s ps-3 whitespace-pre-wrap text-muted-foreground">
                  <Clipped id={`${item.id}:${index}`} text={part.text.trim()} anchor="start" />
                </div>
              )
            })}
            {item.errorMessage !== null && (
              <p className="flex items-start gap-2 text-destructive">
                <CircleAlertIcon aria-hidden className="mt-1 size-4 shrink-0" />
                <span>{item.errorMessage}</span>
              </p>
            )}
          </BubbleContent>
        </Bubble>
      </MessageContent>
    </Message>
  )
}

function CopyButton({ text }: { text: string }): JSX.Element {
  const [state, setState] = useState<CopyState>("idle")
  useEffect(() => {
    if (state === "idle") return
    const timer = setTimeout(() => setState("idle"), COPY_FEEDBACK_MS)
    return () => clearTimeout(timer)
  }, [state])
  const copy = () => {
    Promise.resolve()
      .then(() => navigator.clipboard.writeText(text))
      .then(
        () => setState("copied"),
        () => setState("failed"),
      )
  }
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button variant="ghost" size="icon-sm" className="text-muted-foreground" aria-label={COPY_LABEL[state]} onClick={copy}>
          {state === "copied" ? <CheckIcon /> : state === "failed" ? <XIcon className="text-destructive" /> : <CopyIcon />}
          <span role="status" className="sr-only">
            {state === "idle" ? "" : COPY_LABEL[state]}
          </span>
        </Button>
      </TooltipTrigger>
      <TooltipContent>{COPY_LABEL[state]}</TooltipContent>
    </Tooltip>
  )
}

export function Reply({ session, id, thinking }: { session: string; id: string; thinking: boolean }): JSX.Element | null {
  const item = useMessage(session, id)
  if (item?.kind !== "assistant") return null
  const text = item.parts
    .filter((part) => part.type === "text")
    .map((part) => part.text)
    .join("\n\n")
    .trim()
  return (
    <div>
      <AssistantText item={item} thinking={thinking} flush />
      {text !== "" && (
        <div className="flex pt-2.5">
          <CopyButton text={text} />
        </div>
      )}
    </div>
  )
}
