import { act, render, screen } from "@testing-library/react"
import { createElement, StrictMode } from "react"
import { emit } from "@tauri-apps/api/event"
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks"
import { afterEach, expect, it, vi } from "vitest"
import { App } from "@/App"
import { keys, PixyStore } from "@/store"
import { TestHost } from "@/store/testHost"
import { confirmRequest, measuredItems, messageEnd, userMessage } from "@/store/wireFixtures"
import { fixtureWindowControls } from "./fixture"
import * as bridgeApi from "./index"
import { TauriBridge } from "./tauri"
import type { BridgeBatch, ConnectionItem } from "./types"
import aheadCursor from "../../fixtures/ahead-cursor.json"
import pinnedCore from "../../fixtures/tauri-2.13.0-core.js.txt?raw"

afterEach(() => {
  clearMocks()
  vi.useRealTimers()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

function whenPublished(store: PixyStore, key: string, ready: () => boolean = () => true) {
  return new Promise<void>((resolve) => {
    const stop = store.subscribe(key, () => {
      if (!ready()) return
      stop()
      resolve()
    })
  })
}

type Request = {
  after: number
  reply: (value: (Pick<BridgeBatch, "batchId" | "items"> & Partial<BridgeBatch>) | null) => void
  reject: (error: Error) => void
}

type IpcHandler = Parameters<typeof mockIPC>[0]

function runPinnedCore(handler: IpcHandler) {
  let id = 0
  const internals = {
    callbacks: new Map<number, unknown>(),
    runCallback: (_id: number, _value: unknown) => {},
    ipc: ({ cmd, callback, error, payload }: {
      cmd: string; callback: number; error: number; payload: Parameters<IpcHandler>[1]
    }) => {
      Promise.resolve().then(() => handler(cmd, payload)).then(
        (reply) => internals.runCallback(callback, reply),
        (reason: unknown) => internals.runCallback(error, reason),
      )
    },
  }
  const program = pinnedCore.replace("__TEMPLATE_os_name__", '"macos"')
    .replace("__TEMPLATE_protocol_scheme__", '"http"')
  Function("window", program)({
    __TAURI_INTERNALS__: internals,
    crypto: { getRandomValues: () => [++id] },
  })
  Reflect.set(Reflect.get(window, "__TAURI_INTERNALS__"), "invoke", Reflect.get(internals, "invoke"))
  return internals.callbacks
}

function pullStore(host: TestHost, initial?: ConnectionItem, actualCore = false) {
  const requests: Request[] = []
  let waiting: ((request: Request) => void) | undefined
  const frames: (() => void)[] = []
  let scheduleFrame: (() => void) | undefined
  const store = new PixyStore({
    bridge: new TauriBridge(),
    schedule: (flush) => {
      frames.push(flush)
      scheduleFrame?.()
    },
  })
  const next = () => {
    const request = requests.shift()
    return request === undefined
      ? new Promise<Request>((resolve) => { waiting = resolve })
      : Promise.resolve(request)
  }
  const nextFrame = async () => {
    if (frames.length === 0) await new Promise<void>((resolve) => { scheduleFrame = resolve })
    scheduleFrame = undefined
    return frames.shift()!
  }
  const runFrame = async () => {
    const apply = await nextFrame()
    apply()
  }
  const polled = vi.fn((after: number) => new Promise<BridgeBatch | null>((reply, reject) => {
    const request: Request = {
      after, reject,
      reply: (value) => reply(value === null ? null : {
        ...measuredItems(value.itemBytes === undefined ? value.items : []), ...value,
      }),
    }
    if (waiting === undefined) requests.push(request)
    else {
      const resolve = waiting
      waiting = undefined
      resolve(request)
    }
  }))
  const invoke: IpcHandler = (command, args) => {
    const { after, ids, session, since, kind, fields } = args as {
      after: number; ids: string[]; session: string; since: number; kind: string; fields: Record<string, unknown>
    } ?? {}
    switch (command) {
      case "next_batch": return polled(after)
      case "connect": return host.connect().then((reply) => ({
        ...reply, connection: initial ?? { kind: "connection", state: "connected", revision: 1 },
      }))
      case "set_open_sessions": return host.setOpenSessions(ids)
      case "list_stored": return host.listStored({ all: true })
      case "list_sessions": return host.listSessions()
      case "attach_session": return host.attachSession(session, since)
      case "session_request": return host.request(session, kind, fields)
      case "quit_and_stop_sessions": return host.quitAndStopSessions()
      default: throw new Error(`Unexpected IPC command ${command}`)
    }
  }
  mockIPC(invoke, { shouldMockEvents: !actualCore })
  const callbacks = actualCore ? runPinnedCore(invoke) : undefined
  return { store, next, nextFrame, polled, runFrame, callbacks }
}

it("retries with the same cursor, applies settlement and connection once, and acknowledges it before the frame", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  host.run("open")
  host.run("background")
  const { store, next, nextFrame, polled, runFrame } = pullStore(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const batch = { batchId: 1, items: [
    ...host.keep("background", { type: "agent_start" }, { type: "agent_settled" }),
    { kind: "connection", state: "reconnecting", attempt: 1, revision: 2, disconnectRevision: 2 },
    { kind: "failure", error: { kind: "io", message: "Count each applied batch" } },
  ] } satisfies Pick<BridgeBatch, "batchId" | "items">
  const fail = vi.fn()
  store.onFailure(fail)
  const failed = await next()
  expect(failed.after).toBe(0)
  failed.reject(new Error("reply lost"))
  await vi.advanceTimersByTimeAsync(99)
  expect(polled).toHaveBeenCalledTimes(1)
  await vi.advanceTimersByTimeAsync(1)
  const retry = await next()
  expect(retry.after).toBe(failed.after)
  retry.reply(batch)
  const apply = await nextFrame()
  expect(polled).toHaveBeenCalledTimes(3)
  expect(store.unreadDone.has("background")).toBe(false)
  expect(store.connection.status).toBe("connected")
  apply()
  expect(store.turn("background").kind).toBe("done")
  expect(store.unreadDone.has("background")).toBe(true)
  expect(store.meta("open").loaded).toBe(false)
  expect(store.connection).toMatchObject({ status: "reconnecting", attempt: 1 })
  expect(fail).toHaveBeenCalledTimes(1)

  const advanced = await next()
  expect(advanced.after).toBe(1)
  advanced.reply(batch)
  const newer = await next()
  expect(newer.after).toBe(1)
  newer.reply(null)
  await vi.advanceTimersByTimeAsync(16)
  const reconnect = await next()
  expect(reconnect.after).toBe(1)
  expect(fail).toHaveBeenCalledTimes(1)
  host.keep("open", messageEnd(userMessage("missed during reconnect", 1)))
  const recovered = whenPublished(store, keys.meta("open"), () => store.meta("open").loaded)
  reconnect.reply({ batchId: 2, items: [{ kind: "connection", state: "connected", revision: 3, disconnectRevision: 2 }] })
  await runFrame()
  await recovered
  expect(store.connection.status).toBe("connected")
  expect(store.message("open", store.transcriptIds("open").at(-1) ?? "")).toMatchObject({ text: "missed during reconnect" })
  expect(host.count("get_messages")).toBe(2)
  store.stop()
})

it("backs off two pollers that supersede each other without losing their cursor", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  let waiting: ((reply: null) => void) | undefined
  const poll = vi.spyOn(host, "nextBatch").mockImplementation(() => new Promise((resolve) => {
    if (poll.mock.calls.length <= 8) waiting?.(null)
    waiting = resolve
  }))
  const stores = [new PixyStore({ bridge: host }), new PixyStore({ bridge: host })]
  try {
    await Promise.all(stores.map((store) => store.connect()))
    await vi.advanceTimersByTimeAsync(15)
    expect(poll.mock.calls).toEqual([[0], [0]])
    await vi.advanceTimersByTimeAsync(1)
    expect(poll.mock.calls).toEqual([[0], [0], [0]])
    await vi.advanceTimersByTimeAsync(48)
    expect(poll.mock.calls).toEqual(Array.from({ length: 6 }, () => [0]))
    expect(stores.map((store) => store.connection.pollError)).toEqual([null, null])
  } finally {
    for (const store of stores) store.stop()
  }
})

it("recovers open and background sessions from overflow summaries while polling ahead of the frame", async () => {
  const host = new TestHost()
  host.run("open")
  host.run("background")
  const { store, next, nextFrame, polled, runFrame } = pullStore(host)
  const lastMessage = () => store.message("open", store.transcriptIds("open").at(-1) ?? "")
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const waiting = await next()
  waiting.reply({ batchId: 1, items: host.keep("open", messageEnd(userMessage("first", 1))) })
  const firstFrame = await nextFrame()
  const list = host.listSessions.bind(host)
  const staleReadStarted = host.next("list")
  let releaseStaleRead!: () => void
  const holdStaleRead = new Promise<void>((resolve) => { releaseStaleRead = resolve })
  vi.spyOn(host, "listSessions").mockImplementationOnce(async () => {
    const stale = await list()
    await holdStaleRead
    return stale
  })
  const staleRead = store.refreshLists(false)
  await staleReadStarted
  host.keep("open", messageEnd(userMessage("missed", 2)), messageEnd(userMessage("latest", 3)))
  host.keep("background", { type: "agent_start" }, confirmRequest("question", "Continue?"))
  expect(polled).toHaveBeenCalledTimes(2)
  expect(host.count("get_messages")).toBe(1)
  firstFrame()
  expect(lastMessage()).toMatchObject({ text: "first" })

  const recovered = whenPublished(store, keys.meta("open"), () => store.meta("open").loaded)
  const listed = whenPublished(store, keys.needsYou)
  const publishList = vi.fn()
  store.subscribe(keys.sessions, publishList)
  const afterPause = await next()
  expect(afterPause.after).toBe(1)
  afterPause.reply({ batchId: 2, items: [
    { kind: "resync", session: "open", seq: 3 },
    { kind: "resync", session: "background", seq: 2 },
  ] })
  await runFrame()
  expect(store.meta("open").loaded).toBe(false)
  await recovered
  expect(store.needsYou.has("background")).toBe(false)
  releaseStaleRead()
  await Promise.all([staleRead, listed])
  expect(publishList).toHaveBeenCalledTimes(1)
  expect(lastMessage()).toMatchObject({ text: "latest" })
  expect(store.turn("background").kind).toBe("working")
  expect(store.needsYou.get("background")).toBe(1)
  expect(host.count("get_messages")).toBe(2)
  expect(host.calls.filter((call) => call === "list")).toHaveLength(3)

  const live = await next()
  expect(live.after).toBe(2)
  live.reply({ batchId: 3, items: host.keep("open", messageEnd(userMessage("live again", 4))) })
  await runFrame()
  expect(lastMessage()).toMatchObject({ text: "live again" })
  store.stop()
})

it("keeps startup connection state and ignores older queued revisions", async () => {
  const { store, next, runFrame } = pullStore(new TestHost(), {
    kind: "connection", state: "reconnecting", attempt: 3, revision: 4, disconnectRevision: 4,
  })
  await store.connect()
  expect(store.connection).toMatchObject({ status: "reconnecting", attempt: 3 })
  const old = await next()
  old.reply({ batchId: 1, items: [{ kind: "connection", state: "connected", revision: 3 }] })
  await runFrame()
  expect(store.connection).toMatchObject({ status: "reconnecting", attempt: 3 })
  const current = await next()
  current.reply({ batchId: 2, items: [{ kind: "connection", state: "connected", revision: 5, disconnectRevision: 4 }] })
  await runFrame()
  expect(store.connection.status).toBe("connected")
  store.stop()
})

it("keeps the connection metadata when the initial session list fails during a poll retry", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  vi.spyOn(host, "listSessions").mockRejectedValueOnce(new Error("serve disconnected"))
  const { store, next, runFrame } = pullStore(host)
  const failed = vi.fn()
  store.onFailure(failed)
  const connecting = store.connect()
  const first = await next()
  first.reject(new Error("reply lost"))
  await connecting
  expect(failed).toHaveBeenCalledTimes(1)
  await vi.advanceTimersByTimeAsync(100)
  const retry = await next()
  expect(retry.after).toBe(0)
  retry.reply({ batchId: 1, items: [{ kind: "connection", state: "reconnecting", revision: 2 }] })
  await runFrame()
  expect(store.connection).toMatchObject({ status: "reconnecting", info: { protocol: 2 } })
  const second = await next()
  second.reply({ batchId: 2, items: [{ kind: "connection", state: "connected", revision: 3 }] })
  await runFrame()
  expect(store.connection).toMatchObject({ status: "connected", info: { protocol: 2 } })
  store.stop()
})

