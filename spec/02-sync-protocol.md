# Ruelle Sync Protocol v1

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
  4. Ruelle polls `GET /pair/{pair_id}` until approved
     → `{ "status": "approved", "token", "server_cert_sha256" }`.
  5. Token is saved locally (mode `0600`); self-signed LAN certs are pinned by
     SHA-256 fingerprint.

All subsequent requests send `Authorization: Bearer <token>`.

## 2. Sync Scope (Four Streams)

### A. Library & Book Delivery
- `GET /library?since=<cursor>` → list of books in the user's Nostos library:
  `book_id` (UUID), `title`, `author`, `format` (`epub` | `pdf`),
  `file_sha256`, `file_size`, `cover_sha256`, `shelf_tags`, `reading_status`,
  `updated_at`, `deleted`, optional `work_id` (UUID) and `has_file` (bool).
- `work_id` groups the editions of one work (for example its PDF, EPUB and
  audiobook); the server leaves audiobooks out of `/library`. A book whose
  `work_id` is omitted is its own work. `has_file: false` marks a book Ruelle
  cannot open (such as a paper book) that is still listed because notes refer to
  it. Older servers omit both fields: every book is its own work and `has_file`
  counts as true.
- Covers fetch as small grayscale/low-color WebP/PNG thumbnails via
  `GET /books/{book_id}/cover?w=300`.
- Book binaries download on demand (or automatically for books marked
  `reading` / tagged for Kobo in Nostos) via `GET /books/{book_id}/file` with
  HTTP `Range` resume support for intermittent Wi-Fi. Automatic downloads pick
  one preferred edition per work (EPUB before PDF) and skip a work when any of
  its editions is already on the Kobo.

### B. Topics & Topic Kinds (First-Class Nostos Parity)

Ruelle mirrors Nostos's exact Topic model so readers can tag highlights, write
`[[Topic]]` wikilinks in margin notes, and browse notes by topic completely
offline:

- **Topic kinds (`TopicKindModel` parity):**
  - Up to 12 user-editable kinds per library (default seeds: `Person`, `Idea`,
    `Place`, `Work`, `Event`, `Field`), each carrying `kind_id` (UUID), `name`,
    `normalized_name`, `color_key` (`kind-1` .. `kind-12`), and `sort_order`.
- **Topics (`TopicModel` parity):**
  - `topic_id` (UUID), `name` (display name as written), `normalized_name`
    (trimmed, Unicode NFC, invariant uppercase — so `[[stoicism]]` and
    `[[Stoicism]]` resolve to one topic), `description` (optional, max 4000
    chars), `kind_id` (nullable UUID), `kind_source` (`reader` | `assistant` |
    `connected-app` | `null`), `updated_at`, `deleted`.
- **Endpoint:** `POST /topics/sync`
  - Sends `{ "since": "<cursor>", "topics_upserted": [...], "kinds_cursor": "<cursor>" }`.
  - Server merges any topics created offline on Ruelle by `normalized_name`
    (returning a `remapped_ids` map `{ local_topic_id -> canonical_topic_id }`
    if the topic already existed on Nostos under another UUID) and returns the
    updated `topic_kinds`, changed `topics`, and the new `cursor`.
  - Topics created on Ruelle with a chosen kind send `kind_source: "reader"`.

### C. Highlights, Passages & Margin Notes (`NoteModel` Parity)

Every highlight and margin note made on Ruelle maps 1-to-1 to Nostos's
`NoteModel` and `NoteTopicModel`:

- **Fields per annotation:**
  - `note_id` (UUIDv7, created on device or server)
  - `book_id` (UUID matching the Nostos book; for sideloaded USB books without
    a Nostos `book_id`, matched by `file_sha256` on first sync)
  - `kind`: `"note"` (standard highlight/note) or `"passage"` (multi-paragraph
    saved passage with optional `passage_title` and `passage_end`)
  - `selected_text`: highlighted excerpt plain text (nullable for pure margin
    notes)
  - `content`: reader's written margin note in plain text / Markdown (may
    include `[[Topic]]` wikilinks; empty string for a highlight without a note)
  - `highlight_colour`: Nostos pen name — `"sage"` | `"amber"` | `"blue"` |
    `"rose"` | `null` (never a raw hex code; `null` renders as `sage`)
  - `cfi_range`: EPUB CFI range string (e.g. `epubcfi(/6/4!/4/2,/1:0,/1:42)`)
  - `source_anchor_kind`: `"epub_cfi"` | `"pdf_page"` | `"unknown"`
  - `source_anchor_value`: start anchor (`cfi` or 1-based PDF page number)
  - `context_before` / `context_after`: ~64 chars surrounding text for resilient
    re-anchoring if an EPUB edition shifts
  - `topic_ids`: array of `topic_id` UUIDs explicitly attached (merged on
    Nostos with any `[[Topic]]` wikilinks parsed from `content`)
  - `created_at`, `updated_at` (RFC 3339 UTC), `base_updated_at` (optimistic
    concurrency token), `deleted_at` (nullable tombstone)
- **Endpoint:** `POST /annotations/sync`
  - Client pushes dirty local annotations along with `since: "<cursor>"`.
  - Server applies creates, updates, and tombstones, links `NoteTopic` rows,
    and returns remote changes plus the new `cursor`.
  - **Lossless conflict rule:** If both Ruelle and Nostos edited `content`
    since `base_updated_at`, neither side silently overwrites the other — the
    merged note preserves both texts under a dated separator and unions
    `topic_ids`, returning the merged record to the device.

### D. Reading Progress (Two-Way)
- `POST /progress/sync` sends dirty local positions
  `{ book_id, locator, percent, updated_at }` and receives newer positions from
  Nostos web / mobile readers.
- **Conflict rule:** Most recent timestamp wins; if Nostos is ahead of the
  device's current page, Ruelle shows a quiet non-blocking banner in the reader
  footer ("Synced at 42% on Nostos — Jump") rather than silently teleporting.

## 3. Sync Lifecycle on Kobo

1. User taps **Sync** (or taps a Nostos-only book to download it).
2. `ruelled` powers on Wi-Fi, connects to the saved SSID, checks system clock
   for TLS validity, and runs in order:
   1. `POST /topics/sync` (so any remapped topic IDs resolve before notes push)
   2. `POST /annotations/sync` (highlights, passages, margin notes, topic links)
   3. `POST /progress/sync`
   4. `GET /library` + queued book/cover downloads
3. `ruelled` updates the local SQLite FTS5 cache and **powers down Wi-Fi
   immediately**.
4. Typical online window for a highlight + topic + progress sync: under 5 s.
