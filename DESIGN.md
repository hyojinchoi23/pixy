---
version: alpha
name: Pixy
description: Monochrome, square-cornered, flat design system for Pixy, a coding agent. Used by the desktop app, the website and the docs.
colors:
  light:
    background: "#ffffff"
    foreground: "#0a0a0a"
    card: "#ffffff"
    popover: "#ffffff"
    primary: "#0a0a0a"
    primary-foreground: "#ffffff"
    secondary: "#f2f2f2"
    muted: "#f2f2f2"
    muted-foreground: "#666666"
    accent: "#ebebeb"
    border: "#e3e3e3"
    border-strong: "#0a0a0a"
    input: "#8c8c8c"
    brand: "#2440d8"
    brand-foreground: "#ffffff"
    success: "#1b6e37"
    success-bg: "#eaf4ec"
    warning: "#985700"
    warning-bg: "#f9ecd5"
    destructive: "#b82e1a"
    destructive-foreground: "#ffffff"
    destructive-bg: "#fcebe7"
    diff-add: "#d3ecda"
    diff-add-strong: "#a6dab4"
    diff-remove: "#f8dad3"
    diff-remove-strong: "#f0b0a3"
    sidebar: "#fafafa"
    sidebar-accent: "#ebebeb"
    needs: "#e0a200"
    title-bar: "#000000"
  dark:
    background: "#1a1a1a"
    foreground: "#fafafa"
    card: "#232323"
    popover: "#2a2a2a"
    primary: "#fafafa"
    primary-foreground: "#0a0a0a"
    secondary: "#262626"
    muted: "#262626"
    muted-foreground: "#a3a3a3"
    accent: "#2e2e2e"
    border: "#333333"
    border-strong: "#8c8c8c"
    input: "#808080"
    brand: "#8197ff"
    brand-foreground: "#0d0d0d"
    success: "#6ad487"
    success-bg: "#234430"
    warning: "#f0b44c"
    warning-bg: "#4a3912"
    destructive: "#ff8a75"
    destructive-foreground: "#121212"
    destructive-bg: "#5a2725"
    diff-add: "#27503a"
    diff-add-strong: "#356b4c"
    diff-remove: "#62292a"
    diff-remove-strong: "#86393a"
    sidebar: "#111111"
    sidebar-accent: "#222222"
    needs: "#f0b44c"
    title-bar: "#000000"
typography:
  display:
    fontFamily: IBM Plex Mono
    fontSize: 56px
    fontWeight: 600
    lineHeight: 60px
    letterSpacing: -0.03em
  heading-1:
    fontFamily: IBM Plex Mono
    fontSize: 32px
    fontWeight: 600
    lineHeight: 40px
    letterSpacing: -0.02em
  heading-2:
    fontFamily: IBM Plex Mono
    fontSize: 20px
    fontWeight: 600
    lineHeight: 28px
    letterSpacing: -0.01em
  heading-3:
    fontFamily: IBM Plex Mono
    fontSize: 15px
    fontWeight: 600
    lineHeight: 22px
  body-lg:
    fontFamily: IBM Plex Sans
    fontSize: 17px
    fontWeight: 400
    lineHeight: 28px
  body:
    fontFamily: IBM Plex Sans
    fontSize: 14px
    fontWeight: 400
    lineHeight: 22px
  ui:
    fontFamily: IBM Plex Sans
    fontSize: 14px
    fontWeight: 400
    lineHeight: 20px
  ui-strong:
    fontFamily: IBM Plex Sans
    fontSize: 14px
    fontWeight: 500
    lineHeight: 20px
  ui-sm:
    fontFamily: IBM Plex Sans
    fontSize: 12px
    fontWeight: 400
    lineHeight: 16px
  code:
    fontFamily: IBM Plex Mono
    fontSize: 13px
    fontWeight: 400
    lineHeight: 20px
  label:
    fontFamily: IBM Plex Mono
    fontSize: 11px
    fontWeight: 500
    lineHeight: 16px
    letterSpacing: 0.06em