it("recovers delivery after one lost invoke and keeps pinned Tauri callback usage steady", async () => {
  vi.useFakeTimers()
  const { store, next, polled, runFrame, callbacks } = pullStore(new TestHost(), undefined, true)
  await store.connect()
  const missing = await next()
  expect(missing.after).toBe(0)
  await vi.advanceTimersByTimeAsync(32_999)
  expect(callbacks?.size).toBe(2)
  expect(polled).toHaveBeenCalledTimes(1)
  await vi.advanceTimersByTimeAsync(1)
  expect(polled).toHaveBeenCalledTimes(2)
  expect(callbacks?.size).toBe(4)
  expect(store.connection.pollError).toMatch(/Retrying the connection/)
  const retry = await next()
  expect(retry.after).toBe(missing.after)
  retry.reply({ batchId: 1, items: [{ kind: "connection", state: "reconnecting", revision: 2 }] })
  await runFrame()
  expect(store.connection.status).toBe("reconnecting")
  expect(store.connection.pollError).toBeNull()
  for (let after = 1; after <= 40; after++) {
    const request = await next()
    expect(request.after).toBe(after)
    await vi.advanceTimersByTimeAsync(10_000)
    request.reply({ batchId: after + 1, items: [] })
    await vi.advanceTimersByTimeAsync(0)
    expect(callbacks?.size).toBe(4)
    expect(store.connection.pollError).toBeNull()
  }
  const last = await next()
  expect(last.after).toBe(41)
  store.stop()
  last.reply(null)
  await vi.advanceTimersByTimeAsync(0)
  expect(callbacks?.size).toBe(2)
})

