import { execFileSync, spawn } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { createServer } from "node:http"
import { createConnection } from "node:net"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const REPLY = "smoke-reply"
const APP = resolve(dirname(fileURLToPath(import.meta.url)), "../src-tauri/target/debug/pixy-desktop")
const START_LIMIT_MS = 30_000
const TURN_LIMIT_MS = 60_000
const EXIT_LIMIT_MS = 10_000

class SmokeError extends Error {}

function fail(message) {
  throw new SmokeError(message)
}

function sleep(ms) {
  return new Promise((done) => setTimeout(done, ms))
}

async function waitFor(what, limitMs, check) {
  const deadline = Date.now() + limitMs
  for (;;) {
    const value = await check()
    if (value) return value
    if (Date.now() > deadline) fail(`Timed out after ${limitMs} ms waiting for ${what}.`)
    await sleep(100)
  }
}

function alive(pid) {
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

function startMockLlm() {
  const requests = []
  const server = createServer((request, response) => {
    let body = ""
    request.on("data", (chunk) => {
      body += chunk
    })
    request.on("end", () => {
      requests.push(body)
      const sse =
        `data: {"id":"c1","choices":[{"index":0,"delta":{"role":"assistant","content":"${REPLY}"}}]}\n\n` +
        `data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}\n\n` +
        "data: [DONE]\n\n"
      response.writeHead(200, {
        "content-type": "text/event-stream",
        connection: "close",
        "content-length": Buffer.byteLength(sse),
      })
      response.end(sse)
    })
  })
  return new Promise((done, reject) => {
    server.once("error", reject)
    server.listen(0, "127.0.0.1", () => done({ server, requests, port: server.address().port }))
  })
}

function writeModels(agent, port) {
  mkdirSync(agent, { recursive: true })
  const models = {
    providers: {
      mock: {
        baseUrl: `http://127.0.0.1:${port}`,
        api: "openai-completions",
        apiKey: "test-key",
        models: [{ id: "mock-1", name: "Mock 1", contextWindow: 128000, maxTokens: 4096 }],
      },
    },
  }
  writeFileSync(join(agent, "models.json"), JSON.stringify(models))
}

function startApp(agent, pixy) {
  const app = spawn(APP, [], {
    env: { ...process.env, PIXY_CODING_AGENT_DIR: agent, PIXY_DESKTOP_PIXY: pixy },
    stdio: ["ignore", "ignore", "pipe"],
  })
  const state = { app, stderr: "", exit: null }
  app.stderr.on("data", (chunk) => {
    state.stderr += chunk
  })
  app.on("exit", (code, signal) => {
    state.exit = { code, signal }
  })
  app.on("error", (error) => {
    state.exit = { code: null, signal: null, error }
  })
  return state
}

function servePidOf(appPid) {
  let children
  try {
    children = execFileSync("pgrep", ["-P", String(appPid)], { encoding: "utf8" })
  } catch {
    return null
  }
  for (const line of children.split("\n")) {
    const pid = Number(line.trim())
    if (!pid) continue
    const command = execFileSync("ps", ["-o", "command=", "-p", String(pid)], { encoding: "utf8" })
    if (/\bserve\b/.test(command)) return pid
  }
  return null
}

class Wire {
  constructor(socket) {
    this.socket = socket
    this.buffer = ""
    this.messages = []
    this.waiters = []
    this.nextId = 1
    socket.setEncoding("utf8")
    socket.on("data", (chunk) => {
      this.buffer += chunk
      let newline
      while ((newline = this.buffer.indexOf("\n")) >= 0) {
        const line = this.buffer.slice(0, newline).trim()
        this.buffer = this.buffer.slice(newline + 1)
        if (line) this.messages.push(JSON.parse(line))
      }
      this.wake()
    })
    socket.on("close", () => {
      this.closed = true
      this.wake()
    })
  }

  static open(path) {
    return new Promise((done, reject) => {
      const socket = createConnection(path)
      socket.once("connect", () => done(new Wire(socket)))
      socket.once("error", reject)
    })
  }

  wake() {
    for (const waiter of this.waiters.splice(0)) waiter()
  }

  next(what, limitMs, match) {
    return new Promise((done, reject) => {
      const timer = setTimeout(() => {
        this.waiters = this.waiters.filter((waiter) => waiter !== look)
        reject(new SmokeError(`Timed out after ${limitMs} ms waiting for ${what}.`))
      }, limitMs)
      const look = () => {
        const index = this.messages.findIndex(match)
        if (index >= 0) {
          clearTimeout(timer)
          return done(this.messages.splice(index, 1)[0])
        }
        if (this.closed) {
          clearTimeout(timer)
          return reject(new SmokeError(`pixy serve closed the connection while waiting for ${what}.`))
        }
        this.waiters.push(look)
      }
      look()
    })
  }

  async request(type, fields, limitMs = 10_000) {
    const id = `smoke-${this.nextId++}`
    this.socket.write(`${JSON.stringify({ id, type, ...fields })}\n`)
    const response = await this.next(`the ${type} response`, limitMs, (message) => message.type === "response" && message.id === id)
    if (response.success !== true) fail(`${type} failed: ${JSON.stringify(response)}`)
    if (fields.expected && !sameKey(response.key, fields.expected)) fail(`${type} returned the wrong key: ${JSON.stringify(response)}`)
    return response.data
  }

  close() {
    this.socket.destroy()
  }
}

async function hello(socketPath) {
  const wire = await Wire.open(socketPath)
  const greeting = await wire.next("host.hello", 5_000, (message) => message.type === "host.hello")
  if (greeting.protocol !== 2) fail(`pixy serve speaks protocol ${greeting.protocol}, expected 2.`)
  return wire
}

function readKey(key, source) {
  if (!key || typeof key.conversationId !== "string" || !key.conversationId ||
      !Number.isSafeInteger(key.generation) || key.generation < 1) {
    fail(`${source} did not return a valid conversation key: ${JSON.stringify(key)}`)
  }
  return key
}

function sameKey(a, b) {
  return a?.conversationId === b.conversationId && a?.generation === b.generation
}

async function checkList(wire) {
  const data = await wire.request("host.list", {})
  if (!Array.isArray(data?.sessions)) fail(`host.list answered without a sessions list: ${JSON.stringify(data)}`)
  return data.sessions
}

async function runTurn(wire, work, llm) {
  const created = await wire.request("host.create", { cwd: work, args: ["--no-session", "--model", "mock/mock-1"] }, 30_000)
  const session = created?.session
  if (typeof session !== "string") fail(`host.create answered without a session: ${JSON.stringify(created)}`)
  const expected = readKey(created.key, "host.create")
  await wire.request("prompt", { session, expected, message: "smoke prompt" }, TURN_LIMIT_MS)
  const isEvent = (type) => (message) => message.session === session && message.type === type && sameKey(message.key, expected)
  await wire.next("agent_start", TURN_LIMIT_MS, isEvent("agent_start"))
  await wire.next("message_end with the mock reply", TURN_LIMIT_MS, (message) =>
    isEvent("message_end")(message) && JSON.stringify(message.message ?? {}).includes(REPLY),
  )
  await wire.next("agent_end", TURN_LIMIT_MS, isEvent("agent_end"))
  await wire.next("agent_settled", TURN_LIMIT_MS, isEvent("agent_settled"))
  if (llm.requests.length === 0) fail("The turn ended but the mock LLM got no request.")
  return session
}

async function stopProcess(pid, what) {
  if (!alive(pid)) return
  process.kill(pid, "SIGTERM")
  try {
    await waitFor(`${what} to exit`, EXIT_LIMIT_MS, () => !alive(pid))
  } catch {
    process.kill(pid, "SIGKILL")
  }
}

async function main() {
  if (process.platform === "win32") fail("The smoke script runs on macOS and Linux only.")
  const pixy = process.env.PIXY_DESKTOP_PIXY
  if (!pixy) fail("Set PIXY_DESKTOP_PIXY to a built pixy executable.")
  if (!existsSync(pixy)) fail(`PIXY_DESKTOP_PIXY points at ${pixy}, which does not exist.`)
  if (!existsSync(APP)) fail(`The app binary ${APP} does not exist. Run cargo build in src-tauri first.`)

  const root = realpathSync(mkdtempSync("/tmp/pixy-smoke-"))
  const agent = join(root, "agent")
  const work = join(root, "work")
  mkdirSync(work, { recursive: true })
  const socketPath = join(agent, "serve.sock")
  const llm = await startMockLlm()
  let app = null
  let servePid = null
  const wires = []
  try {
    writeModels(agent, llm.port)
    app = startApp(agent, pixy)
    await waitFor("serve.sock in the agent dir (the app launching pixy serve)", START_LIMIT_MS, () => {
      if (app.exit) fail(`The app exited before pixy serve started: ${JSON.stringify(app.exit)}\n${app.stderr}`)
      return existsSync(socketPath)
    })
    servePid = await waitFor("the pixy serve child of the app", 5_000, () => servePidOf(app.app.pid))
    console.log(`smoke: the app (pid ${app.app.pid}) launched pixy serve (pid ${servePid})`)

    const wire = await hello(socketPath)
    wires.push(wire)
    const sessions = await checkList(wire)
    console.log(`smoke: host.list answered with ${sessions.length} sessions`)
    const session = await runTurn(wire, work, llm)
    console.log(`smoke: a real turn streamed through pixy serve with the mock reply "${REPLY}"`)
    wire.close()

    app.app.kill("SIGTERM")
    await waitFor("the app to exit", EXIT_LIMIT_MS, () => app.exit !== null)
    console.log(`smoke: the app exited (${JSON.stringify(app.exit)})`)
    if (!alive(servePid)) fail("pixy serve stopped when the app exited; ADR-100 requires it to keep running.")
    const again = await hello(socketPath)
    wires.push(again)
    const surviving = await checkList(again)
    const running = surviving.find((entry) => entry.session === session && entry.state === "running")
    if (!running) {
      fail(`Session ${session} is no longer running after the app exited.`)
    }
    const listed = readKey(running.key, "host.list")
    const attached = await again.request("host.attach", { session, since: running.lastSeq, expectedConversationId: listed.conversationId })
    const expected = readKey(attached?.key, "host.attach")
    if (!sameKey(expected, listed)) fail(`Session ${session} changed conversation while reattaching.`)
    const saved = await again.request("get_messages", { session, expected })
    if (!sameKey(saved?.key, expected)) fail(`Session ${session} returned a snapshot for a different conversation.`)
    if (!saved?.messages?.some((message) =>
      message.role === "assistant" && message.content?.some((block) => block.type === "text" && block.text === REPLY),
    )) fail(`Session ${session} did not return its mock reply after the app exited.`)
    await again.request("host.close", { session })
    again.close()
    console.log(`smoke: session ${session} survived app exit and answered get_messages on a new connection`)
  } finally {
    for (const wire of wires) wire.close()
    if (app && app.exit === null) app.app.kill("SIGKILL")
    if (servePid !== null) await stopProcess(servePid, "pixy serve")
    llm.server.close()
    rmSync(root, { recursive: true, force: true })
  }
  if (servePid !== null && alive(servePid)) fail(`pixy serve (pid ${servePid}) did not stop.`)
  console.log("smoke: passed")
}

main().catch((error) => {
  console.error(error instanceof SmokeError ? `smoke failed: ${error.message}` : error)
  process.exit(1)
})
