//! Resolved highlight places from Nostos anchors across paragraphs and PDFs.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::reader::BookDocument;
use ruelle_core::store::{StoredAnnotation, StoredBook};
use ruelle_core::{AppState, Highlight, HighlightPlace, PdfViewMode, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, InputEvent, Rect, RefreshMode};
use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};
use ruelle_shell::{Action, FontPack, Shell};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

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

fn write_epub(path: &Path, chapters: &[String]) {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    files.push((
        "META-INF/container.xml".into(),
        br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
    ));
    let mut manifest = String::new();
    let mut spine = String::new();
    for i in 0..chapters.len() {
        manifest.push_str(&format!(
            r#"<item id="c{i}" href="ch{i}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="c{i}"/>"#));
    }
    files.push((
        "content.opf".into(),
        format!(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata><title>Places</title><creator>Tester</creator></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
        )
        .into_bytes(),
    ));
    for (i, body) in chapters.iter().enumerate() {
        files.push((
            format!("ch{i}.xhtml"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en"><head><title>Ch {i}</title></head><body>{body}</body></html>"#
            )
            .into_bytes(),
        ));
    }
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect();
    write_stored_zip(path, &refs);
}

fn book_state(db: &Path, book_path: &Path) -> AppState {
    book_state_format(db, book_path, "epub")
}

fn book_state_format(db: &Path, book_path: &Path, format: &str) -> AppState {
    let mut state = AppState::open(db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Places".into(),
            author: "Tester".into(),
            format: format.into(),
            file_path: Some(book_path.to_string_lossy().into_owned()),
            file_sha256: "sha-b1".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-20T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    state
}

fn open_shell(state: AppState) -> (Shell, TestDisplay) {
    let fonts = FontPack::load_default().expect("fonts");
    let mut shell = Shell::new(state, fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);
    (shell, display)
}

#[allow(clippy::too_many_arguments)]
fn store_annotation(
    state: &AppState,
    id: &str,
    selected: Option<&str>,
    content: &str,
    colour: HighlightColour,
    cfi: Option<String>,
    kind: SourceAnchorKind,
    anchor: Option<String>,
    before: Option<&str>,
    after: Option<&str>,
    dirty: bool,
) {
    state
        .store
        .upsert_annotation(&StoredAnnotation {
            note_id: id.into(),
            book_id: "b1".into(),
            kind: NoteKind::Note,
            selected_text: selected.map(str::to_string),
            content: content.into(),
            highlight_colour: colour,
            cfi_range: cfi,
            source_anchor_kind: kind,
            source_anchor_value: anchor,
            context_before: before.map(str::to_string),
            context_after: after.map(str::to_string),
            passage_title: None,
            passage_end: None,
            topic_ids: vec![],
            created_at: "2026-12-20T00:00:00Z".into(),
            updated_at: "2026-12-20T00:00:00Z".into(),
            base_updated_at: None,
            deleted_at: None,
            dirty,
        })
        .unwrap();
}

fn char_index(text: &str, byte: usize) -> usize {
    text[..byte].chars().count()
}

fn find_in_book(doc: &BookDocument, needle: &str) -> (usize, usize, usize, usize) {
    for chapter in &doc.chapters {
        for (pi, para) in chapter.paragraphs.iter().enumerate() {
            if let Some(byte) = para.find(needle) {
                let start = char_index(para, byte);
                return (chapter.index, pi, start, start + needle.chars().count());
            }
        }
    }
    panic!("{needle:?} not in book");
}

fn highlight_by_id<'a>(shell: &'a Shell, id: &str) -> &'a Highlight {
    shell
        .state
        .highlights
        .iter()
        .find(|h| h.id == id)
        .expect("highlight present")
}

fn highlight_index(shell: &Shell, id: &str) -> usize {
    shell
        .state
        .highlights
        .iter()
        .position(|h| h.id == id)
        .expect("highlight index")
}

fn show_page(shell: &mut Shell, display: &mut TestDisplay, page: usize) {
    shell.state.books[0].current_page = page;
    let title = shell.state.books[0]
        .pages
        .get(page)
        .map(|p| p.chapter_title.clone())
        .unwrap_or_default();
    shell.state.books[0].chapter_title = title;
    shell.render(display, RefreshMode::Full);
}

fn mark_words_covered(shell: &Shell, idx: usize) -> Vec<(usize, usize)> {
    let zones: Vec<Rect> = shell
        .hit_areas()
        .into_iter()
        .filter(|(_, a)| *a == Action::OpenHighlight(idx))
        .map(|(r, _)| r)
        .collect();
    let mut out = Vec::new();
    for w in shell.word_boxes() {
        let cx = (w.rect.x + w.rect.width / 2) as i32;
        let cy = (w.rect.y + w.rect.height / 2) as i32;
        if zones.iter().any(|z| {
            cx >= z.x as i32
                && cx < (z.x + z.width) as i32
                && cy >= z.y as i32
                && cy < (z.y + z.height) as i32
        }) {
            out.push((w.paragraph_index, w.start_char));
        }
    }
    out
}

fn diff_pixels(a: &[u8], b: &[u8], width: u32, height: u32, y0: u32, y1: u32) -> usize {
    let mut count = 0;
    for y in y0..y1.min(height) {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            if i + 4 <= a.len() && i + 4 <= b.len() && a[i..i + 4] != b[i..i + 4] {
                count += 1;
            }
        }
    }
    count
}

fn six_paragraph_epub(path: &Path) -> (String, Vec<String>) {
    let filler = "The quiet reader keeps a careful place across every line of this paragraph and continues reading slowly.";
    let body = format!(
        "<h1>Heading opens the kept passage and names the chapter for the reader.</h1>\
<p>Prose paragraph carries the kept passage onward with enough words to fill several lines. {filler}</p>\
<ul><li>List item keeps the passage across a list block with several words. {filler}</li></ul>\
<table><tr><td>Table cell keeps the passage across a table block with words. {filler}</td></tr></table>\
<p>Picture paragraph before <img src=\"icon.svg\" width=\"24\" height=\"24\"/> after picture keeps the passage going. {filler}</p>\
<p>Closing paragraph begins normally and ends with the selected closing words here.</p>"
    );
    write_epub(path, &[body]);
    let doc = BookDocument::open(path).unwrap();
    let paras = doc.chapters[0].paragraphs.clone();
    assert_eq!(paras.len(), 6, "fixture paragraphs: {paras:?}");
    let start_phrase = "kept passage";
    let first_byte = paras[0].find(start_phrase).unwrap();
    let mut selected = String::new();
    selected.push_str(&paras[0][first_byte..]);
    for p in &paras[1..5] {
        selected.push_str("\n\n");
        selected.push_str(p);
    }
    selected.push_str("\n\n");
    let end_phrase = "selected closing words";
    let last_end_byte = paras[5].find(end_phrase).unwrap() + end_phrase.len();
    selected.push_str(&paras[5][..last_end_byte]);
    (selected, paras)
}