it("abandons at most one pinned invoke per three deadlines and ignores an abandoned reply", async () => {
  vi.useFakeTimers()
  const { store, next, polled, runFrame, callbacks } = pullStore(new TestHost(), undefined, true)
  await store.connect()
  const abandoned = await next()
  for (let deadline = 1; deadline <= 15; deadline++) {
    await vi.advanceTimersByTimeAsync(11_000)
    expect(polled).toHaveBeenCalledTimes(1 + Math.floor(deadline / 3))
    expect(callbacks?.size).toBe(2 * polled.mock.calls.length)
  }
  expect(polled.mock.calls).toEqual(Array.from({ length: 6 }, () => [0]))
  for (let index = 0; index < 4; index++) await next()
  const current = await next()
  current.reply({ batchId: 1, items: [{ kind: "connection", state: "reconnecting", revision: 2 }] })
  await runFrame()
  expect(store.connection.status).toBe("reconnecting")
  expect(store.connection.pollError).toBeNull()
  expect((await next()).after).toBe(1)
  abandoned.reply({
    batchId: 8, resetCursor: true, items: [{ kind: "connection", state: "closed", revision: 3 }],
  })
  await vi.advanceTimersByTimeAsync(0)
  store.flush()
  expect(store.connection.status).toBe("reconnecting")
  expect(polled).toHaveBeenCalledTimes(7)
  expect(callbacks?.size).toBe(10)
  store.stop()
})

