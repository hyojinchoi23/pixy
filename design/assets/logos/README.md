# Logos

The Pixy logo: the x mark drawn as four butterfly wings, and "Pixy" outlined from IBM Plex Mono SemiBold. These are fixed-color SVGs for `<img>`; in React use `PixyLogo`, `PixyMark` and `PixyWordmark`, which follow `currentColor`.

- `pixy-lockup-on-light.svg` / `pixy-lockup-on-dark.svg`: mark + wordmark. Website header, docs, About screen. On light: `#0a0a0a` (light `foreground`); on dark: `#fafafa` (dark `foreground`).
- `pixy-wordmark-on-light.svg` / `pixy-wordmark-on-dark.svg`: the word only, when the mark is already nearby.
- `pixy-mark-on-light.svg` / `pixy-mark-on-dark.svg`: the mark only, for small places. Minimum 16px.
- `pixy-app-icon.svg`: a white (`#ffffff`) mark on a black (`#0a0a0a`) square. App icon and favicon. The mark is 66% of the square's width, centred; the 16px favicon uses the same ratio.

Keep clear space of at least a quarter of the mark's height. Do not recolor, outline, tilt or add effects.
