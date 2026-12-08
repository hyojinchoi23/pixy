import type { AssistantItem, AssistantPart, ToolItem, TranscriptItem } from "./types"
import { askResult, contentText, editDiff, field, isObject, list, num, replacementMessages, text, type Json } from "./wire"

export interface ChangeSink {
  list(): void
  item(id: string): void
}

type PartBlock = { kind: "part"; itemId: string; partIndex: number }
type ToolBlock = { kind: "tool"; itemId: string }
type Block = PartBlock | ToolBlock

type Live = { baseId: string; next: number; open: string | null; blocks: Map<number, Block>; rows: string[] }
type AssistantRows = Pick<Live, "baseId" | "rows">
const EMPTY: readonly string[] = []

function liveAssistant(baseId: string): Live {
  return { baseId, next: 0, open: null, blocks: new Map(), rows: [] }
}

function pendingTool(id: string, toolCallId: string, name: string): ToolItem {
  return { kind: "tool", id, toolCallId, name, args: {}, argsText: "", status: "pending", output: "", result: null, diff: null }
}

export class Transcript {
  private publishedIds: readonly string[] = EMPTY
  private pendingIds: string[] | null = null
  private readonly items = new Map<string, TranscriptItem>()
  private live: Live | null = null
  private user: string | null = null
  private calls = new Map<string, string>()

  constructor(private readonly sink: ChangeSink) {}

  get ids(): readonly string[] {
    this.publishRows()
    return this.publishedIds
  }

  get empty(): boolean {
    return (this.pendingIds ?? this.publishedIds).length === 0
  }

  publishRows(): void {
    if (this.pendingIds !== null) {
      this.publishedIds = this.pendingIds
      this.pendingIds = null
    }
  }

  get(id: string): TranscriptItem | undefined {
    return this.items.get(id)
  }

  reset(messages: readonly unknown[]): void {
    const previous = this.pendingIds ?? this.publishedIds
    const notify = this.pendingIds === null
    this.pendingIds = []
    this.publishedIds = EMPTY
    this.items.clear()
    this.live = null
    this.user = null
    this.calls = new Map()
    messages.forEach((message, index) => this.messageEnd(`m${index}`, message))
    for (const id of previous) if (!this.items.has(id)) this.sink.item(id)
    if (notify) this.sink.list()
  }

  apply(seq: number, body: Json): void {
    const messages = replacementMessages(body)
    if (messages !== null) this.reset(messages)
    switch (body.type) {
      case "message_start":
        return this.messageStart(seq, body.message)
      case "message_update":
        return this.messageUpdate(body.assistantMessageEvent)
      case "message_end":
        return this.messageEnd(seq, body.message)
      case "tool_execution_start":
      case "tool_execution_update":
      case "tool_execution_end":
        return this.execution(seq, body)
      case "agent_settled":
        return this.finishPending()
    }
  }

  restoreActive(seq: number, assistant: unknown, tools: readonly Json[]): void {
    if (field(assistant, "role") === "assistant") {
      const live = liveAssistant(`active:${seq}`)
      this.live = live
      list(field(assistant, "content")).forEach((block, index) => {
        switch (field(block, "type")) {
          case "text":
            return this.openPart(live, index, "text", text(field(block, "text")) ?? "")
          case "thinking":
            return this.openPart(live, index, "thinking", text(field(block, "thinking")) ?? "")
          case "toolCall": {
            const id = `t:${live.baseId}:${index}`
            live.open = null
            live.blocks.set(index, { kind: "tool", itemId: id })
            live.rows.push(id)
            const argsText = text(field(block, "partialJson")) ?? ""
            this.setCall(this.putTool(id, "", ""), block)
            if (argsText !== "") this.appendToolArgs(id, argsText)
          }
        }
      })
    }
    for (const [index, tool] of tools.entries()) {
      const callId = text(tool.toolCallId)
      if (callId === null) continue
      const row = this.resolveTool(`active:${seq}:${index}`, callId, text(tool.toolName) ?? "")
      this.put({
        ...row,
        status: "running",
        args: isObject(tool.args) ? tool.args : row.args,
        output: contentText(field(tool.partialResult, "content")),
      })
    }
  }

  private messageStart(seq: number, message: unknown): void {
    switch (field(message, "role")) {
      case "user":
        this.user = `u:${seq}`
        this.putUser(this.user, message)
        return
      case "assistant":
        this.live = liveAssistant(`a:${seq}`)
        this.calls = new Map()
    }
  }

