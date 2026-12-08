import type { StoredSession } from "@/bridge/types"

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR
const WEEK = 7 * DAY
const MONTH = 30 * DAY
const YEAR = 365 * DAY

export function workspaceName(cwd: string): string {
  const parts = cwd.split(/[\\/]+/).filter((part) => part !== "")
  return parts[parts.length - 1] ?? cwd
}

export function firstLine(text: string): string {
  return text.trim().split("\n", 1)[0].trim()
}

export function storedTitle(session: StoredSession): string {
  const named = firstLine(session.name ?? "")
  if (named !== "") return named
  const asked = firstLine(session.firstMessage)
  return asked === "" ? "Untitled session" : asked
}

export function relativeAge(modified: number, now: number): string {
  const age = Math.max(0, now - modified)
  if (age < MINUTE) return "now"
  if (age < HOUR) return `${Math.floor(age / MINUTE)}m`
  if (age < DAY) return `${Math.floor(age / HOUR)}h`
  if (age < WEEK) return `${Math.floor(age / DAY)}d`
  if (age < 5 * WEEK) return `${Math.floor(age / WEEK)}w`
  if (age < YEAR) return `${Math.floor(age / MONTH)}mo`
  return `${Math.floor(age / YEAR)}y`
}

function scaled(value: number, unit: string): string {
  const rounded = Math.round(value * 10) / 10
  return `${Number.isInteger(rounded) ? rounded : rounded.toFixed(1)}${unit}`
}

export function formatTokens(count: number): string {
  if (count < 1000) return String(Math.round(count))
  if (count < 999_950) return scaled(count / 1000, "k")
  return scaled(count / 1_000_000, "M")
}

export function formatPercent(percent: number): string {
  if (percent <= 0) return "0%"
  if (percent < 1) return "<1%"
  return `${Math.round(percent)}%`
}
