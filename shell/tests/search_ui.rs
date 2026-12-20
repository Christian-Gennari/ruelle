use ruelle_core::reader::{BookDocument, Chapter, TocEntry};
use ruelle_core::{AppState, LibraryFilter, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, InputEvent, Rect, RefreshMode};
use ruelle_shell::{Action, FontPack, Shell};
use std::time::{Duration, Instant};

struct RecordingDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
    log: Vec<(Rect, RefreshMode)>,
}

impl RecordingDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
            log: Vec::new(),
        }
    }
}

impl Display for RecordingDisplay {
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

fn book_state(dark: bool, font_px: Option<f32>, many_quiet: bool) -> AppState {
    let mut state = AppState::sample();
    state.typography.night_mode = dark;
    if let Some(px) = font_px {
        state.typography.font_size_px = px;
    }
    let mut paragraphs: Vec<String> = Vec::new();
    if many_quiet {
        for i in 0..10 {
            paragraphs.push(format!(
                "Passage {i}: a quiet garden with quiet words and quiet light."
            ));
        }
    } else {
        paragraphs.push(
            "In the quiet garden we spoke of Friedrich Hölderlin and the café beside the Malmö harbour, where the ﬁne light fell across a page."
                .into(),
        );
        paragraphs.push(
            "It’s “quiet” here — a phrase with several words, 42 digits and punctuation (yes!)."
                .into(),
        );
        for i in 0..70 {
            paragraphs.push(format!(
                "Filler paragraph {i}: ordinary words without the target phrase on this page."
            ));
        }
        paragraphs.push("Near the end we find Straße and café together.".into());
    }
    let mut doc = BookDocument::from_paragraphs(
        "Meditations",
        "Marcus Aurelius",
        "Book IV — The Inner Citadel and the Long Road Home",
        paragraphs,
    );
    doc.chapters[0].title = "Book IV — The Inner Citadel and the Long Road Home".into();
    doc.chapters.push(Chapter {
        index: 1,
        spine_index: 1,
        title: "Later Letters".into(),
        href: "ch2.xhtml".into(),
        paragraphs: vec!["Quiet words in a later chapter too.".into()],
    });
    doc.toc.push(TocEntry {
        title: "Later Letters".into(),
        chapter_index: 1,
    });
    state.books[0].document = std::sync::Arc::new(doc);
    state.books[0].pages = std::sync::Arc::new(Vec::new());
    state.highlights.clear();
    state.active_highlight_index = None;
    state.annotation_sheet_open = false;
    state
}

fn tap(shell: &mut Shell, display: &mut RecordingDisplay, action: &Action) {
    let (x, y) = shell
        .hit_center(action)
        .unwrap_or_else(|| panic!("missing hit target {action:?}"));
    assert!(shell.handle_input(InputEvent::TouchUp { x, y }, display));
}

fn type_on_keyboard(shell: &mut Shell, display: &mut RecordingDisplay, text: &str) {
    for ch in text.chars() {
        tap(shell, display, &Action::KeyChar(ch));
    }
}

#[test]
fn typing_key_taps_keep_letters_redraw_small_and_handle_delete_space_clear_done() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let mut state = book_state(false, None, false);
    let mut holderlin = state.books[1].clone();
    holderlin.id = "b-holderlin".into();
    holderlin.title = "Café — L’État".into();
    holderlin.author = "Friedrich Hölderlin".into();
    state.books.push(holderlin);
    let mut shell = Shell::new(state, fonts);
    let mut display = RecordingDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenLibrary, &mut display);
    shell.apply_action(Action::ToggleLibrarySearch, &mut display);

    let full_area = shell.state.viewport_w as u64 * shell.state.viewport_h as u64;
    display.log.clear();
    type_on_keyboard(&mut shell, &mut display, "cafe");
    assert_eq!(shell.state.library_search_query, "cafe");
    assert_eq!(shell.state.filtered_books().len(), 1);
    assert_eq!(shell.state.filtered_books()[0].1.title, "Café — L’État");
    for (rect, mode) in &display.log {
        assert_eq!(
            *mode,
            RefreshMode::Partial,
            "typing must use a clean partial refresh"
        );
        assert!(
            rect.width as u64 * rect.height as u64 <= full_area,
            "typing must not flush the whole screen"
        );
    }
    // The last key only changed the query field and the count/results region.
    let last = display.log.last().unwrap();
    assert!(
        last.0.width as u64 * (last.0.height as u64) < full_area,
        "key tap flushed the whole screen: {:?}",
        last.0
    );

    tap(&mut shell, &mut display, &Action::KeyChar(' '));
    assert_eq!(shell.state.library_search_query, "cafe ");
    tap(&mut shell, &mut display, &Action::KeyBackspace);
    assert_eq!(shell.state.library_search_query, "cafe");
    tap(&mut shell, &mut display, &Action::KeyBackspace);
    assert_eq!(shell.state.library_search_query, "caf");
    tap(&mut shell, &mut display, &Action::ClearLibrarySearch);
    assert_eq!(shell.state.library_search_query, "");
    tap(&mut shell, &mut display, &Action::CloseLibrarySearch);
    assert!(!shell.state.library_search_open);

    // Book search: rapid taps on the on-screen keyboard keep every letter.
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::OpenBookSearch, &mut display);
    display.log.clear();
    type_on_keyboard(&mut shell, &mut display, "quiet ");
    assert_eq!(shell.state.book_search_query, "quiet ");
    assert!(shell.state.book_search_results.total_hits > 0);
    assert!(display
        .log
        .iter()
        .all(|(_, mode)| *mode == RefreshMode::Partial));
    tap(&mut shell, &mut display, &Action::KeyBackspace);
    assert_eq!(shell.state.book_search_query, "quiet");
    tap(&mut shell, &mut display, &Action::ClearBookSearch);
    assert_eq!(shell.state.book_search_query, "");
    assert!(shell.state.book_search_results.total_hits == 0);
    type_on_keyboard(&mut shell, &mut display, "quiet");
    assert_eq!(shell.state.book_search_query, "quiet");
}

