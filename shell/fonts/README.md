# Bundled fonts

`ruelle-shell` embeds these fonts with `include_bytes!`, so the Kobo package
needs no font files on disk.

| File | Family and instance | Use |
| --- | --- | --- |
| `Libron-Regular.ttf` | Libron, wght 400 | Default book text |
| `Libron-Italic.ttf` | Libron Italic, wght 400 | Italic book text |
| `Libron-Bold.ttf` | Libron, wght 700 | Bold book text |
| `Libron-BoldItalic.ttf` | Libron Bold Italic, wght 700 | Bold italic book text |
| `Newsreader-Regular.ttf` | Newsreader, opsz 16, wght 400 | Alternative book text, body copy, list rows |
| `Newsreader-Italic.ttf` | Newsreader Italic, opsz 16, wght 400 | Authors, margin notes, numerals |
| `Newsreader-DisplayMedium.ttf` | Newsreader, opsz 36, wght 500 | Page titles, cover titles |
| `HankenGrotesk-Regular.ttf` | Hanken Grotesk, wght 400 | Small UI text and numbers |
| `HankenGrotesk-SemiBold.ttf` | Hanken Grotesk, wght 600 | Running heads, labels, buttons |
| `CodeMono-Regular.ttf` | JetBrains Mono, wght 400 | Code blocks and inline code (no ligatures) |
| `GreekFallback-Serif.otf` | EB Garamond 12 Regular (Greek subset) | Fallback glyphs missing from the serif/display faces |
| `GreekFallback-SerifItalic.otf` | EB Garamond 12 Italic (Greek subset) | Fallback glyphs missing from Newsreader Italic |
| `Fallback-Sans.ttf` | DejaVu Sans (subset: Greek, Cyrillic, extended Latin, arrows, mathematics, shapes, dingbats) | Last fallback for every face |

Source: the variable fonts in [google/fonts](https://github.com/google/fonts)
(`ofl/newsreader`, `ofl/hankengrotesk`). Each file is a static instance made
with `fontTools.varLib.instancer` and subset to Latin with `pyftsubset`.
The four `Libron-*.ttf` files are the [Libron](https://github.com/nicoverbruggen/libron)
v0.25 release faces (`Libron_Web.zip`, commit `46cf11c`), converted from the
upstream WOFF2 files to TTF with `fontTools` (no glyph changes).
`CodeMono-Regular.ttf` is a Latin and Greek subset of JetBrains Mono Regular
(from `JetBrains/JetBrainsMono`) with layout features dropped, so it has no
ligatures.
The fallbacks are subsets of EB Garamond (from `fonts-ebgaramond`) and
DejaVu Sans (from `fonts-dejavu-core`) and are used only for glyphs the Latin
subsets do not cover.

Licence: SIL Open Font License 1.1 and the Bitstream Vera licence. See
`OFL-Libron.txt`, `OFL-Newsreader.txt`, `OFL-HankenGrotesk.txt`,
`OFL-EBGaramond.txt`, `OFL-JetBrainsMono.txt` and
`BitstreamVera-DejaVu.txt`.
