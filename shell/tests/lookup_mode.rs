//! UI behavior of lookup mode: the calm persistent bottom strip, Go back,
//! Read from here + Undo, finished-book Read again confirmation, and the
//! one-time resume offer.

use ruelle_core::reader::{BookDocument, TypographySettings};
use ruelle_core::store::StoredProgress;
use ruelle_core::{AppState, LookupState, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, InputEvent, Rect, RefreshMode};
use ruelle_shell::{Action, FontPack, Shell};
use std::sync::Arc;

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

fn lookup_state(started_page: Option<usize>, finished: bool) -> AppState {
    let mut state = AppState::sample();
    state.screen = Screen::Library;
    state.books[0].remote_percent = None;
    let paragraphs: Vec<String> = (0..90)
        .map(|i| {
            format!(
                "Lookup paragraph {i}: turning pages while looking something up never loses the reader's place in this calm book."
            )
        })
        .collect();
    let doc =
        BookDocument::from_paragraphs("Meditations", "Marcus Aurelius", "Book IV", paragraphs);
    let typo: TypographySettings = state.typography.clone();
    {
        let book = &mut state.books[0];
        book.document = Arc::new(doc);
        book.pages = Arc::new(Vec::new());
        book.loaded = true;
        book.needs_download = false;
        book.open_failed = false;
        book.file_path = Some("/lookup-test.epub".into());
        book.repaginate(1072, 1448, &typo);
    }
    let total = state.books[0].total_pages;
    assert!(total >= 12);
    let book_id = state.books[0].id.clone();
    match started_page {
        Some(page) => {
            let page = page.min(total - 1);
            let p = state.books[0].pages[page].clone();
            let percent = if finished {
                100
            } else {
                ((page * 100) / (total - 1)).min(100) as u8
            };
            let prog = StoredProgress {
                book_id: book_id.clone(),
                locator: p.locator,
                chapter_index: p.chapter_index,
                page_index: page,
                total_pages: total,
                percent,
                updated_at: "2026-12-21T10:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: false,
                reopen_pending: false,
            };
            state.store.save_progress(&prog).unwrap();
            let status = if finished { "finished" } else { "reading" };
            state.store.set_book_status_only(&book_id, status).unwrap();
            let book = &mut state.books[0];
            book.current_page = page;
            book.percent = percent;
            book.chapter_title = p.chapter_title;
            book.saved_progress = Some(prog);
            book.reading_status = status.into();
        }
        None => {
            state.store.delete_progress(&book_id).unwrap();
            state
                .store
                .set_book_status_only(&book_id, "unread")
                .unwrap();
            let book = &mut state.books[0];
            book.current_page = 0;
            book.percent = 0;
            book.saved_progress = None;
            book.reading_status = "unread".into();
        }
    }
    state
}

/// Shell::new installs the real-font measurer and repaginates the synthetic
/// fixture. Make the stored saved progress agree with the repaginated page.
fn normalize_saved(shell: &mut Shell, finished: bool) -> StoredProgress {
    let book = &shell.state.books[0];
    let page = book.current_page;
    let total = book.total_pages;
    let rendered = book.pages[page].clone();
    let percent = if finished {
        100
    } else {
        ((page * 100) / (total - 1).max(1)).min(100) as u8
    };
    let book_id = book.id.clone();
    let prog = StoredProgress {
        book_id: book_id.clone(),
        locator: rendered.locator,
        chapter_index: rendered.chapter_index,
        page_index: page,
        total_pages: total,
        percent,
        updated_at: "2026-12-21T10:00:00Z".into(),
        remote_locator: None,
        remote_percent: None,
        remote_updated_at: None,
        dirty: false,
        reopen_pending: false,
    };
    shell.state.store.save_progress(&prog).unwrap();
    let status = if finished { "finished" } else { "reading" };
    shell
        .state
        .store
        .set_book_status_only(&book_id, status)
        .unwrap();
    let stored = shell.state.store.get_progress(&book_id).unwrap().unwrap();
    let book = &mut shell.state.books[0];
    book.current_page = page;
    book.percent = percent;
    book.chapter_title = rendered.chapter_title;
    book.saved_progress = Some(stored.clone());
    book.reading_status = status.into();
    stored
}