spacing:
  space-1: 4px
  space-2: 8px
  space-3: 12px
  space-4: 16px
  space-6: 24px
  space-8: 32px
  space-12: 48px
  control: 36px
  control-sm: 32px
  control-lg: 40px
  title-bar: 40px
  rail: 48px
  sidebar: 308px
  side-panel: 280px
  message-max: 720px
  window-wide: 880px
  window-panel: 1180px
  window-min: 440px
rounded:
  none: 0px
  full: 9999px
motion:
  panel-open:
    duration: 120ms
    delay: 0ms
    timingFunction: ease-out
  live-dot:
    duration: 1000ms
    delay: 0ms
    timingFunction: steps(1)
  shimmer:
    duration: 1800ms
    delay: 0ms
    timingFunction: linear
  glyph-morph:
    duration: 350ms
    delay: 0ms
    timingFunction: cubic-bezier(0.34, 1.9, 0.64, 1)
components:
  button-primary:
    backgroundColor: "{colors.light.primary}"
    textColor: "{colors.light.primary-foreground}"
    rounded: "{rounded.none}"
    height: 36px
    typography: "{typography.ui-strong}"
  button-secondary:
    backgroundColor: "{colors.light.secondary}"
    textColor: "{colors.light.foreground}"
    rounded: "{rounded.none}"
    height: 36px
  composer:
    backgroundColor: "{colors.light.card}"
    textColor: "{colors.light.foreground}"
    rounded: "{rounded.none}"
    typography: "{typography.ui}"
  composer-send:
    backgroundColor: "{colors.light.primary}"
    textColor: "{colors.light.primary-foreground}"
    rounded: "{rounded.full}"
    size: 32px
  composer-stop:
    backgroundColor: "{colors.light.destructive}"
    textColor: "{colors.light.destructive-foreground}"
    rounded: "{rounded.full}"
    size: 32px
  user-message:
    backgroundColor: "{colors.light.accent}"
    textColor: "{colors.light.foreground}"
    rounded: "{rounded.none}"
    typography: "{typography.body}"
    padding: 8px 12px
  title-bar:
    backgroundColor: "{colors.light.title-bar}"
    textColor: "{colors.dark.foreground}"
    height: 40px
    typography: "{typography.code}"
  sidebar:
    backgroundColor: "{colors.light.sidebar}"
    textColor: "{colors.light.foreground}"
    rounded: "{rounded.none}"
  sidebar-row-active:
    backgroundColor: "{colors.light.sidebar-accent}"
    typography: "{typography.ui-strong}"
    height: 32px
  badge:
    rounded: "{rounded.none}"
    typography: "{typography.label}"
---

# Pixy design system

Pixy is a coding agent that rewrites Pi's small core in Rust. The name comes from *pixie* and reads Pi into it. The brand looks like an e-ink screen: black type on white, thin rule lines, square corners, flat surfaces. Only floating layers stand out, with a hard ink shadow and no blur. It takes neo-brutalism's square structure but not its thick lines or many colors.

Files referenced here live in [`design/`](design/README.md). Read the component spec in `design/components/` before building or changing a component.

## Overview

- **Monochrome.** Almost everything is a step on a neutral gray scale with no yellow cast (`background`, `card`, `muted`, `border`, `foreground`). Hierarchy comes from weight, size and borders, not color.
- **Controls are black and white.** Buttons, switches and checkboxes use `primary` (black) like shadcn's defaults. No accent color fills a control.
- **Ink blue means "running".** `brand` is used only for running indicators (`LiveDot`, the Running badge), progress bars and the focus ring. Never for links, tab underlines, the logo or decoration. There is no other accent color.
- **Color only for meaning.** `success` (green), `warning` (amber), `destructive` (red, also for destructive actions such as delete and stop).
- **Square, flat, layered with ink shadows.** Every corner is `rounded.none`. Circles (`rounded.full`) are only for the Composer's attach, send and stop buttons, and avatars. Buttons, inputs and cards on the page are flat. Floating layers get a hard ink shadow, and each level has its own frame: level 1 gray (`input`), levels 2 and 3 black (`border-strong`) (see Elevation & Depth).
- **Mono for code, sans for people.** Headings, code, commands, paths, model ids and labels use IBM Plex Mono; text addressed to people uses IBM Plex Sans.
- Light is the default theme. Dark swaps the same token names. Use token names, never raw color values.
- The desktop app is not a full IDE. It is a window kept beside the editor in place of the TUI.

