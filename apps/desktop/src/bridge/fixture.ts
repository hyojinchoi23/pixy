import { PendingItems } from "@/store/pendingItems"
import type { AskQuestion } from "@/store/types"
import { field, isObject, type Json } from "@/store/wire"
import {
  assistant, liveRequest, measuredItems, messageEnd, messageStart, messageUpdate, sessionReply, settledEvent,
  storedSession, textContent, toolCall, toolEnd, toolResult, toolStart, toolUpdate, userMessage,
} from "@/store/wireFixtures"
import { FakeConversation } from "./fakeConversation"
import { BRIDGE_POLL_MS, type CommandFields, type PixyBridge, type StoredQuery, type WindowControls } from "./bridge"
import type { AttachInfo, BridgeBatch, BridgeError, BridgeItem, ConnectReply, SessionSummary, StoredSession } from "./types"

export type FixtureOptions = { itemDelayMs?: number }

const AGENT_DIR = "/tmp/pixy-ui-fixture/agent"
const DAY = 86_400_000
const DEMO_SESSION = "demo"
const DEMO_WORK = "/tmp/pixy-ui-fixture/work"
const DEMO_MODEL = {
  id: "mock-1", name: "Mock 1", provider: "mock", api: "openai-completions", contextWindow: 128000, maxTokens: 4096,
}
const DEMO_STATS = { contextUsage: { tokens: 189, contextWindow: 128000, percent: 0.14765625 } }
const DEMO_USER = userMessage("Run echo hi and tell me the result.", 1)
const DEMO_ARGS = { command: "echo pixy-tool-ok turn0=13535ffcd958" }
const DEMO_RESULT = textContent("pixy-tool-ok turn0=13535ffcd958\n")
const DEMO_REPLY = "The command printed its output. digest=3b802d019242"
const DEMO_TOOL = assistant([toolCall("demo-tool", "bash", DEMO_ARGS)], "toolUse")
const DEMO_ASSISTANT = assistant(textContent(DEMO_REPLY), "stop")
const DEMO_MESSAGES = [DEMO_USER, DEMO_TOOL, toolResult("demo-tool", "bash", DEMO_RESULT, 2), DEMO_ASSISTANT]
const DEMO_EVENTS = [
  { type: "agent_start" },
  messageStart(DEMO_USER),
  messageEnd(DEMO_USER),
  messageStart(assistant([])),
  messageEnd(DEMO_TOOL),
  toolStart("demo-tool", "bash", DEMO_ARGS),
  toolUpdate("demo-tool", "bash", { content: DEMO_RESULT }, DEMO_ARGS),
  toolEnd("demo-tool", "bash", { content: DEMO_RESULT }),
  messageEnd(DEMO_MESSAGES[2]),
  messageStart(assistant([])),
  messageUpdate("text_start", 0),
  messageUpdate("text_delta", 0, { delta: DEMO_REPLY }),
  messageEnd(DEMO_ASSISTANT),
  settledEvent(),
]
const WAITING_SESSION = "demo-waiting"
const SELECT_SESSION = "demo-select"
const WAITING_WORK = "/tmp/pixy-ui-fixture/pixy"
const ASK_CALL = "demo-ask-call"
const WAITING_USER = userMessage("Refresh the Codex OAuth token before it expires, then push the fix.", 1)
const WAITING_TEXT = textContent("The refresh now runs 5 minutes before expiry, and the two auth tests pass. The fix is committed on codex-oauth; pushing it needs your answer.")
const WAITING_ASK = { questions: [
  {
    question: "Push codex-oauth to origin?",
    options: [
      { label: "Push", description: "Push the branch to origin now." },
      { label: "Not yet", description: "Keep the commit local for review.", recommended: true },
    ],
  },
  {
    question: "What should the handoff summary cover?",
    multiple: true,
    options: [{ label: "Refresh timing" }, { label: "Auth tests" }, { label: "Follow-up work" }],
  },
] satisfies AskQuestion[] }
const WAITING_REPLY = assistant([...WAITING_TEXT, toolCall(ASK_CALL, "ask", WAITING_ASK)], "toolUse")

const DEMO_STORED = {
  ...storedSession(`${AGENT_DIR}/sessions/demo.jsonl`, DEMO_WORK, DEMO_USER.content[0].text, "demo-conversation"),
  messageCount: DEMO_MESSAGES.length,
}