it("keeps pulling while frames wait and applies multiple replies in one frame", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, next, nextFrame, polled } = pullStore(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const first = await next()
  first.reply({ batchId: 1, items: host.keep("open", messageEnd(userMessage("first", 1))) })
  const frame = await nextFrame()
  expect(polled).toHaveBeenCalledTimes(2)
  const second = await next()
  expect(second.after).toBe(1)
  second.reply({ batchId: 2, items: host.keep("open", messageEnd(userMessage("second", 2))) })
  expect((await next()).after).toBe(2)
  expect(store.transcriptIds("open")).toEqual([])
  frame()
  expect(store.transcriptIds("open").map((id) => store.message("open", id))).toMatchObject([
    { text: "first" }, { text: "second" },
  ])
  store.stop()
})

it("uses bridge byte sizes and delivers a 5 MiB image batch followed by ordinary events", async () => {
  const host = new TestHost()
  host.run("open")
  const { store, next, nextFrame } = pullStore(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const image = host.keep("open", {
    type: "tool_execution_end", toolCallId: "image", toolName: "read",
    result: { content: [{ type: "image", mimeType: "image/png", data: "A".repeat(5 * 1024 * 1024) }] },
  })
  const toJSON = vi.fn(() => { throw new Error("The webview re-serialized a bridge item.") })
  const payload = measuredItems(image)
  Object.defineProperty(image[0], "toJSON", { value: toJSON })
  const first = await next()
  first.reply({ batchId: 1, ...payload })
  const frame = await nextFrame()
  const following = await next()
  expect(following.after).toBe(1)
  following.reply({ batchId: 2, items: host.keep("open", messageEnd(userMessage("after image", 2))) })
  expect((await next()).after).toBe(2)
  frame()
  const rows = store.transcriptIds("open").map((id) => store.message("open", id))
  expect(rows).toMatchObject([{ kind: "tool", status: "done" }, { text: "after image" }])
  expect(toJSON).not.toHaveBeenCalled()
  expect(host.count("get_messages")).toBe(1)
  store.stop()
})

it("shows a bridge connection error after three failures and clears it on an empty reply", async () => {
  vi.useFakeTimers()
  vi.stubGlobal("matchMedia", () => ({
    matches: true, addEventListener: () => {}, removeEventListener: () => {},
  }))
  const { next } = pullStore(new TestHost())
  vi.spyOn(bridgeApi, "createBridge").mockReturnValue({
    bridge: new TauriBridge(), windowControls: fixtureWindowControls, openUrl: () => {},
  })
  const mounted = render(createElement(App))
  try {
    for (const delay of [100, 200, 400]) {
      await act(async () => {
        const request = await next()
        request.reject(new Error("IPC unavailable"))
        await vi.advanceTimersByTimeAsync(delay)
      })
      expect(screen.queryByText(/desktop bridge is not responding/) !== null).toBe(delay === 400)
    }
    await act(async () => {
      const request = await next()
      request.reply({ batchId: 1, items: [] })
    })
    expect(screen.queryByText(/desktop bridge is not responding/)).toBeNull()
    expect((await next()).after).toBe(1)
  } finally {
    mounted.unmount()
  }
})

it("backs off repeated failures with a cap and cancels the retry on stop", async () => {
  vi.useFakeTimers()
  const { store, next, polled } = pullStore(new TestHost())
  await store.connect()
  for (const [index, delay] of [100, 200, 400, 800, 1600, 2000, 2000].entries()) {
    const request = await next()
    expect(request.after).toBe(0)
    request.reject(new Error("IPC unavailable"))
    await vi.advanceTimersByTimeAsync(delay - 1)
    expect(polled).toHaveBeenCalledTimes(index + 1)
    await vi.advanceTimersByTimeAsync(1)
    expect(polled).toHaveBeenCalledTimes(index + 2)
  }
  const last = await next()
  last.reject(new Error("IPC unavailable"))
  await vi.advanceTimersByTimeAsync(0)
  store.stop()
  await vi.runAllTimersAsync()
  expect(polled).toHaveBeenCalledTimes(8)
})

it.each(["stop", "quit"] as const)("ignores an outstanding reply after %s", async (end) => {
  vi.useFakeTimers()
  const { store, next, polled } = pullStore(new TestHost())
  const failure = vi.fn()
  store.onFailure(failure)
  await store.connect()
  const outstanding = await next()
  if (end === "quit") await store.quitAndStopSessions()
  else store.stop()
  outstanding.reply({ batchId: 1, items: [{ kind: "failure", error: { kind: "io", message: "Late" } }] })
  await vi.runAllTimersAsync()
  expect(failure).not.toHaveBeenCalled()
  expect(polled).toHaveBeenCalledTimes(1)
})


it("shares overlapping failed quits and keeps exactly one poll at the queued cursor", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  const quit = vi.spyOn(host, "quitAndStopSessions").mockRejectedValue(new Error("still running"))
  const { store, next, nextFrame, polled } = pullStore(host)
  await store.connect()
  const first = await next()
  first.reply({ batchId: 1, items: [{ kind: "connection", state: "connected", revision: 2 }] })
  const frame = await nextFrame()
  const outstanding = await next()
  expect(outstanding.after).toBe(1)
  const firstQuit = store.quitAndStopSessions()
  const secondQuit = store.quitAndStopSessions()
  await expect(Promise.allSettled([firstQuit, secondQuit])).resolves.toEqual([
    { status: "rejected", reason: new Error("still running") },
    { status: "rejected", reason: new Error("still running") },
  ])
  expect(quit).toHaveBeenCalledTimes(1)
  expect(polled).toHaveBeenCalledTimes(2)
  frame()
  expect(store.connection.status).toBe("connected")
  outstanding.reply({ batchId: 2, items: [] })
  await vi.advanceTimersByTimeAsync(0)
  expect(polled).toHaveBeenCalledTimes(3)
  expect((await next()).after).toBe(2)
  await expect(store.quitAndStopSessions()).rejects.toThrow("still running")
  expect(quit).toHaveBeenCalledTimes(2)
  store.stop()
})

