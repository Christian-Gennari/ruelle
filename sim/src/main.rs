//! `ruelle-sim` CLI: renders the Ruelle OS visual tour across Kobo device
//! profiles (`clara-bw`, `libra-2`, `libra-colour`, `elipsa-2e`) for fast
//! headless verification & screenshot inspection.

use ruelle_core::reader::BookFormat;
use ruelle_core::text_edit::CaretMove;
use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, Display, InputEvent, RefreshMode};
use ruelle_protocol::{HighlightColour, SyncSummaryDto};
use ruelle_shell::{Action, FontPack, Shell};
use ruelle_sim::SimDisplay;
use std::path::PathBuf;

fn library_fixture_state() -> AppState {
    let mut state = AppState::sample();
    // Long author that needs a second line on a shelf cover.
    state.books[1].author = "Michel Eyquem de Montaigne".into();

    let template = state.books[0].clone();
    let seed = [
        (
            "b-uncontrollability",
            "Uncontrollability",
            "Hannah Arendt",
            17u8,
            "2026-12-06T12:09:00Z",
        ),
        (
            "b-postmodern-ethics",
            "Postmodern Ethics",
            "Zygmunt Bauman",
            0u8,
            "2026-12-06T12:08:00Z",
        ),
        (
            "b-data-intensive",
            "Data-Intensive Systems",
            "Martin Kleppmann",
            22u8,
            "2026-12-06T12:07:00Z",
        ),
    ];
    for (id, title, author, percent, opened_at) in seed {
        let mut book = template.clone();
        let is_pdf = id == "b-postmodern-ethics";
        let work_id = is_pdf.then(|| "w-postmodern-ethics".to_string());
        book.id = id.into();
        book.title = title.into();
        book.author = author.into();
        book.percent = percent;
        book.last_opened_at = opened_at.into();
        book.work_id = work_id.clone();
        if is_pdf {
            book.format = BookFormat::Pdf;
        }
        let ext = if is_pdf { "pdf" } else { "epub" };
        book.file_path = Some(format!("/mnt/onboard/books/{id}.{ext}"));
        state
            .store
            .upsert_book(&ruelle_core::store::StoredBook {
                id: id.into(),
                title: title.into(),
                author: author.into(),
                format: ext.into(),
                file_path: book.file_path.clone(),
                file_sha256: format!("sha-{id}"),
                file_size: book.file_size,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "unread".into(),
                updated_at: opened_at.into(),
                deleted: false,
                work_id: work_id.clone(),
                has_file: true,
            })
            .expect("seed fixture book");
        state.books.push(book);
    }

    // Same work as the local PDF above, but only in Nostos until downloaded.
    let mut remote_edition = template.clone();
    remote_edition.id = "b-postmodern-ethics-epub".into();
    remote_edition.title = "Postmodern Ethics".into();
    remote_edition.author = "Zygmunt Bauman".into();
    remote_edition.format = BookFormat::Epub;
    remote_edition.work_id = Some("w-postmodern-ethics".into());
    remote_edition.file_path = None;
    remote_edition.needs_download = true;
    remote_edition.loaded = false;
    remote_edition.percent = 0;
    remote_edition.remote_percent = None;
    remote_edition.reading_status = "unread".into();
    remote_edition.last_opened_at = "2026-12-06T12:08:00Z".into();
    remote_edition.chapter_title = "In Nostos".into();
    state
        .store
        .upsert_book(&ruelle_core::store::StoredBook {
            id: "b-postmodern-ethics-epub".into(),
            title: "Postmodern Ethics".into(),
            author: "Zygmunt Bauman".into(),
            format: "epub".into(),
            file_path: None,
            file_sha256: "sha-b-postmodern-ethics-epub".into(),
            file_size: remote_edition.file_size,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "unread".into(),
            updated_at: "2026-12-06T12:08:00Z".into(),
            deleted: false,
            work_id: Some("w-postmodern-ethics".into()),
            has_file: true,
        })
        .expect("seed remote edition");
    state.books.push(remote_edition);

    // A Nostos-only book that is not on the Kobo yet, so the shelf shows
    // the cloud status label instead of a progress rule.
    let mut remote_only = template;
    remote_only.id = "nostos-hyperion".into();
    remote_only.title = "Hyperion".into();
    remote_only.author = "Friedrich Hölderlin".into();
    remote_only.file_path = None;
    remote_only.needs_download = true;
    remote_only.loaded = false;
    remote_only.percent = 43;
    remote_only.remote_percent = Some(43);
    remote_only.reading_status = "reading".into();
    remote_only.last_opened_at = "2026-12-06T12:06:00Z".into();
    remote_only.chapter_title = "In Nostos".into();
    state
        .store
        .upsert_book(&ruelle_core::store::StoredBook {
            id: "nostos-hyperion".into(),
            title: "Hyperion".into(),
            author: "Friedrich Hölderlin".into(),
            format: "epub".into(),
            file_path: None,
            file_sha256: "sha-nostos-hyperion".into(),
            file_size: remote_only.file_size,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-06T12:06:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .expect("seed Nostos-only book");
    state.books.push(remote_only);

    state
}

/// Supplemental named screenshots: every screen in light and dark mode,
/// confirmation and Sync states, and the changed error/USB/menu screens.
fn extra_tour(out_dir: &std::path::Path, profile: DeviceProfile) {
    let mut d = SimDisplay::new(profile);
    let shot = |d: &SimDisplay, name: &str| {
        d.save_png(&out_dir.join(name)).expect("save screenshot");
    };
    let fresh = |dark: bool| -> Shell {
        let mut state = library_fixture_state();
        if dark {
            state.typography.night_mode = true;
        }
        Shell::new(state, FontPack::load_default().expect("fonts"))
    };

    // Light: every screen.
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "library.png");
        s.state.set_status("Opening Meditations…");
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "library-message.png");
        s.state.clear_status();
        s.apply_action(Action::ToggleLibrarySearch, &mut d);
        for ch in "med".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "library-search.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(
            Action::SetLibraryFilter(ruelle_core::LibraryFilter::Reading),
            &mut d,
        );
        shot(&d, "library-filter.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(Action::OpenTopics, &mut d);
        shot(&d, "topics.png");
        s.apply_action(Action::OpenTopicDetail("t-solitude".into()), &mut d);
        shot(&d, "topic-detail.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(Action::OpenNotes, &mut d);
        shot(&d, "notes.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        for ch in "retire".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "book-search.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::ToggleReaderOverlay, &mut d);
        s.apply_action(Action::ToggleHighlightsPanel, &mut d);
        shot(&d, "highlights.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        let idx = s
            .state
            .books
            .iter()
            .position(|b| b.title == "Hyperion")
            .expect("Hyperion fixture");
        s.apply_action(Action::OpenStatusMenu(idx), &mut d);
        shot(&d, "book-menu.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenStorage, &mut d);
        shot(&d, "storage.png");
        let ids: Vec<String> = s
            .state
            .downloaded_books()
            .into_iter()
            .take(3)
            .map(|(_, b)| b.id.clone())
            .collect();
        let bytes = s.state.removal_bytes(&ids);
        s.state.pending_removal = Some(ruelle_core::PendingRemoval {
            book_ids: ids,
            bytes_freed: bytes,
        });
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "confirmation.png");
    }
    {
        let mut s = fresh(false);
        for b in &mut s.state.books {
            b.needs_download = true;
        }
        s.apply_action(Action::OpenStorage, &mut d);
        shot(&d, "storage-empty.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenSync, &mut d);
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "sync-idle.png");
        s.state.begin_sync();
        s.state.set_sync_progress(Some("books 2 of 10"));
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "sync-running.png");
        s.state.finish_sync(&SyncSummaryDto {
            topics_pushed: 0,
            topics_pulled: 6,
            topics_remapped: 0,
            annotations_pushed: 3,
            annotations_pulled: 12,
            progress_pushed: 1,
            progress_pulled: 2,
            books_updated: 0,
            books_downloaded: 1,
            books_skipped_space: 0,
            books_failed: 0,
            cancelled: false,
            low_space_notice: None,
            steps: Vec::new(),
        });
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "sync-done.png");
        s.state.fail_sync("Nostos answered with error 503");
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "sync-failed.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenSettings, &mut d);
        for (tab, name) in [
            (ruelle_core::SettingsTab::Display, "settings-display.png"),
            (ruelle_core::SettingsTab::Sync, "settings-sync.png"),
            (ruelle_core::SettingsTab::Books, "settings-books.png"),
            (ruelle_core::SettingsTab::Device, "settings-device.png"),
        ] {
            s.apply_action(Action::SetSettingsTab(tab), &mut d);
            shot(&d, name);
        }
        s.state.nostos_connected = false;
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Sync),
            &mut d,
        );
        shot(&d, "settings-not-paired.png");
        s.state.nostos_connected = true;
        s.state.update_state = ruelle_core::UpdateState::Available {
            version: "0.3.3".into(),
            size_bytes: 9_400_000,
        };
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Device),
            &mut d,
        );
        shot(&d, "settings-update.png");
        s.state.update_state = ruelle_core::UpdateState::Idle;
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Device),
            &mut d,
        );
        s.apply_action(Action::ArmRevertToNickel, &mut d);
        shot(&d, "settings-nickel-confirm.png");
    }
    {
        // A panel without a warm light leaves the Warmth row out.
        let mut no_warmth = SimDisplay::new(profile);
        no_warmth.set_has_warmth(false);
        let mut s = fresh(false);
        s.apply_action(Action::OpenSettings, &mut no_warmth);
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Display),
            &mut no_warmth,
        );
        no_warmth
            .save_png(&out_dir.join("settings-display-no-warmth.png"))
            .expect("save screenshot");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::ToggleReaderOverlay, &mut d);
        s.apply_action(Action::ToggleTypography, &mut d);
        s.apply_action(Action::SetDisplayTab(ruelle_core::DisplayTab::Text), &mut d);
        shot(&d, "display-text.png");
        s.apply_action(Action::SetDisplayTab(ruelle_core::DisplayTab::Page), &mut d);
        shot(&d, "display-page.png");
        s.apply_action(
            Action::SetDisplayTab(ruelle_core::DisplayTab::Light),
            &mut d,
        );
        shot(&d, "display-light.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenWifi, &mut d);
        s.state.wifi_status = None;
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "wifi.png");
    }
    {
        let mut state = library_fixture_state();
        state.books[0].loaded = false;
        state.books[0].file_path = Some("/mnt/onboard/books/missing.epub".into());
        state.books[0].needs_download = false;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        shot(&d, "error-page.png");
    }
    {
        let mut s = Shell::new(
            AppState::empty_offline(),
            FontPack::load_default().expect("fonts"),
        );
        s.render_usb_screen(&mut d);
        shot(&d, "usb.png");
    }
    {
        let mut s = fresh(false);
        s.render_sleep_screen(&mut d);
        shot(&d, "sleep.png");
    }

    // Dark: every screen from the review list, plus the changed sheets.
    {
        let mut s = fresh(true);
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "dark-library.png");
        s.state.set_status("Opening Meditations…");
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "dark-library-message.png");
        s.state.clear_status();
        s.apply_action(Action::ToggleLibrarySearch, &mut d);
        for ch in "med".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "dark-library-search.png");
    }
    {
        let mut s = fresh(true);
        s.apply_action(Action::OpenLibrary, &mut d);
        let idx = s
            .state
            .books
            .iter()
            .position(|b| b.title == "Hyperion")
            .expect("Hyperion fixture");
        s.apply_action(Action::OpenStatusMenu(idx), &mut d);
        shot(&d, "dark-book-menu.png");
        s.apply_action(Action::CloseStatusMenu, &mut d);
        s.apply_action(Action::OpenTopics, &mut d);
        shot(&d, "dark-topics.png");
        s.apply_action(Action::OpenTopicDetail("t-solitude".into()), &mut d);
        shot(&d, "dark-topic-detail.png");
        s.apply_action(Action::OpenNotes, &mut d);
        shot(&d, "dark-notes.png");
        s.apply_action(Action::OpenStorage, &mut d);
        shot(&d, "dark-storage.png");
        let ids: Vec<String> = s
            .state
            .downloaded_books()
            .into_iter()
            .take(3)
            .map(|(_, b)| b.id.clone())
            .collect();
        let bytes = s.state.removal_bytes(&ids);
        s.state.pending_removal = Some(ruelle_core::PendingRemoval {
            book_ids: ids,
            bytes_freed: bytes,
        });
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "dark-confirmation.png");
    }
    {
        let mut s = fresh(true);
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        for ch in "retire".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "dark-book-search.png");
        s.apply_action(Action::CloseBookSearch, &mut d);
        s.apply_action(Action::ToggleReaderOverlay, &mut d);
        s.apply_action(Action::ToggleHighlightsPanel, &mut d);
        shot(&d, "dark-highlights.png");
        s.apply_action(Action::ToggleHighlightsPanel, &mut d);
        s.apply_action(Action::ToggleTypography, &mut d);
        s.apply_action(Action::SetDisplayTab(ruelle_core::DisplayTab::Text), &mut d);
        shot(&d, "dark-display-text.png");
        s.apply_action(Action::SetDisplayTab(ruelle_core::DisplayTab::Page), &mut d);
        shot(&d, "dark-display-page.png");
        s.apply_action(
            Action::SetDisplayTab(ruelle_core::DisplayTab::Light),
            &mut d,
        );
        shot(&d, "dark-display-light.png");
    }
    {
        let mut s = fresh(true);
        s.apply_action(Action::OpenSettings, &mut d);
        for (tab, name) in [
            (
                ruelle_core::SettingsTab::Display,
                "dark-settings-display.png",
            ),
            (ruelle_core::SettingsTab::Sync, "dark-settings-sync.png"),
            (ruelle_core::SettingsTab::Books, "dark-settings-books.png"),
            (ruelle_core::SettingsTab::Device, "dark-settings-device.png"),
        ] {
            s.apply_action(Action::SetSettingsTab(tab), &mut d);
            shot(&d, name);
        }
        s.state.nostos_connected = false;
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Sync),
            &mut d,
        );
        shot(&d, "dark-settings-not-paired.png");
        s.state.nostos_connected = true;
        s.state.update_state = ruelle_core::UpdateState::Available {
            version: "0.3.3".into(),
            size_bytes: 9_400_000,
        };
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Device),
            &mut d,
        );
        shot(&d, "dark-settings-update.png");
        s.state.update_state = ruelle_core::UpdateState::Idle;
        s.apply_action(
            Action::SetSettingsTab(ruelle_core::SettingsTab::Device),
            &mut d,
        );
        s.apply_action(Action::ArmRevertToNickel, &mut d);
        shot(&d, "dark-settings-nickel-confirm.png");
        s.apply_action(Action::OpenWifi, &mut d);
        s.state.wifi_status = None;
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "dark-wifi.png");
    }
    {
        let mut s = fresh(true);
        s.apply_action(Action::OpenSync, &mut d);
        shot(&d, "dark-sync-idle.png");
        s.state.begin_sync();
        s.state.set_sync_progress(Some("notes"));
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "dark-sync-running.png");
        s.state.finish_sync(&SyncSummaryDto {
            topics_pushed: 0,
            topics_pulled: 6,
            topics_remapped: 0,
            annotations_pushed: 3,
            annotations_pulled: 12,
            progress_pushed: 1,
            progress_pulled: 2,
            books_updated: 0,
            books_downloaded: 1,
            books_skipped_space: 0,
            books_failed: 0,
            cancelled: false,
            low_space_notice: None,
            steps: Vec::new(),
        });
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "dark-sync-done.png");
        s.state.fail_sync("Nostos answered with error 503");
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "dark-sync-failed.png");
    }
    {
        let mut state = library_fixture_state();
        state.typography.night_mode = true;
        state.books[0].loaded = false;
        state.books[0].file_path = Some("/mnt/onboard/books/missing.epub".into());
        state.books[0].needs_download = false;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        shot(&d, "dark-error-page.png");
    }
    {
        let mut s = fresh(true);
        s.render_sleep_screen(&mut d);
        shot(&d, "dark-sleep.png");
    }
}

