# Dialog

A modal question that blocks until answered.

**Source:** shadcn/ui [Dialog](https://ui.shadcn.com/docs/components/dialog). Structure, props and behavior are upstream's.
**Pixy changes:** framed in `border-border-strong`; `DialogTitle` in `font-mono`.

**Provide:** `Dialog` › `DialogTrigger asChild` and `DialogContent` › `DialogHeader` (`DialogTitle`, `DialogDescription`), `DialogFooter`.

- Only for destructive or irreversible choices; the action repeats the verb.