it("completes the first connect and starts one poll when quit fails during connect", async () => {
  const host = new TestHost()
  const initial = await host.connect()
  let resolveConnect!: (value: typeof initial) => void
  vi.spyOn(host, "connect").mockReturnValue(new Promise((resolve) => { resolveConnect = resolve }))
  vi.spyOn(host, "quitAndStopSessions").mockRejectedValue(new Error("still running"))
  const { store, next, polled } = pullStore(host)
  const connecting = store.connect()
  expect(store.connection.status).toBe("connecting")
  await expect(store.quitAndStopSessions()).rejects.toThrow("still running")
  expect(polled).not.toHaveBeenCalled()
  resolveConnect(initial)
  await connecting
  expect(store.connection.status).toBe("connected")
  expect(polled).toHaveBeenCalledTimes(1)
  expect((await next()).after).toBe(0)
  store.stop()
})

it("applies the bridge recovery batch when after is exactly one ahead", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  host.run("open")
  const { store, next } = pullStore(host)
  await store.connect()
  store.selectSession(await store.openSession({ kind: "running", session: "open" }))
  const first = await next()
  first.reply({ batchId: aheadCursor.after, items: [] })
  const ahead = await next()
  host.keep("open", messageEnd(userMessage("recovered from the bridge", 1)))
  expect(ahead.after).toBe(aheadCursor.after)
  const recovery = { ...aheadCursor.reply, items: aheadCursor.reply.items as BridgeBatch["items"] }
  ahead.reply(recovery)
  await vi.advanceTimersByTimeAsync(0)
  expect(host.count("get_messages")).toBe(1)
  const current = whenPublished(store, keys.meta("open"), () => store.meta("open").loaded)
  const reread = host.next("get_messages")
  store.flush()
  expect(store.meta("open").loaded).toBe(false)
  await Promise.all([current, reread])
  expect(store.message("open", store.transcriptIds("open").at(-1) ?? "")).toMatchObject({
    text: "recovered from the bridge",
  })
  expect((await next()).after).toBe(recovery.batchId)
  store.stop()
})

