import MarkdownIt from "markdown-it"

const REMEMBERED = 400

const markdown = new MarkdownIt({ html: false, linkify: true, breaks: true })
markdown.disable("image")
markdown.linkify.set({ fuzzyLink: false, fuzzyEmail: false })
markdown.renderer.rules.link_open = (tokens, index, options, _env, self) => {
  tokens[index].attrSet("target", "_blank")
  tokens[index].attrSet("rel", "noreferrer noopener")
  return self.renderToken(tokens, index, options)
}

const plain = new MarkdownIt("zero", { html: false }).enable(["fence", "backticks"])

function remember(render: (source: string) => string): (source: string) => string {
  const rendered = new Map<string, string>()
  return (source) => {
    const cached = rendered.get(source)
    if (cached !== undefined) return cached
    const html = render(source)
    const oldest = rendered.size >= REMEMBERED ? rendered.keys().next().value : undefined
    if (oldest !== undefined) rendered.delete(oldest)
    rendered.set(source, html)
    return html
  }
}

export function renderMarkdown(source: string): string {
  return markdown.render(source)
}

export function renderPlain(source: string): string {
  return plain.render(source)
}

export function createRenderCache() {
  return { finished: remember(renderMarkdown), plain: remember(renderPlain) }
}
