import { expect, it } from "vitest"
import { askAnswerFits } from "./ask"
import type { AskAnswer, AskQuestion } from "./types"

const single: AskQuestion = { question: "Pick one", options: [{ label: "A" }, { label: "B" }] }
const multiple = { ...single, multiple: true }
const written = { question: "Why?" }

it.each<[AskQuestion, AskAnswer, boolean]>([
  [single, { picked: [0] }, true],
  [single, { picked: [], text: "custom" }, true],
  [single, { picked: [], text: "\u0085" }, false],
  [single, { picked: [], text: "\ufeff" }, true],
  [single, { picked: [0], text: " " }, true],
  [single, { picked: [0], text: "custom" }, false],
  [single, { picked: [0, 1] }, false],
  [multiple, { picked: [1, 0], text: "custom" }, true],
  [multiple, { picked: [0, 0] }, false],
  [multiple, { picked: [2], text: "custom" }, false],
  [multiple, { picked: [-1] }, false],
  [multiple, { picked: [0.5] }, false],
  [written, { picked: [0] }, false],
  [written, { picked: [] }, false],
  [written, { picked: [], text: "reason" }, true],
])("matches AskAnswer::fits for %j and %j", (question, answer, expected) => {
  expect(askAnswerFits(question, answer)).toBe(expected)
})
