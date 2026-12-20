use ruelle_core::hyphenation::Language;
use ruelle_core::layout::parse::parse_chapter;
use ruelle_core::layout::RichDocument;
use ruelle_core::reader::{BookDocument, Chapter, TocEntry};
use ruelle_core::{AppState, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, InputEvent, Rect, RefreshMode};
use ruelle_shell::{Action, FontPack, Shell};
use std::collections::HashMap;
use std::sync::Arc;

struct TestDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
    log: Vec<(Rect, RefreshMode)>,
}

impl TestDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
            log: Vec::new(),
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

    fn flush(&mut self, rect: Rect, mode: RefreshMode) {
        self.log.push((rect, mode));
    }
}

fn linked_book_state() -> (AppState, usize, usize, usize) {
    let mut body =
        String::from("<html><body><h1>Chapter One</h1><p>Opening words before the reference.</p>");
    for i in 0..60 {
        body.push_str(&format!(
            "<p>Filler paragraph {i}: ordinary words that keep the chapter moving across pages.</p>"
        ));
    }
    body.push_str(
        "<p>When we began this work<a id=\"ref-preface-s1\" class=\"noteref\" href=\"notes.xhtml#star-note-1\"><sup>*</sup></a> we hoped to present the whole book.</p>",
    );
    for i in 60..110 {
        body.push_str(&format!(
            "<p>Later paragraph {i}: more ordinary words after the reference.</p>"
        ));
    }
    body.push_str("</body></html>");
    let ch1 = parse_chapter(&body, "OEBPS/ch1.xhtml", Some(Language::English), |_| None);

    let mut notes = String::from("<html><body><h1>Notes</h1>");
    notes.push_str(
        "<p id=\"star-note-1\">* A note body for the first reference. <a class=\"backref\" href=\"ch1.xhtml#ref-preface-s1\">Back</a></p>",
    );
    for i in 0..30 {
        notes.push_str(&format!(
            "<p>Note filler {i}: another note in the back matter.</p>"
        ));
    }
    notes.push_str("</body></html>");
    let ch2 = parse_chapter(&notes, "OEBPS/notes.xhtml", Some(Language::English), |_| {
        None
    });

    let link_para = ch1
        .paragraphs
        .iter()
        .position(|p| p.contains("we hoped to present"))
        .expect("paragraph with the note reference");
    let link_char = ch1.paragraphs[link_para]
        .chars()
        .position(|c| c == '*')
        .expect("asterisk in note reference");
    let note_para = ch2
        .paragraphs
        .iter()
        .position(|p| p.starts_with("* A note body"))
        .expect("note paragraph");

    let mut doc =
        BookDocument::from_paragraphs("Linked Book", "Author", "Chapter One", ch1.paragraphs);
    doc.chapters[0].href = "ch1.xhtml".into();
    doc.chapters.push(Chapter {
        index: 1,
        spine_index: 1,
        title: "Notes".into(),
        href: "notes.xhtml".into(),
        paragraphs: ch2.paragraphs,
    });
    doc.toc.push(TocEntry {
        title: "Notes".into(),
        chapter_index: 1,
    });
    doc.rich = Some(Arc::new(RichDocument::new(
        vec![ch1.rich, ch2.rich],
        HashMap::new(),
        None,
        Some(Language::English),
    )));

    let mut state = AppState::sample();
    state.books[0].document = Arc::new(doc);
    state.books[0].pages = Arc::new(Vec::new());
    state.books[0].current_page = 0;
    state.highlights.clear();
    state.annotation_sheet_open = false;
    (state, link_para, link_char, note_para)
}

#[test]
fn tapping_a_note_reference_opens_its_note_and_back_returns_to_the_page() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let (state, link_para, link_char, note_para) = linked_book_state();
    let mut shell = Shell::new(state, fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);

    let (link_page, note_page) = {
        let book = shell.state.active_book().unwrap();
        (
            book.page_for_position(0, link_para, link_char)
                .expect("page with the reference"),
            book.page_for_position(1, note_para, 0)
                .expect("page with the note"),
        )
    };
    assert!(
        note_page >= link_page + 3,
        "links need a visible back jump: reference p{link_page}, note p{note_page}"
    );

    assert!(shell.state.jump_to_page(link_page));
    shell.render(&mut display, RefreshMode::Full);
    let follow_note = Action::FollowLink {
        chapter_index: 1,
        paragraph_index: note_para,
        char_offset: 0,
    };
    let (x, y) = shell
        .hit_center(&follow_note)
        .expect("note reference is tappable on the page");
    display.log.clear();
    assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
    assert_eq!(shell.state.active_book().unwrap().current_page, note_page);
    assert_eq!(
        shell.state.active_book().unwrap().jump_back_page,
        Some(link_page)
    );
    assert!(display
        .log
        .iter()
        .any(|(_, mode)| *mode == RefreshMode::Full));

    let follow_back = Action::FollowLink {
        chapter_index: 0,
        paragraph_index: link_para,
        char_offset: link_char,
    };
    let (x, y) = shell
        .hit_center(&follow_back)
        .expect("back link is tappable on the notes page");
    assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
    assert_eq!(shell.state.active_book().unwrap().current_page, link_page);
    assert_eq!(
        shell.state.active_book().unwrap().jump_back_page,
        Some(note_page)
    );
}

#[test]
fn external_links_are_not_registered_as_tap_targets() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let parsed = parse_chapter(
        "<html><body><p>Read <a href=\"https://example.com\">online</a> now.</p></body></html>",
        "ch.xhtml",
        Some(Language::English),
        |_| None,
    );
    assert_eq!(parsed.rich.paragraphs[0].links().len(), 1);
    assert_eq!(parsed.rich.paragraphs[0].links()[0].target, None);
    let mut doc = BookDocument::from_paragraphs("External", "Author", "Chapter", parsed.paragraphs);
    let rich = RichDocument::new(vec![parsed.rich], HashMap::new(), None, None);
    assert_eq!(rich.chapters[0].paragraphs[0].links()[0].target, None);
    doc.rich = Some(Arc::new(rich));
    let mut state = AppState::sample();
    state.books[0].document = Arc::new(doc);
    state.books[0].pages = Arc::new(Vec::new());
    state.highlights.clear();
    state.annotation_sheet_open = false;
    let mut shell = Shell::new(state, fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.render(&mut display, RefreshMode::Full);
    assert!(!shell
        .hit_areas()
        .iter()
        .any(|(_, action)| matches!(action, Action::FollowLink { .. })));
}