#[test]
fn book_search_results_page_and_open_exact_page_with_marker_in_all_modes() {
    for (dark, font_px) in [(false, None), (true, None), (false, Some(84.0))] {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(book_state(dark, font_px, false), fonts);
        let mut display = RecordingDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let before_page = shell.state.active_book().unwrap().current_page;
        shell.apply_action(Action::OpenBookSearch, &mut display);
        type_on_keyboard(&mut shell, &mut display, "strasse");
        let res = shell.state.book_search_results.clone();
        assert_eq!(res.total_hits, 1, "dark={dark} font={font_px:?}");
        let hit = &res.hits[0];
        assert_eq!(hit.excerpt_match, "Straße");
        assert_eq!(
            hit.chapter_title,
            "Book IV — The Inner Citadel and the Long Road Home"
        );
        assert!(hit.char_end > hit.char_offset + 5);
        let hit_page = hit.page_index;
        assert!(hit_page > 0, "expected later page, got {hit_page}");

        // The row renders with its chapter, page and marked snippet.
        assert!(shell.hit_center(&Action::SelectBookSearchHit(0)).is_some());
        tap(&mut shell, &mut display, &Action::SelectBookSearchHit(0));
        assert_eq!(shell.state.screen, Screen::Reader);
        assert_eq!(shell.state.active_book().unwrap().current_page, hit_page);
        let marker = shell
            .state
            .book_search_marker
            .expect("search marker set after opening hit");
        assert_eq!(marker.chapter_index, hit.chapter_index);
        assert_eq!(marker.paragraph_index, hit.paragraph_index);
        assert_eq!(marker.start_char, hit.char_offset);
        assert_eq!(marker.end_char, hit.char_end);
        let with_marker = shell.rendered_frame().expect("frame").to_vec();
        // The marker is visibly drawn on the opened page.
        shell.state.book_search_marker = None;
        shell.render(&mut display, RefreshMode::Full);
        assert_ne!(
            with_marker,
            shell.rendered_frame().expect("frame"),
            "search match must be marked on the page (dark={dark}, font={font_px:?})"
        );

        // Back returns to the place the search started, keeping query and page.
        shell.state.book_search_marker = Some(marker);
        shell.apply_action(Action::OpenBookSearch, &mut display);
        assert_eq!(shell.state.book_search_query, "strasse");
        assert_eq!(
            shell.state.book_search_results.hits[0].char_offset,
            hit.char_offset
        );
        shell.apply_action(Action::CloseBookSearch, &mut display);
        assert_eq!(shell.state.screen, Screen::Reader);
        assert_eq!(shell.state.active_book().unwrap().current_page, hit_page);
        // Tapping the reader Back chip returns to the page search started on.
        assert_eq!(
            shell.state.active_book().unwrap().jump_back_page,
            Some(before_page)
        );
        shell.apply_action(Action::JumpBack, &mut display);
        assert_eq!(shell.state.active_book().unwrap().current_page, before_page);
    }
}

