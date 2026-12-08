import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { frameOrTimeout } from "./schedule"

describe("frameOrTimeout", () => {
  let frames: FrameRequestCallback[]

  beforeEach(() => {
    frames = []
    vi.useFakeTimers()
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => frames.push(callback))
    vi.stubGlobal("cancelAnimationFrame", () => {})
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it("flushes on the next frame when the window paints", () => {
    const flush = vi.fn()
    frameOrTimeout(flush)
    frames[0](0)
    vi.advanceTimersByTime(250)
    expect(flush).toHaveBeenCalledTimes(1)
  })

  it("flushes after the timeout when no frame comes, as in a hidden window", () => {
    const flush = vi.fn()
    frameOrTimeout(flush)
    vi.advanceTimersByTime(249)
    expect(flush).not.toHaveBeenCalled()
    vi.advanceTimersByTime(1)
    expect(flush).toHaveBeenCalledTimes(1)
    frames[0](0)
    expect(flush).toHaveBeenCalledTimes(1)
  })
})
