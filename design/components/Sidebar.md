# Sidebar

The desktop app's left navigation: one strip that is a 48px icon rail when collapsed and grows to 308px when opened. The icons never move sideways; opening the strip adds labels beside them and session lists below them. There is no separate rail and sidebar, so no list is shown twice.

**Source:** shadcn/ui [Sidebar](https://ui.shadcn.com/docs/components/sidebar) with `collapsible="icon"`. Structure, props and behavior are upstream's; Pixy changes only the theme (square corners, no shadow, Pixy colors) and the widths: pass `--sidebar-width: 308px` and `--sidebar-width-icon: 48px` in the `SidebarProvider` style.

**Provide:** `SidebarProvider` › `Sidebar collapsible="icon"` › `SidebarHeader` (New session, search), `SidebarContent` › one `SidebarGroup` per section, `SidebarFooter` (Settings). Each section header is a `SidebarMenuButton` with its icon; its sessions are a `SidebarMenu` that is hidden while collapsed.

## Order, top to bottom

1. **New session.** A 32px square with a dashed `input` border and `PlusIcon`. Opened, the same box stretches to "New session".
2. **Search.** `SearchIcon`. Opened, it becomes an input with the icon in the same place and a `⌘K` hint on the right.
3. A 1px `sidebar-border` separator.
4. **Needs you** (`BellIcon`): sessions waiting for an approval or an answer. Collapsed, the count sits on the icon as an amber badge. Opened, the count moves to the right of the label and the sessions follow as two-line rows (title / `workspace · what it is waiting for`) with an amber dot.
5. **Working** (`ActivityIcon`, never a spinner icon): sessions whose agent turn is running. Collapsed, the count is an ink-blue badge. Opened, two-line rows (title / `workspace · what it is doing`) with a blinking `LiveDot`.
6. **Workspaces** (`FoldersIcon`): every session as a folder tree. `FolderOpen` / `Folder`, chevron on the right (`ChevronDown` open, `ChevronRight` closed). Sessions are indented under a 1px guide line, title only, no icon. Five latest per folder, then a muted "Show N more" row.
7. **Settings** (`SettingsIcon`), pinned to the bottom.

The icon column is centred 24px from the window edge in both states. Vertical positions of the section icons shift down when the strip opens, by the length of the lists above them.

## Session status dots

6px squares at the right end of a row.

| Dot | Meaning |
|---|---|
| ink blue `brand`, blinking (`LiveDot`) | the agent's turn is running |
| amber (light `#e0a200`, dark `#f0b44c`) | your turn: an approval or a question |
| black `foreground`, after the time | finished and not opened yet |
| none, time only | idle |

The open session is `isActive` (`sidebar-accent` fill, medium weight).

## Collapsed behavior

- Bell and pulse open a flyout beside the rail with that section's sessions (`popover`, `border-strong`, `elevation-2`). Clicking a session opens it and closes the flyout; clicking outside closes it.
- Search and Workspaces open the strip.

## Narrow windows

Below 880px the strip starts collapsed. Opening it covers the whole window width, like a phone screen; the icons stay where they were. Choosing a session or pressing the toggle again returns to the session. See "Layout" in `DESIGN.md`.
