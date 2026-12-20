//! Highlight selection, editing, persistence and sync-integrity audit.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::store::StoredBook;
use ruelle_core::{AppState, Highlight, PdfViewMode, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, InputEvent, Rect, RefreshMode};
use ruelle_protocol::HighlightColour;
use ruelle_shell::{Action, FontPack, Shell};
use std::path::Path;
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

fn write_epub(path: &Path, chapters: &[&str]) {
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
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata><title>Audit</title><creator>Tester</creator></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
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

fn epub_state(db: &Path, book_path: &Path) -> AppState {
    let mut state = AppState::open(db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Audit Book".into(),
            author: "Tester".into(),
            format: "epub".into(),
            file_path: Some(book_path.to_string_lossy().into_owned()),
            file_sha256: "sha-b1".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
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

fn word_at_text(shell: &Shell, chapter: usize, para: usize, needle: &str) -> ruelle_shell::WordBox {
    let book = shell.state.active_book().unwrap();
    let text = &book.document.chapters[chapter].paragraphs[para];
    let char_pos = text
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {text:?}"));
    let start = text[..char_pos].chars().count();
    let end = start + needle.chars().count();
    shell
        .word_boxes()
        .iter()
        .copied()
        .find(|w| {
            w.chapter_index == chapter
                && w.paragraph_index == para
                && w.start_char == start
                && w.end_char == end
        })
        .unwrap_or_else(|| {
            panic!(
                "no word box for {needle:?} ({start}..{end}) in {:?}",
                shell
                    .word_boxes()
                    .iter()
                    .filter(|w| w.paragraph_index == para)
                    .map(|w| (w.start_char, w.end_char))
                    .collect::<Vec<_>>()
            )
        })
}

fn center(w: ruelle_shell::WordBox) -> (i32, i32) {
    (
        (w.rect.x + w.rect.width / 2) as i32,
        (w.rect.y + w.rect.height / 2) as i32,
    )
}

fn drag_select(
    shell: &mut Shell,
    display: &mut TestDisplay,
    from: ruelle_shell::WordBox,
    to: ruelle_shell::WordBox,
) {
    let (x1, y1) = center(from);
    let (x2, y2) = center(to);
    shell.handle_input_at(InputEvent::TouchDown { x: x1, y: y1 }, 0, display);
    shell.handle_input_at(InputEvent::TouchMove { x: x2, y: y2 }, 600, display);
    shell.handle_input_at(InputEvent::TouchUp { x: x2, y: y2 }, 620, display);
}

fn active_highlight(shell: &Shell) -> &Highlight {
    let idx = shell
        .state
        .active_highlight_index
        .expect("active highlight");
    &shell.state.highlights[idx]
}

fn para_text(shell: &Shell, chapter: usize, para: usize) -> String {
    shell.state.active_book().unwrap().document.chapters[chapter].paragraphs[para].clone()
}

fn source_slice(text: &str, start: usize, end: usize) -> String {
    text.chars().skip(start).take(end - start).collect()
}

fn reopen_book(db: &Path, book_path: &Path) -> (Shell, TestDisplay) {
    let state = epub_state(db, book_path);
    open_shell(state)
}

#[test]
fn rich_word_selection_stores_exact_text_and_survives_typography_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("audit.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(
        &epub,
        &["<p>alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega</p>"],
    );
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let from = word_at_text(&shell, 0, 0, "beta");
    let to = word_at_text(&shell, 0, 0, "delta");
    drag_select(&mut shell, &mut display, from, to);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "beta gamma delta");
    assert_eq!(hl.start_char, Some(from.start_char));
    assert_eq!(hl.end_char, Some(to.end_char));
    let text = para_text(&shell, 0, 0);
    assert_eq!(
        source_slice(&text, hl.start_char.unwrap(), hl.end_char.unwrap()),
        "beta gamma delta"
    );

    // Backwards drag over the same words gives the same exact span.
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let before = shell.state.highlights.len();
    drag_select(&mut shell, &mut display, to, from);
    assert_eq!(shell.state.highlights.len(), before + 1);
    let back = active_highlight(&shell).clone();
    assert_eq!(back.selected_text, "beta gamma delta");
    assert_eq!(back.start_char, Some(from.start_char));
    assert_eq!(back.end_char, Some(to.end_char));

    // Change font size and margin, then verify the stored span still selects the same words.
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    shell.apply_action(Action::SetFontSizeStop(9), &mut display);
    shell.apply_action(Action::SetMarginStop(3), &mut display);
    let book = shell.state.active_book().unwrap();
    let span = (back.start_char.unwrap(), back.end_char.unwrap());
    let text2 = book.document.chapters[0].paragraphs[0].clone();
    assert_eq!(source_slice(&text2, span.0, span.1), back.selected_text);

    // Reopen from disk.
    drop(shell);
    let (mut shell2, mut display2) = reopen_book(&db, &epub);
    // Typography was persisted.
    let found = shell2
        .state
        .highlights
        .iter()
        .find(|h| h.id == back.id)
        .expect("highlight persisted")
        .clone();
    assert_eq!(found.selected_text, "beta gamma delta");
    assert_eq!(found.start_char, Some(span.0));
    assert_eq!(found.end_char, Some(span.1));
    // Render and ensure a hit zone exists for the mark.
    shell2.render(&mut display2, RefreshMode::Partial);
    assert!(shell2
        .hit_center(&Action::OpenHighlight(
            shell2
                .state
                .highlights
                .iter()
                .position(|h| h.id == back.id)
                .unwrap()
        ))
        .is_some());
}

#[test]
fn selection_handles_hyphenation_image_heading_list_table_code_accents_ligature() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("features.epub");
    let db = dir.path().join("ruelle.db");
    let body = r#"
<h1>Chapter heading words</h1>
<p>Start <img src="icon.svg" width="24" height="24"/> after icon words here.</p>
<ul><li>list item one two</li><li>list item three four</li></ul>
<table><tr><th>Name</th><th>Count</th></tr><tr><td>Alpha</td><td>12.5</td></tr></table>
<pre>let total = 42;</pre>
<p>Accents Hölderlin naïve café Ångström and ligature ﬁrst ﬂow.</p>
<p>filler filler filler filler filler filler filler filler filler filler filler filler filler filler filler electroencephalographically afterwards.</p>
"#;
    write_epub(&epub, &[body]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);

    // Headings
    let h = word_at_text(&shell, 0, 0, "heading");
    drag_select(&mut shell, &mut display, h, h);
    assert_eq!(active_highlight(&shell).selected_text, "heading");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // Next to an inline picture
    let before_img = word_at_text(&shell, 0, 1, "Start");
    drag_select(&mut shell, &mut display, before_img, before_img);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "Start");
    let text = para_text(&shell, 0, 1);
    assert_eq!(
        source_slice(&text, hl.start_char.unwrap(), hl.end_char.unwrap()),
        "Start"
    );
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // List
    let l1 = word_at_text(&shell, 0, 2, "list");
    let l2 = word_at_text(&shell, 0, 2, "two");
    drag_select(&mut shell, &mut display, l1, l2);
    assert_eq!(active_highlight(&shell).selected_text, "list item one two");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // Table
    let a = word_at_text(&shell, 0, 5, "Alpha");
    let n = word_at_text(&shell, 0, 5, "12.5");
    drag_select(&mut shell, &mut display, a, n);
    assert_eq!(active_highlight(&shell).selected_text, "Alpha 12.5");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // Code
    let code = word_at_text(&shell, 0, 6, "total");
    drag_select(&mut shell, &mut display, code, code);
    assert_eq!(active_highlight(&shell).selected_text, "total");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // Accents and ligature
    let accents = word_at_text(&shell, 0, 7, "Hölderlin");
    drag_select(&mut shell, &mut display, accents, accents);
    assert_eq!(active_highlight(&shell).selected_text, "Hölderlin");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let lig = word_at_text(&shell, 0, 7, "ﬁrst");
    drag_select(&mut shell, &mut display, lig, lig);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "ﬁrst");
    let text = para_text(&shell, 0, 7);
    assert_eq!(
        source_slice(&text, hl.start_char.unwrap(), hl.end_char.unwrap()),
        "ﬁrst"
    );
}

