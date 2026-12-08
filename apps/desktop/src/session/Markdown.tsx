import "./markdown.css"
import { createContext, memo, useContext, useMemo, useState, type JSX, type ReactNode } from "react"
import { createRenderCache, renderMarkdown, renderPlain } from "./renderMarkdown"

const RenderCache = createContext<ReturnType<typeof createRenderCache> | null>(null)

export function ConversationRenderCache({ children }: { children: ReactNode }): JSX.Element {
  const [cache] = useState(createRenderCache)
  return <RenderCache.Provider value={cache}>{children}</RenderCache.Provider>
}

export const Markdown = memo(function Markdown({ text, streaming }: { text: string; streaming: boolean }): JSX.Element {
  const cache = useContext(RenderCache)
  const render = streaming ? renderMarkdown : cache?.finished ?? renderMarkdown
  const html = useMemo(() => render(text), [render, text])
  return <div className="pixy-markdown" dangerouslySetInnerHTML={{ __html: html }} />
})

export const PlainText = memo(function PlainText({ text }: { text: string }): JSX.Element {
  const render = useContext(RenderCache)?.plain ?? renderPlain
  const html = useMemo(() => render(text), [render, text])
  return <div className="pixy-markdown" data-plain="" dangerouslySetInnerHTML={{ __html: html }} />
})
