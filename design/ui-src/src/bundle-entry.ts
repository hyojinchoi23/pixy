// Bundle entry for the design system (window.Pixy). Runs on the host page's React 18.
import * as React from "react"
import * as Base from "./index"
export * from "./index"

// React 18 drops `ref` on plain function components; shadcn's Button is one (React 19 style).
// Forward it here so `asChild` triggers (DropdownMenu, Popover, Tooltip, Dialog) can measure their Button.
export const Button = React.forwardRef<HTMLButtonElement, React.ComponentProps<typeof Base.Button>>(function Button(props, ref) {
  return (Base.Button as unknown as (p: object) => React.ReactElement)({ ...props, ref })
})
// Previews draw with the page's React: Pixy.React and Pixy.createRoot.
import * as ReactDOMClient from "react-dom/client"
export { React }
export const createRoot = ReactDOMClient.createRoot
