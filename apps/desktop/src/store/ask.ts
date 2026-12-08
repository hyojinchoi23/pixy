import type { AskAnswer, AskQuestion } from "./types"

export function trimAskText(text: string): string {
  return text.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "")
}

export function askAnswerFits(question: AskQuestion, { picked, text }: AskAnswer): boolean {
  const options = question.options?.length ?? 0
  if (new Set(picked).size !== picked.length || !picked.every((index) => Number.isInteger(index) && index >= 0 && index < options)) {
    return false
  }
  const written = text !== undefined && trimAskText(text) !== ""
  return (picked.length > 0 || written) &&
    (question.multiple === true || (picked.length <= 1 && !(picked.length > 0 && written)))
}
