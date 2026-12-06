# Ruelle mark

The mark sits in the Nostos and Carrel family: a 1024×1024 rounded tile
(`rx="205"`), one bold geometric lowercase glyph with an asymmetric inner
curve, on one cloth-bound library tile color.

- **Nostos (`n`)** — Forest `#293E32`: the threshold / home you return to.
- **Carrel (`c|`)** — Terracotta `#7D3B25` + Amber `#E5A93B`: the writing desk
  and blinking text cursor.
- **Ruelle (`r.`)** — Bookcloth Indigo `#24394E` + Amber `#E5A93B`: the quiet
  reading alcove and a warm brass full-stop / bookmark nestled inside the arch.

## Tokens

| Token            | Hex       | Use                                |
|------------------|-----------|------------------------------------|
| Bookcloth Indigo | `#24394E` | tile background                    |
| White            | `#FFFFFF` | the "r" arch                       |
| Amber            | `#E5A93B` | the reading period / accent        |
| Ink              | `#262523` | monochrome dark (e-ink / light UI) |
| Paper            | `#FDF8F6` | monochrome light (dark UI)         |

## Locked geometry (1024 canvas)

- Tile: `0..1024`, corner radius `205`.
- Stem: `x = 290..394`, `y = 510..764` (baseline `764` matches Nostos).
- Outer arch: center `(522, 510)`, radii `232 × 234`, top `y = 276`,
  terminating at `(716, 381)`.
- Inner arch: center `(500, 510)` (shifted `22 px` left for the same thin/heavy
  architectural rhythm as Nostos and Carrel), radii `106 × 108`, from
  `(587, 448)` to `(394, 510)`.
- Period: circle centered at `(646, 676)`, radius `88` (bottom flush with
  `y = 764`; horizontal bounds `290..734`, optical center `x = 512.0`).

## Files

- `ruelle-mark-primary.svg` — canonical app icon and social mark.
- `favicon.svg` — identical vector source for web favicons.
- `ruelle-mark-monochrome-dark.svg` — e-ink / light surface knockout (no tile).
- `ruelle-mark-monochrome-light.svg` — dark surface knockout (no tile).

On Kobo e-ink screens, draw from the same vector geometry in 1-bit/grayscale
ink (`#000000` on light paper, `#FFFFFF` in night mode) — static, used only on
first-run, sleep fallback, and Settings → About.
