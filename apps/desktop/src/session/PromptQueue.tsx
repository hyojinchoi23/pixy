import type { ConversationKey } from "@/bridge/types"
import { Button } from "@/components/ui/button"
import { usePromptQueue, useStore } from "@/store"

function QueuedMessages({ label, messages }: { label: string; messages: readonly string[] }) {
  if (messages.length === 0) return null
  return (
    <section aria-label={label} className="min-w-0 px-3 py-2">
      <h3 className="text-xs font-medium text-muted-foreground">{label}</h3>
      <ul className="mt-1 max-h-32 overflow-y-auto text-sm">
        {messages.map((message, index) => (
          <li key={index} className="whitespace-pre-wrap wrap-anywhere">{message}</li>
        ))}
      </ul>
    </section>
  )
}

export function PromptQueue({ session, expected, onError }: {
  session: string
  expected: ConversationKey | null
  onError: (error: unknown) => void
}) {
  const store = useStore()
  const { steering, followUp } = usePromptQueue(session)
  if (steering.length === 0 && followUp.length === 0) return null
  return (
    <div className="divide-y border bg-card">
      {expected !== null && (
        <div className="flex justify-end px-2 py-1">
          <Button variant="ghost" size="sm" onClick={() => void store.clearQueue(session, expected).catch(onError)}>
            Clear queue
          </Button>
        </div>
      )}
      <QueuedMessages label="Steering this turn" messages={steering} />
      <QueuedMessages label="After this turn" messages={followUp} />
    </div>
  )
}
