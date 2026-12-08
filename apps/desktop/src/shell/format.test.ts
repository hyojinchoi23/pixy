import { describe, expect, it } from "vitest"
import type { StoredSession } from "@/bridge/types"
import { formatPercent, formatTokens, relativeAge, storedTitle, workspaceName } from "./format"

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR

function stored(name: string | null, firstMessage: string): StoredSession {
  return { path: "/s.jsonl", id: "s", cwd: "/w", name, parentSessionPath: null, created: null, modified: 0, messageCount: 0, firstMessage }
}

describe("shell formatting", () => {
  it("names a workspace by its last folder on either path style", () => {
    expect(workspaceName("/tmp/pixy-ui-fixture/work")).toBe("work")
    expect(workspaceName("/tmp/site/")).toBe("site")
    expect(workspaceName("C:\\Users\\dev\\api")).toBe("api")
    expect(workspaceName("/")).toBe("/")
  })

  it("titles a stored session by its name, then by the first line it was asked", () => {
    expect(storedTitle(stored("Font preload warning", "Why does the build warn?"))).toBe("Font preload warning")
    expect(storedTitle(stored(null, "Fix the nav links.\nThen run the tests."))).toBe("Fix the nav links.")
    expect(storedTitle(stored("  ", ""))).toBe("Untitled session")
  })

  it("prints a session's age in its largest whole unit", () => {
    const now = 100 * DAY
    expect(relativeAge(now - 30_000, now)).toBe("now")
    expect(relativeAge(now + HOUR, now)).toBe("now")
    expect(relativeAge(now - 59 * MINUTE, now)).toBe("59m")
    expect(relativeAge(now - 2 * HOUR, now)).toBe("2h")
    expect(relativeAge(now - 6 * DAY, now)).toBe("6d")
    expect(relativeAge(now - 7 * DAY, now)).toBe("1w")
    expect(relativeAge(now - 40 * DAY, now)).toBe("1mo")
    expect(relativeAge(now - 800 * DAY, now + 700 * DAY)).toBe("4y")
  })

  it("prints token counts the way the context card reads them", () => {
    expect(formatTokens(189)).toBe("189")
    expect(formatTokens(38_300)).toBe("38.3k")
    expect(formatTokens(200_000)).toBe("200k")
    expect(formatTokens(999_960)).toBe("1M")
    expect(formatTokens(1_250_000)).toBe("1.3M")
  })

  it("never rounds a used context down to nothing", () => {
    expect(formatPercent(0)).toBe("0%")
    expect(formatPercent(0.14765625)).toBe("<1%")
    expect(formatPercent(18.6)).toBe("19%")
  })
})