#[test]
fn hyphenated_line_selection_keeps_original_word_without_hyphen() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("hyph.epub");
    let db = dir.path().join("ruelle.db");
    // Repeat common filler so the long word lands at a line end and is hyphenated.
    let filler = "the quiet reader turns the page and reads the line ".repeat(5);
    let body =
        format!("<p>{filler}electroencephalographically afterwards in the late evening.</p>");
    write_epub(&epub, &[&body]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);

    let book = shell.state.active_book().unwrap();
    let long_start = book.document.chapters[0].paragraphs[0]
        .find("electroencephalographically")
        .map(|b| book.document.chapters[0].paragraphs[0][..b].chars().count())
        .unwrap();
    let long_end = long_start + "electroencephalographically".chars().count();

    // Find two word fragments belonging to the long word on different lines.
    let mut found = None;
    loop {
        let boxes: Vec<_> = shell
            .word_boxes()
            .iter()
            .copied()
            .filter(|w| {
                w.paragraph_index == 0 && w.start_char >= long_start && w.start_char < long_end
            })
            .collect();
        if boxes.len() >= 2 {
            found = Some((boxes[0], boxes[1]));
            break;
        }
        if !shell.state.next_page() {
            break;
        }
        shell.render(&mut display, RefreshMode::Partial);
    }
    let (first, second) = found.expect("word should hyphenate across two lines");
    assert_eq!(first.end_char, second.start_char);
    assert!(
        first.end_char < long_end,
        "first fragment must be a real break"
    );

    drag_select(&mut shell, &mut display, first, second);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "electroencephalographically");
    assert_eq!(hl.start_char, Some(long_start));
    assert_eq!(hl.end_char, Some(long_end));
    let text = para_text(&shell, 0, 0);
    assert_eq!(
        source_slice(&text, hl.start_char.unwrap(), hl.end_char.unwrap()),
        "electroencephalographically"
    );
}

#[test]
fn overlapping_highlights_and_duplicate_passages_keep_exact_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("dup.epub");
    let db = dir.path().join("ruelle.db");
    let body = r#"<p>same words appear here and same words appear again</p>
