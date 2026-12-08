import { describe, expect, it, vi } from "vitest"
import type { SessionTarget } from "@/store"
import { SessionRouter, targetKey } from "./sessions"

type Gate = { resolve: (session: string) => void; reject: (error: unknown) => void }

const SITE: SessionTarget = { kind: "stored", path: "/sessions/site.jsonl", conversationId: "site", cwd: "/site" }
const API: SessionTarget = { kind: "stored", path: "/sessions/api.jsonl", conversationId: "api", cwd: "/api" }

function setup() {
  const gates = new Map<string, Gate>()
  const held = (key: string) => new Promise<string>((resolve, reject) => gates.set(key, { resolve, reject }))
  const store = {
    links: new Map<string, string>(),
    loaded: new Set<string>(),
    openSession: vi.fn((target: SessionTarget) => held(targetKey(target))),
    newSession: vi.fn((cwd: string) => held(`new:${cwd}`)),
  }
  const router = new SessionRouter(store)
  const answer = async (key: string, session: string) => {
    store.loaded.add(session)
    gates.get(key)?.resolve(session)
    await Promise.resolve()
    await Promise.resolve()
  }
  const settle = (target: SessionTarget & { kind: "stored" }, session: string) => {
    store.links.set(target.conversationId, session)
    return answer(targetKey(target), session)
  }
  return { store, router, gates, answer, settle }
}

describe("SessionRouter", () => {
  it("starts one process for a stored session pressed twice and reuses it afterwards", async () => {
    const { store, router, settle } = setup()
    const first = router.open(SITE)
    const second = router.open(SITE)
    expect(store.openSession).toHaveBeenCalledTimes(1)
    expect(router.snapshot().opening).toBe(targetKey(SITE))

    await settle(SITE, "s-site")
    await Promise.all([first, second])
    expect(router.snapshot()).toMatchObject({ selected: "s-site", opening: null })

    const reopened = router.open(SITE)
    expect(store.openSession).toHaveBeenCalledTimes(2)
    await settle(SITE, "s-site")
    await reopened
    expect(router.snapshot().selected).toBe("s-site")
  })

  it("keeps the latest pressed session when an older open answers later", async () => {
    const { store, router, settle } = setup()
    const older = router.open(SITE)
    const newer = router.open(API)

    await settle(API, "s-api")
    await newer
    expect(router.snapshot()).toMatchObject({ selected: "s-api", opening: null })

    await settle(SITE, "s-site")
    await older
    expect(router.snapshot().selected).toBe("s-api")

    const reopened = router.open(SITE)
    expect(store.openSession).toHaveBeenCalledTimes(3)
    await settle(SITE, "s-site")
    await reopened
    expect(router.snapshot().selected).toBe("s-site")
  })

  it("reports the bridge's sentence and keeps the selection when an open fails", async () => {
    const { router, gates, settle } = setup()
    const opened = router.open(SITE)
    await settle(SITE, "s-site")
    await opened

    const failing = router.open(API)
    gates.get(targetKey(API))?.reject({ kind: "command", message: "No session file at this path." })
    await failing
    expect(router.snapshot()).toMatchObject({ selected: "s-site", opening: null, error: "No session file at this path." })
  })

  it("opens a stored session again once its linked session stopped running", async () => {
    const { store, router, settle } = setup()
    const opened = router.open(SITE)
    await settle(SITE, "s-site")
    await opened

    store.links.clear()
    store.loaded.clear()
    const reopened = router.open(SITE)
    expect(store.openSession).toHaveBeenCalledTimes(2)
    await settle(SITE, "s-site-2")
    await reopened
    expect(router.snapshot().selected).toBe("s-site-2")
  })

  it("asks the store to open a running session that holds the file but is not loaded yet", async () => {
    const { store, router, settle } = setup()
    store.links.set(SITE.conversationId, "s-running")

    const opened = router.open(SITE)
    expect(store.openSession).toHaveBeenCalledWith(SITE)
    expect(router.snapshot()).toMatchObject({ selected: null, opening: targetKey(SITE) })
    await settle(SITE, "s-running")
    await opened
    expect(router.snapshot()).toMatchObject({ selected: "s-running", opening: null })
  })

  it("creates one session per press and returns the failure to the caller", async () => {
    const { store, router, gates, answer } = setup()
    const first = router.create("/site")
    const second = router.create("/site")
    expect(store.newSession).toHaveBeenCalledTimes(1)
    expect(router.snapshot().creating).toBe(true)
    await answer("new:/site", "s-new")
    expect(await first).toBeNull()
    expect(await second).toBeNull()
    expect(router.snapshot()).toMatchObject({ selected: "s-new", creating: false })

    const failed = router.create("/missing")
    gates.get("new:/missing")?.reject({ kind: "io", message: "The folder does not exist." })
    expect(await failed).toBe("The folder does not exist.")
    expect(router.snapshot()).toMatchObject({ selected: "s-new", creating: false })
  })
})
