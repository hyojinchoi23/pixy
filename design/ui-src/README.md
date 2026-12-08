# ui-src

React source of the Pixy components, for the desktop app to copy from.

- `src/components/ui/`: shadcn/ui new-york-v4 files. Structure, props and Radix behavior are upstream's; Pixy changed classes only (see "Components" in `../../DESIGN.md`).
- `src/components/pixy/`: Pixy's own components, built from shadcn parts: `composer.tsx`, `tool-call.tsx`, `status-glyph.tsx` (ported from Solid Glass, MIT, notice kept in the file), `diff.tsx`, `live-dot.tsx`, `logo.tsx`, `request-card.tsx` (QuestionCard and PermissionCard).
- `src/index.ts`: the exports, including the lucide icons the components use.
- `styles.css`: Tailwind v4 entry that maps the tokens to Tailwind names (`border-border-strong`, `shadow-raised` …). Load `../tokens.css` before the built CSS.
- `bundle-entry.ts`, `build.mjs`: build a browser bundle (`window.Pixy`, React 18 from the page) used by the design previews. The desktop app does not need them.

`@/` resolves to `src/`. This folder is not part of the workspace build yet; when the desktop app package exists, move the components there.