fn seed_six_paragraph(state: &AppState, selected: &str, paras: &[String]) {
    let start_phrase = "kept passage";
    let start_byte = paras[0].find(start_phrase).unwrap();
    let end_phrase = "selected closing words";
    let end_byte = paras[5].find(end_phrase).unwrap() + end_phrase.len();
    store_annotation(
        state,
        "multi",
        Some(selected),
        "",
        HighlightColour::Sage,
        Some("epubcfi(/6/2!/4/2,/1:0,/1:99999)".into()),
        SourceAnchorKind::EpubCfi,
        Some("epubcfi(/6/2!/4/2)".into()),
        Some(&paras[0][..start_byte]),
        Some(&paras[5][end_byte..]),
        false,
    );
}

fn seed_annotation_with_id(
    state: &AppState,
    id: &str,
    selected: &str,
    cfi: Option<String>,
    kind: SourceAnchorKind,
    anchor_value: Option<String>,
) {
    store_annotation(
        state,
        id,
        Some(selected),
        "",
        HighlightColour::Sage,
        cfi,
        kind,
        anchor_value,
        None,
        None,
        false,
    );
}

fn text_page_pdf(path: &Path, pages: &[Vec<(f32, f32, String)>]) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for lines in pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for (x, y, text) in lines {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    (*x).into(),
                    (*y).into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(text.as_str())],
            ));
        }
        ops.push(Operation::new("ET", vec![]));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn wait_pdf_text(shell: &mut Shell, display: &mut TestDisplay) {
    let start = Instant::now();
    loop {
        shell.poll_background(display);
        if shell.state.active_book().unwrap().pdf_text_loaded {
            break;
        }
        assert!(start.elapsed().as_secs() < 20, "pdf text timeout");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    shell.render(display, RefreshMode::Full);
}

// ---------------------------------------------------------------------------

#[test]
fn resolving_2000_highlights_in_a_5mb_book_stays_fast() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("large.epub");
    let db = dir.path().join("large.db");
    const CHAPTERS: usize = 50;
    const PARAS_PER_CHAPTER: usize = 200;
    let mut chapters = Vec::with_capacity(CHAPTERS);
    for ci in 0..CHAPTERS {
        let mut body = String::new();
        for pi in 0..PARAS_PER_CHAPTER {
            let unique = ci * PARAS_PER_CHAPTER + pi;
            let mut p = format!(
                "Paragraph {ci:02} {pi:03} carries unique{unique:05} words for the reader. "
            );
            while p.chars().count() < 500 {
                p.push_str("The quiet page turns slowly while a careful reader follows the line and keeps the place. ");
            }
            body.push_str(&format!("<p>{p}</p>"));
        }
        chapters.push(body);
    }
    write_epub(&epub, &chapters);
    let mut state = book_state(&db, &epub);
    let mut seeded = Vec::new();
    for (ci, chapter) in chapters.iter().enumerate().take(CHAPTERS) {
        for pi in (0..PARAS_PER_CHAPTER).step_by(5) {
            let unique = ci * PARAS_PER_CHAPTER + pi;
            let needle = format!("unique{unique:05}");
            let p = chapter;
            let start_tag = format!("<p>Paragraph {ci:02} {pi:03} carries ");
            let pos = p.find(&start_tag).unwrap();
            let text_start = pos + "<p>".len();
            let text_end = p[text_start..].find("</p>").unwrap() + text_start;
            let para = &p[text_start..text_end];
            let start = para.find(&needle).unwrap();
            let start_char = para[..start].chars().count();
            let end_char = start_char + needle.chars().count();
            let cfi = format!(
                "epubcfi(/6/{}!/4/{},/1:{},/1:{})",
                (ci + 1) * 2,
                (pi + 1) * 2,
                start_char,
                end_char
            );
            let anchor_value = format!("epubcfi(/6/{}!/4/{})", (ci + 1) * 2, (pi + 1) * 2);
            let id = format!("h-{ci}-{pi}");
            seed_annotation_with_id(
                &state,
                &id,
                &needle,
                Some(cfi),
                SourceAnchorKind::EpubCfi,
                Some(anchor_value),
            );
            seeded.push((ci, pi));
        }
    }
    assert_eq!(seeded.len(), 2000);
    state.reload_from_store().unwrap();
    let t = Instant::now();
    let mut state = state;
    state.open_book(0);
    let elapsed = t.elapsed();
    println!("resolved 2000 highlights in 5MB book: {elapsed:?}");
    assert_eq!(state.screen, Screen::Reader);
    let resolved = state
        .highlights
        .iter()
        .filter(|h| matches!(h.place, HighlightPlace::Text { .. }))
        .count();
    assert_eq!(resolved, 2000);
    // Baseline before the place resolver rewrite was ~778 ms on this machine.
    assert!(elapsed.as_secs_f64() < 3.0, "too slow: {elapsed:?}");
}

