[한국어](README.md) | **English**

# Daemun design system

The colors, fonts, sizes, motion and illustrations used by the web console ([`web/`](../web)). The source of the values is
the CSS variables at the top of [`web/src/app.css`](../web/src/app.css); this document says when to use them.

## Direction

It is the screen where an administrator opens and closes the server's **gate** (대문) and sees who comes and goes. Colors and shapes are taken
from hanok gates and dancheong pigments. The only eye-catching elements are the gate illustration on the dashboard and the port number carved on the plaque;
the rest of the screens are quiet tables and forms.

## Colors

| Variable | Name | Value | Use |
|---|---|---|---|
| `--plaster` | Plaster wall (회벽) | `#E8ECEA` | Background |
| `--plaster-deep` | Deep plaster (짙은 회벽) | `#DCE2DF` | Left menu, login form background |
| `--paper` | Paper (종이) | `#F6F8F7` | Tables, input fields |
| `--line` | Line (선) | `#C9D1CD` | Borders, dividers |
| `--ink` | Ink (먹) | `#1E2422` | Text, lines |
| `--ink-soft` | Soft ink (옅은 먹) | `#4F5A56` | Secondary text |
| `--seokganju` | Seokganju (석간주, red ochre) | `#8A3A2B` | Gate doors, closed state, hard-to-undo actions such as delete |
| `--noerok` | Noerok (뇌록, celadon green) | `#3D7566` | Open, healthy, granted permissions |
| `--gunchung` | Gunchung (군청, ultramarine) | `#2B3F7E` | Primary buttons, links, focus, plaque |
| `--ochre` | Ochre (황토) | `#C08F2A` | Gate bar, warnings |

State is never conveyed by color alone; text goes with it (open/closed, connected/failed).

## Fonts

| Variable | Font | Use |
|---|---|---|
| `--serif` | Gowun Batang (고운바탕) | Headings, plaque |
| `--sans` | IBM Plex Sans KR | Body text |
| `--mono` | IBM Plex Mono | Only for literal values: fingerprints, IPs, paths, timestamps |

All three fonts are OFL; subsetted woff2 files are kept in [`web/src/fonts/`](../web/src/fonts) and embedded in the executable.
The web console runs on servers without internet access and its CSP is `default-src 'self'`, so it uses no CDN.

## Sizes

| Variable | Value | Use |
|---|---|---|
| `--t-small` | 13px | Secondary descriptions, table headers |
| `--t-body` | 15px | Body text |
| `--t-lead` | 18px | `h3`, emphasized paragraphs |
| `--t-h2` | 24px | `h2` |
| `--t-h1` | 32px | `h1` |
| `--t-plaque` | 72px | Port number on the plaque |

## Motion

- Changing the port checks off the steps one by one, and when done the plaque number flips over to the new value (`flip`). This is the only flourish on screen.
- Opening and closing the gate crossfades between the two gate illustrations.
- Notifications (toasts) slide up from the bottom.
- With `prefers-reduced-motion`, all animations and transitions are turned off.

## Icons

Menu icons are SVGs in [`web/src/assets/icons/`](../web/src/assets/icons). They are drawn with strokes only on a 24px grid,
and their color is `currentColor`, so they follow the text color. [`Icon.svelte`](../web/src/lib/Icon.svelte) loads them by name.

## Illustrations

Illustrations are WebP files in [`web/src/assets/`](../web/src/assets). They use ink outlines and flat fills, with no gradients, shadows or text,
and only the palette colors above. When text is needed, it is placed over the illustration in HTML.

| File | Screen |
|---|---|
| `gate-open` / `gate-closed` | Dashboard. The roof and pillar positions match pixel for pixel, so the two can be crossfaded |
| `login-scene` + `pattern-lattice` | Login. Illustration on the left, lattice pattern behind the form on the right |
| `empty-accounts` / `empty-sessions` / `empty-audit` | When accounts, connected sessions or records are empty. Edges are softly blurred so they blend into the background |
| `error-disconnected` / `error-notfound` | Lost connection to the server, address not found |
| `logo-mark` | Left menu logo. Use only at 24px or larger |

The favicon and shortcut icons are in [`web/public/`](../web/public), and the README banner and mark are in [`docs/brand/`](../docs/brand).
