<p align="center">
  <img src="brand/ruelle-mark-primary.svg" width="96" height="96" alt="Ruelle mark">
</p>

# Ruelle OS

**Your Kobo, just for reading — built for Nostos.**

Ruelle OS is a free, open-source e-reader environment for Kobo devices. It
replaces the stock store-first Kobo interface with a calm, single-purpose
reading shell that owns the entire screen, keeps Wi-Fi off until you ask to
sync, and connects natively to [Nostos](https://nostos.page) so your books,
reading position, highlights, and margin notes flow back and forth with one
tap.

Ruelle is the reading sibling to [Carrel OS](https://carrel.nostos.page) (the
distraction-free writing OS for laptops). Together with Nostos they form one
quiet loop: read in Ruelle, return your passages to Nostos, write with live
citations in Carrel.

## Design principles

- **One app owns the screen.** No store tabs, no recommendations, no Discover
  feed, no browser, no Kobo account nag.
- **Offline by default.** Wi-Fi stays off until you start a sync or pair your
  device. Nothing phones home in the background.
- **Nothing is lost.** Every highlight, margin note, and reading position is
  written durably on the device immediately and survives sudden power loss.
- **Reversible install, works on modern Kobos.** Ruelle runs as a full kiosk
  userspace takeover on top of Kobo's stock Linux kernel, so it works even on
  Secure Boot / soldered-eMMC models (Libra Colour, Clara BW/Colour, Elipsa 2E)
  without flashing the internal storage or risking a brick.
- **Your books stay plain files.** Standard EPUB, KEPUB, and PDF files on USB
  storage; highlights and notes export cleanly without Nostos if you want.

## Status

Early planning and specification phase. See:

- [spec/00-rules.md](spec/00-rules.md) — The 10 product rules.
- [spec/01-architecture.md](spec/01-architecture.md) — Kobo kiosk takeover,
  `Platform` trait, simulated e-ink backend, and real-Kobo hardware-in-the-loop
  testing.
- [spec/02-sync-protocol.md](spec/02-sync-protocol.md) — Native Nostos sync
  protocol (pairing, books, progress, highlights, notes).
- [spec/05-phases.md](spec/05-phases.md) — Phased implementation roadmap and
  verification gates.
- [brand/README.md](brand/README.md) — Brand mark geometry and palette.

## License

GPL-3.0-or-later for the reader OS, shell, and daemon ([LICENSE](LICENSE)).
MIT for `protocol/` (planned) so third-party servers and tools can implement
the sync protocol.