#[test]
fn multi_paragraph_highlight_resolves_marks_across_pages_and_survives_edits() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("multi.epub");
    let db = dir.path().join("multi.db");
    let (selected, paras) = six_paragraph_epub(&epub);
    let state = book_state(&db, &epub);
    seed_six_paragraph(&state, &selected, &paras);
    let before = state.store.get_annotation("multi").unwrap().unwrap();
    let mut state = state;
    state.reload_from_store().unwrap();
    let (mut shell, mut display) = open_shell(state);

    let hl = highlight_by_id(&shell, "multi").clone();
    let expected_start = char_index(&paras[0], paras[0].find("kept passage").unwrap());
    let expected_end = char_index(&paras[5], paras[5].find("selected closing words").unwrap())
        + "selected closing words".chars().count();
    assert_eq!(
        hl.place,
        HighlightPlace::Text {
            chapter_index: 0,
            start_paragraph: 0,
            start_char: expected_start,
            end_paragraph: 5,
            end_char: expected_end,
        }
    );
    assert_eq!(hl.paragraph_index, 0);
    assert_eq!(hl.end_paragraph_index, 5);
    assert_eq!(hl.start_char, Some(expected_start));
    assert_eq!(hl.end_char, Some(expected_end));
    assert_eq!(
        shell.state.store.get_annotation("multi").unwrap().unwrap(),
        before,
        "resolving a stored highlight must not write or dirty its row"
    );
    assert!(shell
        .state
        .store
        .dirty_annotations_versions()
        .unwrap()
        .is_empty());

    let idx = highlight_index(&shell, "multi");
    let pages = shell.state.active_book().unwrap().total_pages;
    let mut marked_pages = Vec::new();
    let mut covered_paragraphs = std::collections::BTreeSet::new();
    for page in 0..pages {
        show_page(&mut shell, &mut display, page);
        let words = mark_words_covered(&shell, idx);
        if !words.is_empty() {
            marked_pages.push(page);
            for (p, _) in words {
                covered_paragraphs.insert(p);
            }
        }
    }
    assert!(
        marked_pages.len() >= 2,
        "multi-paragraph mark must span a page break: pages {marked_pages:?}, total {pages}"
    );
    assert_eq!(
        covered_paragraphs,
        (0..=5).collect(),
        "every covered paragraph needs a mark"
    );
    // The prefix of the first paragraph and suffix of the last stay unmarked.
    let first_page = *marked_pages.first().unwrap();
    show_page(&mut shell, &mut display, first_page);
    let first_marked = mark_words_covered(&shell, idx);
    assert!(first_marked
        .iter()
        .any(|&(p, s)| p == 0 && s >= expected_start));
    assert!(!first_marked
        .iter()
        .any(|&(p, s)| p == 0 && s < expected_start));
    show_page(&mut shell, &mut display, *marked_pages.last().unwrap());
    let last_marked = mark_words_covered(&shell, idx);
    assert!(last_marked.iter().any(|&(p, s)| p == 5 && s < expected_end));
    assert!(!last_marked
        .iter()
        .any(|&(p, s)| p == 5 && s >= expected_end));

    // Tapping any marked line opens the highlight.
    for page in [
        *marked_pages.first().unwrap(),
        *marked_pages.last().unwrap(),
    ] {
        show_page(&mut shell, &mut display, page);
        let zone = shell
            .hit_areas()
            .into_iter()
            .find(|(_, a)| *a == Action::OpenHighlight(idx))
            .expect("mark hit zone")
            .0;
        let x = (zone.x + zone.width / 2) as i32;
        let y = (zone.y + zone.height / 2) as i32;
        shell.handle_input_at(InputEvent::TouchUp { x, y }, 50, &mut display);
        assert_eq!(shell.state.active_highlight_index, Some(idx));
        assert!(shell.state.annotation_sheet_open);
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    }

    // Change pen and keep the multi-paragraph place.
    show_page(&mut shell, &mut display, first_page);
    shell.state.active_highlight_index = Some(idx);
    shell.apply_action(Action::SelectPen(HighlightColour::Rose), &mut display);
    assert_eq!(
        highlight_by_id(&shell, "multi").colour,
        HighlightColour::Rose
    );
    assert!(matches!(
        highlight_by_id(&shell, "multi").place,
        HighlightPlace::Text {
            end_paragraph: 5,
            ..
        }
    ));

    // Edit the note.
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    for ch in "kept note".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    shell.apply_action(Action::CommitNote, &mut display);
    assert_eq!(highlight_by_id(&shell, "multi").note, "kept note");

    // Select words may reduce the range to the chosen paragraph only.
    let select_page = shell
        .state
        .active_book()
        .unwrap()
        .pages
        .iter()
        .position(|p| {
            p.paragraphs
                .iter()
                .any(|pp| pp.paragraph_index == 5 && pp.text.contains("selected"))
        })
        .unwrap();
    show_page(&mut shell, &mut display, select_page);
    shell.state.active_highlight_index = Some(idx);
    shell.apply_action(Action::StartWordSelection, &mut display);
    let find_word = |shell: &Shell, needle: &str| -> ruelle_shell::WordBox {
        shell
            .word_boxes()
            .iter()
            .copied()
            .find(|w| {
                let t = &shell.state.books[0].document.chapters[0].paragraphs[w.paragraph_index];
                t.chars()
                    .skip(w.start_char)
                    .take(w.end_char - w.start_char)
                    .collect::<String>()
                    == needle
            })
            .unwrap_or_else(|| panic!("word {needle} not on page"))
    };
    let a = find_word(&shell, "selected");
    let b = find_word(&shell, "words");
    let (ax, ay) = (
        (a.rect.x + a.rect.width / 2) as i32,
        (a.rect.y + a.rect.height / 2) as i32,
    );
    let (bx, by) = (
        (b.rect.x + b.rect.width / 2) as i32,
        (b.rect.y + b.rect.height / 2) as i32,
    );
    shell.handle_input_at(InputEvent::TouchUp { x: ax, y: ay }, 100, &mut display);
    shell.apply_action(Action::CancelWordSelection, &mut display);
    assert!(matches!(
        highlight_by_id(&shell, "multi").place,
        HighlightPlace::Text {
            start_paragraph: 0,
            end_paragraph: 5,
            ..
        }
    ));
    shell.apply_action(Action::StartWordSelection, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: ax, y: ay }, 200, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: bx, y: by }, 300, &mut display);
    let edited = highlight_by_id(&shell, "multi").clone();
    assert_eq!(edited.selected_text, "selected closing words");
    assert_eq!(edited.paragraph_index, 5);
    assert_eq!(edited.end_paragraph_index, 5);
    assert!(matches!(
        edited.place,
        HighlightPlace::Text {
            start_paragraph: 5,
            end_paragraph: 5,
            ..
        }
    ));

    // Delete still removes it from memory and store.
    shell.apply_action(Action::DeleteActiveHighlight, &mut display);
    assert!(shell.state.highlights.iter().all(|h| h.id != "multi"));
    assert!(shell
        .state
        .store
        .get_annotation("multi")
        .unwrap()
        .unwrap()
        .deleted_at
        .is_some());
}

