const EXTERNAL_PROTOCOLS = new Set(["http:", "https:"])

export function openMarkdownLinksWith(root: Document | HTMLElement, open: (url: string) => void): () => void {
  const onClick = (event: Event) => {
    if (!(event.target instanceof Element)) return
    const anchor = event.target.closest<HTMLAnchorElement>(".pixy-markdown a[href]")
    if (anchor === null) return
    event.preventDefault()
    if (EXTERNAL_PROTOCOLS.has(anchor.protocol)) open(anchor.href)
  }
  root.addEventListener("click", onClick)
  return () => root.removeEventListener("click", onClick)
}
