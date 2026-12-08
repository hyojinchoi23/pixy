const LINES = 12
const CHARACTERS = 2000

export type ClipAnchor = "start" | "end"

export type Clip = { shown: string; clipped: boolean }

export function clipText(text: string, anchor: ClipAnchor): Clip {
  if (anchor === "start") {
    let end = -1
    for (let line = 0; line < LINES; line += 1) {
      end = text.indexOf("\n", end + 1)
      if (end === -1) break
    }
    const cut = Math.min(end === -1 ? text.length : end, CHARACTERS)
    return { shown: text.slice(0, cut), clipped: cut < text.length }
  }
  let start = text.length
  for (let line = 0; line < LINES; line += 1) {
    start = text.lastIndexOf("\n", start - 1)
    if (start <= 0) break
  }
  const cut = Math.max(start + 1, text.length - CHARACTERS)
  return { shown: text.slice(cut), clipped: cut > 0 }
}