#[test]
fn selection_matching_tolerates_pdf_and_web_text_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("folding.epub");
    let db = dir.path().join("folding.db");
    write_epub(
        &epub,
        &[r#"<p>Title page words stay untouched.</p>
<p>“Worries” begin with a “quoted” phrase, and the reader keeps reading the first part of the passage until</p>
<p>the second paragraph carries a very long thought across a line break, with commas, and ends cleanly.</p>"#.to_string()],
    );
    let state = book_state(&db, &epub);
    let selected = "\"...\u{201C}Wor-\nries\u{201D} begin with a \u{201C}quoted\u{201D}\u{00A0}phrase , and the reader keeps reading the first part of the passage until\n\n\nthe second paragraph carries a very long thought across a line break , with commas , and ends cleanly.\"";
    store_annotation(
        &state,
        "folded",
        Some(selected),
        "",
        HighlightColour::Amber,
        None,
        SourceAnchorKind::Unknown,
        None,
        None,
        None,
        false,
    );
    let mut state = state;
    state.reload_from_store().unwrap();
    let (shell, _display) = open_shell(state);
    let hl = highlight_by_id(&shell, "folded").clone();
    assert_eq!(
        hl.place,
        HighlightPlace::Text {
            chapter_index: 0,
            start_paragraph: 1,
            start_char: 0,
            end_paragraph: 2,
            end_char: "the second paragraph carries a very long thought across a line break, with commas, and ends cleanly."
                .chars()
                .count(),
        },
        "folded selection did not cover both paragraphs: {hl:?}"
    );
}

#[test]
fn cfi_range_forms_and_koreader_xpointers_resolve_by_chapter_and_text() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("cfi.epub");
    let db = dir.path().join("cfi.db");
    let mut chapters = Vec::new();
    for ci in 0..16 {
        let mut body = String::new();
        for pi in 0..35 {
            body.push_str(&format!(
                "<p>Chapter {ci} paragraph {pi} carries c{ci}p{pi} and enough words to anchor exactly.</p>"
            ));
        }
        chapters.push(body);
    }
    write_epub(&epub, &chapters);
    let state = book_state(&db, &epub);
    let doc = BookDocument::open(&epub).unwrap();
    let mk_expected = |ci: usize, pi: usize, needle: &str| {
        let para = &doc.chapters[ci].paragraphs[pi];
        let byte = para.find(needle).unwrap();
        let start = char_index(para, byte);
        (ci, pi, start, start + needle.chars().count())
    };

    // 1. Multi-node offsets on a nested wrapper path.
    let needle_a = "Chapter 8 paragraph 4 carries c8p4";
    let exp_a = mk_expected(8, 4, needle_a);
    seed_annotation_with_id(
        &state,
        "cfi-a",
        needle_a,
        Some("epubcfi(/6/18!/4/2/10,/9:384,/11:401)".into()),
        SourceAnchorKind::EpubCfi,
        None,
    );
    // 2. Range CFI with another paragraph element hint.
    let needle_b = "Chapter 14 paragraph 2 carries c14p2";
    let exp_b = mk_expected(14, 2, needle_b);
    seed_annotation_with_id(
        &state,
        "cfi-b",
        needle_b,
        Some("epubcfi(/6/30!/4/2/20,/1:393,/3:4)".into()),
        SourceAnchorKind::EpubCfi,
        None,
    );
    // 3. Range CFI with id assertion at the end; spans two paragraphs.
    let needle_c = "Chapter 10 paragraph 5 carries c10p5 and enough words to anchor exactly.\n\nChapter 10 paragraph 6 carries c10p6";
    let para10_5 = &doc.chapters[10].paragraphs[5];
    let para10_6 = &doc.chapters[10].paragraphs[6];
    let sel_c = format!("{}\n\n{}", para10_5, "Chapter 10 paragraph 6 carries c10p6");
    let end_c = "Chapter 10 paragraph 6 carries c10p6".chars().count();
    let _ = (needle_c, para10_6);
    seed_annotation_with_id(
        &state,
        "cfi-c",
        &sel_c,
        Some("epubcfi(/6/22!/4/2/6,/5:144,/6[page50]/1:27)".into()),
        SourceAnchorKind::EpubCfi,
        None,
    );
    // 4. Deep path with an id assertion and a single offset.
    let needle_d = "Chapter 6 paragraph 20 carries c6p20";
    let exp_d = mk_expected(6, 20, needle_d);
    seed_annotation_with_id(
        &state,
        "cfi-d",
        needle_d,
        Some("epubcfi(/6/14!/4/2/42/2[p359c]/1:0)".into()),
        SourceAnchorKind::EpubCfi,
        None,
    );
    // 5. KOReader xpointer spanning paragraphs p[31] and p[32] (1-based).
    let start_e_phrase = "Chapter 11 paragraph 30 carries c11p30";
    let end_e_phrase = "Chapter 11 paragraph 31 carries c11p31";
    let p30 = &doc.chapters[11].paragraphs[30];
    let p31 = &doc.chapters[11].paragraphs[31];
    let start_e_byte = p30.find(start_e_phrase).unwrap();
    let end_e_byte = p31.find(end_e_phrase).unwrap() + end_e_phrase.len();
    let sel_e = format!("{}\n\n{}", &p30[start_e_byte..], &p31[..end_e_byte]);
    let exp_e_start = char_index(p30, start_e_byte);
    let exp_e_end = char_index(p31, end_e_byte);
    seed_annotation_with_id(
        &state,
        "xpointer",
        &sel_e,
        None,
        SourceAnchorKind::Unknown,
        Some("/body/DocFragment[12]/body/section/p[31]/text()[3].3|/body/DocFragment[12]/body/section/p[32]/text()[3].1".into()),
    );

    let mut state = state;
    state.reload_from_store().unwrap();
    let (shell, _display) = open_shell(state);
    let place = |id: &str| highlight_by_id(&shell, id).place;
    assert_eq!(
        place("cfi-a"),
        HighlightPlace::Text {
            chapter_index: exp_a.0,
            start_paragraph: exp_a.1,
            start_char: exp_a.2,
            end_paragraph: exp_a.1,
            end_char: exp_a.3,
        }
    );
    assert_eq!(
        place("cfi-b"),
        HighlightPlace::Text {
            chapter_index: exp_b.0,
            start_paragraph: exp_b.1,
            start_char: exp_b.2,
            end_paragraph: exp_b.1,
            end_char: exp_b.3,
        }
    );
    assert_eq!(
        place("cfi-c"),
        HighlightPlace::Text {
            chapter_index: 10,
            start_paragraph: 5,
            start_char: 0,
            end_paragraph: 6,
            end_char: end_c,
        }
    );
    assert_eq!(
        place("cfi-d"),
        HighlightPlace::Text {
            chapter_index: exp_d.0,
            start_paragraph: exp_d.1,
            start_char: exp_d.2,
            end_paragraph: exp_d.1,
            end_char: exp_d.3,
        }
    );
    assert_eq!(
        place("xpointer"),
        HighlightPlace::Text {
            chapter_index: 11,
            start_paragraph: 30,
            start_char: exp_e_start,
            end_paragraph: 31,
            end_char: exp_e_end,
        }
    );
}

