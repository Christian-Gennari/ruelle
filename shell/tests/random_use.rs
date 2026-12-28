//! Deterministic random-use ("monkey") test for `ruelle-shell`.
//!
//! Drives the real shell against a simulated e-ink display with seeded random
//! touches, swipes, drags, key presses, hardware buttons, time passing and
//! screen changes. After every action it checks state invariants and compares
//! durable state (positions, highlights, settings, removed books) with a
//! fresh `AppState` reopened from the same SQLite database.
//!
//! Environment variables for longer runs:
//! - `RUELLE_MONKEY_SEQUENCES` (default 12): sequences (all scenarios/profiles).
//! - `RUELLE_MONKEY_STEPS` (default 40): steps per sequence.
//! - `RUELLE_MONKEY_START_SEED` (default 0): first seed.
//! - `RUELLE_MONKEY_VERBOSE=1`: print per-sequence timing and slow handlers.
//!
//! All destructive shell signals (return to Nickel, update, USB mount,
//! export, sync, pairing) are emitted by `Shell` only; this harness records
//! and drops them as a stubbed platform. It never runs `main` or touches the
//! host.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::reader::TypographySettings;
use ruelle_core::store::{NewAnnotation, RuelleStore, StoredBook, StoredProgress};
use ruelle_core::{
    AppState, Book, DisplayTab, DownloadPolicy, LibrarySort, Screen, SettingsTab, SleepScreenMode,
};
use ruelle_platform::{
    DeviceProfile, Display, DisplaySpec, HardwareButton, InputEvent, Rect, RefreshMode,
};
use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};
use ruelle_shell::{Action, FontPack, Shell};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Test display (same trait surface as the simulated e-ink backend)
// ---------------------------------------------------------------------------

struct TestDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
}

impl TestDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
        }
    }
}

impl Display for TestDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }
    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
    fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {}
}

// ---------------------------------------------------------------------------
// Deterministic seeded generator (xorshift64*)
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A_1234_5678 | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
    fn range(&mut self, lo: usize, hi_exclusive: usize) -> usize {
        if hi_exclusive <= lo {
            lo
        } else {
            lo + self.below(hi_exclusive - lo)
        }
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.next_u64() % den < num
    }
}

// ---------------------------------------------------------------------------
// Fixtures: EPUB (stored ZIP) and PDF via lopdf, built in a temp dir
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn write_stored_zip(path: &Path, files: &[(&str, &[u8])]) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    std::fs::write(path, out).unwrap();
}

fn write_epub(path: &Path, title: &str, author: &str, chapters: usize, paragraphs: usize) {
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let container = br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec();
    files.push(("META-INF/container.xml".into(), container));
    for ch in 0..chapters {
        manifest.push_str(&format!(
            r#"<item id="ch{ch}" href="ch{ch}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="ch{ch}"/>"#));
        let mut body = String::new();
        body.push_str(&format!("<h1>Chapter {} of {}</h1>", ch + 1, title));
        for p in 0..paragraphs {
            body.push_str(&format!(
                "<p>Chapter {ch} paragraph {p}. The quiet page keeps the reader's place while the lamp warms the room and turns the light across the paper.</p>"
            ));
        }
        let html = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter {}</title></head><body>{body}</body></html>"#,
            ch + 1
        );
        files.push((format!("OEBPS/ch{ch}.xhtml"), html.into_bytes()));
    }
    let opf = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata><title>{title}</title><creator>{author}</creator></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
    );
    files.push(("OEBPS/content.opf".into(), opf.into_bytes()));
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect();
    write_stored_zip(path, &refs);
}

fn write_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for page in 1..=2 {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for line in 0..24 {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    40.into(),
                    (800 - line * 26).into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {page} line {line}: a quiet page renders this line with real PDF text layout."
                ))],
            ));
        }
        ops.push(Operation::new("ET", vec![]));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.0.into(), 595.into(), 900.into()],
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn stored_book(
    id: &str,
    title: &str,
    author: &str,
    format: &str,
    path: &Path,
    status: &str,
) -> StoredBook {
    StoredBook {
        id: id.into(),
        title: title.into(),
        author: author.into(),
        format: format.into(),
        file_path: Some(path.to_string_lossy().into_owned()),
        file_sha256: format!("sha-{id}"),
        file_size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(1),
        cover_sha256: None,
        shelf_tags: vec![],
        reading_status: status.into(),
        updated_at: "2026-12-19T00:00:00Z".into(),
        deleted: false,
        work_id: None,
        has_file: true,
    }
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Library,
    EmptyPaired,
    EmptyUnpaired,
    Unpaired,
    Broken,
    Dark,
}

const SCENARIOS: [Scenario; 6] = [
    Scenario::Library,
    Scenario::EmptyPaired,
    Scenario::EmptyUnpaired,
    Scenario::Unpaired,
    Scenario::Broken,
    Scenario::Dark,
];

impl Scenario {
    fn name(self) -> &'static str {
        match self {
            Scenario::Library => "library",
            Scenario::EmptyPaired => "empty-library",
            Scenario::EmptyUnpaired => "first-run-unpaired",
            Scenario::Unpaired => "unpaired-with-book",
            Scenario::Broken => "broken-books",
            Scenario::Dark => "dark-mode",
        }
    }
}

fn seeded_highlight(state: &mut AppState, with_extras: bool) {
    if state.books.is_empty() {
        return;
    }
    let book_id = state.books[0].id.clone();
    state.ensure_book_loaded(0);
    let paragraph = state.books[0]
        .document
        .chapters
        .first()
        .and_then(|c| c.paragraphs.first())
        .cloned()
        .unwrap_or_default();
    let kind = state.topic_kinds.first().map(|k| k.kind_id.clone());
    let tid = state.ensure_topic("Solitude", kind);
    let end = paragraph.chars().count().min(20);
    let selected: String = paragraph.chars().take(end).collect();
    state.add_highlight_span(
        book_id,
        (0, 0),
        Some((0, end)),
        selected,
        "A quiet note about [[Solitude]].".into(),
        HighlightColour::Amber,
        vec![tid],
    );
    state.annotation_sheet_open = false;
    state.active_highlight_index = None;
    if with_extras {
        // A plain-page highlight as well so Notes / Highlights have more rows.
        let second = state.books[0]
            .document
            .chapters
            .first()
            .and_then(|c| c.paragraphs.get(1))
            .cloned()
            .unwrap_or_default();
        if !second.is_empty() {
            state.add_highlight(
                state.books[0].id.clone(),
                (0, 1),
                second,
                String::new(),
                HighlightColour::Sage,
                vec![],
            );
        }
        state.annotation_sheet_open = false;
        state.active_highlight_index = None;
    }
    state.reader_overlay_open = false;
    state.screen = Screen::Library;
}

