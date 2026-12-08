import type { DiffLine } from "@/components/pixy/diff"

const NUMBERED = /^([+\- ])\s*(\d+) (.*)$/

function parseLine(line: string): DiffLine {
  const match = NUMBERED.exec(line)
  if (match === null) return { type: "context", text: line.trim() }
  const [, sign, no, text] = match
  return { type: sign === "+" ? "add" : sign === "-" ? "remove" : "context", no: Number(no), text }
}

export function parseDiff(diff: string): DiffLine[] {
  return diff === "" ? [] : diff.split("\n").map(parseLine)
}
