import { useMemo, useState, type JSX } from "react"
import { Button } from "@/components/ui/button"
import { clipText, type ClipAnchor } from "./clipText"
import { useRowMemory } from "./rowMemory"

export function Clipped({ id, text, anchor }: { id: string; text: string; anchor: ClipAnchor }): JSX.Element {
  const memory = useRowMemory()
  const [full, setFull] = useState(() => memory?.get(`more:${id}`) === true)
  const clip = useMemo(() => clipText(text, anchor), [text, anchor])
  if (!clip.clipped) return <>{text}</>
  const toggle = () => {
    memory?.set(`more:${id}`, !full)
    setFull(!full)
  }
  const control = (
    <Button variant="link" size="xs" className="px-0 font-sans" aria-expanded={full} onClick={toggle}>
      {full ? "Show less" : "Show more"}
    </Button>
  )
  if (anchor === "end" && !full) {
    return (
      <>
        {control}
        {"\n"}
        {clip.shown}
      </>
    )
  }
  return (
    <>
      {full ? text : clip.shown}
      {"\n"}
      {control}
    </>
  )
}
