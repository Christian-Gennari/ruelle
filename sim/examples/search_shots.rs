//! Deterministic before/after screenshots for library and in-book search.
//! Usage: `ruelle-sim` example `search_shots <out-dir>`.

use ruelle_core::reader::TocEntry;
use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, RefreshMode};
use ruelle_shell::{Action, FontPack, Shell};
use ruelle_sim::SimDisplay;
use std::path::PathBuf;

const LONG_TITLE: &str = "Η Νέμεση της Ιστορίας και το Τέλος της Ουτοπίας: Το Μεγάλο Ταξίδι";
const LONG_CHAPTER: &str = "Book IV — The Inner Citadel and the Long Road Home";

fn add_book(state: &mut AppState, id: &str, title: &str, author: &str, percent: u8) {
    let mut book = state.books[0].clone();
    book.id = id.into();
    book.work_id = None;
    book.title = title.into();
    book.author = author.into();
    book.percent = percent;
    book.current_page = 0;
    book.loaded = true;
    book.needs_download = false;
    book.has_file = true;
    book.file_path = None;
    book.last_opened_at = "2026-12-06T12:10:00Z".into();
    let doc = ruelle_core::reader::BookDocument::from_paragraphs(
        title,
        author,
        title,
        vec![format!("A quiet shelf entry for {title} by {author}.")],
    );
    book.document = std::sync::Arc::new(doc);
    book.pages = std::sync::Arc::new(Vec::new());
    state.books.push(book);
}

fn reading_state(dark: bool, font_px: Option<f32>, many_results: bool) -> AppState {
    let mut state = AppState::sample();
    state.typography.night_mode = dark;
    if let Some(px) = font_px {
        state.typography.font_size_px = px;
    }
    add_book(
        &mut state,
        "b-cafe",
        "Café und Stille: Malmö – Größe",
        "Søren Aabye Kierkegaard",
        12,
    );
    add_book(
        &mut state,
        "b-quiet",
        "The Quiet Practice of Attention and a Very Long Subtitle That Keeps Going",
        "Friedrich Hölderlin",
        44,
    );
    add_book(&mut state, "b-long", LONG_TITLE, "Ελευθέριος Βενιζέλος", 0);

    {
        let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
        doc.chapters[0].title = LONG_CHAPTER.into();
        doc.toc[0].title = LONG_CHAPTER.into();
        if many_results {
            let mut paras = Vec::new();
            for i in 0..50 {
                paras.push(format!("Passage {i}: ",) + &"quiet words in the garden ".repeat(100));
            }
            doc.chapters[0].paragraphs = paras;
        } else {
            doc.chapters[0].paragraphs = vec![
                "In the quiet garden we spoke of Friedrich Hölderlin and the café beside the Malmö harbour, where the ﬁne light fell across a page."
                    .into(),
                "It’s “quiet” here — a phrase with several words, 42 digits and punctuation (yes!).".into(),
                "Another quiet passage with enough words to wrap over several lines so the result excerpt has a clear marked match in the middle of the snippet."
                    .into(),
            ];
        }
        doc.chapters.truncate(1);
        doc.toc.truncate(1);
        doc.toc.push(TocEntry {
            title: LONG_CHAPTER.into(),
            chapter_index: 0,
        });
    }
    state.repaginate_all();
    state
}

fn fresh(dark: bool) -> Shell {
    Shell::new(
        reading_state(dark, None, false),
        FontPack::load_default().expect("fonts"),
    )
}

fn type_query(shell: &mut Shell, display: &mut SimDisplay, query: &str) {
    for ch in query.chars() {
        shell.apply_action(Action::KeyChar(ch), display);
    }
}

fn main() {
    let out = PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "out/search/before".into()),
    );
    std::fs::create_dir_all(&out).expect("create out dir");
    let save = |d: &SimDisplay, name: &str| {
        d.save_png(&out.join(name)).expect("save png");
    };
    let profile = DeviceProfile::ClaraBw;

    // Library search: light, dark, no results.
    for (dark, name) in [(false, "light.png"), (true, "dark.png")] {
        let mut d = SimDisplay::new(profile);
        let mut s = fresh(dark);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(Action::ToggleLibrarySearch, &mut d);
        type_query(&mut s, &mut d, "quiet");
        save(&d, name);
    }
    {
        let mut d = SimDisplay::new(profile);
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(Action::ToggleLibrarySearch, &mut d);
        type_query(&mut s, &mut d, "zzzz");
        save(&d, "no-results.png");
    }

    // In-book search: normal results, dark, no results.
    for (dark, name) in [(false, "in-book-results.png"), (true, "in-book-dark.png")] {
        let mut d = SimDisplay::new(profile);
        let mut s = fresh(dark);
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        type_query(&mut s, &mut d, "quiet");
        save(&d, name);
    }
    {
        let mut d = SimDisplay::new(profile);
        let mut s = fresh(false);
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        type_query(&mut s, &mut d, "zzzz");
        save(&d, "in-book-no-results.png");
    }

    // Many results: 5,000 matches in the book.
    {
        let mut d = SimDisplay::new(profile);
        let mut s = Shell::new(
            reading_state(false, None, true),
            FontPack::load_default().expect("fonts"),
        );
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        type_query(&mut s, &mut d, "quiet");
        save(&d, "many-results.png");
    }

    // Large reader text size with the opened search match marked on the page.
    {
        let mut d = SimDisplay::new(profile);
        let mut state = reading_state(false, Some(84.0), false);
        state.highlights.clear();
        state.active_highlight_index = None;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        type_query(&mut s, &mut d, "Holderlin");
        s.apply_action(Action::SelectBookSearchHit(0), &mut d);
        s.render(&mut d, RefreshMode::Full);
        save(&d, "large-text.png");
    }

    // Reader page with the opened match marked (normal text size).
    {
        let mut d = SimDisplay::new(profile);
        let mut state = reading_state(false, None, false);
        state.highlights.clear();
        state.active_highlight_index = None;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        type_query(&mut s, &mut d, "cafe");
        s.apply_action(Action::SelectBookSearchHit(0), &mut d);
        s.render(&mut d, RefreshMode::Full);
        save(&d, "marked-match.png");
    }

    println!("wrote search screenshots to {}", out.display());
}
