//! Opt-in long-run soak test for `ruelle-shell`.
//!
//! Simulates many hours of reading on a Kobo-sized display: opens and closes
//! different EPUB and PDF books, turns thousands of pages, changes typography
//! and dark mode, visits every screen, reloads the library from SQLite, and
//! adds and deletes highlights. After a warm-up it measures resident memory
//! from `/proc/self/statm`, open file descriptors and thread count, and fails
//! if any of them grows.
//!
//! Run with:
//!   cargo test -p ruelle-shell --test long_run -- --ignored --nocapture
//! `RUELLE_SOAK_SECS` may shorten the run for development (default 60).

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::reader::Typeface;
use ruelle_core::store::StoredBook;
use ruelle_core::{
    AppState, DisplayTab, LibraryFilter, NotesFilter, PdfViewMode, PdfZoom, Screen, SettingsTab,
};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
use ruelle_protocol::HighlightColour;
use ruelle_shell::{Action, FontPack, Shell};
use std::path::Path;
use std::time::{Duration, Instant};

const MEMORY_GROWTH_LIMIT_MB: f64 = 12.0;
const WIDTH: u32 = 1072;
const HEIGHT: u32 = 1448;

struct SoakDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
}

impl SoakDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
        }
    }
}

impl Display for SoakDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }
    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
    fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {}
}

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
    let mut files: Vec<(String, Vec<u8>)> = vec![(
        "META-INF/container.xml".into(),
        br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
    )];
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

fn write_pdf(path: &Path, pages: usize) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for page in 1..=pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for line in 0..26 {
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
            "Count" => pages as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn resident_bytes() -> u64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    pages * page_size
}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .map(|it| it.count())
        .unwrap_or(0)
}

