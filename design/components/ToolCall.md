# ToolCall

A tool the agent ran, with its state and output.

**Source:** Pixy's own. shadcn has no tool-call block, so it composes shadcn [Collapsible](https://ui.shadcn.com/docs/components/collapsible) and Badge.

**Provide:** `<ToolCall tool args status defaultOpen>` with the output as children; `status` is `running`, `done` or `failed`. Failed calls start open.

- The expand chevron sits at the right end: `ChevronRight` when collapsed, `ChevronDown` when open.
- **Quiet success:** status carries no text and no badge. A done call keeps its tool icon and shows nothing more; a failed call swaps the tool icon for a 14px `destructive` X; a running call shimmers its tool name and arguments (`pixy-shimmer`, a light band of `foreground` over muted text). The chevron alone owns the right end. Only a failed call's opened output is tinted `destructive-bg`.