### Logo

- The mark is the x of *pixie* drawn as four butterfly wings: larger upper wings, smaller lower wings, tips sharp like a sparkle. Solid ink only.
- The lockup is the mark plus "Pixy" outlined from IBM Plex Mono SemiBold. Do not retype the wordmark in a live font.
- On light backgrounds use `*-on-light.svg`, on dark `*-on-dark.svg` (`design/assets/logos/`). In React use `PixyLogo`, `PixyMark`, `PixyWordmark`; they follow `currentColor`.
- App icon and favicon: white mark on a black square (`pixy-app-icon.svg`). The mark is 66% of the square's width, centred. The 16px favicon uses the same ratio.
- Never outline it, color it `brand`, tilt it or add effects. Minimum mark size 16px; clear space at least a quarter of its height.
- The logo does not go in the app's title bar: the X mark reads as a close button there.

## Colors

- **Surfaces.** Page: `background`. Message bubbles, Composer, cards: `card`. Sidebar and side panel: `sidebar`. Floating layers: `popover`.
- **Area hierarchy.** Light: title bar (black) → sidebar `#fafafa` → session `#ffffff`. Dark: title bar `#000000` → sidebar and side panel `#111111` → session `#1a1a1a` → bubbles and Composer `#232323`. In dark, the outside is darkest and each inner layer is lighter.
- **Text.** Body: `foreground`. Descriptions, hints, times: `muted-foreground`.
- **Lines.** Dividers and quiet borders: `border`. Frames of cards and of level-2 and level-3 layers (menus, popovers, dialogs): `border-strong`. Input controls and level-1 layers (the Composer): `input` (gray).
- **Fills.** Primary buttons and "on" controls: `primary` with `primary-foreground`. Secondary buttons: `secondary`. Hover and selected rows: `accent` (shadcn's accent is a hover gray, not a brand color).
- **Focus.** `ring` equals `brand`. Every focusable element draws a 2px solid `brand` outline, offset 2px.
- **Status.** Text, icons and borders: `success`, `warning`, `destructive`. Tinted backgrounds: `success-bg`, `warning-bg`, `destructive-bg`. Dark status colors match the brightness of Pi's default dark theme so they do not sink into dark surfaces. Never carry meaning by color alone; pair it with a word or an icon.
- **Diff.** Added lines: `diff-add` background with a `success` `+`. Removed lines: `diff-remove` with a `destructive` `−`. The sign is always visible. Changed words within a line get `diff-add-strong` / `diff-remove-strong`. Diff line backgrounds are one step stronger than the status tint of the box that holds them.
- **Your turn.** `needs` (amber) marks sessions waiting for you: sidebar dots, the Needs you count, the square in question and permission card headers. It is not `warning`: it is a state, not a problem.
- **Recommended.** The recommended option in a question card is the one place `success` green marks something other than a passed result: `success` text on `success-bg`.

## Typography

- **App.** Default UI text `ui` (14/20, shadcn `text-sm`); buttons and selected states `ui-strong`; metadata `ui-sm`; message body `body` (14/22); code `code` (13/20); uppercase labels `label`; card and dialog titles `heading-3`.
- **Website.** Hero `display` (one per page), page title `heading-1`, section titles `heading-2`, lead paragraph `body-lg`, body `body`.
- Headings are mono semibold, body is sans regular. Korean text falls back to IBM Plex Sans KR, then Apple SD Gothic Neo.
- Fonts ship in `design/fonts/` (woff2, 400/500/600) and load through `design/tokens.css`.

## Layout

- 4px grid: `space-1` 4, `space-2` 8, `space-3` 12, `space-4` 16, `space-6` 24, `space-8` 32, `space-12` 48.
- Control heights follow shadcn: buttons and inputs 36px (`sm` 32px, `lg` 40px), sidebar rows 32px.
- Website: `space-12` margins, max width 1120px, sections at least `space-8` apart.

### Desktop window

From top to bottom: the title bar, then three columns: the sidebar on the left, the session in the middle (messages up to 720px wide, the Composer floating at the bottom), the side panel on the right. Columns are divided by `border` lines. Mockups: [`design/desktop/`](design/desktop/README.md).

**Title bar.** 40px, always black (`title-bar`) in both themes, drawn with dark tokens inside. It is split into zones that line up with the columns below, and the zone borders continue the column borders.

- Left zone (rail + sidebar width): macOS traffic lights (drawn by the OS; gone in full screen) and the sidebar toggle.
- Middle zone (session width): `LiveDot` while running, `workspace / session name` (mono 13px, workspace muted), then at the right end the branch button (`stage-1 ⌄`) and the session menu ⋯.
- Right zone (side panel width): the side panel toggle; on Windows followed by minimize, maximize and close (46×40px each, 10px line icons; only close turns `#c42b1c` on hover).
- Collapsing the sidebar or panel shrinks its zone to its buttons and widens the middle. Toggle buttons do not move.
- On macOS with the sidebar collapsed, the traffic lights need more room than the rail, so the left zone sizes to its content and draws no border.
- App menus: macOS uses the system menu bar; Windows puts them in the session menu ⋯.

**One app at every width.** Wide and narrow windows are the same app; only how much each part fills changes. Every part keeps its place at every width.

| Window width | Sidebar | Side panel | Opening it |
|---|---|---|---|
| 1180px and wider | as the user left it | open by default | pushes in beside the session |
| 880–1180px | as the user left it | closed by default | same |
| 440–880px | collapsed to the rail | closed | the sidebar covers the whole window; the side panel fills everything right of the rail, like a phone screen. Pressing again returns to the session. |
| 440px | minimum width: the Composer's details row still fits on one line. The window does not shrink further. | | |

- Below 880px the title bar drops the zone borders and shows: [traffic lights] sidebar toggle · `● session name` … branch icon · session menu · panel toggle. The workspace name and branch name appear only at 880px and wider.
- Closing the side panel leaves the Composer's context ring; clicking it opens the panel (full screen below 880px). Lines changed (`+38 −6`) are shown only in the panel's Changes list, never on the Composer.

## Elevation & Depth

- The only shadow is a hard ink offset to the bottom right with no blur. Higher layers sit further out and slightly darker.
- `elevation-1` (3px, Tailwind `shadow-raised`) with a gray `input` frame: slightly raised within the page. Composer, floating toolbars, sticky headers over scrolled content (a header has no frame, only its bottom divider).
- `elevation-2` (4px, `shadow-md`) with a black `border-strong` frame: above content. Dropdown menus, popovers, selects, hover cards, the rail's flyouts, and the question and permission cards docked above the Composer.
- `elevation-3` (6px, `shadow-lg` and `shadow-xl`) with a black `border-strong` frame: modals over a scrim. Dialogs, sheets, the command palette.
- `shadow-xs` and `shadow-sm` are empty, so the shadows shadcn puts on buttons, inputs and cards do not appear.
- At most two floating layers on screen at once. If a third is needed, make it a dialog.
- Values (light / dark): `elevation-1` `3px 3px 0 0 rgba(20,20,20,.28)` / `rgba(0,0,0,.85)`; `elevation-2` `4px 4px 0 0 rgba(20,20,20,.30)` / `rgba(0,0,0,.88)`; `elevation-3` `6px 6px 0 0 rgba(20,20,20,.32)` / `rgba(0,0,0,.90)`.

## Shapes

- All corners are square (`rounded.none`): buttons, inputs, cards, badges, switches, menus, dialogs, bubbles.
- Round (`rounded.full`) only for the Composer's attach, send and stop buttons, and avatars. All-square felt rigid, so the most-pressed input buttons are round.
- Status dots are 6px squares. The StatusGlyph uses square points.
- Borders are 1px. Focus rings are 2px.

## Motion & Micro-interaction

- UI motion is short and plain. Hover and press change at once; panels open in 120ms ease-out (`panel-open`). Nothing else bounces.
- Running indicators are the only continuous motion:
  - `LiveDot`: a 6px `brand` square blinking once a second (`live-dot`).
  - Running tool calls: the tool name and arguments shimmer (`shimmer`).
  - `StatusGlyph` in the turn header: the one playful motion. Three square points form a figure per activity (thinking, searching, running, writing, compacting), played 1.3× faster than the original with a slight overshoot. Figures change by loop count, not time: two loops per figure within an activity; when the activity changes, the current figure finishes at least one loop and then morphs at a loop boundary (`glyph-morph`, 350ms).
- Under `prefers-reduced-motion`, all of these stop and show a still frame.

## Voice & Content Strategy

- UI text is English, sentence case: "New session", "Delete session". Uppercase only in `label` style (badges, group headers, tool names).
- Short plain sentences. Address the user as "you". System UI never says "I". State facts: "Ran 3 tools", "Tests failed".
- Buttons start with a verb: "Run", "Open folder". Never "OK" or "Submit".
- Errors say what happened and what to do, one sentence each: "No model with this id. Check the provider list."
- The product is "Pixy" everywhere (sentences, wordmark, window title). Lowercase `pixy` only in commands (`pixy --help`) and paths.
- No emoji. Pair status icons with words.
- Use measured numbers: "126 MB per extra session", not "lightweight".

## Components

Components come from shadcn/ui (new-york-v4) as-is, with only classes changed. Specs are in `design/components/`, source in `design/ui-src/`, theme in `design/shadcn/globals.css`.

### Desktop parts

- **Sidebar** ([spec](design/components/Sidebar.md)). One strip: a 48px icon rail when collapsed, 308px when opened, with the icons in the same place. Opening adds labels and session lists; nothing is shown twice. Order: New session (dashed square), search, separator, Needs you (bell + amber count), Working (pulse + blue count), Workspaces (stacked folders, folder tree), Settings at the bottom. Collapsed, bell and pulse open a flyout list (choosing a session opens it); search and Workspaces open the strip.
- **Session status dots** (6px squares, right end of a row): blinking `brand` = the agent's turn is running; `needs` amber = your turn (approval or question); `foreground` black after the time = finished, not opened yet; none = idle.
- **User message.** Gray fill (`accent`), no border, right-aligned. Agent replies have no background, left-aligned.
- **Agent turn.** The header shows `StatusGlyph` + "Working" + elapsed time (m:ss) while working, then `Worked for 1m 12s ›` once the reply starts. A divider always sits right under the header; steps and the final reply both start 16px below it. Steps stay open and pile up while working; when the first character of the reply arrives they fold and the reply streams in under the divider. When done the steps stay folded; clicking the header opens them. 32px between the user message and the turn. While working, the header and divider stick to the top of the session column.
- **Your turn.** When a session waits for you, its turn header shows an amber `needs` square, "Waiting for you" and how long it has waited. The request itself is docked right above the Composer, never in the scrolling transcript (Sphere's layout). QuestionCard and PermissionCard share one frame: black `border-strong`, `elevation-2`, 18px padding; header (`needs` square, mono 15px semibold title, position or kind on the right), then the request in 14px with one gray 12px line, the body, and a footer with a text button on the left, a `secondary` button and the `primary` button at the right end.
  - **QuestionCard** ([spec](design/components/QuestionCard.md)). "Pixy asks", one question at a time with `1/2`. Option rows with a 20px square marker holding the keyboard number; picked turns `foreground` with a check and the row fills `accent`. "Recommended" in `success` on `success-bg`, picked from the start. A multiple-choice question adds a gray "Choose one or more" under it. The last row is a free-text answer. Footer: Don't answer · Back · Next or Send answers.
  - **PermissionCard** ([spec](design/components/PermissionCard.md)). "Pixy needs permission" with what it widens (`network`, `write`, `unconfined`). What and why first, then the exact command in mono on `muted`. Footer: Deny (`destructive` text) · Allow for session · Allow once. Stopping the whole run is the Composer's stop button.
- **StatusGlyph** ([spec](design/components/StatusGlyph.md)). Ported from Solid Glass (MIT). See Motion.
- **ToolCall** ([spec](design/components/ToolCall.md)). "Quiet success": done keeps the tool icon with no mark; failed replaces the icon slot with a red X; running shimmers the tool name and arguments. No text badges. The right end holds the chevron.
- **Composer** ([spec](design/components/Composer.md)). onIt's layout: one line by default (round attach · key hints · round send); when the draft wraps, the text takes the full width and the buttons drop to a second row. Below the box: permission, context ring with percent, and one model button joining model and thinking level with a middle dot (`gpt-6-luna · medium`, no chevron; one menu picks both). No workspace (the title bar shows it) and no diff count.
- **Side panel.** From the top: Context (a foldable card with a colored bar per item; opened, each item's tokens and share), Changes, Checks.

### Disclosure

- Chevrons always sit at the right end of the row: `ChevronRight` when closed, `ChevronDown` when open.
- Use them only where there is something to open. Submenu chevrons (`DropdownMenuSubTrigger`) are a separate case.

### Icons

- [Lucide](https://lucide.dev) (ISC), the set shadcn uses. 16px, default stroke, `currentColor`. In the app use `lucide-react`. Source SVGs of the common ones: `design/assets/icons/`.

### shadcn base

- Taken from upstream unchanged except classes: Button, Badge, Card, Alert, Input, Textarea, Label, Checkbox, Switch, Select, Tabs, Separator, DropdownMenu, Dialog, Tooltip, Popover, Kbd, Collapsible, InputGroup, Sidebar, Sheet, Skeleton, ScrollArea, Message, Bubble, Marker, Spinner.
- Class changes: Card and Dialog titles mono; Card, Dialog, menu, select and popover frames `border-strong`; Switch and Badge square; Badge mono uppercase; Tabs `line` underline `foreground`. Additions: Badge `success`, `warning`, `live`; Alert `success`, `warning`.
- Pixy's own, composed from shadcn parts because shadcn has none: PixyLogo, LiveDot, ToolCall (Collapsible), Composer (InputGroup), StatusGlyph, Diff, QuestionCard and PermissionCard (Button).
- In an app, theme with `design/shadcn/globals.css`. Unchanged shadcn components fetched with `npx shadcn add` already look like Pixy through the theme.

### Adding a component

1. **Look in shadcn/ui first.** If the component or block exists there, start from its latest source.
2. **Keep the structure, restyle only.** Do not change files, props, `variant`/`size`, Radix behavior or accessibility attributes. Change classes only:
   - Corners and shadows come from the theme. Floating layers (menus, popovers, selects, dialogs) get a `border-strong` frame.
   - Control fills are `primary`, `secondary` or `accent` only. `brand` only for running, progress and focus.
   - Status uses `success`, `warning`, `destructive`; red only for destructive actions.
   - Code, paths, ids and card or dialog titles are `font-mono`; uppercase labels use `label`.
3. **Build new only when shadcn has nothing.** Compose shadcn parts (Collapsible, Sidebar, ScrollArea, Popover …) and note in the component spec why shadcn had none.
4. **Keep the diff from upstream small,** so upstream updates can be re-applied the same way.

## Do's and Don'ts

- Do keep surfaces monochrome and build hierarchy from weight, size and borders.
- Do pair every status color with a word or icon.
- Do keep every part in the same place at every window width.
- Do use `border-strong` and an `elevation` shadow for anything that floats.
- Don't fill buttons, switches, links or tabs with `brand` or any accent color.
- Don't round corners, except the Composer's attach, send and stop buttons and avatars.
- Don't blur shadows or add shadows to flat controls.
- Don't put the logo in the title bar, or recolor, outline or tilt it.
- Don't show the same list twice (rail and sidebar are one strip).
- Don't put a diff count or the workspace on the Composer.
- Don't use emoji, "OK", "Submit", or "I" in system UI.