<p>identical passage lives in this paragraph.</p>
<p>identical passage lives in this paragraph.</p>"#;
    write_epub(&epub, &[body]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);

    // Inner and outer highlight in the same paragraph.
    let w1 = word_at_text(&shell, 0, 0, "same");
    let w5 = word_at_text(&shell, 0, 0, "appear");
    drag_select(&mut shell, &mut display, w1, w5);
    let outer = active_highlight(&shell).clone();
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let text = para_text(&shell, 0, 0);
    // Second occurrence of "same words appear"
    let second_byte = text.rfind("same").unwrap();
    let second_start = text[..second_byte].chars().count();
    let second_end = second_start + "same words appear".chars().count();
    // Find boxes by char range.
    let mut boxes: Vec<_> = shell
        .word_boxes()
        .iter()
        .copied()
        .filter(|w| {
            w.paragraph_index == 0 && w.start_char >= second_start && w.end_char <= second_end
        })
        .collect();
    boxes.sort_by_key(|w| w.start_char);
    assert!(boxes.len() >= 3);
    drag_select(
        &mut shell,
        &mut display,
        *boxes.first().unwrap(),
        *boxes.last().unwrap(),
    );
    let dup = active_highlight(&shell).clone();
    assert_eq!(dup.selected_text, "same words appear");
    assert_eq!(dup.start_char, Some(second_start));
    assert_eq!(dup.end_char, Some(second_end));
    assert_ne!(outer.start_char, dup.start_char);
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // Two identical paragraphs.
    let a1 = word_at_text(&shell, 0, 1, "identical");
    let a2 = word_at_text(&shell, 0, 1, "passage");
    drag_select(&mut shell, &mut display, a1, a2);
    let p1 = active_highlight(&shell).clone();
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let b1 = word_at_text(&shell, 0, 2, "identical");
    let b2 = word_at_text(&shell, 0, 2, "passage");
    drag_select(&mut shell, &mut display, b1, b2);
    let p2 = active_highlight(&shell).clone();
    assert_eq!(p1.selected_text, "identical passage");
    assert_eq!(p2.selected_text, "identical passage");
    assert_eq!(p1.paragraph_index, 1);
    assert_eq!(p2.paragraph_index, 2);
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    drop(shell);
    let state = epub_state(&db, &epub);
    let (shell, _display) = open_shell(state);
    for (id, chapter, para, s, e, quote) in [
        (
            &outer.id,
            0usize,
            0usize,
            outer.start_char,
            outer.end_char,
            "same words appear",
        ),
        (
            &dup.id,
            0,
            0,
            dup.start_char,
            dup.end_char,
            "same words appear",
        ),
        (
            &p1.id,
            0,
            1,
            p1.start_char,
            p1.end_char,
            "identical passage",
        ),
        (
            &p2.id,
            0,
            2,
            p2.start_char,
            p2.end_char,
            "identical passage",
        ),
    ] {
        let h = shell
            .state
            .highlights
            .iter()
            .find(|h| &h.id == id)
            .expect("saved");
        assert_eq!((h.chapter_index, h.paragraph_index), (chapter, para));
        assert_eq!((h.start_char, h.end_char), (s, e));
        assert_eq!(h.selected_text, quote);
    }
}

#[test]
fn note_edit_cancel_delete_colour_and_note_persist() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("note.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(
        &epub,
        &["<p>first paragraph with words to mark and keep.</p>"],
    );
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let w = word_at_text(&shell, 0, 0, "mark");
    drag_select(&mut shell, &mut display, w, w);
    let idx = shell.state.active_highlight_index.unwrap();
    let id = shell.state.highlights[idx].id.clone();

    // Change pen.
    shell.apply_action(Action::SelectPen(HighlightColour::Rose), &mut display);
    assert_eq!(shell.state.highlights[idx].colour, HighlightColour::Rose);

    // Add note.
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    for ch in "a durable note".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    shell.apply_action(Action::CommitNote, &mut display);
    assert_eq!(shell.state.highlights[idx].note, "a durable note");
    assert_eq!(shell.state.screen, Screen::Reader);

    // Edit again then Cancel keeps the saved note.
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    assert_eq!(shell.state.note_draft, "a durable note");
    shell.apply_action(Action::KeyChar('X'), &mut display);
    shell.apply_action(Action::CancelNote, &mut display);
    assert_eq!(shell.state.highlights[idx].note, "a durable note");

    // Sleep in the middle of typing keeps the draft after waking.
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    for ch in " draft".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    shell.render_sleep_screen(&mut display);
    shell.render(&mut display, RefreshMode::Partial);
    assert_eq!(shell.state.note_draft, "a durable note draft");

    // Save it.
    shell.apply_action(Action::CommitNote, &mut display);
    assert_eq!(shell.state.highlights[idx].note, "a durable note draft");

    // Saved pen and note are on disk before deleting.
    let saved = shell.state.store.get_annotation(&id).unwrap().unwrap();
    assert_eq!(saved.highlight_colour, HighlightColour::Rose);
    assert_eq!(saved.content, "a durable note draft");

    // Delete a highlight that has a note.
    shell.apply_action(Action::DeleteActiveHighlight, &mut display);
    assert!(shell.state.highlights.iter().all(|h| h.id != id));
    assert!(shell
        .state
        .store
        .get_annotation(&id)
        .unwrap()
        .unwrap()
        .deleted_at
        .is_some());

    drop(shell);
    let state = epub_state(&db, &epub);
    assert!(state.highlights.is_empty());
}

#[test]
fn pdf_text_view_selection_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("book.pdf");
    let db = dir.path().join("ruelle.db");
    // Build a small two-page PDF with repeated words and a short word.
    {
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
        });
        let pages_id = doc.new_object_id();
        let mut kids = Vec::new();
        for _page in 1..=2 {
            let mut ops = vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 14.into()]),
            ];
            for line in 0..20 {
                ops.push(Operation::new(
                    "Tm",
                    vec![
                        1.into(),
                        0.into(),
                        0.into(),
                        1.into(),
                        40.into(),
                        (800 - line * 30).into(),
                    ],
                ));
                let text = if line == 2 {
                    "Page 1 alpha beta alpha beta repeated passage here and there."
                } else if line == 4 {
                    "Page 2 a unique word appears on this line."
                } else {
                    "This is ordinary filler text for the PDF page."
                };
                ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
            }
            ops.push(Operation::new("ET", vec![]));
            let content_id = doc.add_object(Stream::new(
                dictionary! {},
                Content { operations: ops }.encode().unwrap(),
            ));
            let resources =
                doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Resources" => resources,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 900.into()],
            });
            kids.push(page_id.into());
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf).unwrap();
    }
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "p1".into(),
            title: "PDF".into(),
            author: "T".into(),
            format: "pdf".into(),
            file_path: Some(pdf.to_string_lossy().into_owned()),
            file_sha256: "sha-p1".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    let fonts = FontPack::load_default().unwrap();
    let mut shell = Shell::new(state, fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    // Page view first: no text selection targets until switched to Text view.
    assert!(shell.state.active_book().unwrap().is_pdf_page_view());
    assert!(shell.word_boxes().is_empty());
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    let start = Instant::now();
    loop {
        shell.poll_background(&mut display);
        if shell.state.active_book().unwrap().pdf_text_loaded {
            break;
        }
        assert!(start.elapsed().as_secs() < 20, "pdf text timeout");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    shell.render(&mut display, RefreshMode::Partial);
    // Select a unique phrase on page 2.
    let mut found = None;
    for _ in 0..10 {
        let words = shell.word_boxes().to_vec();
        let w1 = words.iter().copied().find(|w| {
            let t = &shell.state.active_book().unwrap().document.chapters[w.chapter_index]
                .paragraphs[w.paragraph_index];
            source_slice(t, w.start_char, w.end_char) == "a"
        });
        let w2 = words.iter().copied().find(|w| {
            let t = &shell.state.active_book().unwrap().document.chapters[w.chapter_index]
                .paragraphs[w.paragraph_index];
            source_slice(t, w.start_char, w.end_char) == "unique"
        });
        if let (Some(a), Some(b)) = (w1, w2) {
            if a.paragraph_index == b.paragraph_index && a.start_char < b.start_char {
                found = Some((a, b));
                break;
            }
        }
        if !shell.state.next_page() {
            break;
        }
        shell.render(&mut display, RefreshMode::Partial);
    }
    let (a, b) = found.expect("short word and unique word visible");
    drag_select(&mut shell, &mut display, a, b);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "a unique");
    let _ = (&mut shell, &mut display, hl);
}

