# Composer

The prompt box at the bottom of a session. Its layout follows onIt's session composer.

**Source:** Pixy's own, built from shadcn Button and Kbd; the layout is onIt's `SessionComposer`.

**Provide:** `<Composer running workspace permission contextUsed model thinking queue details onSend onStop>`. `permission` is `read-only`, `workspace-write` or `full-access`; `contextUsed` is 0 to 1.

- **One line by default:** attach (round gray `secondary` button), key hints as the placeholder, the round send button. Hints: idle `Enter send · ⇧Enter new line`; running `Enter queue · ⌘Enter steer · ⇧Enter new line`.
- **Grows upward:** once the draft wraps or holds a line break, the text takes the full width and attach/send drop to a second row. The text grows to 7 lines, then scrolls.
- **Details row under the box:** permission (red when `full-access`), then on the right the context ring with its percent and one model button that shows the model and its thinking level together (`gpt-6-luna · medium`, no chevron); one menu picks both. The workspace is not repeated here because the title bar shows it; pass `workspace` only where there is no title bar.
- **Context:** the ring and percentage in the details row open the context breakdown (`onContextClick`, or `contextAction` for hosts that only pass non-`on*` props). The diff count is not on the composer; it lives in the side panel's Changes list.
- **Queue:** while running, sending puts the draft in an "After this turn" box above the composer; each line can be cancelled.
- Framed in `border-input` (the gray of input borders, softer than `border-strong`) with `shadow-raised`; focus draws the `ring`.
- Send is a round (`rounded-full`) solid black button; while running with an empty draft it becomes Stop, a round red `destructive` button with a small filled square (Esc also stops). Attach, send and stop are the only round controls in Pixy.