#[test]
fn pdf_page_anchors_and_page_notes_use_pdf_page_map_in_both_views() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("pages.pdf");
    let db = dir.path().join("pages.db");
    let fill = "This is long ordinary filler text that fills each PDF page with enough words for paragraph detection.";
    let mut pages = Vec::new();
    for p in 1..=5 {
        let mut lines = Vec::new();
        for i in 0..10 {
            lines.push((50.0, 800.0 - i as f32 * 28.0, fill.to_string()));
        }
        if p == 2 {
            lines.push((
                50.0,
                500.0,
                "Page two anchor phrase alpha two beta two.".into(),
            ));
        }
        if p == 3 {
            lines.push((
                50.0,
                500.0,
                "Page three target phrase gamma three delta three.".into(),
            ));
            lines.push((
                50.0,
                472.0,
                "Page three second target epsilon three zeta three.".into(),
            ));
        }
        if p == 4 {
            lines.push((
                50.0,
                500.0,
                "Page four plain anchor phrase theta four iota four.".into(),
            ));
        }
        if p == 5 {
            lines.push((
                50.0,
                500.0,
                "Page five kept phrase kappa five lambda five.".into(),
            ));
        }
        pages.push(lines);
    }
    text_page_pdf(&pdf, &pages);
    let doc = BookDocument::open(&pdf).unwrap();
    let p2_text = "Page two anchor phrase alpha two beta two.";
    let p3_text = "Page three target phrase gamma three delta three.";
    let p3_text2 = "Page three second target epsilon three zeta three.";
    let p4_text = "Page four plain anchor phrase theta four iota four.";
    let p5_text = "Page five kept phrase kappa five lambda five.";
    let find = |needle: &str| find_in_book(&doc, needle);
    let exp2 = find(p2_text);
    let exp3 = find(p3_text);
    let exp3b = find(p3_text2);
    let exp4 = find(p4_text);
    let exp5 = find(p5_text);
    assert_eq!(doc.pdf_page_for_char(exp3.0, exp3.1, exp3.2), Some(3));
    assert_eq!(doc.pdf_page_for_char(exp4.0, exp4.1, exp4.2), Some(4));
    assert_eq!(doc.pdf_page_for_char(exp5.0, exp5.1, exp5.2), Some(5));

    let state = book_state_format(&db, &pdf, "pdf");
    // JSON rects anchor on page 3; only the first sentence.
    seed_annotation_with_id(
        &state,
        "json-rects",
        p3_text,
        None,
        SourceAnchorKind::PdfPage,
        Some(
            r#"{"pageNumber":3,"rects":[{"left":0.1,"top":0.29,"width":0.79,"height":0.02}]}"#
                .into(),
        ),
    );
    // JSON yPercent anchor on page 2.
    seed_annotation_with_id(
        &state,
        "json-ypct",
        p2_text,
        None,
        SourceAnchorKind::PdfPage,
        Some(r##"{"pageNumber":2,"yPercent":0,"rects":[]}"##.into()),
    );
    // Plain page number source anchor on page 4.
    seed_annotation_with_id(
        &state,
        "plain-page",
        p4_text,
        None,
        SourceAnchorKind::PdfPage,
        Some("4".into()),
    );
    // Page note with no selected text on page 2.
    store_annotation(
        &state,
        "page-note",
        None,
        "page bookmark note",
        HighlightColour::Blue,
        None,
        SourceAnchorKind::PdfPage,
        Some(r#"{"pageNumber":2,"yPercent":0,"rects":[]}"#.into()),
        None,
        None,
        false,
    );
    // Unmatched text still keeps the PDF page as navigation place.
    seed_annotation_with_id(
        &state,
        "unmatched-pdf",
        "a quote that is not in this pdf at all",
        None,
        SourceAnchorKind::PdfPage,
        Some(r#"{"pageNumber":5,"rects":[]}"#.into()),
    );
    // Multi-paragraph selection on page 3.
    let sel3 = format!("{p3_text}\n\n{p3_text2}");
    seed_annotation_with_id(
        &state,
        "page3-multi",
        &sel3,
        None,
        SourceAnchorKind::PdfPage,
        Some(r#"{"pageNumber":3,"rects":[]}"#.into()),
    );

    let mut state = state;
    state.reload_from_store().unwrap();
    let (mut shell, mut display) = open_shell(state);
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    wait_pdf_text(&mut shell, &mut display);

    let place = |shell: &Shell, id: &str| highlight_by_id(shell, id).place;
    assert_eq!(
        place(&shell, "json-rects"),
        HighlightPlace::Text {
            chapter_index: exp3.0,
            start_paragraph: exp3.1,
            start_char: exp3.2,
            end_paragraph: exp3.1,
            end_char: exp3.3,
        }
    );
    assert_eq!(
        place(&shell, "json-ypct"),
        HighlightPlace::Text {
            chapter_index: exp2.0,
            start_paragraph: exp2.1,
            start_char: exp2.2,
            end_paragraph: exp2.1,
            end_char: exp2.3,
        }
    );
    assert_eq!(
        place(&shell, "plain-page"),
        HighlightPlace::Text {
            chapter_index: exp4.0,
            start_paragraph: exp4.1,
            start_char: exp4.2,
            end_paragraph: exp4.1,
            end_char: exp4.3,
        }
    );
    assert_eq!(
        place(&shell, "page3-multi"),
        HighlightPlace::Text {
            chapter_index: exp3.0,
            start_paragraph: exp3.1,
            start_char: exp3.2,
            end_paragraph: exp3b.1,
            end_char: "Page three second target epsilon three zeta three."
                .chars()
                .count(),
        }
    );
    assert_eq!(
        place(&shell, "page-note"),
        HighlightPlace::PdfPage { page: 2 }
    );
    assert_eq!(
        place(&shell, "unmatched-pdf"),
        HighlightPlace::PdfPage { page: 5 }
    );
    let note_idx = highlight_index(&shell, "page-note");
    assert!(highlight_by_id(&shell, "page-note")
        .mark_span_in(0, 0)
        .is_none());
    assert!(highlight_by_id(&shell, "unmatched-pdf")
        .mark_span_in(0, 0)
        .is_none());

    // Plain (PDF text) path marks both paragraphs of page3-multi.
    let multi_idx = highlight_index(&shell, "page3-multi");
    let pages = shell.state.active_book().unwrap().total_pages;
    let mut marked = false;
    for page in 0..pages {
        show_page(&mut shell, &mut display, page);
        let words = mark_words_covered(&shell, multi_idx);
        if words.iter().any(|&(p, _)| p == exp3.1) && words.iter().any(|&(p, _)| p == exp3b.1) {
            marked = true;
            break;
        }
    }
    assert!(marked, "PDF plain path must mark both covered paragraphs");
    // No mark for the page note or unmatched text.
    for page in 0..pages {
        show_page(&mut shell, &mut display, page);
        assert!(mark_words_covered(&shell, note_idx).is_empty());
        assert!(shell
            .hit_areas()
            .iter()
            .all(|(_, a)| *a != Action::OpenHighlight(note_idx)));
    }

    // PDF page view: opening the page-only note goes to its page, not page 1.
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Page), &mut display);
    shell.state.books[0].current_page = 0;
    let note_idx = highlight_index(&shell, "page-note");
    shell.apply_action(Action::OpenHighlight(note_idx), &mut display);
    assert!(shell.state.annotation_sheet_open);
    let book = shell.state.active_book().unwrap();
    assert_eq!(book.pdf_view_mode, PdfViewMode::Page);
    assert_eq!(book.current_page, 1, "page note lands on PDF page 2");
    // Notes and panel still list an unresolved page note.
    assert!(shell.state.filtered_notes().contains(&note_idx));
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    // Opening the page 5 unmatched highlight from Page view lands on its PDF page.
    let unmatched_idx = highlight_index(&shell, "unmatched-pdf");
    shell.apply_action(Action::OpenHighlight(unmatched_idx), &mut display);
    assert_eq!(
        highlight_by_id(&shell, "unmatched-pdf").place,
        HighlightPlace::PdfPage { page: 5 }
    );
    let book = shell.state.active_book().unwrap();
    assert_eq!(
        book.current_page,
        book.text_page_for_pdf_page(4),
        "unmatched PDF quote lands on the text page covering PDF page 5"
    );
    let page = &book.pages[book.current_page];
    assert!(page.paragraphs.iter().any(|pp| {
        let end = pp.start_char + pp.text.chars().count();
        book.document
            .pdf_pages_for_range(page.chapter_index, pp.paragraph_index, pp.start_char, end)
            .contains(&5)
    }));
}

#[test]
fn unresolved_highlights_draw_nothing_keep_listing_and_move_only_to_known_place() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("unresolved.epub");
    let db = dir.path().join("unresolved.db");
    let mut ch0 = String::from("<h1>Title page must stay clean and unmarked.</h1>");
    for i in 0..12 {
        ch0.push_str(&format!(
            "<p>Chapter one paragraph {i} fills the page with ordinary words and more sentences so the chapter has more than one page.</p>"
        ));
    }
    let mut ch1 = String::from("<h1>Second chapter opens here.</h1>");
    for i in 0..12 {
        ch1.push_str(&format!(
            "<p>Chapter two paragraph {i} carries known chapter words for the fallback place.</p>"
        ));
    }
    write_epub(&epub, &[ch0, ch1]);
    let state = book_state(&db, &epub);
    seed_annotation_with_id(
        &state,
        "nowhere",
        "this quote exists nowhere in the book at all",
        None,
        SourceAnchorKind::Unknown,
        None,
    );
    seed_annotation_with_id(
        &state,
        "chapter-only",
        "another missing quote with a reliable chapter step",
        Some("epubcfi(/6/4!/4/2)".into()),
        SourceAnchorKind::EpubCfi,
        None,
    );
    let mut state = state;
    state.reload_from_store().unwrap();
    let (mut shell, mut display) = open_shell(state);
    assert_eq!(
        highlight_by_id(&shell, "nowhere").place,
        HighlightPlace::NotFound
    );
    assert_eq!(
        highlight_by_id(&shell, "chapter-only").place,
        HighlightPlace::Chapter {
            chapter_index: 1,
            paragraph: Some(0)
        }
    );
    let nowhere_idx = highlight_index(&shell, "nowhere");
    let chapter_idx = highlight_index(&shell, "chapter-only");
    let pages = shell.state.active_book().unwrap().total_pages;
    assert!(pages > 2, "fixture needs multiple pages: {pages}");
    // Render a middle page with unresolved highlights, then without them.
    let mid = 1;
    show_page(&mut shell, &mut display, mid);
    let with_highlights = display.pixels.clone();
    assert!(shell.hit_areas().iter().all(
        |(_, a)| !matches!(a, Action::OpenHighlight(i) if *i == nowhere_idx || *i == chapter_idx)
    ));
    let saved = shell.state.highlights.clone();
    shell.state.highlights.clear();
    shell.render(&mut display, RefreshMode::Full);
    assert_eq!(
        display.pixels, with_highlights,
        "unresolved highlights must not draw any pixels"
    );
    shell.state.highlights = saved;
    show_page(&mut shell, &mut display, mid);
    // Opening the no-place highlight does not move the reader.
    shell.apply_action(Action::OpenHighlight(nowhere_idx), &mut display);
    assert!(shell.state.annotation_sheet_open);
    assert_eq!(shell.state.active_book().unwrap().current_page, mid);
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    // Still listed in Notes and the reader Highlights panel.
    assert!(shell.state.filtered_notes().contains(&nowhere_idx));
    assert!(shell.state.filtered_notes().contains(&chapter_idx));
    shell.apply_action(Action::OpenNotes, &mut display);
    let note_hits = shell.hit_areas();
    assert!(note_hits
        .iter()
        .any(|(_, a)| *a == Action::OpenHighlight(nowhere_idx)));
    assert!(note_hits
        .iter()
        .any(|(_, a)| *a == Action::OpenHighlight(chapter_idx)));
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    shell.apply_action(Action::ToggleHighlightsPanel, &mut display);
    assert!(shell
        .hit_areas()
        .iter()
        .any(|(_, a)| *a == Action::OpenHighlight(nowhere_idx)));
    shell.apply_action(Action::CloseReaderOverlay, &mut display);
    // Opening the chapter-hint highlight goes to the first page of chapter 2.
    shell.apply_action(Action::OpenHighlight(chapter_idx), &mut display);
    let expected_page = shell
        .state
        .active_book()
        .unwrap()
        .pages
        .iter()
        .position(|p| p.chapter_index == 1)
        .unwrap();
    assert_eq!(
        shell.state.active_book().unwrap().current_page,
        expected_page
    );
    assert_ne!(expected_page, 0);
}

