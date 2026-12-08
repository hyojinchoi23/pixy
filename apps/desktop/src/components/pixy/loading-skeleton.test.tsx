import { act, cleanup, render, screen } from "@testing-library/react"
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { Skeleton } from "@/components/ui/skeleton"
import { LoadingSkeleton, SkeletonBlock } from "./loading-skeleton"

describe("LoadingSkeleton", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it("stays invisible for the first 200 ms, then shows its blocks", () => {
    render(
      <LoadingSkeleton loading label="Loading sessions" skeleton={<span>blocks</span>}>
        <span>content</span>
      </LoadingSkeleton>,
    )
    const placeholder = screen.getByRole("status", { name: "Loading sessions" })
    expect(placeholder.classList.contains("invisible")).toBe(true)

    act(() => {
      vi.advanceTimersByTime(199)
    })
    expect(placeholder.classList.contains("invisible")).toBe(true)

    act(() => {
      vi.advanceTimersByTime(1)
    })
    expect(placeholder.classList.contains("invisible")).toBe(false)
    expect(screen.queryByText("content")).toBeNull()
  })

  it("draws blocks that never move", () => {
    const { container } = render(
      <>
        <Skeleton data-testid="plain" />
        <SkeletonBlock data-testid="block" className="h-3 w-24" />
      </>,
    )
    const blocks = [...container.querySelectorAll("[data-slot=skeleton]")]
    expect(blocks).toHaveLength(2)
    for (const block of blocks) {
      expect([...block.classList].filter((name) => name.includes("animate"))).toEqual([])
    }
  })

  it("shows the content without a placeholder once loading ends, and waits again on the next load", () => {
    const view = (loading: boolean) => (
      <LoadingSkeleton loading={loading} label="Loading sessions" skeleton={<span>blocks</span>}>
        <span>content</span>
      </LoadingSkeleton>
    )
    const { rerender } = render(view(true))
    act(() => {
      vi.advanceTimersByTime(200)
    })

    rerender(view(false))
    expect(screen.getByText("content")).toBeDefined()
    expect(screen.queryByRole("status")).toBeNull()

    rerender(view(true))
    expect(screen.getByRole("status").classList.contains("invisible")).toBe(true)
  })
})
