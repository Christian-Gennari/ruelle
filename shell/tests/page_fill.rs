//! Full reader pages end at the bottom margin at every type size and line
//! spacing, with no strip of unused paper below the last line.

use ruelle_core::hyphenation::Language;
use ruelle_core::layout::parse::parse_chapter;
use ruelle_core::layout::RichDocument;
use ruelle_core::reader::{BookDocument, BookFormat, Chapter};
use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
use ruelle_shell::{Action, FontPack, Shell};
use std::sync::Arc;

struct TestDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
}

impl Display for TestDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }
    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
    fn flush(&mut self, _: Rect, _: RefreshMode) {}
}

impl TestDisplay {
    fn last_ink_row(&self) -> usize {
        let row_bytes = self.spec.width as usize * 4;
        self.pixels
            .chunks_exact(row_bytes)
            .rposition(|row| row.as_chunks::<4>().0.iter().any(|px| px[0] < 128))
            .expect("page has text")
    }
}

/// Prose paragraphs of many lengths, so widow and orphan rules apply often.
fn paragraphs() -> Vec<String> {
    let words: Vec<&str> = "he blames the wolf whenever his little room becomes too cramped for \
        him and refuses to acknowledge that at times the wolf is the best part of him while every \
        gentle and terrifying creature of the garden is living quietly inside the same old house"
        .split_whitespace()
        .collect();
    (0..60)
        .map(|p| {
            let n = 25 + (p * 37) % 140;
            let text: Vec<&str> = (0..n)
                .map(|i| words[(i * 7 + p * 5) % words.len()])
                .collect();
            format!("Paragraph {p} {}.", text.join(" "))
        })
        .collect()
}

fn document(rich: bool) -> BookDocument {
    if !rich {
        return BookDocument::from_paragraphs("Fill", "Tester", "One", paragraphs());
    }
    let body: String = paragraphs().iter().map(|p| format!("<p>{p}</p>")).collect();
    let html = format!("<html><body>{body}</body></html>");
    let parsed = parse_chapter(&html, "ch.xhtml", Some(Language::English), |_| None);
    let chapter = Chapter {
        index: 0,
        spine_index: 0,
        title: "One".into(),
        href: "ch.xhtml".into(),
        paragraphs: parsed.paragraphs,
    };
    BookDocument {
        title: "Fill".into(),
        author: "Tester".into(),
        format: BookFormat::Epub,
        file_key: String::new(),
        file_size: 0,
        chapters: vec![chapter],
        toc: vec![],
        pdf_page_map: vec![],
        rich: Some(Arc::new(RichDocument::new(
            vec![parsed.rich],
            Default::default(),
            None,
            Some(Language::English),
        ))),
    }
}

fn check_pages(rich: bool) {
    let doc = Arc::new(document(rich));
    for (font, line_height) in [(48.0f32, 1.30f32), (48.0, 1.48), (60.0, 1.40), (84.0, 1.48)] {
        let mut state = AppState::sample();
        state.highlights.clear();
        state.books[0].remote_percent = None;
        state.typography.font_size_px = font;
        state.typography.line_height = line_height;
        state.typography.margin_px = 48;
        state.books[0].document = doc.clone();
        state.books[0].repaginate(1072, 1448, &state.typography);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
        let spec = DeviceProfile::ClaraBw.spec();
        let mut display = TestDisplay {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
        };
        shell.apply_action(Action::OpenBook(0), &mut display);
        while shell.state.active_book().unwrap().current_page > 0 {
            shell.apply_action(Action::PrevPage, &mut display);
        }
        let total = shell.state.active_book().unwrap().total_pages;
        assert!(total > 5);
        let baseline = spec.height as f32 - 36.0 - font * 0.32;
        for page in 0..(total - 1).min(12) {
            assert_eq!(shell.state.active_book().unwrap().current_page, page);
            let ink = display.last_ink_row();
            assert!(
                ink as f32 >= baseline - 3.0 && ink <= spec.height as usize - 36,
                "rich={rich} font={font} spacing={line_height} page={page}: \
                 text ends at row {ink}, last baseline is {baseline}"
            );
            shell.apply_action(Action::NextPage, &mut display);
        }
    }
}

#[test]
fn full_epub_pages_end_at_the_bottom_margin() {
    check_pages(true);
}

#[test]
fn full_plain_text_pages_end_at_the_bottom_margin() {
    check_pages(false);
}
