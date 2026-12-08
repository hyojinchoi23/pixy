# Diff

A file change, line by line.

**Source:** Pixy's own. shadcn has no diff view; plain elements on Pixy tokens.

**Provide:** `<Diff path lines>`; each line `{type: "add" | "remove" | "context", no, text}`.

- Added lines: light green `diff-add` with a `success` +. Removed: light red `diff-remove` with a `destructive` −. The sign always shows.