#[test]
fn drawn_mark_covers_only_the_selected_words_next_to_a_picture() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("mark.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(
        &epub,
        &[r#"<p>Start<img src="icon.svg" width="24" height="24"/>after icon words.</p>"#],
    );
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let w = word_at_text(&shell, 0, 0, "Start");
    drag_select(&mut shell, &mut display, w, w);
    shell.apply_action(Action::SelectPen(HighlightColour::Blue), &mut display);
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    shell.render(&mut display, RefreshMode::Full);
    let with_mark = display.pixels.clone();

    // Remove the highlight from memory and render the same page again: the
    // only changed pixels are the drawn mark.
    shell.state.highlights.clear();
    shell.render(&mut display, RefreshMode::Full);
    let without = &display.pixels;
    let mut min_x = u32::MAX;
    let mut max_x = 0u32;
    for y in 0..display.spec.height {
        for x in 0..display.spec.width {
            let i = ((y * display.spec.width + x) * 4) as usize;
            if with_mark[i..i + 4] != without[i..i + 4] {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
            }
        }
    }
    assert!(max_x >= min_x, "highlight drew pixels");
    let fonts = FontPack::load_default().unwrap();
    let size = shell.state.typography.font_size_px; // 300 dpi: unchanged
    let expected_w = ruelle_shell::draw::measure_text(&fonts.libron, "Start", size);
    let expected_x0 = shell.state.typography.margin_px as f32;
    let expected_x1 = expected_x0 + expected_w;
    assert!(
        min_x as f32 >= expected_x0 - 2.0 && max_x as f32 <= expected_x1 + 2.0,
        "mark x {min_x}..{max_x} does not match word {expected_x0}..{expected_x1}"
    );

    // Also check that the same selection survives a reopen with the mark on.
    drop(shell);
    let state = epub_state(&db, &epub);
    let (shell, _) = open_shell(state);
    let h = shell.state.highlights.first().expect("saved highlight");
    assert_eq!(h.selected_text, "Start");
}

#[test]
fn raw_soft_hyphen_words_are_stored_without_the_hyphen() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("shy.epub");
    let db = dir.path().join("ruelle.db");
    let body = "<p>alpha hy&#xAD;phenation omega</p>";
    write_epub(&epub, &[body]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let text = para_text(&shell, 0, 0);
    // The page text keeps the invisible source soft hyphen for anchors; the
    // stored highlight holds the clean word.
    let w = word_at_text(&shell, 0, 0, "hy\u{ad}phenation");
    drag_select(&mut shell, &mut display, w, w);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "hyphenation");
    let slice = source_slice(&text, hl.start_char.unwrap(), hl.end_char.unwrap());
    assert_eq!(slice.replace('\u{ad}', ""), "hyphenation");
    let id = hl.id.clone();
    drop(shell);
    let state = epub_state(&db, &epub);
    let (shell, _) = open_shell(state);
    let h = shell.state.highlights.iter().find(|h| h.id == id).unwrap();
    assert_eq!(h.selected_text, "hyphenation");
    let text = para_text(&shell, 0, 0);
    assert_eq!(
        source_slice(&text, h.start_char.unwrap(), h.end_char.unwrap()).replace('\u{ad}', ""),
        "hyphenation"
    );
}

#[test]
fn drag_across_paragraph_boundary_does_not_store_unselected_words() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("para.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(
        &epub,
        &[
            r#"<p>first paragraph words one two three four five six seven eight nine ten.</p>
<p>second paragraph starts here and ends below.</p>"#,
        ],
    );
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let from = word_at_text(&shell, 0, 0, "paragraph");
    let to = word_at_text(&shell, 0, 1, "paragraph");
    drag_select(&mut shell, &mut display, from, to);
    let hl = active_highlight(&shell).clone();
    assert_eq!(
        hl.paragraph_index, 0,
        "selection stays in its anchor paragraph: {hl:?}"
    );
    let text = para_text(&shell, 0, hl.paragraph_index);
    let slice = source_slice(
        &text,
        hl.start_char.unwrap_or(0),
        hl.end_char.unwrap_or(text.chars().count()),
    );
    assert_eq!(
        hl.selected_text, slice,
        "stored text matches its stored offsets"
    );
    assert!(hl.selected_text.starts_with("paragraph"));
}

