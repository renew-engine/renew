# renew brand guide

How to write about the renew game engine and how to use its logo, colours and pictures. The files
in this folder are the source of truth; this page explains how to use them.

## Positioning

renew is a free, open-source game engine written in Rust. It has a deterministic fixed-point
simulation, a Vulkan renderer, and a command line with JSON output and an MCP server, so scripts
and AI coding assistants can build, run and test a game headless.

It is for game developers who want reproducible simulation (lockstep multiplayer, replays,
digest-based tests) and for developers who work with AI coding assistants. Editor-first engines
put a GUI first; renew puts the command line first, and its CI compares simulation digests across
five platforms on every commit.

**Tagline:** *Deterministic game engine in Rust, driven from the command line.*

**Definition.** Use the first paragraph of the positioning above, word for word, when you need a
definition.

**Name.** Write *renew* in lower case, also at the start of a sentence and in titles. The word is
common, so the first mention says what it is: *the renew game engine*, or *renew, an open-source
game engine in Rust*. The GitHub organisation is `renew-engine`, and crates are named
`renew-<name>`.

## Voice and tone

| Rule | In practice |
|---|---|
| Plain and exact | Use the words a developer would use. Give a number with its conditions instead of an adjective. |
| Checkable | Every claim describes something in the repository. Performance numbers state the machine, toolchain, build profile and method. |
| Open about status | renew is in early development. Name what is partial or missing next to what works. |
| No superlatives | Do not write "fastest" or "production-ready", and do not compare with other engines unless you measured both. |
| Calm | No exclamation marks, hype words or emoji in product text. |
| British spelling | As in the code and its documentation: colour, behaviour, rasterise, localisation. |

| Write | Avoid |
|---|---|
| "The simulation reproduces bit for bit on the five targets CI compares." | "Perfectly deterministic everywhere." |
| "The physics showcase ends with the same digest on every run, headless or rendered." | "Rock-solid physics." |
| "Early development: APIs change." | "Production-ready." |

## Colour

The identity uses black, white and greys only. Colour appears in the engine's own pictures, so a
viewer looks at those.

| Token | Hex | Use |
|---|---|---|
| Ink | `#0A0A0A` | Dark backgrounds; text on light |
| Graphite | `#141414` | Raised surfaces on dark |
| Smoke | `#F5F5F5` | Text and marks on dark; quiet surfaces on light |
| Paper | `#FFFFFF` | Light backgrounds |
| Mid grey (light) | `#5C5C5C` | Secondary text on light |
| Mid grey (dark) | `#A0A0A0` | Secondary text on dark |
| Rule (light / dark) | `#E0E0E0` / `#262626` | Hairlines and borders only, never text |

Contrast ratios (WCAG 2.x):

| Foreground on background | Ratio | Passes |
|---|---|---|
| Ink on Paper | 19.8 : 1 | AAA, any size |
| Smoke on Ink | 18.2 : 1 | AAA, any size |
| Smoke on Graphite | 16.9 : 1 | AAA, any size |
| Mid grey (light) `#5C5C5C` on Paper | 6.7 : 1 | AA, any size |
| Mid grey (dark) `#A0A0A0` on Ink | 7.6 : 1 | AAA, any size |
| `#6E6E6E` on Paper | 5.1 : 1 | AA, any size |
| `#8C8C8C` on Paper | 3.4 : 1 | Large text only; not for body text or small labels |

## Typography

- Text uses the platform's interface face (`ui-sans-serif, system-ui, -apple-system, "Segoe UI",
  Roboto, Helvetica, Arial, sans-serif`). Pages load no web fonts, which keeps them fast and
  private.
- Labels, commands and code use the platform's monospace face (`ui-monospace, SFMono-Regular,
  "SF Mono", Menlo, Consolas, "Liberation Mono", monospace`). Small uppercase labels use it with
  wide letter spacing.
- The wordmark is a drawing: a monoline geometric construction in the SVG files. Never set "renew"
  in a font as a substitute.

## Logo

| Asset | File | Use |
|---|---|---|
| Mark | `renew-mark.svg` (inherits `currentColor`), `renew-mark-dark.svg`, `renew-mark-light.svg` | Small spaces, avatars, favicons |
| App icon | `renew-icon.svg`, `renew-icon-512.png` | Icons on a rounded dark tile |
| Wordmark | `renew-wordmark-dark.svg`, `renew-wordmark-light.svg` | Where the mark is already present nearby |
| Lockup | `renew-lockup-dark.svg`, `renew-lockup-light.svg` | The default: mark and wordmark together |
| Banners | `renew-banner-wide.svg`, `renew-banner-wide-light.svg`, `renew-banner.svg`, `renew-banner.png` | README and page headers |
| Social preview | `renew-social-preview.svg`, `renew-social-preview.png` (1280 x 640) | Repository social card, link previews |
| Favicons | `favicon/` | Browser tabs and home-screen icons |

The `-dark` files are drawn for dark backgrounds (light strokes) and the `-light` files for light
backgrounds (dark strokes).

Clear space: keep empty space around the mark and the lockup of at least twice the mark's stroke
width, which is 14 units on the 64-unit mark, or about a fifth of the mark's height.

Minimum sizes: the mark at 16 px (use the favicon files, which are drawn for that size), the
lockup at 96 px wide, the wordmark alone at 64 px wide. Below these sizes the strokes close up.

Do:

- use the files as they are, in Ink or Smoke, on a plain background with enough contrast;
- scale them proportionally;
- use the lockup when in doubt.

Do not:

- recolour the mark or wordmark, or add gradients, outlines, shadows or glows;
- rotate, skew or stretch them, or rebuild them from a font;
- place them over busy pictures without a plain panel behind them;
- combine them with another project's logo in a way that suggests endorsement.

## Screenshots and pictures

- The engine renders every picture of renew, from code in the repository, headless where possible
  (the app framework's `--shot`). Crop and encode only; no painting over or compositing. Say which
  sample and command made the picture.
- Scenes are 16:9 at 1280 x 720. Keep files small: under about 400 KB for a still in the
  repository.
- A good picture shows several systems at once, such as lighting and shadows, materials,
  post-processing and UI over a scene.
- Avoid text on 3D surfaces for now: the engine's projection currently mirrors the X axis, which
  shows as reversed lettering.
- Alt text describes what is in the picture.
- Captions name the subsystems at work, in the voice above.