#[test]
fn repeated_passages_prefer_chapter_paragraph_and_context_hints() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("repeat.epub");
    let db = dir.path().join("repeat.db");
    let repeated = "the repeated passage lives here and keeps its exact place";
    let chapters = vec![
        format!(
            "<p>opening words one {repeated} closing words one {repeated} closing words one</p><p>before two {repeated} after two</p>"
        ),
        format!("<p>{repeated} appears again in chapter two.</p>"),
        format!("<p>{repeated} appears again in chapter three.</p>"),
    ];
    write_epub(&epub, &chapters);
    let state = book_state(&db, &epub);
    // CFI spine hint selects chapter 3 (spine index 2 -> /6/6).
    seed_annotation_with_id(
        &state,
        "chapter-hint",
        &format!("{repeated} appears again in chapter three."),
        Some("epubcfi(/6/6!/4/2,/1:0,/1:5)".into()),
        SourceAnchorKind::EpubCfi,
        None,
    );
    // No locator: context picks the second paragraph in chapter 1.
    store_annotation(
        &state,
        "context-para",
        Some(repeated),
        "",
        HighlightColour::Sage,
        None,
        SourceAnchorKind::Unknown,
        None,
        Some("before two "),
        Some(" after two"),
        false,
    );
    // Same phrase twice in one paragraph: context picks the second one.
    let before_second = format!("opening words one {repeated} closing words one ");
    store_annotation(
        &state,
        "context-occurrence",
        Some(repeated),
        "",
        HighlightColour::Sage,
        None,
        SourceAnchorKind::Unknown,
        None,
        Some(&before_second),
        None,
        false,
    );
    let mut state = state;
    state.reload_from_store().unwrap();
    let (shell, _display) = open_shell(state);
    assert!(matches!(
        highlight_by_id(&shell, "chapter-hint").place,
        HighlightPlace::Text {
            chapter_index: 2,
            ..
        }
    ));
    let context_len = "before two ".chars().count();
    assert_eq!(
        highlight_by_id(&shell, "context-para").place,
        HighlightPlace::Text {
            chapter_index: 0,
            start_paragraph: 1,
            start_char: context_len,
            end_paragraph: 1,
            end_char: context_len + repeated.chars().count(),
        }
    );
    let expected_start = before_second.chars().count();
    assert_eq!(
        highlight_by_id(&shell, "context-occurrence").place,
        HighlightPlace::Text {
            chapter_index: 0,
            start_paragraph: 0,
            start_char: expected_start,
            end_paragraph: 0,
            end_char: expected_start + repeated.chars().count(),
        },
        "picked wrong repeated occurrence"
    );
}