fn build_state(scenario: Scenario, dir: &Path, width: u32, height: u32) -> AppState {
    std::fs::create_dir_all(dir).unwrap();
    let db = dir.join("ruelle.db");
    let epub = dir.join("quiet-book.epub");
    let pdf = dir.join("diagram-book.pdf");
    let finished_a = dir.join("finished-a.epub");
    let finished_b = dir.join("finished-b.epub");
    let broken_epub = dir.join("broken.epub");
    let broken_pdf = dir.join("broken.pdf");
    let missing = dir.join("missing.epub");

    match scenario {
        Scenario::Library | Scenario::Dark => {
            write_epub(&epub, "The Quiet Book", "Ada Reader", 2, 18);
            write_pdf(&pdf);
            write_epub(&finished_a, "Finished Tale", "Bo Writer", 1, 6);
            write_epub(&finished_b, "Finished Notes", "Cy Author", 1, 6);
            {
                let store = RuelleStore::open(&db).unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-epub",
                        "The Quiet Book",
                        "Ada Reader",
                        "epub",
                        &epub,
                        "reading",
                    ))
                    .unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-pdf",
                        "Diagram Book",
                        "Dee Maker",
                        "pdf",
                        &pdf,
                        "reading",
                    ))
                    .unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-fin-1",
                        "Finished Tale",
                        "Bo Writer",
                        "epub",
                        &finished_a,
                        "finished",
                    ))
                    .unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-fin-2",
                        "Finished Notes",
                        "Cy Author",
                        "epub",
                        &finished_b,
                        "finished",
                    ))
                    .unwrap();
                // One finished book has a saved position and an unsynced note.
                store
                    .save_progress(&StoredProgress {
                        book_id: "b-fin-1".into(),
                        locator: "epubcfi(/6/2!/4/2)".into(),
                        chapter_index: 0,
                        page_index: 0,
                        total_pages: 1,
                        percent: 100,
                        updated_at: "2026-12-19T00:00:00Z".into(),
                        remote_locator: None,
                        remote_percent: None,
                        remote_updated_at: None,
                        dirty: true,

                        reopen_pending: false,
                    })
                    .unwrap();
                store
                    .create_annotation(NewAnnotation {
                        book_id: "b-fin-1".into(),
                        kind: NoteKind::Note,
                        selected_text: Some("Finished line kept.".into()),
                        content: String::new(),
                        highlight_colour: HighlightColour::Sage,
                        cfi_range: None,
                        source_anchor_kind: SourceAnchorKind::EpubCfi,
                        source_anchor_value: None,
                        context_before: None,
                        context_after: None,
                        passage_title: None,
                        passage_end: None,
                        topic_ids: vec![],
                    })
                    .unwrap();
            }
            let mut state = AppState::open(&db, width, height).unwrap();
            let idx = state
                .books
                .iter()
                .position(|b| b.id == "b-epub")
                .unwrap_or(0);
            if idx != 0 {
                state.books.swap(0, idx);
            }
            seeded_highlight(&mut state, true);
            state.screen = Screen::Library;
            if scenario == Scenario::Dark {
                state.set_night_mode(true);
            }
            state
        }
        Scenario::EmptyPaired => {
            {
                let store = RuelleStore::open(&db).unwrap();
                store.set_kv("paired", "1").unwrap();
            }
            let state = AppState::open(&db, width, height).unwrap();
            assert_eq!(state.screen, Screen::Library);
            state
        }
        Scenario::EmptyUnpaired => AppState::open(&db, width, height).unwrap(),
        Scenario::Unpaired => {
            write_epub(&epub, "Unpaired Book", "Una Writer", 1, 12);
            {
                let store = RuelleStore::open(&db).unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-unpaired",
                        "Unpaired Book",
                        "Una Writer",
                        "epub",
                        &epub,
                        "reading",
                    ))
                    .unwrap();
            }
            AppState::open(&db, width, height).unwrap()
        }
        Scenario::Broken => {
            std::fs::write(&broken_epub, b"PK\x03\x04not really a zip file").unwrap();
            std::fs::write(&broken_pdf, b"%PDF-1.5 broken bytes without xref").unwrap();
            {
                let store = RuelleStore::open(&db).unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-broken-epub",
                        "Broken EPUB",
                        "Corrupt File",
                        "epub",
                        &broken_epub,
                        "reading",
                    ))
                    .unwrap();
                store
                    .upsert_book(&stored_book(
                        "b-broken-pdf",
                        "Broken PDF",
                        "Corrupt File",
                        "pdf",
                        &broken_pdf,
                        "reading",
                    ))
                    .unwrap();
                let mut missing_book = stored_book(
                    "b-missing",
                    "Missing EPUB",
                    "Gone File",
                    "epub",
                    &missing,
                    "reading",
                );
                missing_book.file_path = Some(missing.to_string_lossy().into_owned());
                store.upsert_book(&missing_book).unwrap();
            }
            AppState::open(&db, width, height).unwrap()
        }
    }
}

// ---------------------------------------------------------------------------
// Invariant helpers
// ---------------------------------------------------------------------------

fn display_min_tap(spec: DisplaySpec) -> u32 {
    // Same reference as shell/src/ui.rs TAP_H (108 at 300 PPI).
    let scale = (spec.dpi.clamp(160, 400) as f32) / 300.0;
    (108.0 * scale).round() as u32
}

/// Touch targets that are documented exceptions to the 9 mm `TAP_H` target.
/// Everything else must meet the minimum tap size.
fn tap_size_exception(
    shell: &Shell,
    action: &Action,
    rect: Rect,
    min: u32,
) -> Option<&'static str> {
    match action {
        Action::Noop => Some("inert panel shield"),
        Action::KeyChar(_)
        | Action::KeyBackspace
        | Action::ToggleShift
        | Action::ToggleSymbols
        | Action::KeyWikilinkPrefix
        | Action::CaretLeft
        | Action::CaretRight
        | Action::ShowAccents(_)
        | Action::DismissAccents => Some("compact on-screen keyboard grid"),
        Action::GoToPageDigit(_) | Action::GoToPageBackspace | Action::CloseGoToPage => {
            Some("compact go-to-page keypad")
        }
        Action::SetSettingsTab(_)
        | Action::SetLibraryFilter(_)
        | Action::SetNotesFilter(_)
        | Action::FilterKind(_)
            if rect.height >= min =>
        {
            Some("small-caps tab labels share adjacent tab columns")
        }
        Action::OpenHighlight(_)
            if shell.state.screen == Screen::Reader
                && !shell.state.reader_overlay_open
                && !shell.state.toc_open
                && !shell.state.typography_sheet_open
                && !shell.state.highlights_panel_open
                && !shell.state.annotation_sheet_open =>
        {
            Some("in-page highlighted word line follows text line height")
        }
        Action::FollowLink { .. } if shell.state.screen == Screen::Reader => {
            Some("in-page note link follows text line height")
        }
        _ => None,
    }
}

fn has_action(areas: &[(Rect, Action)], target: &Action) -> bool {
    areas.iter().any(|(_, a)| a == target)
}

fn has_matching(areas: &[(Rect, Action)], f: impl Fn(&Action) -> bool) -> bool {
    areas.iter().any(|(_, a)| f(a))
}