fn thread_count() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|line| {
            line.strip_prefix("Threads:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0)
}

fn wait_pdf_text(shell: &mut Shell, display: &mut SoakDisplay) {
    let start = Instant::now();
    loop {
        shell.poll_background(display);
        if shell
            .state
            .active_book()
            .is_some_and(|b| !b.is_pdf() || b.pdf_text_loaded)
        {
            return;
        }
        if start.elapsed() > Duration::from_secs(10) {
            panic!("PDF text extraction timed out");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_pdf_page(shell: &mut Shell, display: &mut SoakDisplay) {
    let start = Instant::now();
    loop {
        shell.poll_background(display);
        let ready = shell.state.active_book().is_some_and(|b| {
            if !b.is_pdf_page_view() {
                return true;
            }
            let Some(pdf) = b.pdf.as_ref() else {
                return true;
            };
            let key = pdf.key_for(
                b.current_page,
                b.pdf_part,
                display.spec.width,
                display.spec.height,
                b.pdf_zoom,
            );
            pdf.displayed_page().is_some_and(|(k, _)| k == key)
        });
        if ready {
            return;
        }
        if start.elapsed() > Duration::from_secs(10) {
            panic!("PDF page render timed out");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn open_all_screens(shell: &mut Shell, display: &mut SoakDisplay, topic_id: &str) {
    shell.apply_action(Action::OpenLibrary, display);
    shell.apply_action(Action::SetLibraryFilter(LibraryFilter::Reading), display);
    shell.apply_action(Action::SetLibraryFilter(LibraryFilter::All), display);
    shell.apply_action(Action::OpenTopics, display);
    shell.apply_action(Action::OpenTopicDetail(topic_id.to_string()), display);
    shell.apply_action(Action::OpenNotes, display);
    shell.apply_action(Action::SetNotesFilter(NotesFilter::WithNotes), display);
    shell.apply_action(Action::SetNotesFilter(NotesFilter::All), display);
    shell.apply_action(Action::OpenSync, display);
    shell.apply_action(Action::OpenSettings, display);
    for tab in [
        SettingsTab::Display,
        SettingsTab::Sync,
        SettingsTab::Books,
        SettingsTab::Device,
    ] {
        shell.apply_action(Action::SetSettingsTab(tab), display);
    }
    shell.apply_action(Action::OpenStorage, display);
    shell.apply_action(Action::OpenSettings, display);
    shell.apply_action(Action::OpenWifi, display);
    shell.apply_action(Action::OpenPair, display);
    shell.apply_action(Action::OpenLibrary, display);
    shell.apply_action(Action::ToggleLibrarySearch, display);
    shell.apply_action(Action::KeyChar('q'), display);
    shell.apply_action(Action::CloseLibrarySearch, display);
    shell.apply_action(Action::OpenLibrary, display);
}

fn book_cycle(shell: &mut Shell, display: &mut SoakDisplay, topic_id: &str, cycle: usize) -> u64 {
    let mut pages_turned = 0u64;
    let book_count = shell.state.books.len();
    let mut pdf_ordinal = 0usize;
    for idx in 0..book_count {
        shell.apply_action(Action::OpenBook(idx), display);
        if shell.state.screen != Screen::Reader {
            continue;
        }
        let is_pdf = shell.state.active_book().is_some_and(|b| b.is_pdf());
        if is_pdf {
            if shell
                .state
                .active_book()
                .is_some_and(|b| b.is_pdf_page_view())
            {
                wait_pdf_page(shell, display);
            }
            if shell
                .state
                .active_book()
                .is_some_and(|b| b.pdf_view_mode != PdfViewMode::Text)
            {
                shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), display);
            }
            wait_pdf_text(shell, display);
        }

        // Change typography and dark mode on one book each pass.
        if idx == 0 || idx == book_count - 1 {
            let font_stop = (cycle + idx) % ruelle_core::reader::FONT_SIZE_STOPS.len();
            let margin_stop = (cycle + idx) % ruelle_core::reader::MARGIN_STOPS.len();
            let line_stop = (cycle + idx) % ruelle_core::reader::LINE_HEIGHT_STOPS.len();
            shell.apply_action(Action::SetFontSizeStop(font_stop), display);
            shell.apply_action(Action::SetMarginStop(margin_stop), display);
            shell.apply_action(Action::SetLineHeightStop(line_stop), display);
            shell.apply_action(Action::ToggleTypeface, display);
            shell.apply_action(Action::SetNightMode(cycle.is_multiple_of(2)), display);
        }

        // Reader menu, contents, highlights, display sheets, search.
        if idx == 0 {
            shell.apply_action(Action::ToggleReaderOverlay, display);
            shell.apply_action(Action::ToggleToc, display);
            shell.apply_action(Action::ToggleToc, display);
            shell.apply_action(Action::ToggleHighlightsPanel, display);
            shell.apply_action(Action::ToggleHighlightsPanel, display);
            shell.apply_action(Action::ToggleTypography, display);
            shell.apply_action(Action::SetDisplayTab(DisplayTab::Text), display);
            shell.apply_action(Action::SetDisplayTab(DisplayTab::Page), display);
            shell.apply_action(Action::SetDisplayTab(DisplayTab::Light), display);
            shell.apply_action(Action::ToggleTypography, display);
            shell.apply_action(Action::CloseReaderOverlay, display);
        }
        if idx == 1 {
            shell.apply_action(Action::OpenBookSearch, display);
            for ch in "page".chars() {
                shell.apply_action(Action::KeyChar(ch), display);
            }
            shell.apply_action(Action::CloseBookSearch, display);
        }

        // Add a highlight, visit the annotation screens, then delete it.
        if idx == 0 && !is_pdf {
            if let Some((book_id, chapter, para)) = shell.state.active_book().and_then(|b| {
                let page = b.active_page()?;
                let first = page.paragraphs.first()?;
                Some((b.id.clone(), page.chapter_index, first.paragraph_index))
            }) {
                let hl = shell.state.add_highlight(
                    book_id,
                    (chapter, para),
                    "The quiet page keeps the reader's place.".into(),
                    "A quiet note about [[Solitude]].".into(),
                    HighlightColour::Sage,
                    vec![],
                );
                shell.state.active_highlight_index = Some(hl);
                shell.apply_action(Action::OpenHighlight(hl), display);
                shell.apply_action(Action::OpenTopicPicker, display);
                for ch in "Sol".chars() {
                    shell.apply_action(Action::KeyChar(ch), display);
                }
                shell.apply_action(Action::CloseTopicPicker, display);
                shell.apply_action(Action::OpenNoteComposer, display);
                shell.apply_action(Action::KeyChar('x'), display);
                shell.apply_action(Action::CancelNote, display);
                shell.apply_action(Action::CloseAnnotationSheet, display);
                shell.state.active_highlight_index = Some(hl);
                shell.apply_action(Action::DeleteActiveHighlight, display);
            }
        }

        // A rendered page turn, then many state/database page turns so a
        // one-minute run covers thousands of pages on a slow debug build.
        let before = shell.state.active_book().map(|b| b.current_page);
        shell.apply_action(Action::NextPage, display);
        let after = shell.state.active_book().map(|b| b.current_page);
        if before != after {
            pages_turned += 1;
        }
        for _ in 0..80 {
            if shell.state.next_page() {
                pages_turned += 1;
            } else {
                shell.state.jump_to_page(0);
                if shell.state.next_page() {
                    pages_turned += 1;
                } else {
                    break;
                }
            }
        }
        for _ in 0..3 {
            if shell.state.prev_page() {
                pages_turned += 1;
            }
        }
        if idx % 3 == 0 {
            shell.render(display, RefreshMode::Partial);
        }

        if is_pdf {
            pdf_ordinal += 1;
            // Exercise the page renderer and Fit width zoom once per cycle
            // on one PDF; the other PDFs still render their open page above.
            if pdf_ordinal == 1 {
                shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Page), display);
                wait_pdf_page(shell, display);
                shell.apply_action(Action::SetPdfZoom(PdfZoom::FitWidth), display);
                wait_pdf_page(shell, display);
                shell.apply_action(Action::SetPdfZoom(PdfZoom::FitPage), display);
                let before = shell.state.active_book().map(|b| b.current_page);
                shell.apply_action(Action::NextPage, display);
                wait_pdf_page(shell, display);
                let after = shell.state.active_book().map(|b| b.current_page);
                if before != after {
                    pages_turned += 1;
                }
            }
        }
        let _ = shell.take_signals();
    }

    // Restore the default typography/theme so every measurement starts alike.
    shell.apply_action(Action::SetFontSizeStop(3), display);
    shell.apply_action(Action::SetMarginStop(1), display);
    shell.apply_action(Action::SetLineHeightStop(2), display);
    shell.apply_action(Action::SetTypeface(Typeface::Serif), display);
    shell.apply_action(Action::SetNightMode(false), display);
    shell.apply_action(Action::OpenLibrary, display);
    open_all_screens(shell, display, topic_id);

    // Reload the library from SQLite, then leave the same book open as after
    // every other cycle.
    shell.state.reload_from_store().expect("reload from store");
    shell.apply_action(Action::OpenLibrary, display);
    shell.apply_action(Action::OpenBook(0), display);
    shell.apply_action(Action::OpenLibrary, display);
    let _ = shell.take_signals();
    pages_turned
}

fn setup(dir: &Path) -> (AppState, String) {
    let db = dir.join("soak.db");
    let mut state = AppState::open(&db, WIDTH, HEIGHT).unwrap();
    let mut books = Vec::new();
    for i in 0..8 {
        let path = dir.join(format!("epub-{i}.epub"));
        let title = format!("Quiet Book {i}");
        write_epub(&path, &title, &format!("Author {i}"), 4, 14);
        books.push(StoredBook {
            id: format!("epub-{i}"),
            title,
            author: format!("Author {i}"),
            format: "epub".into(),
            file_path: Some(path.to_string_lossy().into_owned()),
            file_sha256: format!("sha-epub-{i}"),
            file_size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(1),
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: format!("2026-12-19T00:{i:02}:00Z"),
            deleted: false,
            work_id: None,
            has_file: true,
        });
    }
    for i in 0..4 {
        let path = dir.join(format!("pdf-{i}.pdf"));
        write_pdf(&path, 3);
        books.push(StoredBook {
            id: format!("pdf-{i}"),
            title: format!("Quiet PDF {i}"),
            author: format!("Author PDF {i}"),
            format: "pdf".into(),
            file_path: Some(path.to_string_lossy().into_owned()),
            file_sha256: format!("sha-pdf-{i}"),
            file_size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(1),
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: format!("2026-12-19T00:{i:02}:30Z"),
            deleted: false,
            work_id: None,
            has_file: true,
        });
    }
    for book in &books {
        state.store.upsert_book(book).unwrap();
    }
    state.reload_from_store().unwrap();
    let topic_id = state.ensure_topic("Solitude", None);
    (state, topic_id)
}

#[test]
#[ignore = "long-running one-minute soak test; run with --ignored"]
fn long_run_does_not_leak_memory_files_or_threads() {
    let seconds: u64 = std::env::var("RUELLE_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
        .max(2);
    let dir = tempfile::tempdir().unwrap();
    let (state, topic_id) = setup(dir.path());
    let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
    let mut display = SoakDisplay::new(DeviceProfile::ClaraBw);

    // Warm up every cache, screen, PDF worker and font size.
    let start = Instant::now();
    let mut pages_turned = 0u64;
    let mut cycles = 0u64;
    for cycle in 0..1 {
        pages_turned += book_cycle(&mut shell, &mut display, &topic_id, cycle);
        cycles += 1;
    }
    // Let any dropped PDF worker or extraction thread finish.
    std::thread::sleep(Duration::from_millis(400));
    let baseline_rss = resident_bytes();
    let baseline_fds = open_fds();
    let baseline_threads = thread_count();

    while start.elapsed() < Duration::from_secs(seconds) {
        pages_turned += book_cycle(&mut shell, &mut display, &topic_id, cycles as usize);
        cycles += 1;
    }
    // Return to the same state as the baseline measurement and settle.
    std::thread::sleep(Duration::from_millis(400));
    let final_rss = resident_bytes();
    let final_fds = open_fds();
    let final_threads = thread_count();
    let growth_mb = final_rss.saturating_sub(baseline_rss) as f64 / (1024.0 * 1024.0);
    println!(
        "soak: {seconds}s, {cycles} cycles, {pages_turned} page turns, \
         RSS {:.1} -> {:.1} MB (+{:.2} MB, limit {:.1} MB), fds {} -> {}, threads {} -> {}",
        baseline_rss as f64 / 1048576.0,
        final_rss as f64 / 1048576.0,
        growth_mb,
        MEMORY_GROWTH_LIMIT_MB,
        baseline_fds,
        final_fds,
        baseline_threads,
        final_threads,
    );
    if seconds >= 30 {
        assert!(
            pages_turned >= 2000,
            "only {pages_turned} page turns in {seconds}s"
        );
    }
    assert!(
        growth_mb <= MEMORY_GROWTH_LIMIT_MB,
        "resident memory grew by {growth_mb:.2} MB (limit {MEMORY_GROWTH_LIMIT_MB:.1} MB)"
    );
    assert!(
        final_fds <= baseline_fds,
        "open files grew from {baseline_fds} to {final_fds}"
    );
    assert!(
        final_threads <= baseline_threads,
        "threads grew from {baseline_threads} to {final_threads}"
    );
}