#[test]
fn multi_paragraph_marks_draw_all_pens_in_rich_plain_dark_colour_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("pens.epub");
    let db = dir.path().join("pens.db");
    let body = "<p>Opening paragraph has a marked first part with enough words.</p>\
<p>Middle paragraph is fully inside the kept passage with more words.</p>\
<p>Closing paragraph ends with a marked last part.</p>";
    write_epub(&epub, &[body.to_string()]);
    let doc = BookDocument::open(&epub).unwrap();
    let paras = doc.chapters[0].paragraphs.clone();
    assert_eq!(paras.len(), 3);
    let start_phrase = "marked first part";
    let end_phrase = "marked last part";
    let start_byte = paras[0].find(start_phrase).unwrap();
    let end_byte = paras[2].find(end_phrase).unwrap() + end_phrase.len();
    let start = char_index(&paras[0], start_byte);
    let end = char_index(&paras[2], end_byte);
    let selected = format!(
        "{}\n\n{}\n\n{}",
        &paras[0][start_byte..],
        paras[1],
        &paras[2][..end_byte]
    );
    let state = book_state(&db, &epub);
    store_annotation(
        &state,
        "pens",
        Some(&selected),
        "",
        HighlightColour::Sage,
        None,
        SourceAnchorKind::Unknown,
        None,
        None,
        None,
        false,
    );
    let mut state = state;
    state.reload_from_store().unwrap();
    let (mut shell, mut display) = open_shell(state);
    shell.state.active_highlight_index = Some(0);
    let expected_place = HighlightPlace::Text {
        chapter_index: 0,
        start_paragraph: 0,
        start_char: start,
        end_paragraph: 2,
        end_char: end,
    };
    assert_eq!(highlight_by_id(&shell, "pens").place, expected_place);

    let compute_bands = |shell: &Shell| -> Vec<(u32, u32)> {
        (0..=2)
            .map(|p| {
                let ys: Vec<(u32, u32)> = shell
                    .word_boxes()
                    .iter()
                    .filter(|w| w.paragraph_index == p)
                    .map(|w| (w.rect.y, w.rect.y + w.rect.height))
                    .collect();
                assert!(!ys.is_empty(), "paragraph {p} on page");
                (
                    ys.iter().map(|x| x.0).min().unwrap(),
                    ys.iter().map(|x| x.1).max().unwrap(),
                )
            })
            .collect()
    };
    let page = 0usize;
    show_page(&mut shell, &mut display, page);
    let bands = compute_bands(&shell);

    let saved_hl = highlight_by_id(&shell, "pens").clone();
    shell.state.highlights.clear();
    shell.render(&mut display, RefreshMode::Full);
    let baseline = display.pixels.clone();
    shell.state.highlights.push(saved_hl.clone());
    for pen in HighlightColour::ALL {
        shell.state.highlights[0].colour = pen;
        shell.render(&mut display, RefreshMode::Full);
        for (p, &(y0, y1)) in bands.iter().enumerate() {
            let changed = diff_pixels(
                &display.pixels,
                &baseline,
                display.spec.width,
                display.spec.height,
                y0,
                y1,
            );
            assert!(
                changed > 60,
                "pen {pen:?} did not mark paragraph {p}: {changed} pixels"
            );
        }
        // In dark mode the pen still changes pixels in every paragraph.
        shell.state.typography.night_mode = true;
        shell.state.highlights.clear();
        shell.render(&mut display, RefreshMode::Full);
        let dark_baseline = display.pixels.clone();
        shell.state.highlights.push(saved_hl.clone());
        shell.state.highlights[0].colour = pen;
        shell.render(&mut display, RefreshMode::Full);
        for (p, &(y0, y1)) in bands.iter().enumerate() {
            let changed = diff_pixels(
                &display.pixels,
                &dark_baseline,
                display.spec.width,
                display.spec.height,
                y0,
                y1,
            );
            assert!(
                changed > 60,
                "dark pen {pen:?} did not mark paragraph {p}: {changed} pixels"
            );
        }
        shell.state.typography.night_mode = false;
    }

    // Plain reader path (no rich layout) marks every covered paragraph too.
    Arc::make_mut(&mut shell.state.books[0].document).rich = None;
    shell.state.repaginate_all();
    shell.state.highlights[0].colour = HighlightColour::Blue;
    let plain_page = shell
        .state
        .active_book()
        .unwrap()
        .pages
        .iter()
        .position(|p| p.paragraphs.iter().any(|pp| pp.paragraph_index == 0))
        .unwrap();
    show_page(&mut shell, &mut display, plain_page);
    let plain_bands = compute_bands(&shell);
    shell.state.highlights.clear();
    shell.render(&mut display, RefreshMode::Full);
    let plain_baseline = display.pixels.clone();
    shell.state.highlights.push(saved_hl.clone());
    shell.state.highlights[0].colour = HighlightColour::Blue;
    shell.render(&mut display, RefreshMode::Full);
    for &(y0, y1) in &plain_bands {
        let changed = diff_pixels(
            &display.pixels,
            &plain_baseline,
            display.spec.width,
            display.spec.height,
            y0,
            y1,
        );
        assert!(changed > 60, "plain path missed a paragraph: {changed}");
    }

    // Colour panel keeps every pen visible on colour panels.
    let (mut colour_shell, mut colour_display) = {
        let state = book_state(&dir.path().join("pens-colour.db"), &epub);
        store_annotation(
            &state,
            "pens",
            Some(&selected),
            "",
            HighlightColour::Amber,
            None,
            SourceAnchorKind::Unknown,
            None,
            None,
            None,
            false,
        );
        let mut state = state;
        state.reload_from_store().unwrap();
        let fonts = FontPack::load_default().expect("fonts");
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::LibraColour);
        shell.apply_action(Action::OpenBook(0), &mut display);
        (shell, display)
    };
    colour_shell.state.active_highlight_index = Some(0);
    colour_shell.state.highlights[0].colour = HighlightColour::Sage;
    colour_shell.render(&mut colour_display, RefreshMode::Full);
    let colour_bands = compute_bands(&colour_shell);
    colour_shell.state.highlights.clear();
    colour_shell.render(&mut colour_display, RefreshMode::Full);
    let colour_baseline = colour_display.pixels.clone();
    colour_shell.state.highlights.push(saved_hl.clone());
    for pen in HighlightColour::ALL {
        colour_shell.state.highlights[0].colour = pen;
        colour_shell.render(&mut colour_display, RefreshMode::Full);
        for (p, &(y0, y1)) in colour_bands.iter().enumerate() {
            let changed = diff_pixels(
                &colour_display.pixels,
                &colour_baseline,
                colour_display.spec.width,
                colour_display.spec.height,
                y0,
                y1,
            );
            assert!(
                changed > 60,
                "colour pen {pen:?} did not mark paragraph {p}: {changed} pixels"
            );
        }
    }

    // Font size changes and reopening keep the exact place.
    shell.state.highlights[0].colour = HighlightColour::Sage;
    shell.apply_action(Action::SetFontSizeStop(10), &mut display);
    assert_eq!(highlight_by_id(&shell, "pens").place, expected_place);
    shell.apply_action(Action::SetFontSizeStop(0), &mut display);
    assert_eq!(highlight_by_id(&shell, "pens").place, expected_place);
    // Re-open from disk.
    drop(shell);
    let state = AppState::open(&db, 1072, 1448).unwrap();
    let (reopened, _) = open_shell(state);
    let h = highlight_by_id(&reopened, "pens").clone();
    assert_eq!(h.place, expected_place);
    assert_eq!(h.start_char, Some(start));
    assert_eq!(h.end_char, Some(end));
    let _ = colour_shell.state.highlights.len();
}