fn check_hit_areas(shell: &Shell, spec: DisplaySpec) -> Result<(), String> {
    let mut problems = Vec::new();
    let min = display_min_tap(spec);
    for (rect, action) in shell.hit_areas() {
        let on_screen = rect.width > 0
            && rect.height > 0
            && rect.x < spec.width
            && rect.y < spec.height
            && (rect.x as u64 + rect.width as u64) <= spec.width as u64
            && (rect.y as u64 + rect.height as u64) <= spec.height as u64;
        if !on_screen {
            problems.push(format!(
                "hit area off screen: {:?} rect {:?} display {}x{}",
                action, rect, spec.width, spec.height
            ));
        }
        if tap_size_exception(shell, &action, rect, min).is_none()
            && (rect.width < min || rect.height < min)
        {
            problems.push(format!(
                "hit area below {min}px tap minimum: {:?} rect {:?}",
                action, rect
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        problems.sort();
        problems.dedup();
        Err(problems.join("\n"))
    }
}

fn check_state_basics(shell: &Shell) -> Result<(), String> {
    let state = &shell.state;
    if !state.books.is_empty() && state.active_book_index >= state.books.len() {
        return Err(format!(
            "active_book_index {} out of range ({} books)",
            state.active_book_index,
            state.books.len()
        ));
    }
    for (i, book) in state.books.iter().enumerate() {
        if book.total_pages == 0 {
            return Err(format!(
                "book {i} ({}) has total_pages 0 (screen {:?})",
                book.id, state.screen
            ));
        }
        if book.current_page >= book.total_pages {
            return Err(format!(
                "book {i} ({}) current_page {} >= total_pages {}",
                book.id, book.current_page, book.total_pages
            ));
        }
        if let Some(pdf) = book.pdf.as_ref() {
            if book.is_pdf_page_view() {
                let parts = pdf.parts_for_page(
                    book.current_page.min(pdf.page_count.saturating_sub(1)),
                    state.viewport_w,
                    state.viewport_h,
                    book.pdf_zoom,
                );
                if parts == 0 || book.pdf_part >= parts {
                    return Err(format!(
                        "book {} pdf_part {} >= parts {}",
                        book.id, book.pdf_part, parts
                    ));
                }
            }
        }
        if let Some(hl) = book_highlight_count(state, &book.id) {
            if hl > state.highlights.len() {
                return Err(format!(
                    "book {} highlight count {} > highlights {}",
                    book.id,
                    hl,
                    state.highlights.len()
                ));
            }
        }
    }
    if state.screen == Screen::Reader && state.active_book().is_none() {
        return Err("Reader screen without an active book".into());
    }
    if let Some(hi) = state.active_highlight_index {
        if hi >= state.highlights.len() {
            return Err(format!(
                "active_highlight_index {hi} >= highlights {}",
                state.highlights.len()
            ));
        }
    }
    if let Some(idx) = state.status_menu_book {
        if idx >= state.books.len() {
            return Err(format!("status_menu_book {idx} out of range"));
        }
    }
    if let Some(pending) = &state.pending_removal {
        for id in &pending.book_ids {
            if !state.books.iter().any(|b| &b.id == id) {
                return Err(format!("pending removal references missing book {id}"));
            }
        }
    }
    // Highlight counts cached by AppState must match the highlight list.
    let mut book_counts: HashMap<&str, usize> = HashMap::new();
    let mut topic_counts: HashMap<&str, usize> = HashMap::new();
    for hl in &state.highlights {
        *book_counts.entry(hl.book_id.as_str()).or_insert(0) += 1;
        for tid in &hl.topic_ids {
            *topic_counts.entry(tid.as_str()).or_insert(0) += 1;
        }
    }
    for (book_id, expected) in book_counts {
        let got = state
            .book_highlight_counts
            .get(book_id)
            .copied()
            .unwrap_or(0);
        if got != expected {
            return Err(format!(
                "book_highlight_counts[{book_id}] = {got}, expected {expected}"
            ));
        }
    }
    for (topic_id, expected) in topic_counts {
        let got = state
            .topic_highlight_counts
            .get(topic_id)
            .copied()
            .unwrap_or(0);
        if got != expected {
            return Err(format!(
                "topic_highlight_counts[{topic_id}] = {got}, expected {expected}"
            ));
        }
    }
    Ok(())
}

fn book_highlight_count(state: &AppState, id: &str) -> Option<usize> {
    state.book_highlight_counts.get(id).copied()
}

fn check_way_back(shell: &Shell) -> Result<(), String> {
    let state = &shell.state;
    let areas = shell.hit_areas();
    let ok = match state.screen {
        Screen::FirstRun => {
            has_action(&areas, &Action::OpenLibrary) || has_action(&areas, &Action::OpenPair)
        }
        Screen::Pair => {
            if state.pair_editing_url {
                has_action(&areas, &Action::TogglePairUrlEdit)
            } else {
                has_action(&areas, &Action::OpenLibrary)
            }
        }
        Screen::Library => {
            if let Some(idx) = state.status_menu_book {
                has_action(&areas, &Action::CloseStatusMenu)
                    || has_matching(
                        &areas,
                        |a| matches!(a, Action::SetReadingStatus(i, _) if *i == idx),
                    )
            } else if state.library_search_open {
                has_action(&areas, &Action::CloseLibrarySearch)
                    || has_action(&areas, &Action::ToggleLibrarySearch)
            } else {
                true
            }
        }
        Screen::Topics | Screen::Notes => has_action(&areas, &Action::OpenLibrary),
        Screen::TopicDetail => {
            has_action(&areas, &Action::OpenTopics) || has_action(&areas, &Action::OpenLibrary)
        }
        Screen::Reader => has_matching(&areas, |a| {
            matches!(
                a,
                Action::OpenLibrary
                    | Action::ToggleReaderOverlay
                    | Action::CloseReaderOverlay
                    | Action::CloseReaderModal
                    | Action::CloseAnnotationSheet
                    | Action::CancelWordSelection
                    | Action::SelectWholeParagraph
                    | Action::CommitWordSelection
            )
        }),
        Screen::BookSearch => has_action(&areas, &Action::CloseBookSearch),
        Screen::TopicPicker => has_action(&areas, &Action::CloseTopicPicker),
        Screen::NoteComposer => {
            has_action(&areas, &Action::CancelNote) || has_action(&areas, &Action::CommitNote)
        }
        Screen::Sync => has_action(&areas, &Action::OpenLibrary),
        Screen::Settings => has_action(&areas, &Action::OpenLibrary),
        Screen::Storage => {
            has_action(&areas, &Action::OpenSettings)
                && (state.pending_removal.is_none()
                    || has_action(&areas, &Action::CancelRemoveDownloads))
        }
        Screen::Wifi => has_action(&areas, &Action::OpenSettings),
    };
    if !ok {
        return Err(format!(
            "no way back on screen {:?} (overlay={} toc={} typo={} hl={} annotation={} goto={} pair_edit={} status_menu={:?})",
            state.screen,
            state.reader_overlay_open,
            state.toc_open,
            state.typography_sheet_open,
            state.highlights_panel_open,
            state.annotation_sheet_open,
            state.goto_page_open,
            state.pair_editing_url,
            state.status_menu_book
        ));
    }
    if state.revert_confirmation_armed
        && state.screen == Screen::Settings
        && !has_action(&areas, &Action::CancelRevertToNickel)
    {
        return Err("return-to-Nickel confirmation has no Cancel target".into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Reopen-from-database comparison
// ---------------------------------------------------------------------------

fn reopened_text_page(book: &Book, prog: Option<&StoredProgress>) -> usize {
    let Some(prog) = prog else {
        return 0;
    };
    let last = book.total_pages.saturating_sub(1);
    let by_percent = (prog.percent as usize * last) / 100;
    let same_layout = prog.total_pages == book.total_pages
        && prog.page_index < book.pages.len()
        && book
            .pages
            .get(prog.page_index)
            .is_some_and(|p| p.locator == prog.locator);
    let page = if same_layout {
        prog.page_index
    } else if let Some(i) = book.pages.iter().position(|p| p.locator == prog.locator) {
        i
    } else if prog.total_pages == book.total_pages && prog.total_pages > 1 {
        prog.page_index
    } else if let Some(chapter) =
        ruelle_core::reader::cfi_spine_index(&prog.locator).and_then(|spine| {
            book.document
                .chapters
                .iter()
                .find(|c| c.spine_index == spine)
                .map(|c| c.index)
        })
    {
        let first = book.pages.iter().position(|p| p.chapter_index == chapter);
        let last_in = book.pages.iter().rposition(|p| p.chapter_index == chapter);
        match (first, last_in) {
            (Some(a), Some(b)) if (a..=b).contains(&by_percent) => by_percent,
            (Some(a), _) => a,
            _ => by_percent,
        }
    } else if prog.percent > 0 {
        by_percent
    } else {
        prog.page_index
    };
    page.min(last)
}

fn reopened_pdf_page(prog: Option<&StoredProgress>, pdf_pages: usize) -> usize {
    let Some(prog) = prog else {
        return 0;
    };
    if let Some(rest) = prog.locator.strip_prefix("pdf:page:") {
        if let Ok(n) = rest.parse::<usize>() {
            if n >= 1 {
                return (n - 1).min(pdf_pages.saturating_sub(1));
            }
        }
    }
    if prog.percent > 0 {
        return ((prog.percent as usize) * (pdf_pages.saturating_sub(1)) / 100)
            .min(pdf_pages.saturating_sub(1));
    }
    prog.page_index.min(pdf_pages.saturating_sub(1))
}

/// Compare the live state with the state persisted in a separate SQLite
/// connection (`fresh`). The connection is opened once per sequence and every
/// call re-reads all screen-independent rows: settings, books, positions,
/// highlights, topics and removed-book marks.
fn check_reopened(shell: &Shell, fresh: &RuelleStore) -> Result<(), String> {
    let live = &shell.state;
    let kv = |key: &str| -> Result<Option<String>, String> {
        fresh
            .get_kv(key)
            .map_err(|e| format!("reopen get_kv({key}) failed: {e}"))
    };
    let typography = match kv("typography")? {
        Some(raw) => serde_json::from_str::<TypographySettings>(&raw).unwrap_or_default(),
        None => TypographySettings::default(),
    };
    if live.typography != typography {
        return Err(format!(
            "typography not saved/reopened: live {:?} reopened {:?}",
            live.typography, typography
        ));
    }
    macro_rules! same {
        ($name:literal, $a:expr, $b:expr) => {
            if $a != $b {
                return Err(format!(
                    "{} not saved/reopened: live {:?} reopened {:?}",
                    $name, $a, $b
                ));
            }
        };
    }
    let display_tab = kv("display_tab")?
        .as_deref()
        .map(DisplayTab::from_name)
        .unwrap_or_default();
    let settings_tab = kv("settings_tab")?
        .as_deref()
        .map(SettingsTab::from_name)
        .unwrap_or_default();
    let library_sort = kv("library_sort")?
        .as_deref()
        .map(LibrarySort::from_name)
        .unwrap_or_default();
    let frontlight_percent = kv("frontlight_percent")?
        .and_then(|v| v.parse::<u8>().ok())
        .map(|v| v.min(100))
        .unwrap_or(35);
    let warmth_percent = kv("warmth_percent")?
        .and_then(|v| v.parse::<u8>().ok())
        .map(|v| v.min(100))
        .unwrap_or(40);
    let auto_sync_progress = kv("auto_sync_progress")?.as_deref() != Some("0");
    let sleep_screen_mode = kv("sleep_screen_mode")?
        .as_deref()
        .map(SleepScreenMode::from_name)
        .unwrap_or_default();
    let download_policy = kv("download_policy")?
        .as_deref()
        .map(DownloadPolicy::from_name)
        .unwrap_or_default();
    let active_pen = kv("default_pen")?
        .as_deref()
        .map(HighlightColour::from_name)
        .unwrap_or_default();
    let edition_choices = kv("edition_choices")?
        .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
        .unwrap_or_default();
    let pdf_view_modes = kv("pdf_view_modes")?
        .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
        .unwrap_or_default();
    let pdf_zooms = kv("pdf_zooms")?
        .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
        .unwrap_or_default();
    let nostos_connected = kv("paired")?.as_deref() == Some("1");
    let server_url = kv("server_url")?.unwrap_or_else(|| "https://app.nostos.page".into());

    same!("display_tab", live.display_tab, display_tab);
    same!("settings_tab", live.settings_tab, settings_tab);
    same!("library_sort", live.library_sort, library_sort);
    same!(
        "frontlight_percent",
        live.frontlight_percent,
        frontlight_percent
    );
    same!("warmth_percent", live.warmth_percent, warmth_percent);
    same!(
        "auto_sync_progress",
        live.auto_sync_progress,
        auto_sync_progress
    );
    same!(
        "sleep_screen_mode",
        live.sleep_screen_mode,
        sleep_screen_mode
    );
    same!("download_policy", live.download_policy, download_policy);
    same!("active_pen", live.active_pen, active_pen);
    same!("edition_choices", live.edition_choices, edition_choices);
    same!("pdf_view_modes", live.pdf_view_modes, pdf_view_modes);
    same!("pdf_zooms", live.pdf_zooms, pdf_zooms);
    same!("nostos_connected", live.nostos_connected, nostos_connected);
    if !live.pair_editing_url {
        same!("nostos_server_url", live.nostos_server_url, server_url);
    }

    let stored_books = fresh
        .list_books()
        .map_err(|e| format!("reopen list_books failed: {e}"))?;
    let progress = fresh
        .list_progress()
        .map_err(|e| format!("reopen list_progress failed: {e}"))?;
    let fresh_books: HashMap<&str, &StoredBook> =
        stored_books.iter().map(|b| (b.id.as_str(), b)).collect();
    if stored_books.len() != live.books.len() {
        return Err(format!(
            "book count not saved/reopened: live {} reopened {}",
            live.books.len(),
            stored_books.len()
        ));
    }
    for (idx, lb) in live.books.iter().enumerate() {
        let Some(sb) = fresh_books.get(lb.id.as_str()) else {
            return Err(format!("book {} missing after reopen", lb.id));
        };
        let fresh_format = if sb.format == "pdf" { "pdf" } else { "epub" };
        let live_format = if lb.is_pdf() { "pdf" } else { "epub" };
        let fresh_needs_download = sb.file_path.is_none();
        let removed_flag = fresh
            .is_book_removed_from_device(&lb.id)
            .map_err(|e| format!("reopen removed flag {} failed: {e}", lb.id))?;
        if lb.title != sb.title
            || lb.author != sb.author
            || live_format != fresh_format
            || lb.file_path != sb.file_path
            || lb.needs_download != fresh_needs_download
            || lb.has_file != sb.has_file
            || lb.reading_status != sb.reading_status
            || lb.shelf_tags != sb.shelf_tags
            || lb.work_id != sb.work_id
        {
            return Err(format!(
                "book {} metadata not saved/reopened: live path {:?} needs {} status {} / reopened path {:?} needs {} status {}",
                lb.id, lb.file_path, lb.needs_download, lb.reading_status,
                sb.file_path, fresh_needs_download, sb.reading_status
            ));
        }
        if lb.needs_download != fresh_needs_download {
            return Err(format!("book {} removed state changed", lb.id));
        }
        if lb.has_file && removed_flag != lb.needs_download {
            return Err(format!(
                "book {} removed-from-device flag {} != live needs_download {}",
                lb.id, removed_flag, lb.needs_download
            ));
        }
        let saved_progress = progress.get(&lb.id);
        // Reopened position must match the reading place or progress saved by
        // the live state. During a lookup session the live page may be far
        // from the saved place, but SQLite must still hold the saved place.
        if idx == live.active_book_index && live.lookup.active {
            match (&live.lookup.saved_place, saved_progress) {
                (Some(expected), Some(fresh_p)) => {
                    if fresh_p.locator != expected.locator
                        || fresh_p.page_index != expected.page_index
                        || fresh_p.percent != expected.percent
                    {
                        return Err(format!(
                            "book {} lookup changed saved progress: expected {:?} reopened {:?}",
                            lb.id, expected, fresh_p
                        ));
                    }
                }
                (Some(expected), None) => {
                    return Err(format!(
                        "book {} lookup lost saved progress {:?}",
                        lb.id, expected
                    ));
                }
                (None, Some(fresh_p)) => {
                    return Err(format!(
                        "book {} unstarted lookup wrote progress {:?}",
                        lb.id, fresh_p
                    ));
                }
                (None, None) => {}
            }
        } else if idx == live.active_book_index
            && lb.loaded
            && !lb.needs_download
            && lb.file_path.is_some()
            && !lb.open_failed
        {
            if lb.is_pdf() {
                if lb.pdf.is_some() {
                    let count = lb.pdf_page_count();
                    let pdf_idx = reopened_pdf_page(saved_progress, count);
                    let saved_mode = live
                        .pdf_view_modes
                        .get(&lb.id)
                        .map(|s| ruelle_core::PdfViewMode::from_name(s))
                        .unwrap_or(ruelle_core::PdfViewMode::Page);
                    if saved_mode == ruelle_core::PdfViewMode::Text && lb.pdf_has_text() {
                        // The reopened PDF loads text asynchronously and lands
                        // on the text page holding the saved source PDF page.
                        if lb.pdf_view_mode == ruelle_core::PdfViewMode::Text && lb.pdf_text_loaded
                        {
                            let same_layout = saved_progress.is_some_and(|prog| {
                                prog.total_pages == lb.pages.len()
                                    && prog.page_index < lb.pages.len()
                                    && lb
                                        .pages
                                        .get(prog.page_index)
                                        .is_some_and(|p| p.locator == prog.locator)
                            });
                            let got = if same_layout {
                                saved_progress.map_or(0, |p| p.page_index)
                            } else {
                                lb.text_page_for_pdf_page(pdf_idx)
                            };
                            if lb.current_page != got {
                                return Err(format!(
                                    "pdf text book {} position not saved/reopened: live text page {} reopened {} (progress {:?})",
                                    lb.id, lb.current_page, got, saved_progress
                                ));
                            }
                        }
                    } else {
                        let expected = if lb.pdf_view_mode == ruelle_core::PdfViewMode::Page {
                            lb.current_page
                        } else {
                            lb.current_pdf_page()
                        };
                        if expected != pdf_idx {
                            return Err(format!(
                                "pdf book {} position not saved/reopened: live pdf page {} reopened {} (progress {:?}, mode {:?})",
                                lb.id, expected, pdf_idx, saved_progress, lb.pdf_view_mode
                            ));
                        }
                    }
                } else if lb.current_page != saved_progress.map_or(0, |p| p.page_index) {
                    return Err(format!(
                        "broken pdf book {} page not saved/reopened: {} vs {:?}",
                        lb.id, lb.current_page, saved_progress
                    ));
                }
            } else {
                let expected = lb.current_page;
                let got = reopened_text_page(lb, saved_progress);
                if expected != got {
                    return Err(format!(
                        "text book {} position not saved/reopened: live page {} reopened {} (progress {:?})",
                        lb.id, expected, got, saved_progress
                    ));
                }
            }
        } else if !lb.loaded {
            if let Some(saved) = &lb.saved_progress {
                if let Some(fresh_p) = saved_progress {
                    if saved.locator != fresh_p.locator
                        || saved.page_index != fresh_p.page_index
                        || saved.percent != fresh_p.percent
                    {
                        return Err(format!(
                            "book {} saved progress differs after reopen: live {:?} reopened {:?}",
                            lb.id, saved, fresh_p
                        ));
                    }
                }
            }
        }
    }

    let stored_anns = fresh
        .list_highlight_rows()
        .map_err(|e| format!("reopen list_highlight_rows failed: {e}"))?;
    type HighlightSig = (
        String,
        String,
        String,
        HighlightColour,
        Option<String>,
        Vec<String>,
        bool,
    );
    type TopicSig<'a> = (&'a str, &'a str, Option<&'a str>, Option<&'a str>);
    let mut live_hl: BTreeMap<String, HighlightSig> = BTreeMap::new();
    for h in &live.highlights {
        let mut topics = h.topic_ids.clone();
        topics.sort();
        live_hl.insert(
            h.id.clone(),
            (
                h.book_id.clone(),
                h.selected_text.clone(),
                h.note.clone(),
                h.colour,
                h.cfi_range.clone(),
                topics,
                h.synced,
            ),
        );
    }
    let mut re_hl: BTreeMap<String, HighlightSig> = BTreeMap::new();
    for a in &stored_anns {
        let mut topics = a.topic_ids.clone();
        topics.sort();
        re_hl.insert(
            a.note_id.clone(),
            (
                a.book_id.clone(),
                a.selected_text.clone().unwrap_or_default(),
                a.content.clone(),
                a.highlight_colour,
                a.cfi_range.clone(),
                topics,
                !a.dirty,
            ),
        );
    }
    if live_hl != re_hl {
        return Err(format!(
            "highlights not saved/reopened:\nlive {live_hl:?}\nreopened {re_hl:?}"
        ));
    }

    let stored_topics = fresh
        .list_topics(None)
        .map_err(|e| format!("reopen list_topics failed: {e}"))?;
    let live_topics: BTreeMap<&str, TopicSig> = live
        .topics
        .iter()
        .map(|t| {
            (
                t.id.as_str(),
                (
                    t.name.as_str(),
                    t.normalized_name.as_str(),
                    t.kind_id.as_deref(),
                    t.description.as_deref(),
                ),
            )
        })
        .collect();
    let re_topics: BTreeMap<&str, TopicSig> = stored_topics
        .iter()
        .map(|t| {
            (
                t.topic_id.as_str(),
                (
                    t.name.as_str(),
                    t.normalized_name.as_str(),
                    t.kind_id.as_deref(),
                    t.description.as_deref(),
                ),
            )
        })
        .collect();
    if live_topics != re_topics {
        return Err(format!(
            "topics not saved/reopened: live {live_topics:?} reopened {re_topics:?}"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Executing and tracing one sequence
// ---------------------------------------------------------------------------

struct SlowReport {
    entries: Vec<(u64, String, u128)>,
    max_ms: u128,
}

fn timed_call<T>(
    slow: &mut SlowReport,
    seed: u64,
    label: &str,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    let start = Instant::now();
    let out = f();
    let elapsed = start.elapsed();
    slow.record(seed, label, elapsed);
    if elapsed > Duration::from_secs(5) {
        return Err(format!("handler {label} took {} ms", elapsed.as_millis()));
    }
    Ok(out)
}

impl SlowReport {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            max_ms: 0,
        }
    }
    fn record(&mut self, seed: u64, label: &str, elapsed: Duration) {
        let ms = elapsed.as_millis();
        self.max_ms = self.max_ms.max(ms);
        if ms >= 200 {
            self.entries.push((seed, label.to_string(), ms));
        }
    }
}

struct Session<'a> {
    shell: &'a mut Shell,
    display: &'a mut TestDisplay,
    fresh: &'a RuelleStore,
    spec: DisplaySpec,
    seed: u64,
    slow: &'a mut SlowReport,
    now_ms: i64,
    trace: &'a RefCell<Vec<String>>,
}

impl<'a> Session<'a> {
    fn note(&self, text: String) {
        self.trace.borrow_mut().push(text);
    }

    fn event(&mut self, ev: InputEvent, at_ms: i64) -> Result<bool, String> {
        let label = format!("handle_input({ev:?})");
        let shell = &mut *self.shell;
        let display = &mut *self.display;
        timed_call(self.slow, self.seed, &label, || {
            shell.handle_input_at(ev, at_ms, display)
        })
    }

    fn action(&mut self, act: Action) -> Result<(), String> {
        let label = format!("apply_action({act:?})");
        let shell = &mut *self.shell;
        let display = &mut *self.display;
        timed_call(self.slow, self.seed, &label, || {
            shell.apply_action(act, display)
        })
    }

    fn poll(&mut self) -> Result<(), String> {
        let shell = &mut *self.shell;
        let display = &mut *self.display;
        timed_call(self.slow, self.seed, "poll_background", || {
            let _ = shell.poll_background(display);
        })
    }

    /// Wait (bounded) for background PDF text extraction so the next step is
    /// deterministic and hit areas do not depend on thread timing.
    fn settle_pdf_text(&mut self) -> Result<(), String> {
        let started = Instant::now();
        loop {
            let waiting = self.shell.state.books.iter().any(|b| {
                b.pdf
                    .as_ref()
                    .is_some_and(|pdf| pdf.text_requested() && !b.pdf_text_loaded)
            });
            self.poll()?;
            if !waiting {
                return Ok(());
            }
            if started.elapsed() > Duration::from_secs(10) {
                return Err("PDF text extraction did not finish in 10s".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn drop_signals(&mut self) {
        // Stub the platform/daemon: no host actions run.
        let _signals = self.shell.take_signals();
    }

    fn tap_at(&mut self, x: i32, y: i32, hold_ms: i64) -> Result<(), String> {
        self.event(InputEvent::TouchDown { x, y }, self.now_ms)?;
        self.now_ms += hold_ms;
        self.event(InputEvent::TouchUp { x, y }, self.now_ms)?;
        Ok(())
    }

    fn swipe(&mut self, rng: &mut Rng) -> Result<(), String> {
        let w = self.spec.width as i32;
        let h = self.spec.height as i32;
        let left = rng.chance(1, 2);
        let y = rng.range(h as usize / 6, (h as usize * 5) / 6) as i32;
        let min_dx = 160.max(w / 6);
        let (x0, x1) = if left {
            let x0 = rng.range((w * 55 / 100) as usize, (w - 20) as usize) as i32;
            let x1 = (x0 - min_dx - rng.range(0, (w / 5) as usize) as i32).max(4);
            (x0, x1)
        } else {
            let x0 = rng.range(20, (w * 45 / 100).max(21) as usize) as i32;
            let x1 = (x0 + min_dx + rng.range(0, (w / 5) as usize) as i32).min(w - 5);
            (x0, x1)
        };
        let y1 = (y + rng.range(0, 20) as i32 - 10).clamp(4, h - 5);
        self.note(format!("  swipe ({x0},{y}) -> ({x1},{y1})"));
        self.event(InputEvent::TouchDown { x: x0, y }, self.now_ms)?;
        let moves = rng.range(1, 4);
        let duration = rng.range(50, 220) as i64;
        for i in 1..=moves {
            let t = i as f32 / (moves + 1) as f32;
            let x = x0 + ((x1 - x0) as f32 * t) as i32;
            let yy = y + ((y1 - y) as f32 * t) as i32;
            self.now_ms += duration / (moves as i64 + 1);
            self.event(InputEvent::TouchMove { x, y: yy }, self.now_ms)?;
        }
        self.now_ms += duration / (moves as i64 + 1);
        self.event(InputEvent::TouchUp { x: x1, y: y1 }, self.now_ms)?;
        Ok(())
    }

    fn drag(&mut self, rng: &mut Rng) -> Result<(), String> {
        let w = self.spec.width as i32;
        let h = self.spec.height as i32;
        let sliders = self.shell.slider_touch_areas();
        if !sliders.is_empty() && rng.chance(1, 2) {
            let rect = sliders[rng.below(sliders.len())];
            let y = (rect.y + rect.height / 2) as i32;
            let x0 = (rect.x + rect.width / 4) as i32;
            let x1 = (rect.x + rect.width * 3 / 4) as i32;
            let xmid = (rect.x + rect.width / 2) as i32;
            self.note(format!(
                "  slider drag rect={rect:?} ({x0},{y})->({xmid},{y})->({x1},{y})"
            ));
            self.event(InputEvent::TouchDown { x: x0, y }, self.now_ms)?;
            self.now_ms += rng.range(10, 60) as i64;
            self.event(InputEvent::TouchMove { x: xmid, y }, self.now_ms)?;
            self.now_ms += rng.range(10, 60) as i64;
            self.event(InputEvent::TouchMove { x: x1, y }, self.now_ms)?;
            self.now_ms += rng.range(10, 60) as i64;
            self.event(InputEvent::TouchUp { x: x1, y }, self.now_ms)?;
            return Ok(());
        }
        let words = self.shell.word_areas();
        let long_hold = rng.chance(1, 3);
        let (x0, y0, x1, y1) = if !words.is_empty() && rng.chance(3, 4) {
            let a = words[rng.below(words.len())];
            let b = words[rng.below(words.len())];
            (
                (a.x + a.width / 2) as i32,
                (a.y + a.height / 2) as i32,
                (b.x + b.width / 2) as i32,
                (b.y + b.height / 2) as i32,
            )
        } else {
            let x0 = rng.range(20, (w - 20) as usize) as i32;
            let y0 = rng.range(20, (h - 20) as usize) as i32;
            let x1 = (x0 + rng.range(0, (w / 2) as usize) as i32 - w / 4).clamp(4, w - 5);
            let y1 = (y0 + rng.range(0, (h / 2) as usize) as i32 - h / 4).clamp(4, h - 5);
            (x0, y0, x1, y1)
        };
        self.note(format!(
            "  drag long_hold={long_hold} ({x0},{y0})->({x1},{y1})"
        ));
        self.event(InputEvent::TouchDown { x: x0, y: y0 }, self.now_ms)?;
        if long_hold {
            self.now_ms += rng.range(470, 650) as i64;
        } else {
            self.now_ms += rng.range(10, 50) as i64;
        }
        let moves = rng.range(1, 4);
        for i in 1..=moves {
            let t = i as f32 / (moves + 1) as f32;
            let x = x0 + ((x1 - x0) as f32 * t) as i32;
            let y = y0 + ((y1 - y0) as f32 * t) as i32;
            self.now_ms += rng.range(10, 50) as i64;
            self.event(InputEvent::TouchMove { x, y }, self.now_ms)?;
        }
        self.now_ms += rng.range(10, 50) as i64;
        self.event(InputEvent::TouchUp { x: x1, y: y1 }, self.now_ms)?;
        Ok(())
    }

    fn random_point(&self, rng: &mut Rng) -> (i32, i32) {
        let x = rng
            .below(self.spec.width as usize)
            .min(self.spec.width as usize - 1) as i32;
        let y = rng
            .below(self.spec.height as usize)
            .min(self.spec.height as usize - 1) as i32;
        (x, y)
    }

    fn point_in(&self, rng: &mut Rng, rect: Rect) -> (i32, i32) {
        let w = rect.width.max(1) as usize;
        let h = rect.height.max(1) as usize;
        let x = if rng.chance(3, 5) {
            rect.x as usize + w / 2
        } else {
            rect.x as usize + rng.below(w)
        };
        let y = if rng.chance(3, 5) {
            rect.y as usize + h / 2
        } else {
            rect.y as usize + rng.below(h)
        };
        (
            x.min(self.spec.width as usize - 1) as i32,
            y.min(self.spec.height as usize - 1) as i32,
        )
    }

    fn screen_change(&mut self, rng: &mut Rng) -> Result<(), String> {
        let mut choices: Vec<Action> = if self.shell.state.pair_editing_url {
            // The Pair URL editor has no top-level navigation: only Back/Done.
            vec![Action::TogglePairUrlEdit]
        } else {
            vec![
                Action::OpenLibrary,
                Action::OpenTopics,
                Action::OpenNotes,
                Action::OpenSettings,
                Action::OpenSync,
                Action::OpenStorage,
                Action::OpenWifi,
                Action::OpenPair,
            ]
        };
        if !self.shell.state.pair_editing_url && !self.shell.state.books.is_empty() {
            let idx = rng.below(self.shell.state.books.len());
            choices.push(Action::OpenBook(idx));
        }
        let act = choices[rng.below(choices.len())].clone();
        self.note(format!("screen change {act:?}"));
        self.action(act)
    }
}

fn run_sequence(
    seed: u64,
    steps: usize,
    root: &Path,
    fonts: &FontPack,
    trace: &RefCell<Vec<String>>,
    slow: &mut SlowReport,
    verbose: bool,
) -> Result<(), String> {
    let scenario = SCENARIOS[(seed as usize) % SCENARIOS.len()];
    let profile = if ((seed as usize) / SCENARIOS.len()).is_multiple_of(2) {
        DeviceProfile::ClaraBw
    } else {
        DeviceProfile::LibraColour
    };
    let spec = profile.spec();
    let dir = root.join(format!("seed-{seed}"));
    let db = dir.join("ruelle.db");
    let build_start = Instant::now();
    let state = build_state(scenario, &dir, spec.width, spec.height);
    let fresh_store = RuelleStore::open(&db).expect("reopen store connection");
    let mut shell = Shell::new(
        state,
        FontPack {
            serif: fonts.serif.clone(),
            serif_italic: fonts.serif_italic.clone(),
            display: fonts.display.clone(),
            sans: fonts.sans.clone(),
            sans_bold: fonts.sans_bold.clone(),
            mono: fonts.mono.clone(),
            libron: fonts.libron.clone(),
            libron_italic: fonts.libron_italic.clone(),
            libron_bold: fonts.libron_bold.clone(),
            libron_bold_italic: fonts.libron_bold_italic.clone(),
        },
    );
    let mut display = TestDisplay::new(profile);
    shell.render(&mut display, RefreshMode::Full);
    trace.borrow_mut().push(format!(
        "start seed={seed} scenario={} profile={}",
        scenario.name(),
        profile.slug()
    ));
    check_hit_areas(&shell, spec)?;
    check_state_basics(&shell)?;
    check_way_back(&shell)?;
    check_reopened(&shell, &fresh_store)?;

    let mut rng = Rng::new(seed);
    let mut sess = Session {
        shell: &mut shell,
        display: &mut display,
        fresh: &fresh_store,
        spec,
        seed,
        slow,
        now_ms: 0,
        trace,
    };
    let setup_ms = build_start.elapsed();
    let mut checks_ns = 0u128;
    let mut poll_ns = 0u128;
    let steps_start = Instant::now();

    for step in 0..steps {
        let gap = rng.range(0, 80) as i64;
        sess.now_ms += gap;
        let op = rng.below(100);
        match op {
            0..=34 => {
                let areas = sess.shell.hit_areas();
                if areas.is_empty() {
                    let (x, y) = sess.random_point(&mut rng);
                    sess.note(format!("step {step}: tap point ({x},{y})"));
                    sess.tap_at(x, y, rng.range(15, 70) as i64)?;
                } else {
                    let idx = rng.below(areas.len());
                    let (rect, action) = areas[idx].clone();
                    let (x, y) = sess.point_in(&mut rng, rect);
                    sess.note(format!(
                        "step {step}: tap hit[{idx}] {action:?} at ({x},{y}) rect={rect:?}"
                    ));
                    sess.tap_at(x, y, rng.range(15, 70) as i64)?;
                }
            }
            35..=44 => {
                let (x, y) = sess.random_point(&mut rng);
                sess.note(format!("step {step}: tap random point ({x},{y})"));
                sess.tap_at(x, y, rng.range(15, 70) as i64)?;
            }
            45..=52 => {
                let words = sess.shell.word_areas();
                let areas = sess.shell.hit_areas();
                if !words.is_empty() && rng.chance(2, 3) {
                    let rect = words[rng.below(words.len())];
                    let (x, y) = sess.point_in(&mut rng, rect);
                    sess.note(format!("step {step}: long press word ({x},{y})"));
                    sess.tap_at(x, y, rng.range(470, 750) as i64)?;
                } else if !areas.is_empty() && rng.chance(1, 2) {
                    let idx = rng.below(areas.len());
                    let (rect, action) = areas[idx].clone();
                    let (x, y) = sess.point_in(&mut rng, rect);
                    sess.note(format!(
                        "step {step}: long press hit[{idx}] {action:?} at ({x},{y})"
                    ));
                    sess.tap_at(x, y, rng.range(470, 750) as i64)?;
                } else {
                    let (x, y) = sess.random_point(&mut rng);
                    sess.note(format!("step {step}: long press point ({x},{y})"));
                    sess.tap_at(x, y, rng.range(470, 750) as i64)?;
                }
            }
            53..=63 => {
                sess.note(format!("step {step}: drag"));
                sess.drag(&mut rng)?;
            }
            64..=70 => {
                sess.note(format!("step {step}: swipe"));
                sess.swipe(&mut rng)?;
            }
            71..=77 => {
                let chars = b"abcdefghijklmnopqrstuvwxyz 0123456789-[],.";
                let ch = chars[rng.below(chars.len())] as char;
                sess.note(format!("step {step}: key char {ch:?}"));
                sess.event(InputEvent::KeyChar(ch), sess.now_ms)?;
            }
            78..=86 => {
                let which = rng.below(10);
                let ev = match which {
                    0..=3 => InputEvent::ButtonPress(HardwareButton::PageNext),
                    4..=7 => InputEvent::ButtonPress(HardwareButton::PagePrev),
                    8 => InputEvent::ButtonPress(HardwareButton::Power),
                    _ => {
                        if rng.chance(1, 2) {
                            InputEvent::CoverClosed
                        } else {
                            InputEvent::CoverOpened
                        }
                    }
                };
                sess.note(format!("step {step}: hardware {ev:?}"));
                sess.event(ev, sess.now_ms)?;
            }
            87..=90 => {
                let wait = rng.range(100, 3000);
                sess.now_ms += wait as i64;
                sess.note(format!("step {step}: time passes {wait} ms"));
            }
            _ => {
                sess.screen_change(&mut rng)?;
            }
        }
        sess.drop_signals();
        let poll_start = Instant::now();
        sess.settle_pdf_text()?;
        sess.poll()?;
        poll_ns += poll_start.elapsed().as_nanos();
        let check_start = Instant::now();
        if let Err(e) = check_hit_areas(sess.shell, spec) {
            return Err(format!(
                "seed {seed} scenario {} profile {} step {step}: {e}",
                scenario.name(),
                profile.slug()
            ));
        }
        if let Err(e) = check_state_basics(sess.shell) {
            return Err(format!(
                "seed {seed} scenario {} profile {} step {step}: {e}",
                scenario.name(),
                profile.slug()
            ));
        }
        if let Err(e) = check_way_back(sess.shell) {
            return Err(format!(
                "seed {seed} scenario {} profile {} step {step}: {e}",
                scenario.name(),
                profile.slug()
            ));
        }
        if let Err(e) = check_reopened(sess.shell, sess.fresh) {
            return Err(format!(
                "seed {seed} scenario {} profile {} step {step}: {e}",
                scenario.name(),
                profile.slug()
            ));
        }
        checks_ns += check_start.elapsed().as_nanos();
    }
    if verbose {
        eprintln!(
            "  seed {seed} setup={}ms steps={}ms poll={}ms checks={}ms",
            setup_ms.as_millis(),
            steps_start.elapsed().as_millis(),
            poll_ns / 1_000_000,
            checks_ns / 1_000_000
        );
    }
    Ok(())
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(default)
}

#[test]
fn random_use_never_crashes_or_leaves_inconsistent_state() {
    let sequences = env_usize("RUELLE_MONKEY_SEQUENCES", 12);
    let steps = env_usize("RUELLE_MONKEY_STEPS", 40);
    let start = env_u64("RUELLE_MONKEY_START_SEED", 0);
    let verbose = std::env::var("RUELLE_MONKEY_VERBOSE").ok().as_deref() == Some("1");
    let fonts = FontPack::load_default().expect("bundled fonts");
    let root = tempfile::tempdir().expect("tempdir");
    let mut slow = SlowReport::new();
    let began = Instant::now();
    for n in 0..sequences {
        let seed = start + n as u64;
        let trace = Rc::new(RefCell::new(Vec::new()));
        let trace_clone = trace.clone();
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            run_sequence(
                seed,
                steps,
                root.path(),
                &fonts,
                &trace_clone,
                &mut slow,
                verbose,
            )
        }));
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                eprintln!("\nRUELLE_MONKEY FAILURE seed={seed}\n{e}\nTrace:");
                for line in trace.borrow().iter() {
                    eprintln!("  {line}");
                }
                panic!("random-use sequence failed for seed {seed}: {e}");
            }
            Err(payload) => {
                eprintln!("\nRUELLE_MONKEY PANIC seed={seed}\nTrace:\n");
                for line in trace.borrow().iter() {
                    eprintln!("  {line}");
                }
                panic::resume_unwind(payload);
            }
        }
    }
    let elapsed = began.elapsed();
    if verbose || !slow.entries.is_empty() {
        eprintln!(
            "RUELLE_MONKEY sequences={sequences} steps={steps} start_seed={start} elapsed={:.2}s slow_handlers={} max_handler_ms={}",
            elapsed.as_secs_f64(),
            slow.entries.len(),
            slow.max_ms
        );
        for (seed, label, ms) in slow.entries.iter().take(20) {
            eprintln!("  slow seed={seed} {label} {ms} ms");
        }
    }
    // No handler may take unreasonably long; normal renders stay well under.
    assert!(
        slow.max_ms < 5000,
        "a handler took {} ms (limit 5000 ms)",
        slow.max_ms
    );
}

// ---------------------------------------------------------------------------
// Focused regression tests for bugs found by the random-use runs.
// ---------------------------------------------------------------------------

fn clone_fonts(fonts: &FontPack) -> FontPack {
    FontPack {
        serif: fonts.serif.clone(),
        serif_italic: fonts.serif_italic.clone(),
        display: fonts.display.clone(),
        sans: fonts.sans.clone(),
        sans_bold: fonts.sans_bold.clone(),
        mono: fonts.mono.clone(),
        libron: fonts.libron.clone(),
        libron_italic: fonts.libron_italic.clone(),
        libron_bold: fonts.libron_bold.clone(),
        libron_bold_italic: fonts.libron_bold_italic.clone(),
    }
}

fn scenario_shell(
    scenario: Scenario,
    dir: &Path,
    profile: DeviceProfile,
    fonts: &FontPack,
) -> (Shell, TestDisplay, PathBuf) {
    let spec = profile.spec();
    let state = build_state(scenario, dir, spec.width, spec.height);
    let db = dir.join("ruelle.db");
    let mut shell = Shell::new(state, clone_fonts(fonts));
    let mut display = TestDisplay::new(profile);
    shell.render(&mut display, RefreshMode::Full);
    (shell, display, db)
}

/// Real reopen through `AppState::open` + `Shell::open_book` (including PDF
/// background text extraction), returning the restored current page.
fn reopened_current_page(
    db: &Path,
    book_id: &str,
    profile: DeviceProfile,
    fonts: &FontPack,
) -> usize {
    let spec = profile.spec();
    let state = AppState::open(db, spec.width, spec.height).expect("reopen AppState");
    let book_idx = state
        .books
        .iter()
        .position(|b| b.id == book_id)
        .expect("book present after reopen");
    let mut shell = Shell::new(state, clone_fonts(fonts));
    let mut display = TestDisplay::new(profile);
    shell.render(&mut display, RefreshMode::Full);
    shell.apply_action(Action::OpenBook(book_idx), &mut display);
    let started = Instant::now();
    loop {
        shell.poll_background(&mut display);
        let book = shell.state.active_book().expect("active book");
        let waiting_pdf_text = book
            .pdf
            .as_ref()
            .is_some_and(|pdf| pdf.text_requested() && !book.pdf_text_loaded);
        if !waiting_pdf_text {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "reopen PDF text extraction timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    shell.state.active_book().expect("active book").current_page
}

fn poll_pdf_text(shell: &mut Shell, display: &mut TestDisplay, idx: usize) {
    let started = Instant::now();
    loop {
        shell.poll_background(display);
        if shell
            .state
            .books
            .get(idx)
            .is_some_and(|b| b.pdf_text_loaded)
        {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "PDF text extraction timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn jumping_to_a_highlight_preserves_the_saved_reading_position() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let profile = DeviceProfile::ClaraBw;
    let (mut shell, mut display, db) =
        scenario_shell(Scenario::Library, dir.path(), profile, &fonts);
    let epub_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == "b-epub")
        .unwrap();
    shell.apply_action(Action::OpenBook(epub_idx), &mut display);
    let para = shell.state.books[epub_idx]
        .document
        .chapters
        .get(1)
        .and_then(|c| c.paragraphs.first())
        .cloned()
        .expect("second chapter paragraph");
    let hl_idx = shell.state.add_highlight(
        "b-epub".into(),
        (1, 0),
        para,
        String::new(),
        HighlightColour::Sage,
        vec![],
    );
    shell.state.annotation_sheet_open = false;
    shell.apply_action(Action::OpenHighlight(hl_idx), &mut display);
    let live_page = shell.state.books[epub_idx].current_page;
    assert!(live_page > 0, "highlight jump must move to a later page");
    assert!(
        shell.state.lookup.active,
        "highlight jump enters lookup mode"
    );
    assert!(
        shell.state.lookup.saved_place.is_none(),
        "this book had no saved place yet"
    );
    assert_eq!(
        reopened_current_page(&db, "b-epub", profile, &fonts),
        0,
        "looking up a highlight must not move the saved reading place"
    );
    assert!(shell.state.lookup_read_from_here());
    assert_eq!(
        reopened_current_page(&db, "b-epub", profile, &fonts),
        live_page,
        "Read from here commits the lookup page as the saved place"
    );
}

#[test]
fn reaching_the_last_page_updates_live_reading_status() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let pdf = dir.path().join("book.pdf");
    write_pdf(&pdf);
    {
        let store = RuelleStore::open(&db).unwrap();
        store
            .upsert_book(&stored_book(
                "b-pdf",
                "Diagram Book",
                "Author",
                "pdf",
                &pdf,
                "reading",
            ))
            .unwrap();
    }
    let fonts = FontPack::load_default().unwrap();
    let state = AppState::open(&db, 1072, 1448).unwrap();
    let mut shell = Shell::new(state, fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.render(&mut display, RefreshMode::Full);
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert_eq!(shell.state.books[0].total_pages, 2);
    shell.apply_action(Action::NextPage, &mut display);
    assert_eq!(shell.state.books[0].current_page, 1);
    assert_eq!(
        shell.state.books[0].reading_status, "finished",
        "live status must follow the saved final-page progress"
    );
    let fresh = RuelleStore::open(&db).unwrap();
    assert_eq!(
        fresh.get_book("b-pdf").unwrap().unwrap().reading_status,
        "finished"
    );
}

#[test]
fn word_selection_state_does_not_survive_leaving_the_reader() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let (mut shell, mut display, _db) = scenario_shell(
        Scenario::Library,
        dir.path(),
        DeviceProfile::ClaraBw,
        &fonts,
    );
    let epub_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == "b-epub")
        .unwrap();
    let pdf_idx = shell.state.books.iter().position(|b| b.is_pdf()).unwrap();
    shell.apply_action(Action::OpenBook(epub_idx), &mut display);
    shell.apply_action(Action::StartWordSelection, &mut display);
    shell.apply_action(Action::OpenLibrary, &mut display);
    shell.apply_action(Action::OpenBook(pdf_idx), &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);
    assert!(
        shell.hit_areas().iter().any(|(_, a)| matches!(
            a,
            Action::PrevPage | Action::NextPage | Action::ToggleReaderOverlay
        )),
        "a PDF opened after word selection must still have page/overlay targets"
    );
    check_way_back(&shell).expect("way back from PDF reader");
}

#[test]
fn typography_change_persists_reflowed_reading_position() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let profile = DeviceProfile::ClaraBw;
    let (mut shell, mut display, db) =
        scenario_shell(Scenario::Library, dir.path(), profile, &fonts);
    let epub_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == "b-epub")
        .unwrap();
    shell.apply_action(Action::OpenBook(epub_idx), &mut display);
    shell.apply_action(Action::NextPage, &mut display);
    shell.apply_action(Action::NextPage, &mut display);
    let old_pages = shell.state.books[epub_idx].total_pages;
    shell.apply_action(Action::SetFontSizeStop(12), &mut display);
    let book = &shell.state.books[epub_idx];
    assert_ne!(
        book.total_pages, old_pages,
        "font change must repaginate the book"
    );
    let fresh = RuelleStore::open(&db).unwrap();
    let prog = fresh
        .get_progress("b-epub")
        .unwrap()
        .expect("progress exists");
    assert_eq!(prog.total_pages, book.total_pages);
    assert_eq!(prog.page_index, book.current_page);
    assert_eq!(prog.locator, book.pages[book.current_page].locator);
    assert_eq!(
        reopened_current_page(&db, "b-epub", profile, &fonts),
        book.current_page
    );
}

#[test]
fn font_slider_drag_persists_reflowed_reading_position() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let profile = DeviceProfile::ClaraBw;
    let (mut shell, mut display, db) =
        scenario_shell(Scenario::Library, dir.path(), profile, &fonts);
    let epub_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == "b-epub")
        .unwrap();
    shell.apply_action(Action::OpenBook(epub_idx), &mut display);
    shell.apply_action(Action::NextPage, &mut display);
    shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    shell.apply_action(Action::ToggleTypography, &mut display);
    shell.apply_action(Action::SetDisplayTab(DisplayTab::Text), &mut display);
    let before_size = shell.state.typography.font_size_px;
    let old_pages = shell.state.books[epub_idx].total_pages;
    let rect = shell
        .slider_touch_areas()
        .into_iter()
        .next()
        .expect("font size slider");
    let y = (rect.y + rect.height / 2) as i32;
    let x0 = (rect.x + rect.width / 4) as i32;
    let xm = (rect.x + rect.width / 2) as i32;
    let x1 = (rect.x + rect.width * 3 / 4) as i32;
    shell.handle_input_at(InputEvent::TouchDown { x: x0, y }, 0, &mut display);
    shell.handle_input_at(InputEvent::TouchMove { x: xm, y }, 20, &mut display);
    shell.handle_input_at(InputEvent::TouchMove { x: x1, y }, 40, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: x1, y }, 60, &mut display);
    assert_ne!(shell.state.typography.font_size_px, before_size);
    let book = &shell.state.books[epub_idx];
    assert_ne!(book.total_pages, old_pages, "slider must repaginate");
    let fresh = RuelleStore::open(&db).unwrap();
    let prog = fresh
        .get_progress("b-epub")
        .unwrap()
        .expect("progress exists");
    assert_eq!(
        prog.total_pages, book.total_pages,
        "saved layout must match the rendered page frame"
    );
    assert_eq!(prog.page_index, book.current_page);
    assert_eq!(prog.locator, book.pages[book.current_page].locator);
    assert_eq!(
        reopened_current_page(&db, "b-epub", profile, &fonts),
        book.current_page
    );
}

#[test]
fn pdf_text_position_survives_reopen_and_typography_change() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let profile = DeviceProfile::ClaraBw;
    let (mut shell, mut display, db) =
        scenario_shell(Scenario::Library, dir.path(), profile, &fonts);
    let pdf_idx = shell.state.books.iter().position(|b| b.is_pdf()).unwrap();
    shell.apply_action(Action::OpenBook(pdf_idx), &mut display);
    shell.apply_action(
        Action::SetPdfViewMode(ruelle_core::PdfViewMode::Text),
        &mut display,
    );
    poll_pdf_text(&mut shell, &mut display, pdf_idx);
    assert!(shell.state.books[pdf_idx].total_pages > 1);
    shell.apply_action(Action::NextPage, &mut display);
    let page = shell.state.books[pdf_idx].current_page;
    assert_eq!(page, 1);
    assert_eq!(
        reopened_current_page(&db, "b-pdf", profile, &fonts),
        page,
        "PDF text sub-page position must restore exactly"
    );

    let old_pages = shell.state.books[pdf_idx].total_pages;
    shell.apply_action(Action::SetFontSizeStop(12), &mut display);
    let book = &shell.state.books[pdf_idx];
    assert_ne!(book.total_pages, old_pages);
    assert_eq!(
        reopened_current_page(&db, "b-pdf", profile, &fonts),
        book.current_page,
        "PDF text position must survive reflow and reopen"
    );
}

#[test]
fn short_notes_passage_meets_minimum_tap_size() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let profile = DeviceProfile::ClaraBw;
    let (mut shell, mut display, _db) =
        scenario_shell(Scenario::Library, dir.path(), profile, &fonts);
    let epub_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == "b-epub")
        .unwrap();
    shell.apply_action(Action::OpenBook(epub_idx), &mut display);
    shell.state.add_highlight_span(
        "b-epub".into(),
        (0, 0),
        Some((0, 0)),
        String::new(),
        String::new(),
        HighlightColour::Sage,
        vec![],
    );
    shell.state.annotation_sheet_open = false;
    shell.apply_action(Action::OpenNotes, &mut display);
    check_hit_areas(&shell, profile.spec()).expect("Notes hit targets meet minimum");
    assert!(shell
        .hit_areas()
        .iter()
        .any(|(_, a)| matches!(a, Action::OpenHighlight(_))));
}

#[test]
fn empty_library_search_shows_field_done_and_keyboard() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let profile = DeviceProfile::ClaraBw;
    let (mut shell, mut display, _db) =
        scenario_shell(Scenario::EmptyPaired, dir.path(), profile, &fonts);
    shell.apply_action(Action::ToggleLibrarySearch, &mut display);
    assert!(shell.state.library_search_open);
    assert!(
        shell
            .hit_areas()
            .iter()
            .any(|(_, a)| *a == Action::CloseLibrarySearch),
        "empty library search must show its visible Done control"
    );
    assert!(
        shell
            .hit_areas()
            .iter()
            .any(|(_, a)| matches!(a, Action::KeyChar(_))),
        "empty library search must show the keyboard"
    );
    check_way_back(&shell).expect("way back from empty library search");
}
