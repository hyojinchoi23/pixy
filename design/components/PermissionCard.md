# PermissionCard

A request to do something the session's permission mode blocks, docked above the Composer.

**Source:** Pixy's own, laid out after Sphere's PermissionCard. Same frame as QuestionCard (`RequestCard`); composes shadcn Button.

**Provide:** `<PermissionCard request reason command kind agent onDecide>`; `onDecide` receives `once`, `session` or `deny` (`decideAction` for hosts that only pass non-`on*` props).

- **Place and frame:** as QuestionCard: above the Composer, square, `border-strong` frame, `elevation-2`.
- **Header:** a 6px `needs` square, "Pixy needs permission" in mono 15px semibold, and what it widens on the right (`network`, `write`, `unconfined`).
- **Lead:** what it wants to do, as a question in 14px ("Run this command with network access?"), then why in 12px `muted-foreground`. What and why come before any button.
- **Command:** the exact command or path the approval covers, mono 13px on `muted`.
- **Footer:** "Deny" as a `destructive` text button on the left, in the place of QuestionCard's "Don't answer"; on the right "Allow for session" (`secondary`) and "Allow once" (`primary`) at the end. A session approval covers the exact command, folder and access, in this session and its sub-agents.
- To stop the whole run, use the Composer's stop button; the card has no stop.