#[test]
fn passages_with_other_quote_marks_or_a_footnote_number_still_find_their_words() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("letters.epub");
    let db = dir.path().join("letters.db");
    let first = "‘Then the city grows larger,’ he said, ‘and needs more room than it had before.’";
    let second = "‘It does,’ I answered, ‘and the guardians must know this.’";
    let noted = "A careful reader returns to the same page many times.12 Each visit leaves a trace, and the traces together become a map of the reading that no summary can replace.";
    write_epub(
        &epub,
        &[
            "<p>Opening words of the book.</p>".into(),
            format!("<p>{first}</p><p>{second}</p>"),
            format!("<p>{noted}</p>"),
        ],
    );
    let mut state = book_state(&db, &epub);
    let quotes = "'Then the city grows larger', he said, 'and needs more room than it had before'.'It does', I answered, 'and the guardians must know this.'\\";
    let footnote = noted.replace("12 Each", " Each");
    let absent = noted.replace("careful reader", "hurried writer");
    for (id, text) in [
        ("quotes", quotes),
        ("footnote", footnote.as_str()),
        ("absent", absent.as_str()),
    ] {
        seed_annotation_with_id(&state, id, text, None, SourceAnchorKind::Unknown, None);
    }
    state.reload_from_store().unwrap();
    let (shell, _display) = open_shell(state);
    let letters = |s: &str| -> String { s.chars().filter(|c| c.is_alphanumeric()).collect() };
    let covered = |id: &str| -> String {
        let HighlightPlace::Text {
            chapter_index,
            start_paragraph,
            start_char,
            end_paragraph,
            end_char,
        } = highlight_by_id(&shell, id).place
        else {
            panic!("{id} has no text place");
        };
        let paras = &shell.state.books[0].document.chapters[chapter_index].paragraphs;
        (start_paragraph..=end_paragraph)
            .map(|p| {
                let from = if p == start_paragraph { start_char } else { 0 };
                let to = if p == end_paragraph {
                    end_char
                } else {
                    usize::MAX
                };
                letters(&paras[p].chars().take(to).skip(from).collect::<String>())
            })
            .collect()
    };
    assert_eq!(covered("quotes"), letters(first) + &letters(second));
    assert_eq!(covered("footnote"), letters(noted));
    assert_eq!(
        highlight_by_id(&shell, "absent").place,
        HighlightPlace::NotFound
    );
}