function syntheticStored(now: number): StoredSession[] {
  const entry = (cwd: string, id: string, ageDays: number, messageCount: number, firstMessage: string, name: string | null): StoredSession => ({
    ...storedSession(`${AGENT_DIR}/sessions/--${cwd.replaceAll("/", "-").slice(1)}--/${id}.jsonl`, cwd, firstMessage, id),
    name,
    created: now - ageDays * DAY - 3_600_000,
    modified: now - ageDays * DAY,
    messageCount,
  })
  return [
    entry("/tmp/pixy-ui-fixture/site", "01a24e7f-0000-7000-8000-000000000001", 1, 14, "Fix the broken nav links on the docs page.", null),
    entry("/tmp/pixy-ui-fixture/site", "01a24e7f-0000-7000-8000-000000000002", 3, 6, "Why does the build warn about the font preload?", "Font preload warning"),
    entry("/tmp/pixy-ui-fixture/api", "01a24e7f-0000-7000-8000-000000000003", 2, 22, "Add pagination to the list endpoint.", null),
    entry("/tmp/pixy-ui-fixture/api", "01a24e7f-0000-7000-8000-000000000004", 6, 9, "Explain the retry policy in the client.", null),
  ]
}

export class FixtureBridge implements PixyBridge {
  private readonly itemDelayMs: number
  private items = new PendingItems()
  private retained: BridgeBatch | null = null
  private batchId = 0
  private waiting?: (batch: BridgeBatch | null) => void
  private readonly hosted = new Map<string, FakeConversation>()
  private readonly created: string[] = []
  private replay: Promise<void> = Promise.resolve()

  constructor(options: FixtureOptions = {}) {
    this.itemDelayMs = options.itemDelayMs ?? 30
    const hosted = new FakeConversation(DEMO_SESSION, DEMO_WORK, DEMO_STORED.id, DEMO_STORED.path, {
      model: DEMO_MODEL, sessionName: DEMO_STORED.firstMessage,
    })
    for (const event of DEMO_EVENTS) hosted.keep(event)
    hosted.messages = [...DEMO_MESSAGES]
    this.hosted.set(DEMO_SESSION, hosted)
    const waiting = new FakeConversation(WAITING_SESSION, WAITING_WORK, "demo-waiting-conversation", `${AGENT_DIR}/sessions/demo-waiting.jsonl`, {
      model: DEMO_MODEL, sessionName: "Wire Codex OAuth refresh",
    })
    for (const event of [
      { type: "agent_start" }, messageStart(WAITING_USER), messageEnd(WAITING_USER), messageStart(WAITING_REPLY), messageEnd(WAITING_REPLY),
      toolStart(ASK_CALL, "ask", WAITING_ASK),
      liveRequest("demo-ask", "ask", WAITING_ASK, Date.now() - 12 * 60_000),
    ]) waiting.keep(event)
    this.hosted.set(WAITING_SESSION, waiting)

    const select = new FakeConversation(SELECT_SESSION, WAITING_WORK, "demo-select-conversation", null, {
      model: DEMO_MODEL, sessionName: "Extension select demo",
    })
    const selectReply = assistant(WAITING_TEXT, "stop")
    for (const event of [
      { type: "agent_start" }, messageStart(WAITING_USER), messageEnd(WAITING_USER), messageStart(selectReply), messageEnd(selectReply),
      liveRequest("demo-push", "select", { title: "Push codex-oauth to origin?", options: ["Push", "Not yet"] }, Date.now()),
    ]) select.keep(event)
    this.hosted.set(SELECT_SESSION, select)
  }

  get demoSession(): string {
    return DEMO_SESSION
  }

  get createdSessions(): readonly string[] {
    return this.created
  }

  whenReplayed(): Promise<void> {
    return this.replay
  }

  publish(session: string, ...bodies: Json[]): void {
    const hosted = this.session(session)
    this.emit(bodies.map((body) => hosted.keep(body)))
  }

  async connect(): Promise<ConnectReply> {
    return {
      info: { agentDir: AGENT_DIR, endpoint: `${AGENT_DIR}/serve.sock`, started: false, protocol: 2 },
      connection: { kind: "connection", state: "connected", revision: 1 },
    }
  }

