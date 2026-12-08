# StatusGlyph

The sign that an agent turn is going, and what it is doing: three points that make a different figure for each kind of work. It sits before "Working" in the turn header.

**Source:** ported from [Solid Glass](https://github.com/deeplethe/solid-glass) `src/components/ui/status-glyph.tsx` (MIT License, Copyright (c) 2026 DeepLethe). Keep that notice with the file.

**Provide:** `<StatusGlyph activity shape speed figure>`. `activity` is `thinking`, `searching`, `running`, `writing` or `compacting`; `figure` plays one figure alone (see `STATUS_FIGURES`).

- Ten figures: spin, ring, atom, tumble (thinking, taken in turn); wave, sweep (writing); lap, circuit (running); reach (searching); gather (compacting). Not random: the activity decides the figures. An activity with several plays each for 2 full loops, then hands over at the end of a loop, when the points are back at their opening pose.
- When the activity changes, the current figure first finishes at least one loop, then the points travel into the new figure at the end of a loop (350ms). Fast tool calls therefore never flicker through figures.
- **Pixy changes:** square points by default (`shape="round"` for the original circles), every figure played 1.3x faster (`speed`), and moves that overshoot and settle back (easeOutBack) so the glyph reads light and bouncy.
- Colour is `currentColor`, normally `foreground`. Reduced motion holds each figure's opening pose; offscreen glyphs stop drawing.
- In the turn header, the header and its divider stick to the top of the session while the turn is working, so the glyph stays in view as the steps grow; once the reply starts they scroll normally.
- Map Pixy steps to activities: reading files and grep → searching, shell and tests → running, edits and diffs → writing, model text → thinking, compaction → compacting.
