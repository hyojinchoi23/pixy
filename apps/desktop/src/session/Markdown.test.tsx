import { cleanup, render } from "@testing-library/react"
import { afterEach, describe, expect, it } from "vitest"
import { Markdown, PlainText } from "./Markdown"

const SOURCE = ['<div onclick="steal()">block</div>', "", 'Inline <img src="x" onerror="steal()"> and <script>steal()</script> with **bold** text.'].join("\n")

describe("Markdown", () => {
  afterEach(cleanup)

  it.each([{ streaming: true }, { streaming: false }])("renders raw HTML from the model as text (%o)", ({ streaming }) => {
    const { container } = render(<Markdown text={SOURCE} streaming={streaming} />)

    expect(container.querySelector("img, script, [onclick], [onerror]")).toBeNull()
    expect(container.textContent).toContain('<div onclick="steal()">block</div>')
    expect(container.textContent).toContain('<img src="x" onerror="steal()">')
    expect(container.textContent).toContain("<script>steal()</script>")
    expect(container.querySelector("strong")?.textContent).toBe("bold")
  })

  it("renders raw HTML in a user message as text and keeps code spans", () => {
    const { container } = render(<PlainText text={'Port `tui/fuzzy` and <img src="x" onerror="steal()"> **as typed**'} />)

    expect(container.querySelector("img, strong, [onerror]")).toBeNull()
    expect(container.querySelector("code")?.textContent).toBe("tui/fuzzy")
    expect(container.textContent).toContain('<img src="x" onerror="steal()"> **as typed**')
  })
})
