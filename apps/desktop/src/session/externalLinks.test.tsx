import { cleanup, fireEvent, render } from "@testing-library/react"
import { afterEach, describe, expect, it, vi } from "vitest"
import { openMarkdownLinksWith } from "./externalLinks"
import { Markdown } from "./Markdown"

function clickLink(text: string) {
  const open = vi.fn<(url: string) => void>()
  const { container } = render(<Markdown text={text} streaming={false} />)
  const stop = openMarkdownLinksWith(container, open)
  const anchor = container.querySelector("a")
  if (anchor === null) throw new Error("the markdown rendered no link")
  const followed = fireEvent.click(anchor)
  stop()
  return { open, followed }
}

describe("openMarkdownLinksWith", () => {
  afterEach(cleanup)

  it.each(["http://example.com/docs", "https://example.com/docs?page=2"])("opens %s outside the window", (url) => {
    const { open, followed } = clickLink(`[docs](${url})`)

    expect(open).toHaveBeenCalledExactlyOnceWith(url)
    expect(followed).toBe(false)
  })

  it.each(["javascript:alert(1)", "file:///etc/passwd"])("does nothing for %s", (url) => {
    const { container } = render(<div className="pixy-markdown" />)
    const anchor = document.createElement("a")
    anchor.href = url
    anchor.textContent = "link"
    container.querySelector(".pixy-markdown")?.append(anchor)
    const open = vi.fn<(url: string) => void>()
    const stop = openMarkdownLinksWith(container, open)

    const followed = fireEvent.click(anchor)
    stop()

    expect(open).not.toHaveBeenCalled()
    expect(followed).toBe(false)
  })
})