#[test]
fn book_search_matches_after_large_text_repagination() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let mut shell = Shell::new(book_state(false, None, false), fonts);
    let mut display = RecordingDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::OpenBookSearch, &mut display);
    type_on_keyboard(&mut shell, &mut display, "strasse");
    let normal_page = shell.state.book_search_results.hits[0].page_index;
    assert!(normal_page > 0);
    shell.apply_action(Action::CloseBookSearch, &mut display);
    shell.apply_action(Action::SetFontSizeStop(12), &mut display);
    assert_eq!(shell.state.typography.font_size_px, 84.0);
    shell.apply_action(Action::OpenBookSearch, &mut display);
    assert_eq!(shell.state.book_search_results.query, "strasse");
    assert_eq!(shell.state.book_search_results.total_hits, 1);
    let large_page = shell.state.book_search_results.hits[0].page_index;
    assert_ne!(large_page, normal_page);
    tap(&mut shell, &mut display, &Action::SelectBookSearchHit(0));
    assert_eq!(shell.state.active_book().unwrap().current_page, large_page);
    assert!(shell.state.book_search_marker.is_some());
}

#[test]
fn book_search_keeps_query_and_result_page_across_close_and_reopen() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let mut shell = Shell::new(book_state(false, None, true), fonts);
    let mut display = RecordingDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    let reader_page = shell.state.active_book().unwrap().current_page;
    shell.apply_action(Action::OpenBookSearch, &mut display);
    type_on_keyboard(&mut shell, &mut display, "quiet");
    let total = shell.state.book_search_results.total_hits;
    assert!(total >= 20, "expected paged results, got {total}");
    assert!(shell.hit_center(&Action::BookSearchNextPage).is_some());
    tap(&mut shell, &mut display, &Action::BookSearchNextPage);
    assert_eq!(shell.state.book_search_page, 1);
    let page_one_hits: Vec<_> = shell
        .state
        .book_search_results
        .hits
        .iter()
        .map(|h| (h.chapter_index, h.paragraph_index, h.char_offset))
        .collect();
    shell.apply_action(Action::CloseBookSearch, &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);
    assert_eq!(shell.state.active_book().unwrap().current_page, reader_page);
    shell.apply_action(Action::OpenBookSearch, &mut display);
    assert_eq!(shell.state.book_search_query, "quiet");
    assert_eq!(shell.state.book_search_page, 1);
    let reopened: Vec<_> = shell
        .state
        .book_search_results
        .hits
        .iter()
        .map(|h| (h.chapter_index, h.paragraph_index, h.char_offset))
        .collect();
    assert_eq!(reopened, page_one_hits);
}

#[test]
fn library_search_folds_titles_and_copes_with_very_long_queries() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let mut state = book_state(false, None, false);
    let mut a = state.books[1].clone();
    a.id = "b-cafe".into();
    a.title = "Café — L’État".into();
    a.author = "Søren Kierkegaard".into();
    state.books.push(a);
    let mut b = state.books[1].clone();
    b.id = "b-malmo".into();
    b.title = "Malmö – Größe".into();
    b.author = "Anon".into();
    b.percent = 0;
    b.reading_status = "unread".into();
    state.books.push(b);
    let mut shell = Shell::new(state, fonts);
    let mut display = RecordingDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenLibrary, &mut display);
    shell.apply_action(Action::ToggleLibrarySearch, &mut display);
    type_on_keyboard(&mut shell, &mut display, "cafe");
    assert_eq!(shell.state.filtered_books().len(), 1);
    assert_eq!(shell.state.filtered_books()[0].1.id, "b-cafe");
    shell.apply_action(Action::ClearLibrarySearch, &mut display);
    // Straight and curly quotes match each other.
    shell.state.library_search_query = "l'etat".into();
    shell.render(&mut display, RefreshMode::Partial);
    assert_eq!(shell.state.filtered_books().len(), 1);
    assert_eq!(shell.state.filtered_books()[0].1.id, "b-cafe");
    shell.state.library_search_query = "l’état".into();
    shell.render(&mut display, RefreshMode::Partial);
    assert_eq!(shell.state.filtered_books().len(), 1);
    shell.apply_action(Action::ClearLibrarySearch, &mut display);
    type_on_keyboard(&mut shell, &mut display, "malmo");
    assert_eq!(shell.state.filtered_books().len(), 1);
    assert_eq!(shell.state.filtered_books()[0].1.id, "b-malmo");
    shell.apply_action(Action::ClearLibrarySearch, &mut display);

    // Very long queries render without overflow/O(n^2) work in both searches.
    let long_query = "quiet ".repeat(2000);
    shell.state.library_search_query = long_query.clone();
    shell.render(&mut display, RefreshMode::Full);
    assert!(shell.state.filtered_books().is_empty());
    shell.apply_action(Action::ClearLibrarySearch, &mut display);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::OpenBookSearch, &mut display);
    shell.state.book_search_query = long_query;
    shell.apply_action(Action::ClearBookSearch, &mut display);
    shell.state.book_search_query = "a".repeat(10_000);
    let start = Instant::now();
    shell.state.run_book_search();
    shell.render(&mut display, RefreshMode::Partial);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "long query took too long: {:?}",
        start.elapsed()
    );
    assert!(shell.state.book_search_results.total_hits == 0);
    // Search filter tabs still apply to searched books.
    shell.apply_action(Action::OpenLibrary, &mut display);
    shell.apply_action(Action::ToggleLibrarySearch, &mut display);
    shell.state.library_search_query = "malmo".into();
    shell.apply_action(
        Action::SetLibraryFilter(LibraryFilter::Reading),
        &mut display,
    );
    assert!(shell.state.filtered_books().is_empty());
    shell.apply_action(Action::SetLibraryFilter(LibraryFilter::All), &mut display);
    assert_eq!(shell.state.filtered_books().len(), 1);
}

