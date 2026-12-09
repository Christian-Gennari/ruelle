# Bundled fonts

`ruelle-shell` embeds these fonts with `include_bytes!`, so the Kobo package
needs no font files on disk.

| File | Family and instance | Use |
| --- | --- | --- |
| `Newsreader-Regular.ttf` | Newsreader, opsz 16, wght 400 | Book text, body copy, list rows |
| `Newsreader-Italic.ttf` | Newsreader Italic, opsz 16, wght 400 | Authors, margin notes, numerals |
| `Newsreader-DisplayMedium.ttf` | Newsreader, opsz 36, wght 500 | Page titles, cover titles |
| `HankenGrotesk-Regular.ttf` | Hanken Grotesk, wght 400 | Small UI text and numbers |
| `HankenGrotesk-SemiBold.ttf` | Hanken Grotesk, wght 600 | Running heads, labels, buttons |

Source: the variable fonts in [google/fonts](https://github.com/google/fonts)
(`ofl/newsreader`, `ofl/hankengrotesk`). Each file is a static instance made
with `fontTools.varLib.instancer` and subset to Latin with `pyftsubset`.

Licence: SIL Open Font License 1.1. See `OFL-Newsreader.txt` and
`OFL-HankenGrotesk.txt`.
