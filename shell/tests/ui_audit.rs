//! Automated UI audit for every Ruelle screen, sheet, dialog and overlay.
//!
//! Renders the real shell (debug-build text/fill recorder) on three Kobo
//! profiles in light and dark, with short, long and extreme content, and
//! checks:
//! - every touch target is on screen, at least `TAP_H` in both directions
//!   (with the compact keyboard keys documented in `register_hit` exempt),
//!   and enabled targets do not overlap unless one is a deliberate backdrop;
//! - every text run stays on screen and inside its component container, is
//!   not cut by a later fill, does not overlap another text run, and is not
//!   shortened in the middle of a word without an ellipsis;
//! - text contrast against its sampled background is readable (WCAG AA).
//!
//! The normal test runs a distributed subset under 30 s in debug; the full
//! 3-profile x light/dark x every-scenario matrix is behind `#[ignore]`.
//!
//! Set `RUELLE_AUDIT_OUT=<dir>` to also write every rendered frame as PNG.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::reader::{BookFormat, Chapter, TocEntry};
use ruelle_core::{
    AppState, DisplayTab, LibraryFilter, LibrarySort, NotesFilter, PendingRemoval, Screen,
    SettingsTab, SleepScreenMode, Topic, UpdateState, WifiEditField,
};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
use ruelle_protocol::{SyncSummaryDto, WifiNetworkDto, SYNC_CANCELLED};
use ruelle_shell::{Action, FontPack, Shell};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Test display + PNG output
// ---------------------------------------------------------------------------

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
    fn save_png(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = fs::File::create(path).expect("create audit png");
        let mut enc = png::Encoder::new(file, self.spec.width, self.spec.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(&self.pixels).expect("png data");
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

fn clone_fonts(f: &FontPack) -> FontPack {
    FontPack {
        serif: f.serif.clone(),
        serif_italic: f.serif_italic.clone(),
        display: f.display.clone(),
        sans: f.sans.clone(),
        sans_bold: f.sans_bold.clone(),
        mono: f.mono.clone(),
        libron: f.libron.clone(),
        libron_italic: f.libron_italic.clone(),
        libron_bold: f.libron_bold.clone(),
        libron_bold_italic: f.libron_bold_italic.clone(),
    }
}

// ---------------------------------------------------------------------------
// Content helpers
// ---------------------------------------------------------------------------

fn repeat_to_chars(base: &str, len: usize) -> String {
    let mut out = String::new();
    for ch in base.chars().cycle() {
        if out.chars().count() >= len {
            break;
        }
        out.push(ch);
    }
    out
}

fn long_title() -> String {
    repeat_to_chars(
        "The Uncontrollability of the Quiet World: Η Νέμεση της Ιστορίας και το Τέλος της Ουτοπίας — ",
        200,
    )
}

fn long_author() -> String {
    let words = [
        "Friedrich",
        "Wilhelm",
        "Christian",
        "Karl",
        "Ferdinand",
        "Freiherr",
        "von",
        "Humboldt",
        "Ελευθέριος",
        "Βενιζέλος",
        "Søren",
        "Aabye",
        "Kierkegaard",
        "Ångström",
        "Ökologie",
        "Größe",
        "Länge",
        "Gemäß",
        "静かな",
        "読書",
        "Тихая",
        "книга",
        "для",
        "долгого",
        "вечера",
        "with",
        "a",
        "very",
        "long",
        "author",
        "list",
        "of",
        "forty",
        "words",
        "that",
        "must",
        "wrap",
        "across",
        "several",
        "lines",
    ];
    words.join(" ")
}

const GREEK_TEXT: &str = "Η αρχαία βιβλιοθήκη και η τέχνη της ανάγνωσης σε ήσυχες σελίδες";
const CYRILLIC_TEXT: &str = "Тихая книга для долгого вечера и спокойного чтения при свете лампы";
const CJK_TEXT: &str = "静かな読書のための長い題名と静かなページをめくる時間";
const LONG_NOTE: &str = "A long margin note that keeps going: compare this passage with Montaigne's back shop, with the Greek idea of eudaimonia and with the quiet practice of attention across the whole book. It also mentions [[Solitude]] and [[Stoicism]].";

fn long_ssid() -> String {
    repeat_to_chars(
        "Bibliothek der Freien Universität zu Berlin – Gastnetzwerk 5 GHz Extended — Δίκτυο Σπιτιού — Ångström Lab ",
        140,
    )
}

fn sample_state(dark: bool) -> AppState {
    let mut s = AppState::sample();
    s.typography.night_mode = dark;
    s.screen = Screen::Library;
    s.annotation_sheet_open = false;
    s.active_highlight_index = None;
    s.reader_overlay_open = false;
    s.toc_open = false;
    s.typography_sheet_open = false;
    s.highlights_panel_open = false;
    s.scrubber_preview_page = None;
    s.goto_page_open = false;
    s.goto_page_draft.clear();
    s.status_menu_book = None;
    s.library_search_open = false;
    s.library_search_query.clear();
    s.library_search_keyboard_open = true;
    s.status_banner = None;
    s.pending_removal = None;
    s.wifi_status = None;
    s.wifi_editing = WifiEditField::None;
    s.wifi_ssid_draft.clear();
    s.wifi_password_draft.clear();
    s.wifi_networks.clear();
    s.pair_code = None;
    s.pair_id = None;
    s.pair_status = None;
    s.pair_editing_url = false;
    s.topic_search_query.clear();
    s.note_draft.clear();
    s.kbd_shift = false;
    s.kbd_symbols = false;
    s.library_page = 0;
    s.notes_page = 0;
    s.topics_page = 0;
    s.topic_detail_page = 0;
    s.storage_page = 0;
    s.storage_selected_book_ids.clear();
    s.highlights_page = 0;
    s.toc_page = None;
    s.update_state = UpdateState::Idle;
    s.revert_confirmation_armed = false;
    s.active_kind_filter = None;
    s.notes_filter = NotesFilter::All;
    s.library_filter = LibraryFilter::All;
    s.library_sort = LibrarySort::Recent;
    s.settings_tab = SettingsTab::Display;
    s.display_tab = DisplayTab::Text;
    s.sync_in_progress = false;
    s.sync_completed = false;
    s.sync_error = None;
    s.sync_steps.clear();
    s.sync_progress_label = None;
    s.sync_low_space_message = None;
    s.battery_percent = 84;
    s.remote_progress_dismissed_books.clear();
    s
}

fn apply_extreme_books(state: &mut AppState) {
    if let Some(b) = state.books.get_mut(0) {
        b.title = long_title();
        b.author = long_author();
    }
    if let Some(b) = state.books.get_mut(1) {
        b.title = GREEK_TEXT.to_string();
        b.author = String::new();
    }
    if let Some(b) = state.books.get_mut(2) {
        b.title = CYRILLIC_TEXT.to_string();
        b.author = CJK_TEXT.to_string();
    }
    if let Some(b) = state.books.get_mut(3) {
        b.title = repeat_to_chars(CJK_TEXT, 120);
        b.author = "李 静読".to_string();
    }
}

fn add_topic(state: &mut AppState, id: &str, name: &str, desc: Option<&str>) {
    let kind_id = state.topic_kinds.first().map(|k| k.kind_id.clone());
    state.topics.push(Topic {
        id: id.to_string(),
        name: name.to_string(),
        normalized_name: name.to_lowercase(),
        kind_id,
        description: desc.map(str::to_string),
    });
}

fn add_filler_books(state: &mut AppState, n: usize, downloaded: bool) {
    let template = state.books[0].clone();
    for i in 0..n {
        let mut b = template.clone();
        b.id = format!("bulk-{i}");
        b.work_id = None;
        b.title = match i % 4 {
            0 => repeat_to_chars("The Quiet Archive of Long Titles ", 128),
            1 => format!("{GREEK_TEXT} {i}"),
            2 => format!("{CYRILLIC_TEXT} {i}"),
            _ => format!("{CJK_TEXT} {i}"),
        };
        b.author = if i % 3 == 0 {
            long_author()
        } else if i % 3 == 1 {
            String::new()
        } else {
            format!("Author {i}")
        };
        b.file_size = 102_400 + (i as u64) * 8192;
        b.percent = (i % 101) as u8;
        b.reading_status = if b.percent >= 100 {
            "finished".into()
        } else if b.percent > 0 {
            "reading".into()
        } else {
            "unread".into()
        };
        b.needs_download = !downloaded;
        b.loaded = false;
        b.file_path = None;
        b.remote_percent = None;
        b.current_page = 0;
        b.total_pages = 1;
        state.books.push(b);
    }
}

fn open_reader(state: &mut AppState, idx: usize) {
    state.ensure_book_loaded(idx);
    state.open_book(idx);
}

fn add_long_reader_book(state: &mut AppState) {
    let typo = state.typography.clone();
    let (vw, vh) = (state.viewport_w, state.viewport_h);
    let (title, author) = {
        let book = &mut state.books[0];
        let doc = Arc::make_mut(&mut book.document);
        doc.title = long_title();
        doc.author = long_author();
        doc.chapters[0].title =
            repeat_to_chars("Book IV — The Inner Citadel and the Long Road Home ", 96);
        doc.toc[0].title = doc.chapters[0].title.clone();
        for i in 0..30 {
            doc.chapters[0].paragraphs.push(format!(
                "Ångström {i}: quiet reading in der Größe der Stille — Η Νέμεση της Ιστορίας — quiet retired thought."
            ));
        }
        for c in 1..16 {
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
        (doc.title.clone(), doc.author.clone())
    };
    if let Some(b) = state.books.get_mut(0) {
        b.title = title;
        b.author = author;
        b.repaginate(vw, vh, &typo);
    }
}

// ---------------------------------------------------------------------------
// PDF fixture
// ---------------------------------------------------------------------------

fn write_audit_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for page in 1..=2 {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for line in 0..16 {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    40.into(),
                    (800 - line * 32).into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {page} line {line}: a quiet audit page with real PDF text."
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
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn pdf_fixture_path() -> PathBuf {
    let path = PathBuf::from(format!(
        "/tmp/opencode/ruelle-ui-audit-{}.pdf",
        std::process::id()
    ));
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !path.exists() {
        write_audit_pdf(&path);
    }
    path
}

fn add_pdf_book(state: &mut AppState, text_mode: bool) -> usize {
    let path = pdf_fixture_path();
    let mut book = state.books[0].clone();
    book.id = "b-pdf-audit".into();
    book.work_id = None;
    book.title = "Audit PDF with a Long Title for the Display Sheet".into();
    book.author = "PDF Author".into();
    book.format = BookFormat::Pdf;
    book.file_path = Some(path.to_string_lossy().into_owned());
    book.has_file = true;
    book.loaded = false;
    book.needs_download = false;
    book.open_failed = false;
    book.pdf = None;
    book.pdf_view_mode = if text_mode {
        ruelle_core::PdfViewMode::Text
    } else {
        ruelle_core::PdfViewMode::Page
    };
    book.pdf_zoom = ruelle_core::PdfZoom::FitPage;
    book.pdf_text_loaded = false;
    book.saved_progress = None;
    book.total_pages = 2;
    book.current_page = 0;
    if text_mode {
        state.pdf_view_modes.insert(book.id.clone(), "text".into());
    } else {
        state.pdf_view_modes.insert(book.id.clone(), "page".into());
    }
    let idx = state.books.len();
    state.books.push(book);
    state.ensure_book_loaded(idx);
    idx
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Scenario {
    FirstRun,
    PairStart,
    PairCode,
    PairUrl,
    PairError,
    LibraryAll,
    LibraryReading,
    LibraryUnread,
    LibraryHighlights,
    LibraryTitle,
    LibraryAuthor,
    LibraryExtreme,
    LibraryOne,
    LibraryEmpty,
    Library5000,
    LibraryMenu,
    LibraryMenuDownload,
    LibraryEditions,
    LibraryBanner,
    Topics,
    TopicsEmpty,
    TopicsExtreme,
    TopicDetail,
    TopicDetailEmpty,
    TopicDetailLong,
    Notes,
    NotesWith,
    NotesUnsynced,
    NotesEmpty,
    NotesLong,
    Reader,
    ReaderToolbar,
    ReaderRemote,
    ReaderContents,
    ReaderHighlights,
    ReaderHighlightsEmpty,
    ReaderGotoValid,
    ReaderGotoInvalid,
    ReaderLookup,
    ReaderLookupAlone,
    ReaderLookupUnstarted,
    ReaderLookupFinished,
    ReaderLookupConfirm,
    ReaderLookupUndo,
    ReaderLookupResume,
    Annotation,
    AnnotationManyTopics,
    AnnotationEmptyNote,
    AnnotationExtreme,
    DefinitionFound,
    DefinitionNotFound,
    DefinitionNoDictionary,
    DefinitionManySenses,
    TopicPicker,
    TopicPickerCreate,
    NoteComposer,
    NoteComposerLong,
    NoteComposerAuto,
    NoteAccent,
    DisplayText,
    DisplayPage,
    DisplayLight,
    DisplayNoWarmth,
    PdfPageText,
    PdfPageLight,
    PdfTextPage,
    PdfTextLight,
    ErrorPage,
    ErrorPageLong,
    SettingsDisplay,
    SettingsDisplayNoWarmth,
    SettingsSync,
    SettingsSyncUnpaired,
    SettingsBooks,
    SettingsDeviceIdle,
    SettingsDeviceChecking,
    SettingsDeviceUpToDate,
    SettingsDeviceAvailable,
    SettingsDeviceInstalling,
    SettingsDeviceFailed,
    SettingsRevertConfirm,
    SyncIdle,
    SyncRunning,
    SyncDone,
    SyncFailed,
    SyncUnpaired,
    SyncCancelled,
    Storage,
    StorageEmpty,
    StorageOne,
    Storage5000,
    StorageSelected,
    StorageConfirm,
    Wifi,
    WifiLong,
    WifiPassword,
    WifiSsid,
    WifiError,
    SleepCover,
    SleepRuelle,
    SleepEmpty,
    Usb,
}

impl Scenario {
    fn slug(self) -> &'static str {
        match self {
            Self::FirstRun => "first-run",
            Self::PairStart => "pair-start",
            Self::PairCode => "pair-code",
            Self::PairUrl => "pair-url",
            Self::PairError => "pair-error",
            Self::LibraryAll => "library-all",
            Self::LibraryReading => "library-reading",
            Self::LibraryUnread => "library-unread",
            Self::LibraryHighlights => "library-highlights",
            Self::LibraryTitle => "library-sort-title",
            Self::LibraryAuthor => "library-sort-author",
            Self::LibraryExtreme => "library-extreme",
            Self::LibraryOne => "library-one",
            Self::LibraryEmpty => "library-empty",
            Self::Library5000 => "library-5000",
            Self::LibraryMenu => "library-menu",
            Self::LibraryMenuDownload => "library-menu-download",
            Self::LibraryEditions => "library-editions",
            Self::LibraryBanner => "library-banner",
            Self::Topics => "topics",
            Self::TopicsEmpty => "topics-empty",
            Self::TopicsExtreme => "topics-extreme",
            Self::TopicDetail => "topic-detail",
            Self::TopicDetailEmpty => "topic-detail-empty",
            Self::TopicDetailLong => "topic-detail-long",
            Self::Notes => "notes",
            Self::NotesWith => "notes-with",
            Self::NotesUnsynced => "notes-unsynced",
            Self::NotesEmpty => "notes-empty",
            Self::NotesLong => "notes-long",
            Self::Reader => "reader",
            Self::ReaderToolbar => "reader-toolbar",
            Self::ReaderRemote => "reader-remote-strip",
            Self::ReaderContents => "reader-contents",
            Self::ReaderHighlights => "reader-highlights",
            Self::ReaderHighlightsEmpty => "reader-highlights-empty",
            Self::ReaderGotoValid => "reader-goto-valid",
            Self::ReaderGotoInvalid => "reader-goto-invalid",
            Self::ReaderLookup => "reader-lookup",
            Self::ReaderLookupAlone => "reader-lookup-alone",
            Self::ReaderLookupUnstarted => "reader-lookup-unstarted",
            Self::ReaderLookupFinished => "reader-lookup-finished",
            Self::ReaderLookupConfirm => "reader-lookup-confirm",
            Self::ReaderLookupUndo => "reader-lookup-undo",
            Self::ReaderLookupResume => "reader-lookup-resume",
            Self::Annotation => "annotation-sheet",
            Self::AnnotationManyTopics => "annotation-many-topics",
            Self::AnnotationEmptyNote => "annotation-empty-note",
            Self::AnnotationExtreme => "annotation-extreme",
            Self::DefinitionFound => "definition-found",
            Self::DefinitionNotFound => "definition-not-found",
            Self::DefinitionNoDictionary => "definition-no-dictionary",
            Self::DefinitionManySenses => "definition-many-senses",
            Self::TopicPicker => "topic-picker",
            Self::TopicPickerCreate => "topic-picker-create",
            Self::NoteComposer => "note-composer",
            Self::NoteComposerLong => "note-composer-long",
            Self::NoteComposerAuto => "note-composer-autocomplete",
            Self::NoteAccent => "note-composer-accents",
            Self::DisplayText => "display-text",
            Self::DisplayPage => "display-page",
            Self::DisplayLight => "display-light",
            Self::DisplayNoWarmth => "display-no-warmth",
            Self::PdfPageText => "pdf-page-display-page",
            Self::PdfPageLight => "pdf-page-display-light",
            Self::PdfTextPage => "pdf-text-display-page",
            Self::PdfTextLight => "pdf-text-display-light",
            Self::ErrorPage => "error-page",
            Self::ErrorPageLong => "error-page-long",
            Self::SettingsDisplay => "settings-display",
            Self::SettingsDisplayNoWarmth => "settings-display-no-warmth",
            Self::SettingsSync => "settings-sync",
            Self::SettingsSyncUnpaired => "settings-sync-unpaired",
            Self::SettingsBooks => "settings-books",
            Self::SettingsDeviceIdle => "settings-device-idle",
            Self::SettingsDeviceChecking => "settings-device-checking",
            Self::SettingsDeviceUpToDate => "settings-device-up-to-date",
            Self::SettingsDeviceAvailable => "settings-device-available",
            Self::SettingsDeviceInstalling => "settings-device-installing",
            Self::SettingsDeviceFailed => "settings-device-failed",
            Self::SettingsRevertConfirm => "settings-revert-confirm",
            Self::SyncIdle => "sync-idle",
            Self::SyncRunning => "sync-running",
            Self::SyncDone => "sync-done",
            Self::SyncFailed => "sync-failed",
            Self::SyncUnpaired => "sync-unpaired",
            Self::SyncCancelled => "sync-cancelled",
            Self::Storage => "storage",
            Self::StorageEmpty => "storage-empty",
            Self::StorageOne => "storage-one",
            Self::Storage5000 => "storage-5000",
            Self::StorageSelected => "storage-selected",
            Self::StorageConfirm => "storage-confirm",
            Self::Wifi => "wifi",
            Self::WifiLong => "wifi-long",
            Self::WifiPassword => "wifi-password",
            Self::WifiSsid => "wifi-ssid",
            Self::WifiError => "wifi-error",
            Self::SleepCover => "sleep-cover",
            Self::SleepRuelle => "sleep-ruelle",
            Self::SleepEmpty => "sleep-empty",
            Self::Usb => "usb",
        }
    }
}

const ALL_SCENARIOS: &[Scenario] = &[
    Scenario::FirstRun,
    Scenario::PairStart,
    Scenario::PairCode,
    Scenario::PairUrl,
    Scenario::PairError,
    Scenario::LibraryAll,
    Scenario::LibraryReading,
    Scenario::LibraryUnread,
    Scenario::LibraryHighlights,
    Scenario::LibraryTitle,
    Scenario::LibraryAuthor,
    Scenario::LibraryExtreme,
    Scenario::LibraryOne,
    Scenario::LibraryEmpty,
    Scenario::Library5000,
    Scenario::LibraryMenu,
    Scenario::LibraryMenuDownload,
    Scenario::LibraryEditions,
    Scenario::LibraryBanner,
    Scenario::Topics,
    Scenario::TopicsEmpty,
    Scenario::TopicsExtreme,
    Scenario::TopicDetail,
    Scenario::TopicDetailEmpty,
    Scenario::TopicDetailLong,
    Scenario::Notes,
    Scenario::NotesWith,
    Scenario::NotesUnsynced,
    Scenario::NotesEmpty,
    Scenario::NotesLong,
    Scenario::Reader,
    Scenario::ReaderToolbar,
    Scenario::ReaderRemote,
    Scenario::ReaderContents,
    Scenario::ReaderHighlights,
    Scenario::ReaderHighlightsEmpty,
    Scenario::ReaderGotoValid,
    Scenario::ReaderGotoInvalid,
    Scenario::ReaderLookup,
    Scenario::ReaderLookupAlone,
    Scenario::ReaderLookupUnstarted,
    Scenario::ReaderLookupFinished,
    Scenario::ReaderLookupConfirm,
    Scenario::ReaderLookupUndo,
    Scenario::ReaderLookupResume,
    Scenario::Annotation,
    Scenario::AnnotationManyTopics,
    Scenario::AnnotationEmptyNote,
    Scenario::AnnotationExtreme,
    Scenario::DefinitionFound,
    Scenario::DefinitionNotFound,
    Scenario::DefinitionNoDictionary,
    Scenario::DefinitionManySenses,
    Scenario::TopicPicker,
    Scenario::TopicPickerCreate,
    Scenario::NoteComposer,
    Scenario::NoteComposerLong,
    Scenario::NoteComposerAuto,
    Scenario::NoteAccent,
    Scenario::DisplayText,
    Scenario::DisplayPage,
    Scenario::DisplayLight,
    Scenario::DisplayNoWarmth,
    Scenario::PdfPageText,
    Scenario::PdfPageLight,
    Scenario::PdfTextPage,
    Scenario::PdfTextLight,
    Scenario::ErrorPage,
    Scenario::ErrorPageLong,
    Scenario::SettingsDisplay,
    Scenario::SettingsDisplayNoWarmth,
    Scenario::SettingsSync,
    Scenario::SettingsSyncUnpaired,
    Scenario::SettingsBooks,
    Scenario::SettingsDeviceIdle,
    Scenario::SettingsDeviceChecking,
    Scenario::SettingsDeviceUpToDate,
    Scenario::SettingsDeviceAvailable,
    Scenario::SettingsDeviceInstalling,
    Scenario::SettingsDeviceFailed,
    Scenario::SettingsRevertConfirm,
    Scenario::SyncIdle,
    Scenario::SyncRunning,
    Scenario::SyncDone,
    Scenario::SyncFailed,
    Scenario::SyncUnpaired,
    Scenario::SyncCancelled,
    Scenario::Storage,
    Scenario::StorageEmpty,
    Scenario::StorageOne,
    Scenario::Storage5000,
    Scenario::StorageSelected,
    Scenario::StorageConfirm,
    Scenario::Wifi,
    Scenario::WifiLong,
    Scenario::WifiPassword,
    Scenario::WifiSsid,
    Scenario::WifiError,
    Scenario::SleepCover,
    Scenario::SleepRuelle,
    Scenario::SleepEmpty,
    Scenario::Usb,
];

enum RenderKind {
    Normal,
    Sleep,
    Usb,
    AccentRow,
}

struct Built {
    shell: Shell,
    display: TestDisplay,
    kind: RenderKind,
}

fn build_scenario(
    scenario: Scenario,
    profile: DeviceProfile,
    dark: bool,
    fonts: &FontPack,
) -> Built {
    let mut state = sample_state(dark);
    let mut display = TestDisplay::new(profile);
    let mut kind = RenderKind::Normal;

    match scenario {
        Scenario::FirstRun => {
            state.screen = Screen::FirstRun;
        }
        Scenario::PairStart => {
            state.screen = Screen::Pair;
            state.nostos_connected = false;
        }
        Scenario::PairCode => {
            state.screen = Screen::Pair;
            state.nostos_connected = false;
            state.pair_code = Some("K7M-4QP".into());
            state.pair_id = Some("pair-sample".into());
            state.pair_status = Some(
                "Waiting for approval in Nostos… Open https://app.nostos.page/pair on a phone."
                    .into(),
            );
            state.device_name = "Kobo Libra Colour on the long shelf ".repeat(4);
        }
        Scenario::PairUrl => {
            state.screen = Screen::Pair;
            state.pair_editing_url = true;
            state.nostos_server_url =
                "https://nostos.example.org/very/long/base/path/for/the/pairing/flow".into();
        }
        Scenario::PairError => {
            state.screen = Screen::Pair;
            state.pair_status = Some(
                "Nostos answered with error 503 while waiting for approval. Check the server address and try again later."
                    .into(),
            );
        }
        Scenario::LibraryAll => {}
        Scenario::LibraryReading => {
            state.library_filter = LibraryFilter::Reading;
        }
        Scenario::LibraryUnread => {
            state.library_filter = LibraryFilter::Unread;
            let mut unread = state.books[0].clone();
            unread.id = "b-unread-audit".into();
            unread.work_id = None;
            unread.title = "An Unread Book with a Long Title for the Shelf".into();
            unread.author = "Ada Reader".into();
            unread.percent = 0;
            unread.reading_status = "unread".into();
            unread.needs_download = false;
            unread.loaded = false;
            unread.file_path = None;
            unread.current_page = 0;
            unread.total_pages = 1;
            state.books.push(unread);
        }
        Scenario::LibraryHighlights => {
            state.library_filter = LibraryFilter::Highlights;
        }
        Scenario::LibraryTitle => {
            state.library_sort = LibrarySort::Title;
        }
        Scenario::LibraryAuthor => {
            state.library_sort = LibrarySort::Author;
        }
        Scenario::LibraryExtreme => {
            apply_extreme_books(&mut state);
            if let Some(b) = state.books.get_mut(1) {
                b.needs_download = true;
                b.percent = 43;
                b.remote_percent = Some(43);
            }
            state.status_banner = None;
        }
        Scenario::LibraryOne => {
            let keep = state.books[0].id.clone();
            state.books.truncate(1);
            state.highlights.retain(|h| h.book_id == keep);
        }
        Scenario::LibraryEmpty => {
            state = AppState::empty_offline();
            state.typography.night_mode = dark;
            state.screen = Screen::Library;
        }
        Scenario::Library5000 => {
            add_filler_books(&mut state, 5000, true);
        }
        Scenario::LibraryMenu => {
            state.status_menu_book = Some(0);
            apply_extreme_books(&mut state);
        }
        Scenario::LibraryMenuDownload => {
            if let Some(b) = state.books.get_mut(0) {
                b.needs_download = true;
                b.remote_percent = Some(43);
                b.title = long_title();
                b.author = long_author();
            }
            state.status_menu_book = Some(0);
        }
        Scenario::LibraryEditions => {
            let mut remote = state.books[0].clone();
            remote.id = "b-meditations-remote".into();
            remote.work_id = Some("w-meditations".into());
            remote.format = BookFormat::Epub;
            remote.file_path = None;
            remote.needs_download = true;
            remote.loaded = false;
            remote.title = "Meditations".into();
            remote.author = "Marcus Aurelius".into();
            state.books[0].work_id = Some("w-meditations".into());
            state.books.push(remote);
            state.status_menu_book = Some(0);
        }
        Scenario::LibraryBanner => {
            state.status_banner = Some(
                "Opening Η Νέμεση της Ιστορίας και το Τέλος της Ουτοπίας: Το Μεγάλο Ταξίδι…".into(),
            );
        }
        Scenario::Topics => {
            state.screen = Screen::Topics;
        }
        Scenario::TopicsEmpty => {
            state.screen = Screen::Topics;
            state.topics.clear();
        }
        Scenario::TopicsExtreme => {
            state.screen = Screen::Topics;
            add_topic(
                &mut state,
                "t-very-long",
                &long_title(),
                Some(&"A long description about attention, silence and reading. ".repeat(8)),
            );
            add_topic(&mut state, "t-greek", GREEK_TEXT, Some(CYRILLIC_TEXT));
            add_topic(&mut state, "t-cjk", CJK_TEXT, None);
            add_topic(&mut state, "t-empty", "", Some("   "));
            for i in 0..120 {
                add_topic(
                    &mut state,
                    &format!("t-extra-{i}"),
                    &format!("Topic {i:03} — {GREEK_TEXT}"),
                    Some("A quiet description in the index."),
                );
            }
        }
        Scenario::TopicDetail => {
            state.screen = Screen::TopicDetail;
            state.selected_topic_id = Some("t-solitude".into());
        }
        Scenario::TopicDetailEmpty => {
            state.screen = Screen::TopicDetail;
            add_topic(
                &mut state,
                "t-empty-detail",
                &"An empty topic with a long name ".repeat(8),
                None,
            );
            state.selected_topic_id = Some("t-empty-detail".into());
        }
        Scenario::TopicDetailLong => {
            state.screen = Screen::TopicDetail;
            state.selected_topic_id = Some("t-solitude".into());
            if let Some(t) = state.topics.iter_mut().find(|t| t.id == "t-solitude") {
                t.name = "Solitude and the Long Quiet Practice of Attention ".repeat(4);
                t.description = Some(
                    "Montaigne's back shop of the mind: quiet space reserved for oneself and for slow reading. "
                        .repeat(4),
                );
            }
            let base = state.highlights[0].clone();
            for i in 0..8 {
                let mut h = base.clone();
                h.id = format!("h-topic-{i}");
                h.selected_text =
                    format!("Highlight {i}: {LONG_NOTE} — {GREEK_TEXT} — {CYRILLIC_TEXT}");
                h.note = LONG_NOTE.to_string();
                h.topic_ids = vec!["t-solitude".into()];
                state.highlights.push(h);
            }
        }
        Scenario::Notes => {
            state.screen = Screen::Notes;
        }
        Scenario::NotesWith => {
            state.screen = Screen::Notes;
            state.notes_filter = NotesFilter::WithNotes;
        }
        Scenario::NotesUnsynced => {
            state.screen = Screen::Notes;
            state.notes_filter = NotesFilter::Unsynced;
        }
        Scenario::NotesEmpty => {
            state.screen = Screen::Notes;
            state.highlights.clear();
        }
        Scenario::NotesLong => {
            state.screen = Screen::Notes;
            let ids: Vec<String> = state.topics.iter().map(|t| t.id.clone()).collect();
            for h in &mut state.highlights {
                h.selected_text = format!(
                    "{} {} {}",
                    "nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul ".repeat(2),
                    GREEK_TEXT,
                    CYRILLIC_TEXT
                );
                h.note = format!("{LONG_NOTE} {CJK_TEXT}");
                h.topic_ids = ids.clone();
                h.synced = false;
            }
        }
        Scenario::Reader => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
        }
        Scenario::ReaderToolbar => {
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
        }
        Scenario::ReaderRemote => {
            open_reader(&mut state, 0);
            if let Some(b) = state.books.get_mut(0) {
                b.percent = 10;
                b.remote_percent = Some(44);
            }
            state.remote_progress_dismissed_books.clear();
        }
        Scenario::ReaderContents => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.toc_open = true;
            state.toc_page = None;
        }
        Scenario::ReaderHighlights => {
            open_reader(&mut state, 0);
            let base = state.highlights[0].clone();
            for i in 0..9 {
                let mut h = base.clone();
                h.id = format!("h-reader-{i}");
                h.paragraph_index = i % 4;
                h.start_char = None;
                h.end_char = None;
                h.selected_text = format!(
                    "Highlight {i}: quiet words in a very long passage about Ångström, Größe and Η Νέμεση with more words to clip."
                );
                h.note = if i % 2 == 0 {
                    format!("Note {i} with [[Solitude]] and a longer line of reflection about attention.")
                } else {
                    String::new()
                };
                state.highlights.push(h);
            }
            state.reader_overlay_open = true;
            state.highlights_panel_open = true;
            state.highlights_page = 0;
        }
        Scenario::ReaderHighlightsEmpty => {
            state.highlights.retain(|h| h.book_id != "b-meditations");
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.highlights_panel_open = true;
        }
        Scenario::ReaderGotoValid => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.goto_page_open = true;
            state.goto_page_draft = "1".into();
        }
        Scenario::ReaderGotoInvalid => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.goto_page_open = true;
            state.goto_page_draft = "999".into();
        }
        Scenario::ReaderLookup => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
            state.jump_to_page(4);
        }
        Scenario::ReaderLookupAlone => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
            state.jump_to_page(4);
            state.dismiss_jump_back();
        }
        Scenario::ReaderLookupUnstarted => {
            open_reader(&mut state, 0);
            state.lookup = ruelle_core::LookupState {
                active: true,
                ..Default::default()
            };
        }
        Scenario::ReaderLookupFinished => {
            open_reader(&mut state, 3);
            assert!(state.lookup.active && state.lookup.finished);
        }
        Scenario::ReaderLookupConfirm => {
            open_reader(&mut state, 3);
            state.lookup_request_read_again();
            assert!(state.lookup.confirm_read_again);
        }
        Scenario::ReaderLookupUndo => {
            add_long_reader_book(&mut state);
            open_reader(&mut state, 0);
            state.jump_to_page(4);
            assert!(state.lookup_read_from_here());
        }
        Scenario::ReaderLookupResume => {
            open_reader(&mut state, 0);
            let book_id = state.books[0].id.clone();
            state.lookup.resume_offer = Some(ruelle_core::store::LookupResumeOffer {
                book_id,
                page_index: 12,
                percent: 70,
                locator: None,
            });
        }
        Scenario::Annotation => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.annotation_sheet_open = true;
        }
        Scenario::AnnotationManyTopics => {
            open_reader(&mut state, 0);
            state.highlights[0].topic_ids = state.topics.iter().map(|t| t.id.clone()).collect();
            state.highlights[0].note = LONG_NOTE.into();
            state.highlights[0].synced = false;
            state.active_highlight_index = Some(0);
            state.annotation_sheet_open = true;
        }
        Scenario::AnnotationEmptyNote => {
            open_reader(&mut state, 0);
            state.highlights[0].note.clear();
            state.highlights[0].synced = true;
            state.active_highlight_index = Some(0);
            state.annotation_sheet_open = true;
        }
        Scenario::AnnotationExtreme => {
            open_reader(&mut state, 0);
            add_topic(
                &mut state,
                "t-unbroken",
                &repeat_to_chars(
                    "UncontrollabilityoftheWorldandtheQuietPracticeofAttention ",
                    80,
                )
                .replace(' ', ""),
                None,
            );
            state.highlights[0].topic_ids = vec![
                "t-unbroken".into(),
                "t-solitude".into(),
                "t-stoicism".into(),
                "t-marcus".into(),
            ];
            state.highlights[0].note = "A very long margin note about attention, silence and the quiet practice of reading across editions. "
                .repeat(4);
            state.highlights[0].selected_text =
                "nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul "
                    .repeat(2);
            state.highlights[0].synced = false;
            state.active_highlight_index = Some(0);
            state.annotation_sheet_open = true;
        }
        Scenario::DefinitionFound
        | Scenario::DefinitionNotFound
        | Scenario::DefinitionNoDictionary
        | Scenario::DefinitionManySenses => {
            open_reader(&mut state, 0);
            state.definition_sheet_open = true;
            state.annotation_sheet_open = false;
            state.definition_word = "retreats".into();
            state.definition_target = Some(ruelle_core::DefinitionTarget {
                book_id: "b-meditations".into(),
                chapter_index: 0,
                paragraph_index: 0,
                start_char: Some(9),
                end_char: Some(17),
                raw_word: "retreats".into(),
                selected_text: "retreats".into(),
            });
            state.definition_lookup = Some(match scenario {
                Scenario::DefinitionFound => {
                    ruelle_core::dictionary::DictionaryLookup::Found(
                        ruelle_core::dictionary::DictionaryEntry {
                            queried: "retreats".into(),
                            headword: "retreat".into(),
                            inflected_from: Some("retreats".into()),
                            senses: vec![
                                ruelle_core::dictionary::DictionarySense {
                                    pos: "noun".into(),
                                    definition: "An act of moving back or withdrawing, especially to a quiet or sheltered place.".into(),
                                },
                                ruelle_core::dictionary::DictionarySense {
                                    pos: "verb".into(),
                                    definition: "Withdraw from a difficult or dangerous situation.".into(),
                                },
                            ],
                            source_name: Some("English Dictionary".into()),
                        },
                    )
                }
                Scenario::DefinitionNotFound => {
                    ruelle_core::dictionary::DictionaryLookup::NotFound {
                        queried: "flibbertigibbet".into(),
                        normalized: "flibbertigibbet".into(),
                    }
                }
                Scenario::DefinitionNoDictionary => {
                    ruelle_core::dictionary::DictionaryLookup::NoDictionary
                }
                Scenario::DefinitionManySenses => {
                    let senses = (0..24)
                        .map(|i| ruelle_core::dictionary::DictionarySense {
                            pos: if i % 2 == 0 { "noun".into() } else { "verb".into() },
                            definition: format!(
                                "Sense {i}: a deliberately long offline definition that wraps across several lines of the calm e-ink page and keeps enough text to exercise multi-page definition pagination cleanly."
                            ),
                        })
                        .collect();
                    ruelle_core::dictionary::DictionaryLookup::Found(
                        ruelle_core::dictionary::DictionaryEntry {
                            queried: "retreats".into(),
                            headword: "retreat".into(),
                            inflected_from: Some("retreats".into()),
                            senses,
                            source_name: Some("English Dictionary".into()),
                        },
                    )
                }
                _ => unreachable!("definition scenario"),
            });
        }
        Scenario::TopicPicker => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.screen = Screen::TopicPicker;
            state.topic_search_query = "Sol".into();
        }
        Scenario::TopicPickerCreate => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.screen = Screen::TopicPicker;
            state.topic_search_query = "A brand new topic name that is very long ".repeat(3);
        }
        Scenario::NoteComposer => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.screen = Screen::NoteComposer;
        }
        Scenario::NoteComposerLong => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.screen = Screen::NoteComposer;
            state.note_draft = format!(
                "{LONG_NOTE} It goes on for several lines so the composer must keep the caret visible while the keyboard is open. Größe Ångström Η Νέμεση και άλλα."
            );
        }
        Scenario::NoteComposerAuto => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.screen = Screen::NoteComposer;
            state.note_draft =
                "Echoes Montaigne's back shop and a long line of reflection in the margin, with a quiet thought about attention and reading across editions. Tie to [[So"
                    .into();
        }
        Scenario::NoteAccent => {
            open_reader(&mut state, 0);
            state.active_highlight_index = Some(0);
            state.screen = Screen::NoteComposer;
            state.note_draft = "Ångström and Größe".into();
            kind = RenderKind::AccentRow;
        }
        Scenario::DisplayText => {
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Text;
        }
        Scenario::DisplayPage => {
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Page;
        }
        Scenario::DisplayLight => {
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Light;
        }
        Scenario::DisplayNoWarmth => {
            display.spec.has_warmth = false;
            open_reader(&mut state, 0);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Light;
        }
        Scenario::PdfPageText => {
            let idx = add_pdf_book(&mut state, false);
            open_reader(&mut state, idx);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Page;
        }
        Scenario::PdfPageLight => {
            let idx = add_pdf_book(&mut state, false);
            open_reader(&mut state, idx);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Light;
        }
        Scenario::PdfTextPage => {
            let idx = add_pdf_book(&mut state, true);
            open_reader(&mut state, idx);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Page;
        }
        Scenario::PdfTextLight => {
            let idx = add_pdf_book(&mut state, true);
            open_reader(&mut state, idx);
            state.reader_overlay_open = true;
            state.typography_sheet_open = true;
            state.display_tab = DisplayTab::Light;
        }
        Scenario::ErrorPage => {
            state.books[0].open_failed = true;
            state.books[0].file_path = Some("/mnt/onboard/books/missing.epub".into());
            state.screen = Screen::Reader;
            state.active_book_index = 0;
            state.books[0].document = Arc::new(ruelle_core::reader::BookDocument::from_paragraphs(
                state.books[0].title.clone(),
                state.books[0].author.clone(),
                state.books[0].title.clone(),
                vec![
                    "Ruelle could not open this book. The file may be damaged or incomplete.".into(),
                    "Copy it to the Kobo again, or for a Nostos book, remove the file over USB and sync to download it again.".into(),
                    "Details: unexpected end of file while reading chapter 3".into(),
                ],
            ));
        }
        Scenario::ErrorPageLong => {
            state.books[0].open_failed = true;
            state.books[0].title = long_title();
            state.books[0].file_path = Some("/mnt/onboard/books/missing.epub".into());
            state.screen = Screen::Reader;
            state.active_book_index = 0;
            let mut paras = vec![
                "Ruelle could not open this book. The file may be damaged or incomplete.".into(),
                "Copy it to the Kobo again, or for a Nostos book, remove the file over USB and sync to download it again. "
                    .repeat(3),
                format!("Details: {GREEK_TEXT} {CYRILLIC_TEXT} {CJK_TEXT}"),
            ];
            for i in 0..12 {
                paras.push(format!(
                    "Trace {i}: {}",
                    "unexpected end of file while reading chapter ".repeat(3)
                ));
            }
            state.books[0].document = Arc::new(ruelle_core::reader::BookDocument::from_paragraphs(
                state.books[0].title.clone(),
                state.books[0].author.clone(),
                state.books[0].title.clone(),
                paras,
            ));
        }
        Scenario::SettingsDisplay => {
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::Display;
        }
        Scenario::SettingsDisplayNoWarmth => {
            display.spec.has_warmth = false;
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::Display;
        }
        Scenario::SettingsSync => {
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::Sync;
            state.wifi_active = true;
            state.wifi_ssid_draft = long_ssid();
            state.nostos_server_url =
                "https://nostos.example.org/a/very/long/base/path/for/the/server ".repeat(2);
        }
        Scenario::SettingsSyncUnpaired => {
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::Sync;
            state.nostos_connected = false;
        }
        Scenario::SettingsBooks => {
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::Books;
            apply_extreme_books(&mut state);
        }
        Scenario::SettingsDeviceIdle
        | Scenario::SettingsDeviceChecking
        | Scenario::SettingsDeviceUpToDate
        | Scenario::SettingsDeviceAvailable
        | Scenario::SettingsDeviceInstalling
        | Scenario::SettingsDeviceFailed
        | Scenario::SettingsRevertConfirm => {
            state.screen = Screen::Settings;
            state.settings_tab = SettingsTab::Device;
            state.device_name = "Kobo Libra Colour on the long shelf ".repeat(4);
            match scenario {
                Scenario::SettingsDeviceChecking => state.update_state = UpdateState::Checking,
                Scenario::SettingsDeviceUpToDate => state.update_state = UpdateState::UpToDate,
                Scenario::SettingsDeviceAvailable => {
                    state.update_state = UpdateState::Available {
                        version: "0.3.3-rc.2026.12.20".into(),
                        size_bytes: 9_400_000,
                    }
                }
                Scenario::SettingsDeviceInstalling => {
                    state.update_state = UpdateState::Installing {
                        version: "0.3.3-rc.2026.12.20".into(),
                    }
                }
                Scenario::SettingsDeviceFailed => state.update_state = UpdateState::Failed,
                Scenario::SettingsRevertConfirm => state.revert_confirmation_armed = true,
                _ => state.update_state = UpdateState::Idle,
            }
        }
        Scenario::SyncIdle => {
            state.screen = Screen::Sync;
        }
        Scenario::SyncRunning => {
            state.screen = Screen::Sync;
            state.begin_sync();
            state.set_sync_progress(Some("books 2 of 10"));
        }
        Scenario::SyncDone => {
            state.screen = Screen::Sync;
            state.begin_sync();
            state.finish_sync(&SyncSummaryDto {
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
                low_space_notice: Some(
                    "Not all books fit in the free space; download the rest later.".into(),
                ),
                steps: Vec::new(),
            });
        }
        Scenario::SyncFailed => {
            state.screen = Screen::Sync;
            state.begin_sync();
            state.fail_sync(
                "Nostos answered with error 503 while fetching topics and notes from https://app.nostos.page/sync — please check the server address and try again.",
            );
        }
        Scenario::SyncUnpaired => {
            state.screen = Screen::Sync;
            state.nostos_connected = false;
        }
        Scenario::SyncCancelled => {
            state.screen = Screen::Sync;
            state.begin_sync();
            state.fail_sync(SYNC_CANCELLED);
        }
        Scenario::Storage => {
            state.screen = Screen::Storage;
        }
        Scenario::StorageEmpty => {
            state.screen = Screen::Storage;
            for b in &mut state.books {
                b.needs_download = true;
            }
        }
        Scenario::StorageOne => {
            state.screen = Screen::Storage;
            state.books.truncate(1);
        }
        Scenario::Storage5000 => {
            state.screen = Screen::Storage;
            add_filler_books(&mut state, 5000, true);
        }
        Scenario::StorageSelected => {
            state.screen = Screen::Storage;
            let ids: Vec<String> = state.books.iter().take(2).map(|b| b.id.clone()).collect();
            state.storage_selected_book_ids = ids;
        }
        Scenario::StorageConfirm => {
            state.screen = Screen::Storage;
            let ids: Vec<String> = state.books.iter().take(3).map(|b| b.id.clone()).collect();
            state.pending_removal = Some(PendingRemoval {
                book_ids: ids,
                bytes_freed: 4_200_000,
            });
        }
        Scenario::Wifi => {
            state.screen = Screen::Wifi;
            state.wifi_networks = vec![
                WifiNetworkDto {
                    ssid: "Ångström Lab".into(),
                    signal: -66,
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
                    ssid: "Café Größe".into(),
                    signal: -72,
                    secured: false,
                    saved: false,
                },
            ];
        }
        Scenario::WifiLong => {
            state.screen = Screen::Wifi;
            state.wifi_networks = vec![WifiNetworkDto {
                ssid: long_ssid(),
                signal: -48,
                secured: true,
                saved: true,
            }];
            for i in 0..18 {
                state.wifi_networks.push(WifiNetworkDto {
                    ssid: format!("{GREEK_TEXT} {i} — {CYRILLIC_TEXT}"),
                    signal: -50 - i,
                    secured: i % 2 == 0,
                    saved: i % 3 == 0,
                });
            }
        }
        Scenario::WifiPassword => {
            state.screen = Screen::Wifi;
            state.wifi_networks = vec![WifiNetworkDto {
                ssid: long_ssid(),
                signal: -48,
                secured: true,
                saved: true,
            }];
            state.wifi_ssid_draft = long_ssid();
            state.wifi_editing = WifiEditField::Password;
            state.wifi_password_draft =
                "correct-horse-battery-staple-12345-and-more-secret-text".into();
            state.wifi_status = Some(format!("Password required for {}", long_ssid()));
        }
        Scenario::WifiSsid => {
            state.screen = Screen::Wifi;
            state.wifi_ssid_draft = long_ssid();
            state.wifi_editing = WifiEditField::Ssid;
            state.wifi_status = None;
        }
        Scenario::WifiError => {
            state.screen = Screen::Wifi;
            state.wifi_status = Some(
                "Could not connect to the network. Check the password and that the access point is in range, then try again."
                    .into(),
            );
            state.wifi_networks = vec![WifiNetworkDto {
                ssid: long_ssid(),
                signal: -48,
                secured: true,
                saved: true,
            }];
        }
        Scenario::SleepCover => {
            kind = RenderKind::Sleep;
        }
        Scenario::SleepRuelle => {
            state.sleep_screen_mode = SleepScreenMode::RuelleDesign;
            kind = RenderKind::Sleep;
        }
        Scenario::SleepEmpty => {
            state = AppState::empty_offline();
            state.typography.night_mode = dark;
            kind = RenderKind::Sleep;
        }
        Scenario::Usb => {
            kind = RenderKind::Usb;
        }
    }

    let mut shell = Shell::new(state, clone_fonts(fonts));
    if matches!(scenario, Scenario::PdfTextPage | Scenario::PdfTextLight) {
        // Wait for the background PDF text extraction before the final frame.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !shell
            .state
            .active_book()
            .is_some_and(|b| b.pdf_text_ready())
            && std::time::Instant::now() < deadline
        {
            if !shell.poll_background(&mut display) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
    match kind {
        RenderKind::Normal => shell.render(&mut display, RefreshMode::Full),
        RenderKind::Sleep => shell.render_sleep_screen(&mut display),
        RenderKind::Usb => shell.render_usb_screen(&mut display),
        RenderKind::AccentRow => {
            shell.apply_action(Action::ShowAccents('a'), &mut display);
        }
    }
    Built {
        shell,
        display,
        kind,
    }
}

// ---------------------------------------------------------------------------
// Audit checks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Fault {
    ctx: String,
    kind: &'static str,
    detail: String,
}