/// Hard-case screenshots: long titles, Swedish/German/Greek text, 0/1/500
/// items, long Wi-Fi names, long notes, long errors, and states that the main
/// tour does not visit (pair URL, Wi-Fi password, Go to page, updates).
fn hard_tour(out_dir: &std::path::Path, profile: DeviceProfile) {
    use ruelle_core::reader::{Chapter, TocEntry};
    use ruelle_core::{
        LibraryFilter, NotesFilter, SettingsTab, SleepScreenMode, Topic, UpdateState, WifiEditField,
    };
    use ruelle_protocol::WifiNetworkDto;

    let mut d = SimDisplay::new(profile);
    let shot = |d: &SimDisplay, name: &str| {
        d.save_png(&out_dir.join(name)).expect("save screenshot");
    };
    let fresh = |dark: bool| -> Shell {
        let mut state = library_fixture_state();
        if dark {
            state.typography.night_mode = true;
        }
        Shell::new(state, FontPack::load_default().expect("fonts"))
    };
    let long_title = "Η Νέμεση της Ιστορίας και το Τέλος της Ουτοπίας: Το Μεγάλο Ταξίδι";
    let long_author = "Friedrich Wilhelm Christian Karl Ferdinand Freiherr von Humboldt";

    // Library: long titles and authors in Swedish, German and Greek.
    {
        let mut state = library_fixture_state();
        let edits = [
            (long_title, long_author),
            (
                "Ångström och Ökologie: Größe, Länge, Gemäß",
                "Søren Aabye Kierkegaard",
            ),
            (
                "The Uncontrollability of the World and the Quiet Practice of Attention",
                "Hannah Arendt",
            ),
            (
                "Η αρχαία βιβλιοθήκη και η τέχνη της ανάγνωσης",
                "Ελευθέριος Βενιζέλος",
            ),
            (
                "The Elements of Typographic Style: Version 4.0 with a Long Subtitle",
                "Robert Bringhurst",
            ),
        ];
        for (i, (title, author)) in edits.into_iter().enumerate() {
            if let Some(b) = state.books.get_mut(i) {
                b.title = title.into();
                b.author = author.into();
            }
        }
        state.books[0].chapter_title = "Book IV — The Inner Citadel and the Long Road Home".into();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "hard-library-long.png");
    }
    // Library: 0 and 1 book, filters, sorting and a search without matches.
    {
        let mut state = library_fixture_state();
        state.books.truncate(1);
        state.highlights.retain(|h| h.book_id == state.books[0].id);
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "hard-library-one.png");
    }
    {
        let mut state = library_fixture_state();
        state.books.clear();
        state.highlights.clear();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "hard-library-zero.png");
    }
    {
        let mut state = library_fixture_state();
        let template = state.books[1].clone();
        state.books = (0..500)
            .map(|i| {
                let mut b = template.clone();
                b.id = format!("bulk-{i}");
                b.work_id = None;
                b.title = match i % 3 {
                    0 => format!("Βιβλίο {i}: Η αρχαία βιβλιοθήκη"),
                    1 => format!("Bok {i}: Ångström och Östergötland"),
                    _ => format!("Band {i}: Größe und Stille"),
                };
                b.author = match i % 3 {
                    0 => "Ελευθέριος Βενιζέλος".into(),
                    1 => "Søren Aabye Kierkegaard".into(),
                    _ => "Friedrich Hölderlin".into(),
                };
                b.percent = (i % 101) as u8;
                b.reading_status = if b.percent >= 100 {
                    "finished".into()
                } else if b.percent > 0 {
                    "reading".into()
                } else {
                    "unread".into()
                };
                b.needs_download = false;
                b.loaded = false;
                b.file_path = None;
                b
            })
            .collect();
        state.highlights.clear();
        state.active_book_index = 0;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "hard-library-500.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(Action::SetLibraryFilter(LibraryFilter::Unread), &mut d);
        shot(&d, "hard-library-unread.png");
        s.apply_action(Action::SetLibraryFilter(LibraryFilter::Highlights), &mut d);
        shot(&d, "hard-library-highlights.png");
        s.apply_action(Action::SetLibraryFilter(LibraryFilter::All), &mut d);
        s.apply_action(Action::CycleLibrarySort, &mut d);
        shot(&d, "hard-library-sort-title.png");
        s.apply_action(Action::CycleLibrarySort, &mut d);
        shot(&d, "hard-library-sort-author.png");
        s.apply_action(Action::ToggleLibrarySearch, &mut d);
        for ch in "zzzz".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "hard-library-search-none.png");
    }

    // Pairing: start, URL editing with keyboard, long error status.
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenPair, &mut d);
        shot(&d, "hard-pair-start.png");
        s.state.pair_editing_url = true;
        s.state.nostos_server_url = "https://nostos.example.org/very/long/base/path".into();
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-pair-url.png");
        s.state.pair_editing_url = false;
        s.state.pair_code = Some("K7M-4QP".into());
        s.state.pair_status = Some(
            "Nostos answered with error 503 while waiting for approval. Check the server address and try again."
                .into(),
        );
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-pair-error.png");
    }

    // Wi-Fi: long names, Greek/Swedish/German, password entry with keyboard.
    {
        let mut state = library_fixture_state();
        state.wifi_networks = vec![
            WifiNetworkDto {
                ssid: "Bibliothek der Freien Universität zu Berlin – Gastnetzwerk 5 GHz Extended"
                    .into(),
                signal: -48,
                secured: true,
                saved: true,
            },
            WifiNetworkDto {
                ssid: "Δίκτυο Σπιτιού".into(),
                signal: -60,
                secured: true,
                saved: false,
            },
            WifiNetworkDto {
                ssid: "Ångström Lab".into(),
                signal: -66,
                secured: true,
                saved: false,
            },
            WifiNetworkDto {
                ssid: "Café Größe".into(),
                signal: -72,
                secured: false,
                saved: false,
            },
            WifiNetworkDto {
                ssid: "kobo".into(),
                signal: 0,
                secured: true,
                saved: true,
            },
        ];
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenWifi, &mut d);
        s.state.wifi_status = None;
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-wifi-list.png");
        s.apply_action(Action::SelectWifiNetwork(1), &mut d);
        s.state.wifi_ssid_draft =
            "Bibliothek der Freien Universität zu Berlin – Gastnetzwerk 5 GHz Extended".into();
        s.state.wifi_editing = WifiEditField::Password;
        s.state.wifi_status = Some(format!("Password required for {}", s.state.wifi_ssid_draft));
        for ch in "correct-horse-battery-staple-12345".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "hard-wifi-password.png");
        s.apply_action(Action::KeyChar('!'), &mut d);
        shot(&d, "hard-wifi-password-typing.png");
        s.apply_action(Action::EditWifiField(WifiEditField::Ssid), &mut d);
        s.state.wifi_status = None;
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-wifi-ssid.png");
    }

    // Storage: one book and 500 books.
    {
        let mut state = library_fixture_state();
        state.books.truncate(1);
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenStorage, &mut d);
        shot(&d, "hard-storage-one.png");
    }
    {
        let mut state = library_fixture_state();
        let template = state.books[0].clone();
        state.books = (0..500)
            .map(|i| {
                let mut b = template.clone();
                b.id = format!("bulk-{i}");
                b.work_id = None;
                b.title = match i % 3 {
                    0 => format!("Βιβλίο {i}: Η αρχαία βιβλιοθήκη"),
                    1 => format!("Bok {i}: Ångström och Östergötland"),
                    _ => format!("Band {i}: Größe und Stille"),
                };
                b.author = match i % 3 {
                    0 => "Ελευθέριος Βενιζέλος".into(),
                    1 => "Søren Aabye Kierkegaard".into(),
                    _ => "Friedrich Hölderlin".into(),
                };
                b.file_size = 102_400 + (i as u64) * 8192;
                b.needs_download = false;
                b.loaded = false;
                b.file_path = Some(format!("/mnt/onboard/books/bulk-{i}.epub"));
                b.reading_status = if i % 7 == 0 {
                    "finished".into()
                } else if i % 2 == 0 {
                    "reading".into()
                } else {
                    "unread".into()
                };
                b.percent = if i % 7 == 0 { 100 } else { 0 };
                b
            })
            .collect();
        state.highlights.clear();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenStorage, &mut d);
        shot(&d, "hard-storage-500.png");
    }

    // Sync: unpaired, a long failure, and large counts.
    {
        let mut state = library_fixture_state();
        state.nostos_connected = false;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenSync, &mut d);
        shot(&d, "hard-sync-unpaired.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenSync, &mut d);
        s.state.begin_sync();
        s.state.fail_sync(
            "Nostos answered with error 503 while fetching topics and notes from https://app.nostos.page/sync",
        );
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-sync-long-error.png");
    }
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenSync, &mut d);
        s.state.begin_sync();
        s.state.finish_sync(&SyncSummaryDto {
            topics_pushed: 500,
            topics_pulled: 500,
            topics_remapped: 0,
            annotations_pushed: 500,
            annotations_pulled: 500,
            progress_pushed: 500,
            progress_pulled: 500,
            books_updated: 1,
            books_downloaded: 42,
            books_skipped_space: 0,
            books_failed: 0,
            cancelled: false,
            low_space_notice: None,
            steps: Vec::new(),
        });
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-sync-done-large.png");
    }

    // Update flow and a long Wi-Fi name on the Settings Sync tab.
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenSettings, &mut d);
        s.apply_action(Action::SetSettingsTab(SettingsTab::Device), &mut d);
        for (state, name) in [
            (UpdateState::Checking, "hard-update-checking.png"),
            (UpdateState::UpToDate, "hard-update-uptodate.png"),
            (
                UpdateState::Available {
                    version: "0.3.3".into(),
                    size_bytes: 9_400_000,
                },
                "hard-update-available.png",
            ),
            (
                UpdateState::Installing {
                    version: "0.3.3".into(),
                },
                "hard-update-installing.png",
            ),
            (UpdateState::Failed, "hard-update-failed.png"),
        ] {
            s.state.update_state = state;
            s.render(&mut d, RefreshMode::Full);
            shot(&d, name);
        }
        s.state.update_state = UpdateState::Idle;
        s.state.wifi_active = true;
        s.state.wifi_ssid_draft =
            "Bibliothek der Freien Universität zu Berlin – Gastnetzwerk 5 GHz Extended".into();
        s.apply_action(Action::SetSettingsTab(SettingsTab::Sync), &mut d);
        shot(&d, "hard-settings-long-wifi.png");
    }

    // Book menu: long title and author.
    {
        let mut state = library_fixture_state();
        state.books[0].title = long_title.into();
        state.books[0].author = long_author.into();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenLibrary, &mut d);
        s.apply_action(Action::OpenStatusMenu(0), &mut d);
        shot(&d, "hard-book-menu-long.png");
    }

    // Reader: long title/chapter, many TOC entries, Go to page valid/invalid.
    {
        let mut state = library_fixture_state();
        state.books[0].title = long_title.into();
        state.books[0].author = long_author.into();
        {
            let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
            doc.title = long_title.into();
            doc.author = long_author.into();
            doc.chapters[0].title = "Book IV — The Inner Citadel and the Long Road Home".into();
            doc.toc[0].title = doc.chapters[0].title.clone();
            for i in 0..40 {
                doc.chapters[0].paragraphs.push(format!(
                    "Ångström {i}: quiet reading in the Größe der Stille — Η Νέμεση της Ιστορίας — quiet retired thought."
                ));
            }
            for c in 1..15 {
                let title = match c % 3 {
                    0 => format!("Κεφάλαιο {c} — Η αρχαία βιβλιοθήκη"),
                    1 => format!("Kapitel {c} — Größe und Stille"),
                    _ => format!("Kapitel {c} — Ångström och Östergötland"),
                };
                doc.chapters.push(Chapter {
                    index: c,
                    spine_index: c,
                    title: title.clone(),
                    href: format!("chapter{}.xhtml", c + 1),
                    paragraphs: vec![format!(
                        "Passage {c}: quiet words for book search — Η Νέμεση — Größe — Ångström."
                    )],
                });
                doc.toc.push(TocEntry {
                    title,
                    chapter_index: c,
                });
            }
        }
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.state.repaginate_all();
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-reader-clean.png");
        s.apply_action(Action::ToggleReaderOverlay, &mut d);
        shot(&d, "hard-reader-footer.png");
        s.apply_action(Action::ToggleToc, &mut d);
        shot(&d, "hard-contents-many.png");
        s.apply_action(Action::ToggleToc, &mut d);
        s.apply_action(Action::OpenGoToPage, &mut d);
        for ch in "8".chars() {
            s.apply_action(Action::GoToPageDigit(ch), &mut d);
        }
        shot(&d, "hard-goto-page-valid.png");
        for ch in "999".chars() {
            s.apply_action(Action::GoToPageDigit(ch), &mut d);
        }
        shot(&d, "hard-goto-page-invalid.png");
        s.apply_action(Action::CloseGoToPage, &mut d);
        s.apply_action(Action::CloseReaderOverlay, &mut d);
        s.apply_action(Action::OpenBookSearch, &mut d);
        for ch in "quiet".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "hard-book-search-many.png");
        s.apply_action(Action::ClearBookSearch, &mut d);
        for ch in "Νεμεση".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "hard-book-search-greek.png");
        s.apply_action(Action::ClearBookSearch, &mut d);
        for ch in "zzzz".chars() {
            s.apply_action(Action::KeyChar(ch), &mut d);
        }
        shot(&d, "hard-book-search-none.png");
    }

    // Highlights: empty, many (pager), and a long sheet with many topics.
    {
        let mut state = library_fixture_state();
        state.highlights.retain(|h| h.book_id != "b-meditations");
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::ToggleReaderOverlay, &mut d);
        s.apply_action(Action::ToggleHighlightsPanel, &mut d);
        shot(&d, "hard-highlights-empty.png");
    }
    {
        let mut state = library_fixture_state();
        let base = state.highlights[0].clone();
        for i in 1..9 {
            let mut h = base.clone();
            h.id = format!("h-extra-{i}");
            let para = i % 4;
            h.paragraph_index = para;
            h.end_paragraph_index = para;
            h.start_char = None;
            h.end_char = None;
            let ch = h.chapter_index;
            let text = state.books[0].document.chapters[ch].paragraphs[para].clone();
            h.place = ruelle_core::HighlightPlace::Text {
                chapter_index: ch,
                start_paragraph: para,
                start_char: 0,
                end_paragraph: para,
                end_char: text.chars().count(),
            };
            h.selected_text = format!(
                "Highlight {i}: quiet words in a very long passage about Ångström, Größe and Η Νέμεση."
            );
            h.note = if i % 2 == 0 {
                format!(
                    "Note {i} with [[Solitude]] and a longer line of reflection about attention."
                )
            } else {
                String::new()
            };
            h.synced = i % 2 == 0;
            state.highlights.push(h);
        }
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::ToggleReaderOverlay, &mut d);
        s.apply_action(Action::ToggleHighlightsPanel, &mut d);
        shot(&d, "hard-highlights-many.png");
    }
    {
        let mut state = library_fixture_state();
        let topic_ids: Vec<String> = state.topics.iter().map(|t| t.id.clone()).collect();
        let h = &mut state.highlights[0];
        h.selected_text = "nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul, particularly when he has within him such thoughts that by looking into them he is immediately in perfect tranquillity".into();
        h.note = "A long margin note that keeps going: compare this passage with Montaigne's back shop, with the Greek idea of eudaimonia and with the quiet practice of attention across the whole book. It also mentions [[Solitude]] and [[Stoicism]].".into();
        h.topic_ids = topic_ids;
        h.synced = false;
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenHighlight(0), &mut d);
        shot(&d, "hard-highlight-sheet-long.png");
    }

    // Note composer: a long multi-line note with autocomplete.
    {
        let state = library_fixture_state();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::HighlightParagraph(0), &mut d);
        s.apply_action(Action::OpenNoteComposer, &mut d);
        s.state.note_draft = "This is a long margin note about attention, Größe, Ångström and Η Νέμεση. It goes on for several lines so the composer must keep the caret visible while the keyboard is open. It keeps going and going, mentioning quiet reading, the back shop of the mind, and a final link to [[So".into();
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-note-long.png");
        s.state.note_draft.push_str("litude]] ");
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-note-long-committed-link.png");
        // The caret in the middle of the note, and both symbol pages.
        let middle = s.state.note_draft.find("caret").expect("word in the note");
        s.state.move_caret(CaretMove::To(middle));
        s.apply_action(Action::ToggleSymbols, &mut d);
        shot(&d, "hard-note-caret-symbols.png");
        s.apply_action(Action::ToggleShift, &mut d);
        shot(&d, "hard-note-caret-symbols-more.png");
        s.apply_action(Action::ToggleSymbols, &mut d);
        shot(&d, "hard-note-caret.png");
    }

    // Topics: empty, long topic detail, and a topic with no passages.
    {
        let mut state = library_fixture_state();
        state.topics.clear();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenTopics, &mut d);
        shot(&d, "hard-topics-empty.png");
    }
    {
        let mut state = library_fixture_state();
        let kind_id = state.topic_kinds.get(1).map(|k| k.kind_id.clone());
        state.topics.push(Topic {
            id: "t-long".into(),
            name: "The Uncontrollability of the World and the Quiet Practice of Attention".into(),
            normalized_name: "the uncontrollability of the world and the quiet practice of attention".into(),
            kind_id,
            description: Some("A long description about attention, silence and the quiet practice of reading across Swedish, German and Greek editions of the same work.".into()),
        });
        state.topics.push(Topic {
            id: "t-empty".into(),
            name: "Η αρχαία βιβλιοθήκη".into(),
            normalized_name: "η αρχαια βιβλιοθηκη".into(),
            kind_id: None,
            description: None,
        });
        let mut h = state.highlights[0].clone();
        h.id = "h-long-topic".into();
        h.topic_ids = vec!["t-long".into()];
        h.note = "A very long note attached to the topic detail passage, with enough words to wrap over two lines and show the layout clearly on the page.".into();
        state.highlights.push(h);
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenTopicDetail("t-long".into()), &mut d);
        shot(&d, "hard-topic-detail-long.png");
        s.apply_action(Action::OpenTopicDetail("t-empty".into()), &mut d);
        shot(&d, "hard-topic-detail-empty.png");
    }

    // Notes: empty, one, and a long note.
    {
        let mut state = library_fixture_state();
        state.highlights.clear();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenNotes, &mut d);
        shot(&d, "hard-notes-empty.png");
        s.apply_action(Action::SetNotesFilter(NotesFilter::Unsynced), &mut d);
        shot(&d, "hard-notes-all-synced.png");
    }
    {
        let mut state = library_fixture_state();
        state.highlights.truncate(1);
        state.highlights[0].note = "A long note that wraps onto two lines and ends with a clear statement about attention, quiet reading, Größe and Ångström in the margin.".into();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.apply_action(Action::OpenNotes, &mut d);
        shot(&d, "hard-notes-one-long.png");
    }

    // Message bar: a long status over the shelf.
    {
        let mut s = fresh(false);
        s.apply_action(Action::OpenLibrary, &mut d);
        s.state.set_status(
            "Opening Η Νέμεση της Ιστορίας και το Τέλος της Ουτοπίας: Το Μεγάλο Ταξίδι…",
        );
        s.render(&mut d, RefreshMode::Full);
        shot(&d, "hard-message-long.png");
        s.state.clear_status();
    }

    // Sleep screens: long title and the Ruelle design.
    {
        let mut state = library_fixture_state();
        state.books[0].title = long_title.into();
        state.books[0].author = long_author.into();
        let mut s = Shell::new(state, FontPack::load_default().expect("fonts"));
        s.render_sleep_screen(&mut d);
        shot(&d, "hard-sleep-long.png");
        s.state.sleep_screen_mode = SleepScreenMode::RuelleDesign;
        s.render_sleep_screen(&mut d);
        shot(&d, "hard-sleep-ruelle.png");
    }

    // Dark hard cases: long library and long highlight sheet.
    {
        let mut s = fresh(true);
        s.state.books[0].title = long_title.into();
        s.state.books[0].author = long_author.into();
        s.state.books[1].title = "Ångström och Ökologie: Größe, Länge, Gemäß".into();
        s.state.books[1].author = "Søren Aabye Kierkegaard".into();
        s.apply_action(Action::OpenLibrary, &mut d);
        shot(&d, "hard-dark-library-long.png");
        s.apply_action(Action::OpenBook(0), &mut d);
        s.apply_action(Action::OpenHighlight(0), &mut d);
        shot(&d, "hard-dark-highlight-sheet.png");
    }
}