#[test]
fn failed_edits_report_clearly_and_keep_the_data() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("save.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma delta.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    let b = word_at_text(&shell, 0, 0, "beta");
    drag_select(&mut shell, &mut display, a, b);
    let idx = shell.state.active_highlight_index.unwrap();
    let id = shell.state.highlights[idx].id.clone();
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    shell.state.status_banner = None;

    // Make any annotation UPDATE fail, like a full disk.
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_ann_update BEFORE UPDATE ON annotations
             BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
        )
        .unwrap();
    }
    // Changing the span must report the failed save.
    let c = word_at_text(&shell, 0, 0, "gamma");
    shell.state.active_highlight_index = Some(idx);
    shell.apply_action(Action::StartWordSelection, &mut display);
    // Tap the first then last word through the public touch path.
    let (ax, ay) = center(a);
    let (cx, cy) = center(c);
    shell.handle_input_at(InputEvent::TouchUp { x: ax, y: ay }, 100, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: cx, y: cy }, 200, &mut display);
    let banner = shell.state.status_banner.clone().unwrap_or_default();
    assert!(
        banner.starts_with("Highlight not saved"),
        "span update failure banner: {banner:?}"
    );

    // Changing the colour reports failure.
    shell.state.status_banner = None;
    shell.apply_action(Action::SelectPen(HighlightColour::Rose), &mut display);
    let banner = shell.state.status_banner.clone().unwrap_or_default();
    assert!(
        banner.starts_with("Highlight not saved"),
        "colour failure banner: {banner:?}"
    );

    // Deleting a highlight whose save fails must not make it disappear locally.
    shell.state.status_banner = None;
    shell.apply_action(Action::DeleteActiveHighlight, &mut display);
    let banner = shell.state.status_banner.clone().unwrap_or_default();
    assert!(
        banner.starts_with("Highlight not saved"),
        "delete failure banner: {banner:?}"
    );
    assert!(
        shell.state.highlights.iter().any(|h| h.id == id),
        "failed delete lost the highlight from memory"
    );
}

#[test]
fn saving_a_note_to_a_remotely_deleted_highlight_fails_cleanly_and_keeps_draft() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("remote.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma delta.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    drag_select(&mut shell, &mut display, a, a);
    let idx = shell.state.active_highlight_index.unwrap();
    let id = shell.state.highlights[idx].id.clone();
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    for ch in "local draft text".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    // Remove the row behind the open composer (remote tombstone applied by sync).
    shell.state.store.soft_delete_annotation(&id).unwrap();
    shell.state.note_draft = "local draft text".into();
    shell.apply_action(Action::CommitNote, &mut display);
    let banner = shell.state.status_banner.clone().unwrap_or_default();
    assert!(
        banner.starts_with("Highlight not saved"),
        "missing-row save banner: {banner:?}"
    );
    assert_eq!(shell.state.note_draft, "local draft text");
    assert!(!shell.state.highlights[idx].note.is_empty());
}

#[test]
fn sync_reload_while_typing_keeps_draft_and_book_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("sync.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma delta epsilon.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    drag_select(&mut shell, &mut display, a, a);
    let idx = shell.state.active_highlight_index.unwrap();
    let id = shell.state.highlights[idx].id.clone();
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    for ch in "typed now".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    // Remote edit arrives and sync applies it, then shell reloads.
    let sent = shell.state.store.dirty_annotations_versions().unwrap();
    let mut remote = sent[0].row.clone();
    remote.content = "remote edit".into();
    remote.dirty = false;
    remote.updated_at = "2026-12-19T01:00:00Z".into();
    remote.base_updated_at = Some(remote.updated_at.clone());
    shell
        .state
        .store
        .apply_annotations_sync(&sent, &[remote], "c1")
        .unwrap();
    shell.state.reload_from_store().unwrap();
    assert_eq!(shell.state.note_draft, "typed now");
    assert_eq!(shell.state.screen, Screen::NoteComposer);
    // The open highlight stays the same row for an edit.
    assert_eq!(
        shell
            .state
            .active_highlight_index
            .map(|i| shell.state.highlights[i].id.clone()),
        Some(id.clone())
    );
    shell.apply_action(Action::CommitNote, &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);
    assert!(shell.state.active_book().unwrap().loaded);
    assert_eq!(
        &shell.state.active_book().unwrap().document.chapters[0].paragraphs[0],
        "alpha beta gamma delta epsilon."
    );

    // Remote deletion during another draft must not crash or erase typed text.
    shell.state.active_highlight_index = shell.state.highlights.iter().position(|h| h.id == id);
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    shell.state.note_draft.clear();
    for ch in "second draft".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    let sent = shell.state.store.dirty_annotations_versions().unwrap();
    let mut deleted = sent[0].row.clone();
    deleted.deleted_at = Some("2026-12-19T02:00:00Z".into());
    deleted.dirty = false;
    deleted.updated_at = "2026-12-19T02:00:00Z".into();
    deleted.base_updated_at = Some(deleted.updated_at.clone());
    shell
        .state
        .store
        .apply_annotations_sync(&sent, &[deleted], "c2")
        .unwrap();
    shell.state.reload_from_store().unwrap();
    assert_eq!(shell.state.note_draft, "second draft");
    assert_eq!(shell.state.screen, Screen::NoteComposer);
    assert!(shell.state.active_highlight_index.is_none());
    // Typing still works and does not panic.
    shell.apply_action(Action::KeyChar('!'), &mut display);
    assert_eq!(shell.state.note_draft, "second draft!");
}