  private messageUpdate(event: unknown): void {
    const live = this.live
    if (!isObject(event) || live === null) return
    const index = num(event.contentIndex) ?? 0
    const block = live.blocks.get(index)
    switch (event.type) {
      case "text_start":
      case "thinking_start":
        return this.openPart(live, index, event.type === "text_start" ? "text" : "thinking")
      case "text_delta":
      case "thinking_delta":
        if (block?.kind === "part") this.editPart(block, (current) => current + (text(event.delta) ?? ""))
        return
      case "text_end":
      case "thinking_end":
        if (block?.kind === "part") this.editPart(block, () => text(event.content) ?? "")
        return
      case "toolcall_start": {
        const id = `t:${live.baseId}:${index}`
        live.open = null
        live.blocks.set(index, { kind: "tool", itemId: id })
        live.rows.push(id)
        this.putTool(id, text(event.id) ?? "", text(event.toolName) ?? "")
        return
      }
      case "toolcall_delta":
        if (block?.kind === "tool") this.appendToolArgs(block.itemId, text(event.delta) ?? "")
        return
      case "toolcall_end":
        if (block?.kind === "tool") this.setCall(this.items.get(block.itemId) as ToolItem, event.toolCall)
    }
  }

  private messageEnd(seq: number | string, message: unknown): void {
    switch (field(message, "role")) {
      case "user":
        this.putUser(this.user ?? `u:${seq}`, message)
        this.user = null
        return
      case "assistant":
        this.finalize(this.live ?? liveAssistant(`a:${seq}`), message)
        this.live = null
        return
      case "toolResult": {
        const callId = text(field(message, "toolCallId"))
        if (callId === null) return
        const name = text(field(message, "toolName"))
        const tool = this.resolveTool(seq, callId, name ?? "")
        this.putResult({ ...tool, name: name ?? tool.name }, message, field(message, "isError"), true)
      }
    }
  }

  private finalize(live: AssistantRows, message: unknown): void {
    const final = liveAssistant(live.baseId)
    const stopReason = text(field(message, "stopReason"))
    const errorMessage = text(field(message, "errorMessage"))
    const previousTools = new Map<string, ToolItem>()
    for (const id of live.rows) {
      const item = this.items.get(id)
      if (item?.kind === "tool" && item.toolCallId !== "") previousTools.set(item.toolCallId, item)
    }
    this.calls = new Map()
    list(field(message, "content")).forEach((block, index) => {
      switch (field(block, "type")) {
        case "text":
          return this.openPart(final, index, "text", text(field(block, "text")) ?? "", false)
        case "thinking":
          return this.openPart(final, index, "thinking", text(field(block, "thinking")) ?? "", false)
        case "toolCall": {
          const callId = text(field(block, "id")) ?? ""
          const provisional = this.items.get(`t:${live.baseId}:${index}`)
          const tool = previousTools.get(callId) ?? (provisional?.kind === "tool" && provisional.toolCallId === ""
            ? provisional
            : pendingTool(`t:${live.baseId}:call:${index}:${callId}`, callId, ""))
          previousTools.delete(callId)
          final.open = null
          final.rows.push(tool.id)
          this.setCall(tool, block, false)
        }
      }
    })
    if (errorMessage !== null && final.open === null) this.openSegment(final, false)
    for (const id of final.rows) {
      const item = this.items.get(id)
      if (item?.kind === "assistant") this.put({ ...item, streaming: false, stopReason, errorMessage: id === final.open ? errorMessage : null }, false)
    }
    if (stopReason === "aborted" || stopReason === "error") this.finishPending()
    this.replaceRows(live.rows, final.rows)
  }

  private replaceRows(before: readonly string[], after: readonly string[]): void {
    if (before.length === after.length && before.every((id, index) => id === after[index])) return
    const notify = this.pendingIds === null
    const rows = this.pendingIds ??= [...this.publishedIds]
    if (before.length === 0) {
      for (const id of after) rows.push(id)
      if (notify) this.sink.list()
      return
    }
    const removed = new Set(before)
    const kept = new Set(after)
    for (const id of removed) {
      if (kept.has(id)) continue
      this.items.delete(id)
      this.sink.item(id)
    }
    const tail = rows.length - before.length
    if (before.every((id, index) => id === rows[tail + index])) {
      rows.length = tail
      for (const id of after) rows.push(id)
    } else {
      const at = rows.indexOf(before[0])
      this.pendingIds = [...rows.slice(0, at), ...after, ...rows.slice(at).filter((id) => !removed.has(id))]
    }
    if (notify) this.sink.list()
  }