#[test]
fn large_book_typing_stays_responsive_and_leaving_cancels_background_search() {
    let fonts = FontPack::load_default().expect("fonts embedded");
    let para = "Prince Andrei looked up at the lofty infinite sky above Austerlitz while the smoke drifted quietly over the field and the garden stayed quiet. ".repeat(110);
    let mut chapters = Vec::new();
    let mut total = 0usize;
    for ch in 0..22 {
        let mut paragraphs = Vec::new();
        for p in 0..50 {
            let text = if ch == 12 && p == 20 {
                "Natasha stood by the window listening to Friedrich Hölderlin in the moonlight."
                    .to_string()
            } else {
                para.clone()
            };
            total += text.len();
            paragraphs.push(text);
        }
        chapters.push(Chapter {
            index: ch,
            spine_index: ch,
            title: format!("Book {}", ch + 1),
            href: format!("ch{ch}.xhtml"),
            paragraphs,
        });
    }
    assert!(total > 4_000_000, "fixture is {total} bytes");
    let mut state = AppState::sample();
    let mut doc = BookDocument::from_paragraphs("Large", "Author", "Chapter", Vec::new());
    doc.chapters = chapters;
    state.books[0].document = std::sync::Arc::new(doc);
    state.books[0].pages = std::sync::Arc::new(Vec::new());
    state.annotation_sheet_open = false;
    let mut shell = Shell::new(state, fonts);
    let mut display = RecordingDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::OpenBookSearch, &mut display);

    let start = Instant::now();
    type_on_keyboard(&mut shell, &mut display, "quietly");
    assert!(
        start.elapsed() < Duration::from_millis(800),
        "five fast key taps blocked for {:?}",
        start.elapsed()
    );
    assert_eq!(shell.state.book_search_query, "quietly");
    assert!(shell.state.has_pending_search() || !shell.state.book_search_results.hits.is_empty());
    let wait = Instant::now();
    while shell.state.has_pending_search() {
        shell.poll_background(&mut display);
        if wait.elapsed() > Duration::from_secs(20) {
            panic!("background search timed out");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shell.state.book_search_results.query, "quietly");
    assert!(shell.state.book_search_results.total_hits > 1000);
    assert_eq!(shell.state.book_search_results.hits.len(), 250);
    assert!(shell.state.book_search_results.hits.windows(2).all(|p| (
        p[0].chapter_index,
        p[0].paragraph_index,
        p[0].char_offset
    ) < (
        p[1].chapter_index,
        p[1].paragraph_index,
        p[1].char_offset
    )));

    // Typing again cancels the old run and leaving the screen cancels it too.
    tap(&mut shell, &mut display, &Action::ClearBookSearch);
    type_on_keyboard(&mut shell, &mut display, "holderlin");
    assert!(shell.state.has_pending_search());
    tap(&mut shell, &mut display, &Action::CloseBookSearch);
    assert!(!shell.state.has_pending_search());
    assert!(!shell.state.book_search_pending);
    assert_eq!(shell.state.book_search_query, "holderlin");
    shell.apply_action(Action::OpenBookSearch, &mut display);
    let wait = Instant::now();
    while shell.state.has_pending_search() {
        shell.poll_background(&mut display);
        if wait.elapsed() > Duration::from_secs(20) {
            panic!("background search timed out after reopen");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shell.state.book_search_results.total_hits, 1);
    assert_eq!(shell.state.book_search_results.query, "holderlin");
}