fn text_seen(shell: &Shell, needle: &str) -> bool {
    #[cfg(debug_assertions)]
    {
        shell
            .recorded_text_boxes()
            .iter()
            .any(|tb| tb.text.contains(needle))
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = (shell, needle);
        true
    }
}

fn tap_action(shell: &mut Shell, display: &mut TestDisplay, action: &Action) {
    let (x, y) = shell
        .hit_center(action)
        .unwrap_or_else(|| panic!("missing hit target {action:?}"));
    assert!(shell.handle_input(InputEvent::TouchUp { x, y }, display));
}

fn assert_strip_targets_are_clean(shell: &Shell, profile: DeviceProfile) {
    let spec = profile.spec();
    let min_tap = (108.0 * spec.dpi as f32 / 300.0).round() as u32;
    for (rect, action) in shell.hit_areas() {
        if matches!(
            action,
            Action::LookupGoBack
                | Action::LookupReadFromHere
                | Action::LookupReadAgain
                | Action::LookupConfirmReadAgain
                | Action::LookupCancelReadAgain
                | Action::PlaceMovedUndo
                | Action::ResumeOfferContinue
                | Action::ResumeOfferDismiss
        ) {
            assert!(
                rect.width >= min_tap && rect.height >= min_tap,
                "{action:?} too small: {rect:?}"
            );
            assert!(
                rect.x + rect.width <= spec.width && rect.y + rect.height <= spec.height,
                "{action:?} off screen: {rect:?}"
            );
        }
    }
}