  nextBatch(after: number): Promise<BridgeBatch | null> {
    this.waiting?.(null)
    this.waiting = undefined
    if (this.retained?.batchId === after) this.retained = null
    if (this.retained !== null) return Promise.resolve(this.retained)
    if (!this.items.empty) return Promise.resolve(this.takeBatch())
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.waiting = undefined
        resolve(this.takeBatch())
      }, BRIDGE_POLL_MS)
      this.waiting = (batch) => {
        clearTimeout(timer)
        resolve(batch)
      }
    })
  }

  private takeBatch(): BridgeBatch {
    const items: BridgeItem[] = []
    const itemBytes: number[] = []
    let byteSize = 0
    for (const [item, size] of this.items.values()) {
      items.push(item)
      itemBytes.push(size)
      byteSize += size
    }
    const batch = { batchId: ++this.batchId, byteSize, itemBytes, items }
    this.items = new PendingItems()
    this.retained = batch
    return batch
  }

  async setOpenSessions(_ids: string[]): Promise<void> {}

  async listSessions(): Promise<SessionSummary[]> {
    return [...this.hosted.values()].map(({ summary }) => summary)
  }

  async listStored(_query: StoredQuery): Promise<StoredSession[]> {
    return [DEMO_STORED, ...syntheticStored(Date.now())].sort((a, b) => b.modified - a.modified)
  }

  async createSession(cwd: string, args: string[] = []): Promise<AttachInfo> {
    const session = `${DEMO_SESSION}-${this.created.length + 1}`
    const opened = args.indexOf("--session")
    const file = opened < 0 ? `${AGENT_DIR}/sessions/${session}.jsonl` : args[opened + 1]
    const stored = opened < 0 ? undefined : (await this.listStored({ all: true })).find(({ path }) => path === file)
    const hosted = new FakeConversation(session, cwd, stored?.id ?? session, file, {
      model: DEMO_MODEL, sessionName: stored?.name ?? stored?.firstMessage,
    })
    if (opened >= 0) hosted.messages = [...DEMO_MESSAGES]
    this.created.push(session)
    this.hosted.set(session, hosted)
    return hosted.attached(0)
  }

  async attachSession(session: string, since: number, expectedConversationId?: string): Promise<AttachInfo> {
    const hosted = this.session(session)
    const info = hosted.attached(since, expectedConversationId)
    this.emit(hosted.kept.filter((item) => item.seq > since))
    return info
  }

  async detachSession(_session: string): Promise<void> {}

  async closeSession(_session: string): Promise<void> {}

  async request(session: string, kind: string, fields: CommandFields): Promise<unknown> {
    const hosted = this.session(session)
    if (kind === "get_session_stats") return sessionReply(hosted.key, DEMO_STATS)
    const result = hosted.answer(kind, fields, (item) => this.emit([item]), [DEMO_MODEL])
    if (kind === "prompt" && field(result.data, "disposition") === "started") {
      this.schedule(hosted, fields.message)
    }
    if (kind === "extension_ui_response" && hosted.summary.pendingUiRequestCount === 0) {
      if (session === WAITING_SESSION) {
        const cancelled = field(fields.answer, "cancelled") === true
        const content = textContent(cancelled ? "The user left these questions unanswered." : "The user answered the questions.")
        const details = { ...WAITING_ASK, ...(cancelled ? { cancelled: true } : { answers: field(fields.answer, "answers") }) }
        this.publish(session,
          toolEnd(ASK_CALL, "ask", { content, details }),
          messageEnd({ ...toolResult(ASK_CALL, "ask", content, Date.now()), details }),
          settledEvent(),
        )
      } else if (session === SELECT_SESSION) {
        this.publish(session, settledEvent())
      }
    }
    return result
  }

  async quitAndStopSessions(): Promise<void> {}

  private session(session: string): FakeConversation {
    const hosted = this.hosted.get(session)
    if (hosted !== undefined) return hosted
    throw { kind: "command", message: `Unknown session: ${session}` } satisfies BridgeError
  }

  private emit(items: BridgeItem[]): void {
    if (items.length === 0) return
    this.items.pushBatch(measuredItems(items))
    if (this.waiting !== undefined) {
      const respond = this.waiting
      this.waiting = undefined
      respond(this.takeBatch())
    }
  }

  private schedule(hosted: FakeConversation, message: unknown): void {
    const key = hosted.key
    const timestamp = Date.now()
    const events = DEMO_EVENTS.map((body: Json) => {
      if (!isObject(body.message) || body.message.role !== "user" || typeof message !== "string") return body
      return { ...body, message: { ...body.message, timestamp, content: [{ type: "text", text: message }] } }
    })
    this.replay = this.replay.then(async () => {
      if (this.itemDelayMs === 0) {
        this.emit(events.map((body) => hosted.keep(body, key)))
      } else {
        for (const body of events) {
          await new Promise((resolve) => setTimeout(resolve, this.itemDelayMs))
          this.emit([hosted.keep(body, key)])
        }
      }
    })
  }

}

export function fixtureOpenUrl(url: string): void {
  window.open(url, "_blank", "noopener")
}

export const fixtureWindowControls: WindowControls = {
  platform: "web",
  minimize: async () => {},
  toggleMaximize: async () => {},
  isMaximized: async () => false,
  close: async () => {},
  startDragging: async () => {},
}
