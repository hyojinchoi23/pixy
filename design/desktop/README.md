# Desktop app mockup

The final desktop session window. Each state is a static HTML page (open it in a browser; no script runs) and a 2x PNG. All pages share `mockup.css`, which holds the tokens, component styles and page styles, and loads fonts from `../fonts/`. Animations are frozen: the StatusGlyph and blinking dots show one frame.

| State | Page | Picture |
|---|---|---|
| 1440px, agent working: header sticky, steps open | `session-1440-working.html` | `session-1440-working.png` |
| 1440px, turn done: "Worked for 42s ›", steps folded | `session-1440-done.html` | `session-1440-done.png` |
| 1440px, sidebar collapsed to the rail | `session-1440-rail.html` | `session-1440-rail.png` |
| 1440px, rail flyout for Needs you | `session-1440-rail-needs.html` | `session-1440-rail-needs.png` |
| 1440px, session waiting for a permission: PermissionCard above the composer | `session-1440-your-turn.html` | `session-1440-your-turn.png` |
| 1440px, session with questions: QuestionCard above the composer | `session-1440-question.html` | `session-1440-question.png` |
| 1440px, dark | `session-1440-dark.html` | `session-1440-dark.png` |
| 480px, default (rail only) | `session-480.html` | `session-480.png` |
| 480px, sidebar opened over the whole width | `session-480-sidebar.html` | `session-480-sidebar.png` |
| 480px, side panel opened right of the rail | `session-480-panel.html` | `session-480-panel.png` |
| 480px, dark | `session-480-dark.html` | `session-480-dark.png` |

The window chrome is drawn as macOS (traffic lights on the left). On Windows the minimize, maximize and close buttons sit at the right end of the title bar; see "Layout" in `../../DESIGN.md`.
