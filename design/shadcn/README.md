# shadcn theme

`globals.css` themes a shadcn/ui app (Tailwind CSS v4, shadcn/ui new-york-v4 as of 2026-11-30) as Pixy.

- Replace the app's `globals.css` with this file. `:root` holds the light values; `.dark` or `[data-theme="dark"]` the dark ones. Corners (0), ink shadows (`elevation-1` to `3`) and colors come from the theme, so unchanged shadcn components fetched with `npx shadcn add` already look like Pixy. Needs `tw-animate-css`.
- Variable names match shadcn (`--background`, `--primary`, `--border`, `--ring`, `--sidebar-*` …). Pixy adds `--border-strong`, `--brand`, `--success`, `--warning`, `--*-bg`, `--diff-add`, `--diff-remove` and `--elevation-1` to `3`; in Tailwind they read `border-border-strong`, `text-brand`, `bg-diff-add`, `shadow-raised`.
- Components whose classes Pixy changed, and Pixy's own components, are in `../ui-src/src/components/`.
- Dependencies: `radix-ui`, `class-variance-authority`, `clsx`, `tailwind-merge`, `lucide-react`, `tw-animate-css`. Fonts: IBM Plex Sans, IBM Plex Mono (`../fonts/`).