it.each(["stop", "quit", "failed connect"] as const)("clears the poll error on %s", async (end) => {
  vi.useFakeTimers()
  const host = new TestHost()
  const { store, next, polled } = pullStore(host)
  await store.connect()
  for (const delay of [100, 200, 400]) {
    const request = await next()
    request.reject(new Error("IPC unavailable"))
    await vi.advanceTimersByTimeAsync(delay)
  }
  expect(store.connection.pollError).toMatch(/Retrying the connection/)
  const outstanding = await next()
  if (end === "stop") store.stop()
  else if (end === "quit") await store.quitAndStopSessions()
  else {
    vi.spyOn(host, "connect").mockRejectedValue(new Error("serve unavailable"))
    await store.connect()
    expect(store.connection.status).toBe("failed")
  }
  expect(store.connection.pollError).toBeNull()
  outstanding.reject(new Error("late rejection"))
  await vi.runAllTimersAsync()
  expect(polled).toHaveBeenCalledTimes(4)
  expect(store.connection.pollError).toBeNull()
})

it("shows the native quit failure when the first connect failed and no poll started", async () => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true, addEventListener: () => {}, removeEventListener: () => {},
  }))
  const host = new TestHost()
  vi.spyOn(host, "connect").mockRejectedValue(new Error("serve unavailable"))
  const { polled } = pullStore(host)
  vi.spyOn(bridgeApi, "createBridge").mockReturnValue({
    bridge: new TauriBridge(), windowControls: fixtureWindowControls, openUrl: () => {},
  })
  const mounted = render(createElement(App))
  try {
    await act(async () => {})
    expect(screen.getByText(/Pixy could not connect.*serve unavailable/)).toBeTruthy()
    await act(() => emit("pixy://quit-failed", {
      kind: "disconnected", message: "The app is not connected to pixy serve yet.",
    }))
    expect(screen.getByText("The app is not connected to pixy serve yet.")).toBeTruthy()
    expect(polled).not.toHaveBeenCalled()
  } finally {
    mounted.unmount()
  }
})