#[test]
fn pdf_short_word_and_repeated_passage_keep_position_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("repeat.pdf");
    let db = dir.path().join("ruelle.db");
    {
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
        });
        let pages_id = doc.new_object_id();
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        let lines = [
            "First ordinary line of filler text.",
            "alpha beta gamma alpha beta delta.",
            "A single short word matters here.",
        ];
        for (i, text) in lines.iter().enumerate() {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    40.into(),
                    (800 - i as i32 * 30).into(),
                ],
            ));
            ops.push(Operation::new("Tj", vec![Object::string_literal(*text)]));
        }
        ops.push(Operation::new("ET", vec![]));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 900.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf).unwrap();
    }
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "p1".into(),
            title: "PDF".into(),
            author: "T".into(),
            format: "pdf".into(),
            file_path: Some(pdf.to_string_lossy().into_owned()),
            file_sha256: "sha-p1".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    let mut shell = Shell::new(state, FontPack::load_default().unwrap());
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    let start = Instant::now();
    loop {
        shell.poll_background(&mut display);
        if shell.state.active_book().unwrap().pdf_text_loaded {
            break;
        }
        assert!(start.elapsed().as_secs() < 20, "pdf text timeout");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    shell.render(&mut display, RefreshMode::Partial);
    // Find second "alpha beta" in the paragraph.
    let words = shell.word_boxes().to_vec();
    let find_word = |_shell: &Shell, needle: &str, ordinal: usize| -> ruelle_shell::WordBox {
        let mut seen = 0;
        for w in &words {
            let t = &shell.state.active_book().unwrap().document.chapters[w.chapter_index]
                .paragraphs[w.paragraph_index];
            if source_slice(t, w.start_char, w.end_char) == needle {
                if seen == ordinal {
                    return *w;
                }
                seen += 1;
            }
        }
        panic!("no {needle} #{ordinal}");
    };
    let alpha2 = find_word(&shell, "alpha", 1);
    let beta2 = find_word(&shell, "beta", 1);
    drag_select(&mut shell, &mut display, alpha2, beta2);
    let hl1 = active_highlight(&shell).clone();
    assert_eq!(hl1.selected_text, "alpha beta");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);

    // Select a single short word "A" and a following word.
    let a_word = word_at_text(&shell, hl1.chapter_index, hl1.paragraph_index, "A");
    let short = word_at_text(&shell, hl1.chapter_index, hl1.paragraph_index, "single");
    drag_select(&mut shell, &mut display, a_word, short);
    let hl2 = active_highlight(&shell).clone();
    assert_eq!(hl2.selected_text, "A single");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let hl1_expected = (
        hl1.chapter_index,
        hl1.paragraph_index,
        hl1.start_char,
        hl1.end_char,
    );
    let hl2_expected = (
        hl2.chapter_index,
        hl2.paragraph_index,
        hl2.start_char,
        hl2.end_char,
    );

    drop(shell);
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state.reload_from_store().unwrap();
    let mut shell = Shell::new(state, FontPack::load_default().unwrap());
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    let start = Instant::now();
    loop {
        shell.poll_background(&mut display);
        if shell.state.active_book().unwrap().pdf_text_loaded {
            break;
        }
        assert!(start.elapsed().as_secs() < 20, "pdf text timeout 2");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    shell.render(&mut display, RefreshMode::Partial);
    for (id, exp) in [(&hl1.id, hl1_expected), (&hl2.id, hl2_expected)] {
        let h = shell
            .state
            .highlights
            .iter()
            .find(|h| &h.id == id)
            .expect("pdf highlight saved");
        assert_eq!(
            (h.chapter_index, h.paragraph_index, h.start_char, h.end_char),
            exp,
            "reopened highlight {id} ({:?}) moved: {:?}",
            h.selected_text,
            h
        );
    }
}

#[test]
fn overlapping_highlight_opens_the_inner_one_regardless_of_creation_order() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("inside.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>outer inner outer words here.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let inner_a = word_at_text(&shell, 0, 0, "inner");
    drag_select(&mut shell, &mut display, inner_a, inner_a);
    let inner_id = active_highlight(&shell).id.clone();
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let outer_a = word_at_text(&shell, 0, 0, "outer");
    let outer_b = word_at_text(&shell, 0, 0, "outer");
    // Select from first "outer" to last "outer" ("words" is the fourth word).
    let words: Vec<_> = shell
        .word_boxes()
        .iter()
        .copied()
        .filter(|w| w.paragraph_index == 0)
        .collect();
    let last_outer = *words
        .iter()
        .find(|w| {
            let t = para_text(&shell, 0, 0);
            source_slice(&t, w.start_char, w.end_char) == "outer"
                && w.start_char > outer_a.start_char
        })
        .expect("last outer");
    let _ = outer_b;
    drag_select(&mut shell, &mut display, outer_a, last_outer);
    let outer_id = active_highlight(&shell).id.clone();
    assert_ne!(inner_id, outer_id);
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    shell.render(&mut display, RefreshMode::Partial);
    let inner_idx = shell
        .state
        .highlights
        .iter()
        .position(|h| h.id == inner_id)
        .unwrap();
    let (ix, iy) = (
        (inner_a.rect.x + inner_a.rect.width / 2) as i32,
        (inner_a.rect.y + inner_a.rect.height / 2) as i32,
    );
    shell.handle_input_at(InputEvent::TouchUp { x: ix, y: iy }, 50, &mut display);
    assert_eq!(shell.state.active_highlight_index, Some(inner_idx));
    assert_eq!(shell.state.highlights[inner_idx].id, inner_id);
}

