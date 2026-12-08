# Tooltip

An ink label for icon-only buttons.

**Source:** shadcn/ui [Tooltip](https://ui.shadcn.com/docs/components/tooltip). Structure, props and behavior are upstream's.
**Pixy changes:** none beyond the theme (square corners, no shadow, Pixy colors).

**Provide:** `TooltipProvider` once around the app, then `Tooltip` › `TooltipTrigger asChild` and `TooltipContent`.

- Every icon-only button gets a tooltip and an `aria-label`.
