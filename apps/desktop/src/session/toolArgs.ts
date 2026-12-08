import type { ToolItem } from "@/store"

const SUMMARY_KEYS = ["command", "path", "pattern", "url", "query"]

export function summarizeArgs(item: ToolItem): string {
  for (const key of SUMMARY_KEYS) {
    const value = item.args[key]
    if (typeof value === "string") return value
  }
  const first = Object.values(item.args).find((value) => typeof value === "string")
  return typeof first === "string" ? first : ""
}

export function formatArgs(item: ToolItem): string {
  const entries = Object.entries(item.args)
  if (entries.length === 0) return item.argsText
  return entries.map(([key, value]) => `${key}: ${typeof value === "string" ? value : JSON.stringify(value, null, 2)}`).join("\n")
}
