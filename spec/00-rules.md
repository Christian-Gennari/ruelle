# Ruelle rules

These ten rules decide every product question. A feature that breaks a rule
does not ship.

1. **One app owns the screen.** After boot takeover, `ruelle-shell` owns the
   entire framebuffer and all input. No Kobo store, no Discover feed, no
   recommendations, no browser, no Kobo account login, no ads.
2. **The network is off unless the user starts a sync.** Wi-Fi stays powered
   down at all other times. Nothing runs in the background on the network. The
   only exceptions are pairing, Wi-Fi setup, and an explicit sync or book
   download started by the user.
3. **Nothing is lost.** Every highlight, margin note, bookmark, and reading
   position is durably committed on local storage within 1 second (SQLite WAL +
   atomic journal / `fdatasync`). A sudden battery drain, crash, or reboot
   never loses an annotation or reading place.
4. **Books and notes can always leave.** Books remain normal EPUB/KEPUB/PDF
   files on `/mnt/onboard` readable over USB mass storage by any computer.
   Highlights and notes can be exported to plain Markdown/JSON over USB with no
   network and no account.
5. **Fast to the page.** Under 1 second from sleep/cover-open back to the open
   page. Instant page turns (<150 ms partial refresh on monochrome e-ink). No
   splash animations, no login wall.
6. **Silence and calm typography.** No pop-ups, toasts, reading streaks, badges,
   gamified stats, or unsolicited update prompts. Only destructive actions
   (delete book, reset device, uninstall Ruelle) use a confirmation dialog.
7. **One way to do each thing.** One library view, one calm reader, a small
   curated set of book typefaces (Newsreader, Literata, Hanken Grotesk, plus
   publisher default), and clean e-ink controls (size, margins, line height,
   frontlight, warmth). No plugin zoo.
8. **Reversible.** Ruelle installs on top of Kobo's stock Linux kernel and does
   not change the bootloader, the kernel, or the partition layout. Its only
   changes to the stock root filesystem are one udev rule and one guarded
   start-up hook, and it keeps the original script. A single menu action — or
   removing one trigger file over USB — boots straight back into stock Nickel.
9. **No AI reads or writes for you.** The device never summarizes books,
   rewrites passages, or chats about the text.
10. **Built for Nostos, complete without it.** Pairing with Nostos (Cloud or
    self-hosted) brings two-way book delivery, reading progress, and instant
    highlight/note sync into your Nostos library and Carrel quote palette.
    Without any server, Ruelle still works completely over USB.
