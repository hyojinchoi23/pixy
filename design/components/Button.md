# Button

Actions in black and white.

**Source:** shadcn/ui [Button](https://ui.shadcn.com/docs/components/button). Structure, props and behavior are upstream's.
**Pixy changes:** none beyond the theme (square corners, no shadow, Pixy colors).

**Provide:** `<Button variant size asChild>`: variants `default` `destructive` `outline` `secondary` `ghost` `link`; sizes `xs` `sm` `default` `lg` and `icon`, `icon-xs`, `icon-sm`, `icon-lg`.

- `default` (solid ink) once per view, for the action that moves the work forward.
- `destructive` only for delete and stop. Buttons never take `brand` as a fill.
- Buttons are square. The only round buttons are Composer's attach, send and stop.
