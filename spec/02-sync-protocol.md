# Ruelle Sync Protocol v1 (Draft)

HTTPS + JSON. Modeled directly on Carrel Sync Protocol v1 so Nostos Cloud and
self-hosted Nostos reuse the same pairing UX, auth model, and security posture.
Wire types live in `ruelle-protocol` (MIT).

The Kobo is strictly a client and only opens the network when the user taps
**Sync**, pairs the device, or downloads a book from the Nostos catalog.

## 1. Discovery & Pairing

- **Nostos Cloud:** `https://app.nostos.page/ruelle/v1` (configurable).
- **Self-hosted Nostos:** LAN mDNS (`_nostos._tcp` / `_ruelle._tcp`),
  Tailscale hostname, or manually entered URL.
- **Pairing flow (identical to Carrel):**
  1. `POST /pair/start` `{ "device_name": "Kobo Libra", "device_pubkey": "<ed25519>" }`
     → `{ "pair_id", "code": "R4K-9MT", "expires_at" }`.
  2. Ruelle displays the short code (and QR code) on e-ink.
  3. User approves the code in Nostos (`Settings → Devices` / `/pair`).
  4. Ruelle polls `GET /pair/{pair_id}` until approved → `{ "status": "approved", "token", "server_cert_sha256" }`.
  5. Token is saved locally (mode `0600`); self-signed LAN certs are pinned by
     SHA-256 fingerprint.

All subsequent requests send `Authorization: Bearer <token>`.

## 2. Sync Scope (Three Streams)

### A. Library & Book Delivery
- `GET /library?since=<cursor>` → list of books in the user's Nostos library
  with `book_id`, `title`, `author`, `format` (`epub` | `pdf`), `file_sha256`,
  `file_size`, `cover_sha256`, `shelf_tags`, `reading_status`, `updated_at`.
- Ruelle downloads covers thumbnails (small grayscale/low-color WebP/PNG) for
  the library shelf and downloads full book files on demand (or automatically
  for books tagged `On Kobo` / `Reading` in Nostos) via:
  - `GET /books/{book_id}/file` (supports HTTP `Range` resume for flaky Wi-Fi)
  - `GET /books/{book_id}/cover?w=300`

### B. Reading Progress (Two-Way)
- `POST /progress/sync` sends dirty local positions `{ book_id, locator, percent, updated_at }`
  and receives newer positions from other devices / Nostos web reader.
- Conflict rule: furthest/most-recent timestamp wins; if another device is
  ahead, Ruelle shows a quiet one-tap prompt ("Jump to page 142 synced from
  Nostos?") instead of silently teleporting the reader.

### C. Highlights & Margin Notes (Two-Way, Lossless)
- `POST /annotations/sync` exchanges delta batches keyed by `since=<cursor>`:
  - Client pushes new/edited/deleted highlights and margin notes
    (`highlight_id`, `book_id`, `locator`, `quote_text`, `context_before`,
    `context_after`, `note_markdown`, `color`, `updated_at`, `deleted_at`).
  - Server returns highlights/notes added or edited in Nostos (including edits
    made in the web app) plus the new opaque `cursor`.
- **Conflict rule:** If both sides edited the same highlight's `note_markdown`
  since the last sync, **never overwrite silently** — preserve both bodies
  (or keep server rev + append device note under a dated divider) so zero
  thoughts are ever lost.

## 3. Sync Lifecycle on Kobo

1. User taps **Sync** (or opens a Nostos-only book to download it).
2. `ruelled` powers on Wi-Fi, connects to the saved SSID, verifies clock drift
   (TLS safety), and runs:
   - Flush pending local annotations → `POST /annotations/sync`
   - Exchange reading progress → `POST /progress/sync`
   - Refresh catalog metadata + queued book downloads → `GET /library`
3. `ruelled` cleanly disconnects and **powers down Wi-Fi immediately**.
4. Total online window for a typical highlight + progress sync: under 5 seconds.
