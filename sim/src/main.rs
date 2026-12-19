//! `ruelle-sim` CLI: renders the Ruelle OS visual tour across Kobo device
//! profiles (`clara-bw`, `libra-2`, `libra-colour`, `elipsa-2e`) for fast
//! headless verification & screenshot inspection.

use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, InputEvent, RefreshMode};
use ruelle_protocol::HighlightColour;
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
        book.id = id.into();
        book.title = title.into();
        book.author = author.into();
        book.percent = percent;
        book.last_opened_at = opened_at.into();
        book.file_path = Some(format!("/mnt/onboard/books/{id}.epub"));
        state
            .store
            .upsert_book(&ruelle_core::store::StoredBook {
                id: id.into(),
                title: title.into(),
                author: author.into(),
                format: "epub".into(),
                file_path: book.file_path.clone(),
                file_sha256: format!("sha-{id}"),
                file_size: book.file_size,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "unread".into(),
                updated_at: opened_at.into(),
                deleted: false,
            })
            .expect("seed fixture book");
        state.books.push(book);
    }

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
        })
        .expect("seed Nostos-only book");
    state.books.push(remote_only);

    state
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ruelle-sim error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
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

    // 9. Settings screen (Nostos pairing, Auto-progress sync, Frontlight, Sleep, Storage, USB, Export, Revert)
    shell.apply_action(Action::OpenSettings, &mut display);
    display.save_png(&out_dir.join("10-settings.png"))?;
    shell.state.update_state = ruelle_core::UpdateState::Available {
        version: "0.3.3".into(),
        size_bytes: 9_400_000,
    };
    shell.render(&mut display, RefreshMode::Partial);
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
    display.save_png(&out_dir.join("16-reader-typography.png"))?;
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

    println!(
        "ruelle-sim [{}] rendered 21 screens to {} (full={}, partial={}, fast={})",
        profile.slug(),
        out_dir.display(),
        display.metrics.full_count,
        display.metrics.partial_count,
        display.metrics.fast_mono_count,
    );
    Ok(())
}
