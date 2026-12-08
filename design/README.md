# design

Pixy's design system and the desktop app mockup. The rules live in [`../DESIGN.md`](../DESIGN.md); this folder holds the files they point to.

| Path | What |
|---|---|
| `tokens.css`, `tokens.json` | Design tokens: light and dark colors, type styles, spacing, radius, elevation. `tokens.css` loads the fonts from `fonts/`. |
| `fonts/` | IBM Plex Sans and IBM Plex Mono, 400/500/600, woff2 (SIL Open Font License). |
| `shadcn/globals.css` | Theme for a shadcn/ui + Tailwind v4 app. See `shadcn/README.md`. |
| `components/*.md` | One spec per component: what it is for, its source, props and rules. |
| `ui-src/` | React source of the components (shadcn/ui new-york-v4 with Pixy classes, plus Pixy's own). Reference for the desktop app. |
| `assets/logos/` | Logo, wordmark and app icon SVGs. |
| `assets/icons/` | The Lucide icons Pixy uses most, as SVG. |
| `desktop/` | Final desktop app mockup: static HTML pages and 2x PNGs, light and dark, 1440px and 480px. |

The design was made in Claude's design tools; these files are the final export. Only final designs are kept here: earlier explorations (the beige board, logo color studies, layout A/B comparisons) are not.