#[test]
fn lookup_strip_go_back_and_read_from_here_with_undo() {
    let fonts = FontPack::load_default().expect("fonts");
    let mut shell = Shell::new(lookup_state(Some(5), false), fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.render(&mut display, RefreshMode::Full);
    let mut saved = normalize_saved(&mut shell, false);
    let saved_page = saved.page_index;
    shell.apply_action(Action::OpenBook(0), &mut display);
    let book_id = shell.state.books[0].id.clone();
    saved = shell.state.store.get_progress(&book_id).unwrap().unwrap();
    assert_eq!(saved.page_index, saved_page);
    assert!(!shell.state.lookup.active);

    assert!(shell.state.jump_to_page(saved_page + 4));
    shell.render(&mut display, RefreshMode::Full);
    assert!(shell.state.lookup.active);
    assert_eq!(shell.state.lookup.saved_page, Some(saved_page));
    assert!(shell.hit_center(&Action::LookupGoBack).is_some());
    assert!(shell.hit_center(&Action::LookupReadFromHere).is_some());
    // The old Back chip shares the same calm band without overlapping.
    assert!(shell.hit_center(&Action::JumpBack).is_some());
    assert!(shell.hit_center(&Action::DismissJumpBack).is_some());
    assert_strip_targets_are_clean(&shell, DeviceProfile::ClaraBw);
    assert!(
        text_seen(&shell, &format!("Your place: {}%", saved.percent)),
        "lookup strip shows the saved percent"
    );
    assert!(text_seen(&shell, "Go back"));
    assert!(text_seen(&shell, "Read from here"));
    assert_eq!(
        shell.state.store.get_progress(&book_id).unwrap().unwrap(),
        saved
    );
    assert!(shell.state.store.dirty_progress().unwrap().is_empty());

    // Tap margin of the strip: no page turn behind it.
    let page = shell.state.books[0].current_page;
    let spec = display.spec();
    assert!(shell.handle_input(
        InputEvent::TouchUp {
            x: 2,
            y: (spec.height as i32) - 20,
        },
        &mut display
    ));
    assert_eq!(shell.state.books[0].current_page, page);

    // Go back restores the exact saved place with zero progress writes.
    tap_action(&mut shell, &mut display, &Action::LookupGoBack);
    assert!(!shell.state.lookup.active);
    assert_eq!(shell.state.books[0].current_page, saved_page);
    let restored = shell.state.store.get_progress(&book_id).unwrap().unwrap();
    assert_eq!(restored.page_index, saved_page);
    assert_eq!(restored.locator, saved.locator);
    assert_eq!(restored.percent, saved.percent);
    assert!(!restored.dirty);
    assert_eq!(shell.state.active_book().unwrap().percent, saved.percent);

    // Read from here commits the lookup page and shows Place moved | Undo.
    assert!(shell.state.jump_to_page(saved_page + 5));
    shell.render(&mut display, RefreshMode::Full);
    tap_action(&mut shell, &mut display, &Action::LookupReadFromHere);
    assert!(!shell.state.lookup.active);
    assert!(shell.state.lookup.place_moved_undo.is_some());
    shell.render(&mut display, RefreshMode::Partial);
    assert!(shell.hit_center(&Action::PlaceMovedUndo).is_some());
    assert_strip_targets_are_clean(&shell, DeviceProfile::ClaraBw);
    assert!(text_seen(&shell, "Place moved"));
    assert!(text_seen(&shell, "Undo"));
    assert_eq!(
        shell
            .state
            .store
            .get_progress(&book_id)
            .unwrap()
            .unwrap()
            .page_index,
        saved_page + 5
    );

    tap_action(&mut shell, &mut display, &Action::PlaceMovedUndo);
    assert!(shell.state.lookup.place_moved_undo.is_none());
    assert_eq!(shell.state.books[0].current_page, saved_page);
    let undone = shell.state.store.get_progress(&book_id).unwrap().unwrap();
    assert_eq!(undone.page_index, saved_page);
    assert_eq!(undone.percent, saved.percent);
}

#[test]
fn sustained_lookup_emphasizes_read_from_here_and_shows_once_resume_offer() {
    let fonts = FontPack::load_default().expect("fonts");
    let mut shell = Shell::new(lookup_state(Some(5), false), fonts);
    let mut display = TestDisplay::new(DeviceProfile::LibraColour);
    shell.render(&mut display, RefreshMode::Full);
    let saved = normalize_saved(&mut shell, false);
    let saved_page = saved.page_index;
    shell.apply_action(Action::OpenBook(0), &mut display);
    let offer_page = saved_page + 8;
    assert!(shell.state.jump_to_page(saved_page + 3));
    for _ in 0..5 {
        shell.apply_action(Action::NextPage, &mut display);
    }
    assert!(shell.state.lookup.active);
    assert!(shell.state.lookup.emphasize_read_from_here);
    shell.render(&mut display, RefreshMode::Full);
    assert_strip_targets_are_clean(&shell, DeviceProfile::LibraColour);
    assert!(shell.hit_center(&Action::LookupReadFromHere).is_some());

    // Leave the reader from the library button: saved place is restored and
    // the once-only offer is stored locally.
    shell.apply_action(Action::OpenLibrary, &mut display);
    assert!(!shell.state.lookup.active);
    assert_eq!(shell.state.books[0].current_page, saved_page);
    let book_id = shell.state.books[0].id.clone();
    assert!(shell
        .state
        .store
        .get_kv(&format!("lookup_resume_offer:{book_id}"))
        .unwrap()
        .is_some());
    assert!(shell.state.store.dirty_progress().unwrap().is_empty());

    // Next open at the saved place shows Continue from p. 13? once.
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert_eq!(shell.state.books[0].current_page, saved_page);
    assert!(shell.state.lookup.resume_offer.is_some());
    assert!(shell.hit_center(&Action::ResumeOfferContinue).is_some());
    assert!(shell.hit_center(&Action::ResumeOfferDismiss).is_some());
    assert_strip_targets_are_clean(&shell, DeviceProfile::LibraColour);
    assert!(
        text_seen(&shell, &format!("Continue from p. {}?", offer_page + 1)),
        "resume offer names the lookup page"
    );
    assert!(text_seen(&shell, "Continue"));
    assert!(text_seen(&shell, "Dismiss"));

    // Dismiss stays at the saved place and the offer is gone next time.
    tap_action(&mut shell, &mut display, &Action::ResumeOfferDismiss);
    assert!(shell.state.lookup.resume_offer.is_none());
    assert_eq!(shell.state.books[0].current_page, saved_page);
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert!(shell.state.lookup.resume_offer.is_none());

    // Continue opens lookup at the offered location with the original place.
    shell
        .state
        .store
        .set_lookup_resume_offer(&ruelle_core::store::LookupResumeOffer {
            book_id: book_id.clone(),
            page_index: saved_page + 7,
            percent: 70,
            locator: None,
        })
        .unwrap();
    shell.apply_action(Action::OpenBook(0), &mut display);
    tap_action(&mut shell, &mut display, &Action::ResumeOfferContinue);
    assert!(shell.state.lookup.active);
    assert_eq!(shell.state.books[0].current_page, saved_page + 7);
    assert_eq!(shell.state.lookup.saved_page, Some(saved_page));
    assert_eq!(
        shell
            .state
            .store
            .get_progress(&book_id)
            .unwrap()
            .unwrap()
            .page_index,
        saved_page
    );
}

#[test]
fn finished_lookup_strip_read_again_confirmation_and_stays_finished() {
    let fonts = FontPack::load_default().expect("fonts");
    let mut shell = Shell::new(lookup_state(Some(5), true), fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.render(&mut display, RefreshMode::Full);
    let saved = normalize_saved(&mut shell, true);
    let saved_page = saved.page_index;
    let book_id = shell.state.books[0].id.clone();
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert!(shell.state.lookup.active && shell.state.lookup.finished);
    assert!(shell.hit_center(&Action::LookupReadAgain).is_some());
    assert!(shell.hit_center(&Action::LookupGoBack).is_none());
    assert_strip_targets_are_clean(&shell, DeviceProfile::ClaraBw);
    assert!(text_seen(&shell, "Finished"));
    assert!(text_seen(&shell, "Read again"));

    // Page turns keep finished mode and never save progress.
    shell.apply_action(Action::NextPage, &mut display);
    assert!(shell.state.lookup.active && shell.state.lookup.finished);
    assert_eq!(shell.state.books[0].reading_status, "finished");
    assert_eq!(
        shell.state.store.get_progress(&book_id).unwrap().unwrap(),
        saved
    );
    assert!(shell.state.store.dirty_progress().unwrap().is_empty());

    // Read again opens a clean confirmation overlay with Cancel / Read again.
    assert!(shell.state.jump_to_page(saved_page + 5));
    shell.render(&mut display, RefreshMode::Full);
    tap_action(&mut shell, &mut display, &Action::LookupReadAgain);
    assert!(shell.state.lookup.confirm_read_again);
    assert!(shell.hit_center(&Action::LookupCancelReadAgain).is_some());
    assert!(shell.hit_center(&Action::LookupConfirmReadAgain).is_some());
    assert_strip_targets_are_clean(&shell, DeviceProfile::ClaraBw);
    assert!(text_seen(&shell, "Read this book again?"));
    assert!(text_seen(&shell, "Cancel"));

    // Cancel keeps the book finished.
    tap_action(&mut shell, &mut display, &Action::LookupCancelReadAgain);
    assert!(!shell.state.lookup.confirm_read_again);
    assert!(shell.state.lookup.active && shell.state.lookup.finished);
    assert_eq!(
        shell
            .state
            .store
            .get_book(&book_id)
            .unwrap()
            .unwrap()
            .reading_status,
        "finished"
    );

    // Confirm clears Finished, saves the current page, and exits lookup.
    tap_action(&mut shell, &mut display, &Action::LookupReadAgain);
    tap_action(&mut shell, &mut display, &Action::LookupConfirmReadAgain);
    assert!(!shell.state.lookup.active);
    assert_eq!(shell.state.books[0].reading_status, "reading");
    let prog = shell.state.store.get_progress(&book_id).unwrap().unwrap();
    assert_eq!(prog.page_index, saved_page + 5);
    assert!(prog.dirty);
    assert!(prog.reopen_pending);
    assert_eq!(
        shell
            .state
            .store
            .get_book(&book_id)
            .unwrap()
            .unwrap()
            .reading_status,
        "reading"
    );
}

#[test]
fn lookup_state_strip_helpers() {
    let mut lookup = LookupState::default();
    assert!(!lookup.is_active());
    assert!(!lookup.has_strip());
    lookup.active = true;
    assert!(lookup.is_active());
    assert!(lookup.has_strip());
    let state = lookup_state(None, false);
    assert_eq!(state.lookup, LookupState::default());
}

#[test]
fn read_from_here_at_end_then_undo_restores_reading_status_in_sqlite() {
    let fonts = FontPack::load_default().expect("fonts");
    let mut shell = Shell::new(lookup_state(Some(5), false), fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.render(&mut display, RefreshMode::Full);
    let saved = normalize_saved(&mut shell, false);
    let saved_page = saved.page_index;
    let book_id = shell.state.books[0].id.clone();

    shell.apply_action(Action::OpenBook(0), &mut display);
    let last_page = shell.state.books[0].total_pages - 1;
    assert!(shell.state.jump_to_page(last_page));
    shell.render(&mut display, RefreshMode::Full);
    assert!(shell.state.lookup.active);

    // Committing "Read from here" at the last page marks the book finished in SQLite.
    tap_action(&mut shell, &mut display, &Action::LookupReadFromHere);
    assert!(!shell.state.lookup.active);
    assert_eq!(shell.state.books[0].reading_status, "finished");
    assert_eq!(
        shell
            .state
            .store
            .get_book(&book_id)
            .unwrap()
            .unwrap()
            .reading_status,
        "finished"
    );
    assert!(shell.state.lookup.place_moved_undo.is_some());

    // Undo must restore both the saved page AND the persisted reading status.
    tap_action(&mut shell, &mut display, &Action::PlaceMovedUndo);
    assert_eq!(shell.state.books[0].current_page, saved_page);
    assert_eq!(shell.state.books[0].reading_status, "reading");
    assert_eq!(
        shell
            .state
            .store
            .get_book(&book_id)
            .unwrap()
            .unwrap()
            .reading_status,
        "reading"
    );
    assert_eq!(
        shell
            .state
            .store
            .get_progress(&book_id)
            .unwrap()
            .unwrap()
            .page_index,
        saved_page
    );
}

#[test]
fn finished_book_keeps_lookup_strip_and_zero_writes_across_sleep() {
    let fonts = FontPack::load_default().expect("fonts");
    let mut shell = Shell::new(lookup_state(Some(5), true), fonts);
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.render(&mut display, RefreshMode::Full);
    let saved = normalize_saved(&mut shell, true);
    let saved_page = saved.page_index;
    let book_id = shell.state.books[0].id.clone();

    shell.apply_action(Action::OpenBook(0), &mut display);
    assert!(shell.state.lookup.active && shell.state.lookup.finished);
    assert!(shell.state.jump_to_page(saved_page + 4));
    shell.render(&mut display, RefreshMode::Full);

    // Sleep and wake while reading a finished book must keep lookup mode active.
    shell.state.leave_reader_for_sleep();
    shell.render(&mut display, RefreshMode::Full);
    assert!(shell.state.lookup.active && shell.state.lookup.finished);
    assert_eq!(shell.state.books[0].current_page, saved_page);
    assert!(shell.hit_center(&Action::LookupReadAgain).is_some());

    // Turning a page after wake must still write zero progress.
    shell.apply_action(Action::NextPage, &mut display);
    assert!(shell.state.lookup.active && shell.state.lookup.finished);
    assert_eq!(
        shell.state.store.get_progress(&book_id).unwrap().unwrap(),
        saved
    );
    assert!(shell.state.store.dirty_progress().unwrap().is_empty());
}