impl Fault {
    fn new(ctx: &str, kind: &'static str, detail: impl Into<String>) -> Self {
        Self {
            ctx: ctx.to_string(),
            kind,
            detail: detail.into(),
        }
    }
}

fn overlaps(a: Rect, b: Rect) -> bool {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    x1 > x0 && y1 > y0
}

fn srgb_lin(c: u8) -> f32 {
    let v = c as f32 / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(rgb: [u8; 3]) -> f32 {
    0.2126 * srgb_lin(rgb[0]) + 0.7152 * srgb_lin(rgb[1]) + 0.0722 * srgb_lin(rgb[2])
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let la = luminance(a);
    let lb = luminance(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn is_backdrop(rect: Rect, action: &Action, spec: DisplaySpec) -> bool {
    if matches!(action, Action::Noop) {
        return true;
    }
    let full_w = rect.width >= (spec.width * 9 / 10);
    let full_h = rect.height >= (spec.height * 9 / 10);
    match action {
        Action::CloseReaderOverlay
        | Action::CloseStatusMenu
        | Action::CloseAnnotationSheet
        | Action::CloseDefinition
        | Action::DismissAccents
        | Action::ToggleReaderOverlay
        | Action::PrevPage
        | Action::NextPage => full_w || full_h,
        _ => false,
    }
}

fn is_small_target_exempt(action: &Action) -> bool {
    // Compact keyboard letter keys cannot be 9 mm wide ten across a 1072 px
    // screen; `register_hit` documents them as the one compact-target class.
    matches!(
        action,
        Action::KeyChar(_) | Action::KeyWikilinkPrefix | Action::CaretLeft | Action::CaretRight
    )
}

fn collect_sources(state: &AppState) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |s: &str| {
        if s.chars().count() >= 8 {
            out.push(s.to_string());
        }
    };
    add(&state.nostos_server_url);
    add(&state.device_name);
    add(&state.wifi_ssid_draft);
    if let Some(s) = &state.wifi_status {
        add(s);
    }
    if let Some(s) = &state.sync_error {
        add(s);
    }
    if let Some(s) = &state.status_banner {
        add(s);
    }
    if let Some(s) = &state.pair_status {
        add(s);
    }
    for b in &state.books {
        add(&b.title);
        add(&b.author);
        add(&b.chapter_title);
        for c in &b.document.chapters {
            add(&c.title);
            for p in &c.paragraphs {
                add(p);
            }
        }
        for t in &b.document.toc {
            add(&t.title);
        }
    }
    for t in &state.topics {
        add(&t.name);
        if let Some(d) = &t.description {
            add(d);
        }
    }
    for h in &state.highlights {
        add(&h.selected_text);
        add(&h.note);
    }
    for n in &state.wifi_networks {
        add(&n.ssid);
    }
    out
}

fn audit_case(
    scenario: Scenario,
    profile: DeviceProfile,
    dark: bool,
    built: &Built,
    faults: &mut Vec<Fault>,
    out_dir: Option<&Path>,
) {
    let theme = if dark { "dark" } else { "light" };
    let ctx = format!("{} [{} {}]", scenario.slug(), profile.slug(), theme);
    let spec = built.display.spec;
    if let Some(dir) = out_dir {
        built.display.save_png(&dir.join(format!(
            "{}_{}_{}.png",
            profile.slug(),
            theme,
            scenario.slug()
        )));
    }

    // --- Touch targets -----------------------------------------------------
    let min_tap = (108.0 * spec.dpi as f32 / 300.0).round() as u32;
    let hits = if matches!(built.kind, RenderKind::Sleep | RenderKind::Usb) {
        Vec::new()
    } else {
        built.shell.hit_areas()
    };
    let backdrop_flags: Vec<bool> = hits
        .iter()
        .map(|(rect, action)| is_backdrop(*rect, action, spec))
        .collect();
    // Controls under a later deliberate backdrop (a sheet or open overlay)
    // are shadowed and not reachable; check only the active layer.
    let shadowed: Vec<bool> = hits
        .iter()
        .enumerate()
        .map(|(i, (rect, _))| {
            if backdrop_flags[i] {
                return false;
            }
            let mut total = 0usize;
            let mut covered = 0usize;
            for gy in 0..8 {
                for gx in 0..8 {
                    let x = rect.x as f32 + (gx as f32 + 0.5) / 8.0 * rect.width as f32;
                    let y = rect.y as f32 + (gy as f32 + 0.5) / 8.0 * rect.height as f32;
                    total += 1;
                    if hits.iter().enumerate().skip(i + 1).any(|(j, (later, _))| {
                        backdrop_flags[j]
                            && x >= later.x as f32 - 2.0
                            && y >= later.y as f32 - 2.0
                            && x <= (later.x + later.width) as f32 + 2.0
                            && y <= (later.y + later.height) as f32 + 2.0
                    }) {
                        covered += 1;
                    }
                }
            }
            covered == total
        })
        .collect();
    for (i, (rect, action)) in hits.iter().enumerate() {
        if shadowed[i] {
            continue;
        }
        if rect.x + rect.width > spec.width || rect.y + rect.height > spec.height {
            faults.push(Fault::new(
                &ctx,
                "hit-off-screen",
                format!("{action:?} rect {:?}", rect),
            ));
        }
        let reader_highlight = matches!(action, Action::OpenHighlight(_))
            && built.shell.state.screen == Screen::Reader;
        let reader_link = matches!(action, Action::FollowLink { .. })
            && built.shell.state.screen == Screen::Reader;
        if !is_small_target_exempt(action)
            && !reader_highlight
            && !reader_link
            && (rect.width < min_tap || rect.height < min_tap)
        {
            faults.push(Fault::new(
                &ctx,
                "hit-too-small",
                format!(
                    "{action:?} is {}x{} (min {min_tap}) at {},{}",
                    rect.width, rect.height, rect.x, rect.y
                ),
            ));
        }
        for (j, (other, other_action)) in hits.iter().enumerate().skip(i + 1) {
            if shadowed[j] || !overlaps(*rect, *other) {
                continue;
            }
            if is_backdrop(*rect, action, spec) || is_backdrop(*other, other_action, spec) {
                continue;
            }
            faults.push(Fault::new(
                &ctx,
                "hit-overlap",
                format!(
                    "{action:?} {:?} overlaps {other_action:?} {:?}",
                    rect, other
                ),
            ));
        }
    }
    if !matches!(built.kind, RenderKind::Sleep | RenderKind::Usb) {
        for rect in built.shell.slider_touch_areas() {
            if rect.x + rect.width > spec.width || rect.y + rect.height > spec.height {
                faults.push(Fault::new(&ctx, "slider-off-screen", format!("{:?}", rect)));
            }
            if rect.width < min_tap || rect.height < min_tap {
                faults.push(Fault::new(
                    &ctx,
                    "slider-too-small",
                    format!(
                        "{}x{} (min {min_tap}) at {},{}",
                        rect.width, rect.height, rect.x, rect.y
                    ),
                ));
            }
            for (hit, action) in &hits {
                if !overlaps(rect, *hit) {
                    continue;
                }
                if is_backdrop(*hit, action, spec) {
                    continue;
                }
                faults.push(Fault::new(
                    &ctx,
                    "slider-hit-overlap",
                    format!("slider {:?} overlaps {action:?} {:?}", rect, hit),
                ));
            }
        }
    }

    // --- Text boxes --------------------------------------------------------
    let boxes = built.shell.recorded_text_boxes();
    let sources = collect_sources(&built.shell.state);
    let st = &built.shell.state;
    let inputs: [&str; 7] = [
        st.library_search_query.as_str(),
        st.topic_search_query.as_str(),
        st.note_draft.as_str(),
        st.goto_page_draft.as_str(),
        st.wifi_ssid_draft.as_str(),
        st.wifi_password_draft.as_str(),
        if st.pair_editing_url {
            st.nostos_server_url.as_str()
        } else {
            ""
        },
    ];
    for (i, tb) in boxes.iter().enumerate() {
        if tb.left < 0
            || tb.top < 0
            || tb.right > spec.width as i32
            || tb.bottom > spec.height as i32
        {
            faults.push(Fault::new(
                &ctx,
                "text-off-screen",
                format!(
                    "{:?} box {},{}..{},{} size {:.1}",
                    tb.text, tb.left, tb.top, tb.right, tb.bottom, tb.size
                ),
            ));
        }
        if tb.clipped_by_fill {
            faults.push(Fault::new(
                &ctx,
                "text-cut-by-fill",
                format!(
                    "{:?} box {},{}..{},{}",
                    tb.text, tb.left, tb.top, tb.right, tb.bottom
                ),
            ));
        }
        if let Some((cx0, cy0, cx1, cy1)) = tb.container {
            if tb.left < cx0 - 1 || tb.top < cy0 - 1 || tb.right > cx1 + 1 || tb.bottom > cy1 + 1 {
                faults.push(Fault::new(
                    &ctx,
                    "text-outside-container",
                    format!(
                        "{:?} box {},{}..{},{} outside container {},{}..{},{}",
                        tb.text, tb.left, tb.top, tb.right, tb.bottom, cx0, cy0, cx1, cy1
                    ),
                ));
            }
        }
        let cr = contrast(tb.color, tb.background);
        if cr < 4.5 {
            faults.push(Fault::new(
                &ctx,
                "text-contrast",
                format!(
                    "{:?} contrast {:.2} fg {:?} bg {:?} size {:.1}",
                    tb.text, cr, tb.color, tb.background, tb.size
                ),
            ));
        }
        // A recorded run that is a proper prefix of a source string and ends
        // in the middle of a Latin word without an ellipsis or hyphen is cut.
        // Single-character keys/initials, active input fields and scripts
        // that wrap between characters (CJK) are not truncation.
        let last_char = tb.text.chars().last();
        if last_char.is_some_and(|c| c.is_alphanumeric())
            && tb.text.is_ascii()
            && tb.text.chars().count() >= 3
            && !inputs.contains(&tb.text.as_str())
        {
            for src in &sources {
                if tb.text.len() < src.len()
                    && src.starts_with(&tb.text)
                    && src.chars().any(char::is_whitespace)
                {
                    let next = src[tb.text.len()..].chars().next();
                    if next.is_some_and(|c| c.is_alphanumeric()) {
                        faults.push(Fault::new(
                            &ctx,
                            "text-cut-mid-word",
                            format!("{:?} truncated from {:?}", tb.text, src),
                        ));
                        break;
                    }
                }
            }
        }
        for other in boxes.iter().skip(i + 1) {
            let x0 = tb.left.max(other.left);
            let y0 = tb.top.max(other.top);
            let x1 = tb.right.min(other.right);
            let y1 = tb.bottom.min(other.bottom);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            // Synthetic bold draws the same run twice, one pixel apart.
            if tb.text == other.text
                && (tb.left - other.left).abs() <= 2
                && (tb.top - other.top).abs() <= 2
            {
                continue;
            }
            faults.push(Fault::new(
                &ctx,
                "text-overlap",
                format!(
                    "{:?} {},{}..{},{} overlaps {:?} {},{}..{},{}",
                    tb.text,
                    tb.left,
                    tb.top,
                    tb.right,
                    tb.bottom,
                    other.text,
                    other.left,
                    other.top,
                    other.right,
                    other.bottom
                ),
            ));
        }
    }
}

fn run_audit(cases: &[(Scenario, DeviceProfile, bool)], label: &str) -> Vec<Fault> {
    let fonts = FontPack::load_default().expect("fonts");
    let out_dir = std::env::var_os("RUELLE_AUDIT_OUT").map(PathBuf::from);
    let mut faults = Vec::new();
    let start = std::time::Instant::now();
    for &(scenario, profile, dark) in cases {
        let built = build_scenario(scenario, profile, dark, &fonts);
        audit_case(
            scenario,
            profile,
            dark,
            &built,
            &mut faults,
            out_dir.as_deref(),
        );
    }
    eprintln!(
        "ui_audit {label}: {} renders in {:.2}s, {} faults",
        cases.len(),
        start.elapsed().as_secs_f64(),
        faults.len()
    );
    faults
}

fn report(faults: &[Fault]) {
    if faults.is_empty() {
        return;
    }
    let mut by_ctx: std::collections::BTreeMap<&str, Vec<&Fault>> =
        std::collections::BTreeMap::new();
    for f in faults {
        by_ctx.entry(&f.ctx).or_default().push(f);
    }
    let mut printed = 0usize;
    for (ctx, list) in &by_ctx {
        eprintln!("--- {ctx}: {} ---", list.len());
        for f in list {
            if printed >= 1200 {
                eprintln!("... (truncated)");
                return;
            }
            eprintln!("  [{}] {}", f.kind, f.detail);
            printed += 1;
        }
    }
}

fn normal_cases() -> Vec<(Scenario, DeviceProfile, bool)> {
    const PROFILES: [DeviceProfile; 3] = [
        DeviceProfile::ClaraBw,
        DeviceProfile::LibraColour,
        DeviceProfile::Elipsa2e,
    ];
    let mut cases = Vec::new();
    for (i, &scenario) in ALL_SCENARIOS.iter().enumerate() {
        // Every scenario in both light and dark; rotate profiles so all three
        // panels are exercised across the suite.
        let light_profile = PROFILES[i % PROFILES.len()];
        let dark_profile = PROFILES[(i + 1) % PROFILES.len()];
        cases.push((scenario, light_profile, false));
        cases.push((scenario, dark_profile, true));
    }
    cases
}

#[test]
fn ui_audit_all_screens() {
    let cases = normal_cases();
    let faults = run_audit(&cases, "normal");
    report(&faults);
    assert!(
        faults.is_empty(),
        "{} UI audit faults found across {} renders",
        faults.len(),
        cases.len()
    );
}

#[test]
#[ignore]
fn ui_audit_full_matrix() {
    const PROFILES: [DeviceProfile; 3] = [
        DeviceProfile::ClaraBw,
        DeviceProfile::LibraColour,
        DeviceProfile::Elipsa2e,
    ];
    let mut cases = Vec::new();
    for &scenario in ALL_SCENARIOS {
        for profile in PROFILES {
            for dark in [false, true] {
                cases.push((scenario, profile, dark));
            }
        }
    }
    let faults = run_audit(&cases, "full");
    report(&faults);
    assert!(
        faults.is_empty(),
        "{} UI audit faults found across {} renders",
        faults.len(),
        cases.len()
    );
}