it("waits for a previous poll invoke to settle when manually reconnecting", async () => {
  vi.useFakeTimers()
  const { store, next, polled, callbacks } = pullStore(new TestHost(), undefined, true)
  await store.connect()
  const outstanding = await next()
  await store.connect()
  expect(polled).toHaveBeenCalledTimes(1)
  expect(callbacks?.size).toBe(2)
  outstanding.reply({ batchId: 1, items: [] })
  await vi.advanceTimersByTimeAsync(0)
  expect(polled).toHaveBeenCalledTimes(2)
  expect((await next()).after).toBe(1)
  store.stop()
})

it("starts a fresh poll when connect succeeds after a failed connect with a pending invoke", async () => {
  vi.useFakeTimers()
  const host = new TestHost()
  const { store, next, polled } = pullStore(host)
  await store.connect()
  const outstanding = await next()
  vi.spyOn(host, "connect").mockRejectedValueOnce(new Error("serve unavailable"))
  await store.connect()
  expect(store.connection.status).toBe("failed")
  expect(polled).toHaveBeenCalledTimes(1)
  await store.connect()
  expect(store.connection.status).toBe("connected")
  expect(polled.mock.calls).toEqual([[outstanding.after], [outstanding.after]])
  const fresh = await next()
  fresh.reply({ batchId: 1, items: [] })
  await vi.advanceTimersByTimeAsync(0)
  expect((await next()).after).toBe(1)
  store.stop()
})

it("stops the mounted app's poll when the screen unmounts", async () => {
  vi.useFakeTimers()
  vi.stubGlobal("matchMedia", () => ({
    matches: true, addEventListener: () => {}, removeEventListener: () => {},
  }))
  const { next, polled } = pullStore(new TestHost())
  vi.spyOn(bridgeApi, "createBridge").mockReturnValue({
    bridge: new TauriBridge(), windowControls: fixtureWindowControls, openUrl: () => {},
  })
  const screen = render(createElement(StrictMode, null, createElement(App)))
  let pending!: Request
  await act(async () => { pending = await next() })
  screen.unmount()
  pending.reject(new Error("late rejection"))
  await vi.runAllTimersAsync()
  expect(polled).toHaveBeenCalledTimes(1)
})
