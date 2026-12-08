import { useEffect, useState, type JSX } from "react"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type { ConversationKey } from "@/bridge/types"
import { useSessionMeta, useStore } from "@/store"
import { loadModelChoices, modelKey, type ModelChoices } from "./modelChoices"

export function ModelMenu({ session, expected, onError }: { session: string; expected: ConversationKey; onError: (error: unknown) => void }): JSX.Element | null {
  const store = useStore()
  const model = useSessionMeta(session, (meta) => meta.model)
  const level = useSessionMeta(session, (meta) => meta.thinkingLevel)
  const [open, setOpen] = useState(false)
  const [choices, setChoices] = useState<ModelChoices | null>(null)

  useEffect(() => {
    if (!open) return
    let current = true
    loadModelChoices(store, session, expected, model, level).then(
      (loaded) => {
        if (current) setChoices(loaded)
      },
      (error: unknown) => {
        if (current) onError(error)
      },
    )
    return () => {
      current = false
    }
  }, [open, store, session, expected, model, level, onError])

  const models = choices?.models ?? (model === null ? [] : [model])
  const levels = choices?.levels ?? (level === null ? [] : [level])
  const pickModel = (key: string) => {
    const picked = models.find((candidate) => modelKey(candidate) === key)
    if (picked !== undefined) store.setModel(session, expected, picked.provider, picked.id).catch(onError)
  }
  const pickLevel = (next: string) => {
    store.setThinkingLevel(session, expected, next).catch(onError)
  }

  if (model === null && level === null) return null

  return (
    <DropdownMenu open={open} onOpenChange={setOpen}>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="sm"
          className="h-7 min-w-0 shrink gap-1.5 px-2 text-xs font-normal"
          aria-label={model === null ? "Choose a model" : `Model ${model.id}, thinking ${level ?? "unknown"}`}
        >
          <span className="truncate font-mono">{model?.id ?? "No model"}</span>
          {level !== null && (
            <>
              <span aria-hidden className="text-muted-foreground">
                ·
              </span>
              <span className="shrink-0 text-muted-foreground">{level}</span>
            </>
          )}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent side="top" align="end" className="max-w-(--radix-dropdown-menu-content-available-width) min-w-56">
        <DropdownMenuLabel className="label text-muted-foreground uppercase">Model</DropdownMenuLabel>
        {models.length === 0 ? (
          <p className="px-2 py-1.5 text-sm text-muted-foreground">No models available.</p>
        ) : (
          <DropdownMenuRadioGroup value={model === null ? "" : modelKey(model)} onValueChange={pickModel}>
            {models.map((candidate) => (
              <DropdownMenuRadioItem key={modelKey(candidate)} value={modelKey(candidate)}>
                <span className="truncate font-mono">{candidate.id}</span>
                <span className="ms-auto ps-4 text-xs text-muted-foreground">{candidate.provider}</span>
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
        )}
        {levels.length > 0 && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuLabel className="label text-muted-foreground uppercase">Thinking</DropdownMenuLabel>
            <DropdownMenuRadioGroup value={level ?? ""} onValueChange={pickLevel}>
              {levels.map((name) => (
                <DropdownMenuRadioItem key={name} value={name}>
                  {name}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