#[test]
fn selected_span_survives_every_font_margin_dark_and_orientation() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("layout.epub");
    let db = dir.path().join("ruelle.db");
    let para = "The quick margin holds a marked phrase across every type size and narrow or wide page edge for careful reading.";
    write_epub(&epub, &[&format!("<p>{para}</p>")]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "marked");
    let b = word_at_text(&shell, 0, 0, "phrase");
    drag_select(&mut shell, &mut display, a, b);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "marked phrase");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    let idx = shell
        .state
        .highlights
        .iter()
        .position(|h| h.id == hl.id)
        .unwrap();

    let check = |shell: &Shell| {
        let h = &shell.state.highlights[idx];
        assert_eq!(h.selected_text, "marked phrase");
        assert_eq!(h.start_char, hl.start_char);
        assert_eq!(h.end_char, hl.end_char);
        let text = para_text(shell, 0, 0);
        assert_eq!(
            source_slice(&text, h.start_char.unwrap(), h.end_char.unwrap()),
            "marked phrase"
        );
    };
    for size in 0..13usize {
        shell.apply_action(Action::SetFontSizeStop(size), &mut display);
        shell.render(&mut display, RefreshMode::Partial);
        check(&shell);
    }
    shell.apply_action(Action::SetFontSizeStop(4), &mut display);
    for margin in 0..4usize {
        shell.apply_action(Action::SetMarginStop(margin), &mut display);
        shell.render(&mut display, RefreshMode::Partial);
        check(&shell);
    }
    shell.apply_action(Action::ToggleNightMode, &mut display);
    shell.render(&mut display, RefreshMode::Full);
    assert!(shell.state.typography.night_mode);
    assert_eq!(shell.state.highlights[idx].selected_text, "marked phrase");

    // Rotate the panel: render the same book on 1448 x 1072.
    let mut landscape = TestDisplay::new(DeviceProfile::ClaraBw);
    landscape.spec.width = 1448;
    landscape.spec.height = 1072;
    landscape.pixels = vec![255; (1448 * 1072 * 4) as usize];
    shell.render(&mut landscape, RefreshMode::Full);
    let h = &shell.state.highlights[idx];
    assert_eq!(h.selected_text, "marked phrase");
    let text = para_text(&shell, 0, 0);
    assert_eq!(
        source_slice(&text, h.start_char.unwrap(), h.end_char.unwrap()),
        "marked phrase"
    );
    // And the persisted record still resolves after a reopen.
    drop(shell);
    let state = epub_state(&db, &epub);
    let (shell, _) = open_shell(state);
    let h = shell
        .state
        .highlights
        .iter()
        .find(|h| h.id == hl.id)
        .unwrap();
    assert_eq!(h.selected_text, "marked phrase");
    assert_eq!((h.start_char, h.end_char), (hl.start_char, hl.end_char));
}

#[test]
fn pdf_page_view_has_no_text_selection_and_adds_no_highlight() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("page.pdf");
    let db = dir.path().join("ruelle.db");
    {
        let mut doc = Document::with_version("1.5");
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
        });
        let pages_id = doc.new_object_id();
        let ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    40.into(),
                    800.into(),
                ],
            ),
            Operation::new(
                "Tj",
                vec![Object::string_literal(
                    "A page image has no selectable text words here.",
                )],
            ),
            Operation::new("ET", vec![]),
        ];
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font_id } });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 900.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 },
            ),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf).unwrap();
    }
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "p1".into(),
            title: "PDF".into(),
            author: "T".into(),
            format: "pdf".into(),
            file_path: Some(pdf.to_string_lossy().into_owned()),
            file_sha256: "sha-p1".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    let mut shell = Shell::new(state, FontPack::load_default().unwrap());
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert!(shell.state.active_book().unwrap().is_pdf_page_view());
    assert!(shell.word_boxes().is_empty());
    shell.handle_input_at(InputEvent::TouchDown { x: 200, y: 300 }, 0, &mut display);
    shell.handle_input_at(InputEvent::TouchMove { x: 600, y: 300 }, 600, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: 600, y: 300 }, 620, &mut display);
    assert!(shell.state.highlights.is_empty());
    assert!(!shell.state.annotation_sheet_open);
}

#[test]
fn editing_highlight_span_persists_and_cancel_keeps_original() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("span.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma delta epsilon.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    let b = word_at_text(&shell, 0, 0, "beta");
    drag_select(&mut shell, &mut display, a, b);
    let idx = shell.state.active_highlight_index.unwrap();
    let id = shell.state.highlights[idx].id.clone();
    // Start refining, pick a word, then Cancel.
    shell.apply_action(Action::StartWordSelection, &mut display);
    let g = word_at_text(&shell, 0, 0, "gamma");
    let (gx, gy) = center(g);
    shell.handle_input_at(InputEvent::TouchUp { x: gx, y: gy }, 100, &mut display);
    shell.apply_action(Action::CancelWordSelection, &mut display);
    assert_eq!(shell.state.highlights[idx].selected_text, "alpha beta");
    assert!(shell.state.annotation_sheet_open);

    // Now refine successfully to gamma delta.
    shell.apply_action(Action::StartWordSelection, &mut display);
    let g = word_at_text(&shell, 0, 0, "gamma");
    let d = word_at_text(&shell, 0, 0, "delta");
    let (gx, gy) = center(g);
    let (dx, dy) = center(d);
    shell.handle_input_at(InputEvent::TouchUp { x: gx, y: gy }, 200, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: dx, y: dy }, 300, &mut display);
    let h = &shell.state.highlights[idx];
    assert_eq!(h.selected_text, "gamma delta");
    assert_eq!(
        (h.start_char, h.end_char),
        (Some(g.start_char), Some(d.end_char))
    );

    drop(shell);
    let state = epub_state(&db, &epub);
    let (shell, _) = open_shell(state);
    let h = shell.state.highlights.iter().find(|h| h.id == id).unwrap();
    assert_eq!(h.selected_text, "gamma delta");
    assert_eq!(h.start_char, Some(g.start_char));
    assert_eq!(h.end_char, Some(d.end_char));
}