  private openSegment(live: Live, append = true): string {
    const id = `${live.baseId}:${live.next++}`
    live.open = id
    live.rows.push(id)
    this.put({ kind: "assistant", id, parts: [], streaming: true, stopReason: null, errorMessage: null }, append)
    return id
  }

  private openPart(live: Live, index: number, type: AssistantPart["type"], value = "", append = true): void {
    const itemId = live.open ?? this.openSegment(live, append)
    const item = this.items.get(itemId) as AssistantItem
    live.blocks.set(index, { kind: "part", itemId, partIndex: item.parts.length })
    this.put({ ...item, parts: [...item.parts, { type, text: value }] }, append)
  }

  private editPart(block: PartBlock, edit: (current: string) => string): void {
    const item = this.items.get(block.itemId) as AssistantItem
    const parts = item.parts.map((part, index) => (index === block.partIndex ? { ...part, text: edit(part.text) } : part))
    this.put({ ...item, parts })
  }

  private appendToolArgs(id: string, delta: string): void {
    const tool = this.items.get(id) as ToolItem
    const argsText = tool.argsText + delta
    this.put({ ...tool, argsText, ...parsedArgs(argsText) })
  }

  private putUser(id: string, message: unknown): void {
    this.put({ kind: "user", id, text: contentText(field(message, "content")) })
  }

  private putTool(id: string, callId: string, name: string): ToolItem {
    const before = this.items.get(id) as ToolItem | undefined
    const tool = before ?? pendingTool(id, callId, name)
    if (before === undefined) this.put(tool)
    return tool
  }

  private setCall(tool: ToolItem, call: unknown, append = true): void {
    const { id } = tool
    const callId = text(field(call, "id")) || tool.toolCallId
    const args = field(call, "arguments")
    if (callId !== tool.toolCallId && this.calls.get(tool.toolCallId) === id) this.calls.delete(tool.toolCallId)
    this.calls.set(callId, id)
    this.put({ ...tool, toolCallId: callId, name: text(field(call, "name")) ?? tool.name, args: isObject(args) ? args : tool.args }, append)
  }

  private resolveTool(seq: number | string, callId: string, name: string): ToolItem {
    const id = this.calls.get(callId) ?? `t:event:${seq}`
    this.calls.set(callId, id)
    return this.putTool(id, callId, name)
  }

  private execution(seq: number, body: Json): void {
    const tool = this.resolveTool(seq, text(body.toolCallId) ?? "", text(body.toolName) ?? "")
    const name = text(body.toolName) ?? tool.name
    switch (body.type) {
      case "tool_execution_start":
        return this.put({ ...tool, name, args: isObject(body.args) ? body.args : tool.args, status: "running" })
      case "tool_execution_update": {
        const status = tool.status === "pending" && tool.result === null ? "running" : tool.status
        return this.put({ ...tool, name, status, output: contentText(field(body.partialResult, "content")) })
      }
      case "tool_execution_end":
        return this.putResult({ ...tool, name }, body.result, body.isError)
    }
  }

  private putResult(tool: ToolItem, result: unknown, isError: unknown, confirmed = false): void {
    const content = field(result, "content")
    const output = content === undefined && !confirmed ? tool.output : contentText(content)
    const provided = field(result, "details")
    const details = provided === undefined && !confirmed ? tool.result?.details : provided
    const failed = typeof isError === "boolean" ? isError : !confirmed && tool.status === "error"
    const ask = tool.name === "ask" ? askResult(details) : null
    const resultData = { text: output, details, ...(ask === null ? {} : { ask }) }
    this.put({ ...tool, status: failed ? "error" : "done", output, result: resultData, diff: editDiff(details) })
  }

  private finishPending(): void {
    for (const id of this.calls.values()) {
      const item = this.items.get(id)
      if (item?.kind === "tool" && item.status === "pending") this.put({ ...item, status: "notRun" }, false)
    }
  }

  private put(item: TranscriptItem, append = true): void {
    const fresh = !this.items.has(item.id)
    this.items.set(item.id, item)
    this.sink.item(item.id)
    if (!append || !fresh) return
    const notify = this.pendingIds === null
    const rows = this.pendingIds ??= [...this.publishedIds]
    rows.push(item.id)
    if (notify) this.sink.list()
  }
}

function parsedArgs(argsText: string): { args?: Record<string, unknown> } {
  try {
    const parsed: unknown = JSON.parse(argsText)
    return isObject(parsed) ? { args: parsed } : {}
  } catch {
    return {}
  }
}
