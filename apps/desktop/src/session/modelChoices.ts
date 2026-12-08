import type { ConversationKey } from "@/bridge/types"
import type { ModelInfo, PixyStore } from "@/store"

export type ModelChoices = { models: readonly ModelInfo[]; levels: readonly string[] }

const REASONING_LEVELS: readonly string[] = ["off", "minimal", "low", "medium", "high"]

export function modelKey(model: ModelInfo): string {
  return `${model.provider}/${model.id}`
}

export async function loadModelChoices(
  store: Pick<PixyStore, "availableModels">,
  session: string,
  expected: ConversationKey,
  model: ModelInfo | null,
  thinkingLevel: string | null,
): Promise<ModelChoices> {
  const available = await store.availableModels(session, expected)
  const listed = model === null || available.some((candidate) => modelKey(candidate) === modelKey(model))
  const levels = model?.reasoning === true ? REASONING_LEVELS : []
  return {
    models: listed ? available : [model, ...available],
    levels: thinkingLevel === null || levels.includes(thinkingLevel) ? levels : [...levels, thinkingLevel],
  }
}