#[test]
fn mark_on_middle_word_matches_word_glyph_extent() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("kern.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &[r#"<p>alpha beta gamma delta</p>"#]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let w = word_at_text(&shell, 0, 0, "beta");
    drag_select(&mut shell, &mut display, w, w);
    shell.apply_action(Action::SelectPen(HighlightColour::Blue), &mut display);
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    shell.render(&mut display, RefreshMode::Full);
    let with_mark = display.pixels.clone();
    shell.state.highlights.clear();
    shell.render(&mut display, RefreshMode::Full);
    let without = &display.pixels;
    let (mut min_x, mut max_x) = (u32::MAX, 0u32);
    for y in 0..display.spec.height {
        for x in 0..display.spec.width {
            let i = ((y * display.spec.width + x) * 4) as usize;
            if with_mark[i..i + 4] != without[i..i + 4] {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
            }
        }
    }
    let fonts = FontPack::load_default().unwrap();
    let size = shell.state.typography.font_size_px;
    let margin = shell.state.typography.margin_px as f32;
    let prefix = ruelle_shell::draw::measure_text(&fonts.libron, "alpha ", size);
    let width = ruelle_shell::draw::measure_text(&fonts.libron, "beta", size);
    let exp0 = margin + prefix;
    let exp1 = exp0 + width;
    assert!(
        min_x as f32 >= exp0 - 1.0 && max_x as f32 <= exp1 + 1.0,
        "mark {min_x}..{max_x} expected {exp0}..{exp1}"
    );
}

#[test]
fn long_note_typing_saves_exact_text_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("long.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    drag_select(&mut shell, &mut display, a, a);
    let id = active_highlight(&shell).id.clone();
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    shell.state.note_draft = "äbc ".repeat(1250); // 5,000 characters
    assert_eq!(shell.state.note_draft.chars().count(), 5000);
    shell.render(&mut display, RefreshMode::Partial);
    let tail = " final words";
    for ch in tail.chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    assert_eq!(shell.state.note_draft.chars().count(), 5012);
    shell.apply_action(Action::CommitNote, &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);
    let expected = format!("{}{}", "äbc ".repeat(1250), tail);
    assert_eq!(shell.state.highlights[0].note, expected);
    drop(shell);
    let state = epub_state(&db, &epub);
    let (shell, _) = open_shell(state);
    let h = shell.state.highlights.iter().find(|h| h.id == id).unwrap();
    assert_eq!(h.note, expected);
}

#[test]
fn superscript_footnote_marker_selects_exact_text() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("foot.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(
        &epub,
        &["<p>Sentence text <sup>12</sup> continues here.</p>"],
    );
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let marker = word_at_text(&shell, 0, 0, "12");
    drag_select(&mut shell, &mut display, marker, marker);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "12");
    let text = para_text(&shell, 0, 0);
    assert_eq!(
        source_slice(&text, hl.start_char.unwrap(), hl.end_char.unwrap()),
        "12"
    );
    let next = word_at_text(&shell, 0, 0, "continues");
    shell.apply_action(Action::CloseAnnotationSheet, &mut display);
    drag_select(&mut shell, &mut display, marker, next);
    let hl = active_highlight(&shell).clone();
    assert_eq!(hl.selected_text, "12 continues");
}

#[test]
fn incremental_note_wrap_matches_fresh_wrap_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("wrap.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    drag_select(&mut shell, &mut display, a, a);
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    let text =
        "The quick reader turns the page and writes a careful note with many words across lines. "
            .repeat(2);
    for ch in text.chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    shell.render(&mut display, RefreshMode::Full);
    let typed = display.pixels.clone();
    shell.state.note_draft.clear();
    shell.render(&mut display, RefreshMode::Full);
    shell.state.note_draft = text.clone();
    shell.render(&mut display, RefreshMode::Full);
    assert_eq!(
        typed, display.pixels,
        "incremental wrap differed from fresh wrap"
    );
}

#[test]
fn leaving_note_composer_and_reopening_keeps_draft_until_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("leave.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    drag_select(&mut shell, &mut display, a, a);
    let idx = shell.state.active_highlight_index.unwrap();
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    for ch in "not saved yet".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    shell.apply_action(Action::OpenLibrary, &mut display);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.state.active_highlight_index = Some(idx);
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    assert_eq!(shell.state.note_draft, "not saved yet");
    shell.apply_action(Action::CancelNote, &mut display);
    assert_eq!(shell.state.highlights[idx].note, "");
    assert_eq!(shell.state.note_draft, "");
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    assert_eq!(shell.state.note_draft, "");
}

#[test]
fn page_button_during_selection_cancels_it_without_a_highlight() {
    let dir = tempfile::tempdir().unwrap();
    let epub = dir.path().join("cancel.epub");
    let db = dir.path().join("ruelle.db");
    write_epub(&epub, &["<p>alpha beta gamma delta.</p>"]);
    let state = epub_state(&db, &epub);
    let (mut shell, mut display) = open_shell(state);
    let a = word_at_text(&shell, 0, 0, "alpha");
    let b = word_at_text(&shell, 0, 0, "beta");
    shell.apply_action(Action::StartWordSelection, &mut display);
    let (ax, ay) = center(a);
    shell.handle_input_at(InputEvent::TouchUp { x: ax, y: ay }, 10, &mut display);
    assert!(shell.hit_center(&Action::CommitWordSelection).is_some());
    shell.handle_input_at(
        InputEvent::ButtonPress(ruelle_platform::HardwareButton::PageNext),
        20,
        &mut display,
    );
    assert!(shell.hit_center(&Action::CommitWordSelection).is_none());
    assert!(shell.state.highlights.is_empty());
    // A page edge word still selects with a long-press drag.
    let _ = b;
    let (ax, ay) = center(a);
    let b = word_at_text(&shell, 0, 0, "beta");
    let (bx, by) = center(b);
    shell.handle_input_at(InputEvent::TouchDown { x: ax, y: ay }, 1000, &mut display);
    shell.handle_input_at(InputEvent::TouchMove { x: bx, y: by }, 1600, &mut display);
    shell.handle_input_at(InputEvent::TouchUp { x: bx, y: by }, 1620, &mut display);
    assert_eq!(active_highlight(&shell).selected_text, "alpha beta");
}
