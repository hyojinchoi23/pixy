# Message

One turn of the transcript, built from shadcn's Message, Bubble and Marker.

**Source:** shadcn/ui [Message](https://ui.shadcn.com/docs/components/message), [Bubble](https://ui.shadcn.com/docs/components/bubble), [Marker](https://ui.shadcn.com/docs/components/marker).
**Pixy changes:** none beyond the theme.

**Provide:** `MessageGroup` › `Message align` › `MessageContent` › `Bubble variant align` › `BubbleContent`; `MessageHeader` for the model line; `Marker variant="separator"` for events between turns (compaction, branch, resume).

- The user's prompt: `align="end"`, `Bubble variant="outline"`. Pixy's reply: `Bubble variant="ghost"`, no box.
- Tool activity between turns is a ToolCall.