fn write_pdf_fixture(path: &std::path::Path) -> Result<(), String> {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create fixture dir: {e}"))?;
    }
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    let pages_text: [[&str; 6]; 2] = [
        [
            "The Quiet Page",
            "A PDF opens as a page: the whole page fills the screen, with pictures, borders and layout in place.",
            "Ruelle renders the page on a background thread, prepares the next page, and keeps reading calm on e-ink.",
            "The Display sheet changes between Page and Text, fits the page to the screen or to its width, and keeps that choice for this book.",
            "Scans are cleaned so grey or yellow paper turns white and ink turns black; dark mode inverts them after that.",
            "Use the centre tap for the menu and the side taps, swipes or buttons to turn the page.",
        ],
        [
            "Chapter Two",
            "Text pages flow on without a forced break for every PDF page, joining a paragraph that continues on the next page.",
            "Reading progress is stored as pdf:page locators and synced in the same format as before, so places survive updates.",
            "Highlights and search results open in Text view at the same place without changing the kept Page or Text choice.",
            "Large colour scans are decoded at a reduced size when the image is much larger than the screen, so turns stay quick.",
            "The page you see is always the last one ready; a new page appears only when the render is complete.",
        ],
    ];
    for (page_index, texts) in pages_text.iter().enumerate() {
        let mut ops = vec![Operation::new("BT", vec![])];
        let title = texts[0];
        ops.push(Operation::new("Tf", vec!["F1".into(), 20.into()]));
        ops.push(Operation::new(
            "Tm",
            vec![
                1.into(),
                0.into(),
                0.00.into(),
                1.into(),
                54.into(),
                776.into(),
            ],
        ));
        ops.push(Operation::new("Tj", vec![Object::string_literal(title)]));
        let mut y = 742.0f32;
        for body in &texts[1..] {
            ops.push(Operation::new("Tf", vec!["F1".into(), 11.into()]));
            let mut line = String::new();
            for word in body.split_whitespace() {
                if line.chars().count() + word.chars().count() + 1 > 76 {
                    ops.push(Operation::new(
                        "Tm",
                        vec![
                            1.into(),
                            0.into(),
                            0.00.into(),
                            1.into(),
                            54.into(),
                            y.into(),
                        ],
                    ));
                    ops.push(Operation::new(
                        "Tj",
                        vec![Object::string_literal(line.as_str())],
                    ));
                    line.clear();
                    y -= 17.0;
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            if !line.is_empty() {
                ops.push(Operation::new(
                    "Tm",
                    vec![
                        1.into(),
                        0.into(),
                        0.00.into(),
                        1.into(),
                        54.into(),
                        y.into(),
                    ],
                ));
                ops.push(Operation::new(
                    "Tj",
                    vec![Object::string_literal(line.as_str())],
                ));
                y -= 17.0;
            }
            y -= 12.0;
            if y < 90.0 {
                break;
            }
        }
        ops.push(Operation::new("ET", vec![]));
        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new(
            "RG",
            vec![0.25.into(), 0.25.into(), 0.25.into()],
        ));
        ops.push(Operation::new("w", vec![1.into()]));
        ops.push(Operation::new(
            "re",
            vec![44.into(), 40.into(), 507.into(), 760.into()],
        ));
        ops.push(Operation::new("S", vec![]));
        ops.push(Operation::new("Q", vec![]));
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            content.encode().map_err(|e| e.to_string())?,
        ));
        let resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        let _ = page_index;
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
    doc.save(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn wait_pdf_screen(shell: &mut Shell, display: &mut SimDisplay) -> Result<(), String> {
    let start = std::time::Instant::now();
    loop {
        shell.poll_background(display);
        let ready = shell
            .state
            .active_book()
            .and_then(|b| {
                if b.is_pdf_page_view() {
                    let pdf = b.pdf.as_ref()?;
                    let (w, h) = (display.spec().width, display.spec().height);
                    let parts = pdf.parts_for_page(b.current_page, w, h, b.pdf_zoom);
                    let part = b.pdf_part.min(parts.saturating_sub(1));
                    let key = pdf.key_for(b.current_page, part, w, h, b.pdf_zoom);
                    Some(
                        pdf.displayed_page().is_some_and(|(k, _)| k == key)
                            && !pdf.failed_for(&key),
                    )
                } else {
                    None
                }
            })
            .unwrap_or(false);
        if ready {
            shell.render(display, RefreshMode::Partial);
            return Ok(());
        }
        if start.elapsed() > std::time::Duration::from_secs(30) {
            return Err("PDF page render timed out".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn pdf_fixture_state(pdf_path: &std::path::Path, dark: bool) -> Result<(AppState, usize), String> {
    let mut state = library_fixture_state();
    if dark {
        state.typography.night_mode = true;
    }
    let idx = state
        .books
        .iter()
        .position(|b| b.id == "b-postmodern-ethics")
        .ok_or("missing PDF fixture book")?;
    let book = &mut state.books[idx];
    book.file_path = Some(pdf_path.to_string_lossy().into_owned());
    book.format = BookFormat::Pdf;
    book.loaded = false;
    book.pdf = None;
    book.saved_progress = None;
    book.percent = 0;
    Ok((state, idx))
}

fn pdf_tour(out_dir: &std::path::Path, profile: DeviceProfile) -> Result<(), String> {
    let fixture = out_dir.join("fixtures/sample.pdf");
    write_pdf_fixture(&fixture)?;
    let fonts = || FontPack::load_default().expect("fonts");
    let mut light = SimDisplay::new(profile);
    let (state, idx) = pdf_fixture_state(&fixture, false)?;
    let mut shell = Shell::new(state, fonts());
    shell.apply_action(Action::OpenBook(idx), &mut light);
    wait_pdf_screen(&mut shell, &mut light)?;
    light.save_png(&out_dir.join("pdf-page-full.png"))?;
    shell.apply_action(Action::ToggleReaderOverlay, &mut light);
    wait_pdf_screen(&mut shell, &mut light)?;
    light.save_png(&out_dir.join("pdf-page-menu.png"))?;
    shell.apply_action(Action::ToggleTypography, &mut light);
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Page),
        &mut light,
    );
    light.save_png(&out_dir.join("pdf-display.png"))?;
    shell.apply_action(Action::CloseReaderOverlay, &mut light);
    shell.apply_action(
        Action::SetPdfZoom(ruelle_core::PdfZoom::FitWidth),
        &mut light,
    );
    wait_pdf_screen(&mut shell, &mut light)?;
    light.save_png(&out_dir.join("pdf-fit-width.png"))?;
    shell.apply_action(Action::NextPage, &mut light);
    wait_pdf_screen(&mut shell, &mut light)?;
    light.save_png(&out_dir.join("pdf-fit-width-part2.png"))?;

    let mut dark = SimDisplay::new(profile);
    let (state, idx) = pdf_fixture_state(&fixture, true)?;
    let mut shell = Shell::new(state, fonts());
    shell.apply_action(Action::OpenBook(idx), &mut dark);
    wait_pdf_screen(&mut shell, &mut dark)?;
    dark.save_png(&out_dir.join("pdf-dark.png"))?;
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ruelle-sim error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("measure") {
        return ruelle_sim::measure::run(&args[2..]);
    }
    let mut profile = DeviceProfile::ClaraBw;
    let mut out_dir = PathBuf::from("out/screens/clara-bw");

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                let slug = args.get(i).ok_or("--profile requires a value")?;
                profile = DeviceProfile::from_slug(slug)
                    .ok_or_else(|| format!("unknown profile '{slug}'"))?;
            }
            "--out" => {
                i += 1;
                out_dir = PathBuf::from(args.get(i).ok_or("--out requires a path")?);
            }
            "--version" | "-V" => {
                println!("ruelle-sim {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
        i += 1;
    }

    let fonts = FontPack::load_default()?;
    let mut display = SimDisplay::new(profile);
    let mut shell = Shell::new(library_fixture_state(), fonts);

    // 1. First Run
    shell.render(&mut display, RefreshMode::Full);
    display.save_png(&out_dir.join("01-first-run.png"))?;

    // 1b. Pair with Nostos (active code view)
    shell.apply_action(Action::OpenPair, &mut display);
    shell.state.pair_code = Some("K7M-4QP".into());
    shell.state.pair_id = Some("pair-sample".into());
    shell.state.pair_status = Some("Waiting for approval in Nostos…".into());
    shell.render(&mut display, RefreshMode::Partial);
    display.save_png(&out_dir.join("02-pair.png"))?;

    // 2. Library
    shell.apply_action(Action::OpenLibrary, &mut display);
    display.save_png(&out_dir.join("03-library.png"))?;
    if let Some(idx) = shell
        .state
        .books
        .iter()
        .position(|b| b.title == "Postmodern Ethics")
    {
        shell.apply_action(Action::OpenStatusMenu(idx), &mut display);
        display.save_png(&out_dir.join("03b-book-menu.png"))?;
        shell.apply_action(Action::CloseStatusMenu, &mut display);
    }

    // 3. Topics Index
    let (x, y) = shell
        .hit_center(&Action::OpenTopics)
        .ok_or("missing Topics hit target")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    display.save_png(&out_dir.join("04-topics.png"))?;

    // 4. Solitude Topic Detail (cross-book highlights & margin notes)
    let (x, y) = shell
        .hit_center(&Action::OpenTopicDetail("t-solitude".into()))
        .ok_or("missing Solitude topic row")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    display.save_png(&out_dir.join("05-topic-detail.png"))?;

    // 5. Reader clean page with non-blocking Nostos remote-progress sync banner
    shell.apply_action(Action::OpenLibrary, &mut display);
    let (x, y) = shell
        .hit_center(&Action::OpenBook(0))
        .ok_or("missing book 0")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    display.save_png(&out_dir.join("06-reader-clean.png"))?;

    // 6. Reader with Annotation Sheet visible
    shell.state.annotation_sheet_open = true;
    shell.apply_action(Action::SelectPen(HighlightColour::Sage), &mut display);
    display.save_png(&out_dir.join("07-reader-annotation.png"))?;

    // 7. Topic Picker with live FTS5 prefix search & inline Create Topic
    shell.apply_action(Action::OpenTopicPicker, &mut display);
    for ch in "Inner".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    display.save_png(&out_dir.join("08-topic-picker.png"))?;

    // 8. Margin Note Composer with [[ inline Nostos Topic autocomplete
    shell.apply_action(Action::CloseTopicPicker, &mut display);
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    shell.state.note_draft = "Echoes Montaigne's back shop — tie to [[So".into();
    shell.render(&mut display, RefreshMode::Partial);
    display.save_png(&out_dir.join("09-note-composer.png"))?;
    shell.apply_action(Action::ShowAccents('a'), &mut display);
    display.save_png(&out_dir.join("19-keyboard-accents.png"))?;
    shell.apply_action(Action::DismissAccents, &mut display);

    // 9. Settings tabs (Nostos pairing, Sync, Storage/USB/export, Device/update)
    shell.apply_action(Action::OpenSettings, &mut display);
    for (tab, name) in [
        (ruelle_core::SettingsTab::Display, "10-settings-display.png"),
        (ruelle_core::SettingsTab::Sync, "10-settings-sync.png"),
        (ruelle_core::SettingsTab::Books, "10-settings-books.png"),
        (ruelle_core::SettingsTab::Device, "10-settings-device.png"),
    ] {
        shell.apply_action(Action::SetSettingsTab(tab), &mut display);
        display.save_png(&out_dir.join(name))?;
    }
    shell.state.update_state = ruelle_core::UpdateState::Available {
        version: "0.3.3".into(),
        size_bytes: 9_400_000,
    };
    shell.apply_action(
        Action::SetSettingsTab(ruelle_core::SettingsTab::Device),
        &mut display,
    );
    display.save_png(&out_dir.join("22-settings-update.png"))?;
    shell.state.update_state = ruelle_core::UpdateState::Idle;

    // 9a. Storage manager (Settings -> Storage)
    shell.apply_action(Action::OpenStorage, &mut display);
    display.save_png(&out_dir.join("20-storage.png"))?;

    // 9b. Notes: the commonplace book of every highlight and margin note
    shell.apply_action(Action::OpenNotes, &mut display);
    display.save_png(&out_dir.join("13-notes.png"))?;

    // 9c. Sync timeline, Wi-Fi networks and the reader's Type & light sheet
    shell.apply_action(Action::OpenSync, &mut display);
    display.save_png(&out_dir.join("14-sync.png"))?;
    shell.apply_action(Action::OpenWifi, &mut display);
    shell.state.wifi_status = None;
    shell.render(&mut display, RefreshMode::Partial);
    display.save_png(&out_dir.join("15-wifi.png"))?;
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    shell.apply_action(Action::ToggleTypography, &mut display);
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Text),
        &mut display,
    );
    display.save_png(&out_dir.join("16-reader-typography.png"))?;
    display.save_png(&out_dir.join("25-display-text.png"))?;
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Page),
        &mut display,
    );
    display.save_png(&out_dir.join("25b-display-page.png"))?;
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Light),
        &mut display,
    );
    display.save_png(&out_dir.join("26-display-light.png"))?;
    shell.apply_action(Action::ToggleTypography, &mut display);
    shell.apply_action(Action::ToggleToc, &mut display);
    display.save_png(&out_dir.join("17-reader-contents.png"))?;

    // 9d. In-book search
    shell.apply_action(Action::OpenBookSearch, &mut display);
    for ch in "retire".chars() {
        shell.apply_action(Action::KeyChar(ch), &mut display);
    }
    display.save_png(&out_dir.join("21-book-search.png"))?;
    shell.apply_action(Action::OpenLibrary, &mut display);

    // 9e. Pure reading page without bars, then the reader menu open.
    shell.apply_action(Action::OpenBook(0), &mut display);
    if shell.state.should_show_remote_progress_banner().is_some() {
        shell.apply_action(Action::DismissRemoteProgress, &mut display);
    }
    display.save_png(&out_dir.join("23-reader-full-page.png"))?;
    shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    display.save_png(&out_dir.join("24-reader-menu.png"))?;
    shell.apply_action(Action::CloseReaderOverlay, &mut display);

    // 10. Sleep screen (full refresh before suspend)
    shell.render_sleep_screen(&mut display);
    display.save_png(&out_dir.join("11-sleep.png"))?;

    // 11. Empty Library cold-start view
    let empty_fonts = FontPack::load_default()?;
    let mut empty_shell = Shell::new(AppState::empty_offline(), empty_fonts);
    empty_shell.apply_action(Action::OpenLibrary, &mut display);
    display.save_png(&out_dir.join("12-empty-library.png"))?;

    // 12. USB mass storage hand-off
    empty_shell.render_usb_screen(&mut display);
    display.save_png(&out_dir.join("18-usb.png"))?;

    // 13. Dark mode: whole interface in the neutral e-ink palette.
    shell.apply_action(Action::SetNightMode(true), &mut display);
    shell.apply_action(Action::OpenLibrary, &mut display);
    display.save_png(&out_dir.join("27-dark-library.png"))?;

    // Reader page with all four pens visible on one page.
    let book_id = shell.state.books[0].id.clone();
    {
        let doc = std::sync::Arc::make_mut(&mut shell.state.books[0].document);
        doc.chapters[0].paragraphs = vec![
            "Men seek retreats for themselves, houses in the country, sea-shores, and mountains; and thou too art wont to desire such things very much.".into(),
            "For nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul, particularly when he has within him such thoughts.".into(),
            "Constantly then give to thyself this retreat, and renew thyself; and let thy principles be brief and fundamental.".into(),
            "Remember how long thou hast been putting off these things, and how often thou hast received an opportunity from the gods.".into(),
        ];
    }
    shell.state.highlights.retain(|h| h.book_id != book_id);
    for (i, pen) in HighlightColour::ALL.into_iter().enumerate() {
        let text = shell.state.books[0].document.chapters[0].paragraphs[i].clone();
        shell
            .state
            .add_highlight(book_id.clone(), (0, i), text, String::new(), pen, vec![]);
    }
    shell.state.repaginate_all();
    shell.state.remote_progress_dismissed_books.push(book_id);
    shell.apply_action(Action::OpenBook(0), &mut display);
    display.save_png(&out_dir.join("28-dark-reader-pens.png"))?;
    shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    display.save_png(&out_dir.join("29-dark-menu.png"))?;
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Text),
        &mut display,
    );
    shell.apply_action(Action::ToggleTypography, &mut display);
    display.save_png(&out_dir.join("30-dark-display-text.png"))?;
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Page),
        &mut display,
    );
    display.save_png(&out_dir.join("30b-dark-display-page.png"))?;
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Light),
        &mut display,
    );
    display.save_png(&out_dir.join("31-dark-display-light.png"))?;
    shell.apply_action(Action::CloseReaderOverlay, &mut display);
    shell.apply_action(Action::OpenSettings, &mut display);
    shell.apply_action(
        Action::SetSettingsTab(ruelle_core::SettingsTab::Display),
        &mut display,
    );
    display.save_png(&out_dir.join("32-dark-settings-display.png"))?;
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::HighlightParagraph(0), &mut display);
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    display.save_png(&out_dir.join("33-dark-keyboard.png"))?;

    pdf_tour(&out_dir, profile)?;

    extra_tour(&out_dir, profile);
    hard_tour(&out_dir, profile);

    let screens = std::fs::read_dir(&out_dir).map(|d| d.count()).unwrap_or(0);
    println!(
        "ruelle-sim [{}] rendered {screens} screens to {} (full={}, partial={}, fast={})",
        profile.slug(),
        out_dir.display(),
        display.metrics.full_count,
        display.metrics.partial_count,
        display.metrics.fast_mono_count,
    );
    Ok(())
}
