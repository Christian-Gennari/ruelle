//! Pure-Rust Ruelle application state, durable SQLite store, and EPUB/PDF reader
//! core. Decoupled from framebuffer / hardware drivers so every flow runs
//! identically in the Simulated E-Ink Backend and on real Kobo devices.

pub mod pdf_page;
mod pdf_text;
pub mod reader;
pub mod store;
pub mod text_edit;

use pdf_page::PdfBook;
pub use pdf_page::{PdfViewMode, PdfZoom};

use chrono::Utc;
pub use reader::FooterProgress;
use reader::{
    BookDocument, BookFormat, BookSearchResults, Layout, LineMeasure, PageFrame, Paginator,
    RenderedPage, TypographySettings,
};
pub mod dictionary;
pub mod hyphenation;
pub mod layout;

use ruelle_protocol::{
    extract_wikilink_topics, normalize_topic_name, HighlightColour, NoteKind, SourceAnchorKind,
    SyncSummaryDto, TopicKindDto, WifiNetworkDto, SYNC_STEP_KEYS,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use store::{
    LookupResumeOffer, NewAnnotation, RuelleStore, StoredAnnotation, StoredBook,
    StoredHighlightRow, StoredProgress, StoredTopic,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    FirstRun,
    Pair,
    Library,
    Topics,
    TopicDetail,
    Reader,
    BookSearch,
    TopicPicker,
    NoteComposer,
    Notes,
    Sync,
    Settings,
    Storage,
    Wifi,
}

impl Screen {
    /// True while a book is open, also behind its search, topic and note
    /// screens.
    pub fn in_book(self) -> bool {
        matches!(
            self,
            Self::Reader | Self::BookSearch | Self::TopicPicker | Self::NoteComposer
        )
    }
}

/// In-app Ruelle update state shown in Settings (#89).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        size_bytes: u64,
    },
    Installing {
        version: String,
    },
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WifiEditField {
    #[default]
    None,
    Ssid,
    Password,
}

const BOOK_SEARCH_MAX_HITS: usize = 250;
/// Above this much text a book search runs in the background so typing and
/// taps never wait for the scan.
const ASYNC_SEARCH_BYTES: usize = 200_000;

struct SearchJob {
    cancel: Arc<std::sync::atomic::AtomicBool>,
    rx: std::sync::mpsc::Receiver<SearchOutcome>,
}

struct SearchOutcome {
    id: u64,
    results: BookSearchResults,
}

/// Tab the reader's bottom Display sheet opens on; remembers the last used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayTab {
    #[default]
    Text,
    Page,
    Light,
}

impl DisplayTab {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Page => "page",
            Self::Light => "light",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "page" => Self::Page,
            "light" => Self::Light,
            _ => Self::Text,
        }
    }
}

/// Tab the Settings screen opens on; remembers the last used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Display,
    Sync,
    Books,
    Device,
}

impl SettingsTab {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Sync => "sync",
            Self::Books => "books",
            Self::Device => "device",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "sync" => Self::Sync,
            "books" => Self::Books,
            "device" => Self::Device,
            _ => Self::Display,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryFilter {
    #[default]
    All,
    Reading,
    Unread,
    Highlights,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibrarySort {
    #[default]
    Recent,
    Title,
    Author,
}

impl LibrarySort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::Title => "title",
            Self::Author => "author",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "title" => Self::Title,
            "author" => Self::Author,
            _ => Self::Recent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "Recent",
            Self::Title => "Title",
            Self::Author => "Author",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Recent => Self::Title,
            Self::Title => Self::Author,
            Self::Author => Self::Recent,
        }
    }
}

/// Sleep screen display mode (#78).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SleepScreenMode {
    #[default]
    BookCover,
    RuelleDesign,
}

impl SleepScreenMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BookCover => "book_cover",
            Self::RuelleDesign => "ruelle_design",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ruelle_design" | "ruelle" => Self::RuelleDesign,
            _ => Self::BookCover,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::BookCover => "Book cover",
            Self::RuelleDesign => "Ruelle design",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::BookCover => Self::RuelleDesign,
            Self::RuelleDesign => Self::BookCover,
        }
    }
}

/// Which Nostos library books manual sync downloads automatically (#82).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DownloadPolicy {
    #[default]
    All,
    ReadingOnly,
}

impl DownloadPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::ReadingOnly => "reading",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "reading" | "reading_only" => Self::ReadingOnly,
            _ => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All books",
            Self::ReadingOnly => "Only books I am reading",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::All => Self::ReadingOnly,
            Self::ReadingOnly => Self::All,
        }
    }
}

/// Filter for the Notes view (every highlight and margin note across books).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotesFilter {
    #[default]
    All,
    WithNotes,
    Unsynced,
}

/// State of the manual sync shown on the Sync screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SyncState {
    #[default]
    Idle,
    Running,
    Done,
    Failed(String),
}

/// Reader confirmation before removing more than one downloaded book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRemoval {
    pub book_ids: Vec<String>,
    pub bytes_freed: u64,
}

impl PendingRemoval {
    pub fn count(&self) -> usize {
        self.book_ids.len()
    }
}

/// The fixed Sync steps, in order, before, during and after a sync.
pub const SYNC_STEP_LABELS: [&str; 7] = [
    "Wi-Fi",
    "Library",
    "Topics",
    "Highlights & notes",
    "Reading places",
    "Books",
    "Wi-Fi off",
];

fn sent_received(sent: usize, received: usize, one: &str, many: &str) -> String {
    let noun = |n: usize| if n == 1 { one } else { many };
    match (sent, received) {
        (0, 0) => "Nothing new".into(),
        (s, 0) => format!("{s} {} sent", noun(s)),
        (0, r) => format!("{r} received"),
        (s, r) => format!("{s} {} sent, {r} received", noun(s)),
    }
}

/// Plain-word result for each fixed Sync step after a completed sync.
pub fn sync_step_results(summary: &SyncSummaryDto) -> Vec<String> {
    let library = match summary.books_updated {
        0 => "Nothing new".into(),
        1 => "1 book updated".into(),
        n => format!("{n} books updated"),
    };
    let topics = sent_received(
        summary.topics_pushed,
        summary.topics_pulled,
        "topic",
        "topics",
    );
    let notes = sent_received(
        summary.annotations_pushed,
        summary.annotations_pulled,
        "note",
        "notes",
    );
    let places = sent_received(
        summary.progress_pushed,
        summary.progress_pulled,
        "place",
        "places",
    );
    let books = if summary.cancelled {
        match summary.books_downloaded {
            0 => "Stopped".into(),
            1 => "Stopped · 1 book downloaded".into(),
            n => format!("Stopped · {n} books downloaded"),
        }
    } else {
        let mut parts = Vec::new();
        match summary.books_downloaded {
            0 => {}
            1 => parts.push("1 book downloaded".to_string()),
            n => parts.push(format!("{n} books downloaded")),
        }
        match summary.books_failed {
            0 => {}
            1 => parts.push("1 failed".to_string()),
            n => parts.push(format!("{n} failed")),
        }
        if let Some(notice) = &summary.low_space_notice {
            parts.push(notice.clone());
        }
        if parts.is_empty() {
            "Nothing new".into()
        } else {
            parts.join(" · ")
        }
    };
    vec![
        "Connected".into(),
        library,
        topics,
        notes,
        places,
        books,
        "Off".into(),
    ]
}

#[derive(Debug, Clone)]
pub struct Book {
    pub id: String,
    /// Shared by all editions of one work; `None` means the book is its own work.
    pub work_id: Option<String>,
    /// False for a book Ruelle cannot open (for example a paper book).
    pub has_file: bool,
    pub title: String,
    pub author: String,
    pub format: BookFormat,
    pub file_path: Option<String>,
    pub file_size: u64,
    pub reading_status: String,
    pub shelf_tags: Vec<String>,
    pub percent: u8,
    pub current_page: usize,
    pub total_pages: usize,
    pub chapter_title: String,
    pub remote_percent: Option<u8>,
    pub remote_locator: Option<String>,
    /// RFC 3339 timestamp of last open / progress update (for Recent sort and Storage).
    pub last_opened_at: String,
    /// Shared so cloning a `Book` (the renderer does, every frame) is cheap.
    pub document: Arc<BookDocument>,
    pub pages: Arc<Vec<RenderedPage>>,
    /// Inclusive `(first_page, last_page)` bounds per chapter index, computed
    /// once per pagination for O(1) footer chapter-progress lookup.
    pub chapter_page_ranges: Arc<Vec<(usize, usize)>>,
    /// `false` while only the library metadata is in memory. The EPUB/PDF is
    /// parsed and paginated on open (`AppState::ensure_book_loaded`), so start
    /// up and post-sync reloads stay fast however many books are downloaded.
    pub loaded: bool,
    /// Position to restore when the book is loaded.
    pub saved_progress: Option<StoredProgress>,
    /// Exact reading position kept across font changes, with the page it was
    /// resolved to. Repeated changes reuse it instead of rounding down to a
    /// page start each time; a page turn makes it stale.
    pub reflow_anchor: Option<((usize, usize, usize), usize)>,
    /// Previous page to jump back to after a non-adjacent jump (in-memory only).
    pub jump_back_page: Option<usize>,
    /// The file could not be opened and an error page is shown instead: never
    /// save progress or highlights against it.
    pub open_failed: bool,
    /// The book is in the Nostos library but its file is not on this Kobo:
    /// opening it asks `ruelled` to download it first.
    pub needs_download: bool,
    /// Open PDF page renderer and lazy text extractor (PDF books only).
    pub pdf: Option<Arc<PdfBook>>,
    /// Current PDF view (Page or Text); for PDFs the kept value is stored.
    pub pdf_view_mode: PdfViewMode,
    /// Current PDF zoom (Fit page / Fit width), kept per book.
    pub pdf_zoom: PdfZoom,
    /// Current part inside a Fit width PDF page.
    pub pdf_part: usize,
    /// True once the background PDF text extraction has been applied.
    pub pdf_text_loaded: bool,
    /// `(text_page, pdf_page)` remembered across a Page -> Text switch so a
    /// round trip returns to the exact PDF page even when a text screen spans
    /// two PDF pages.
    pub pdf_anchor: Option<(usize, usize)>,
}

/// Lightweight document shown for a book that is not loaded (yet).
fn placeholder_document(title: &str, author: &str, downloaded: bool) -> BookDocument {
    let text = if downloaded {
        format!("Opening '{title}' by {author}…")
    } else {
        format!("'{title}' by {author} · not on this Kobo")
    };
    BookDocument::from_paragraphs(
        title.to_string(),
        author.to_string(),
        title.to_string(),
        vec![text],
    )
}

/// Library entry for a stored book without reading its file.
fn lazy_book(
    sb: StoredBook,
    prog: Option<StoredProgress>,
    viewport_w: u32,
    viewport_h: u32,
    typography: &TypographySettings,
) -> Book {
    let downloaded = sb.file_path.is_some();
    let last_opened_at = prog
        .as_ref()
        .map(|p| p.updated_at.clone())
        .unwrap_or_else(|| sb.updated_at.clone());
    let file_size = if sb.file_size > 0 {
        sb.file_size
    } else {
        sb.file_path
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            .unwrap_or(0)
    };
    let mut book = Book {
        document: Arc::new(placeholder_document(&sb.title, &sb.author, downloaded)),
        id: sb.id,
        work_id: sb.work_id,
        has_file: sb.has_file,
        title: sb.title,
        author: sb.author,
        format: if sb.format == "pdf" {
            BookFormat::Pdf
        } else {
            BookFormat::Epub
        },
        file_path: sb.file_path,
        file_size,
        reading_status: sb.reading_status,
        shelf_tags: sb.shelf_tags,
        percent: prog.as_ref().map(|p| p.percent).unwrap_or(0),
        current_page: 0,
        total_pages: 1,
        chapter_title: String::new(),
        remote_percent: prog.as_ref().and_then(|p| p.remote_percent),
        remote_locator: prog.as_ref().and_then(|p| p.remote_locator.clone()),
        last_opened_at,
        pages: Arc::new(Vec::new()),
        chapter_page_ranges: Arc::new(Vec::new()),
        loaded: !downloaded,
        saved_progress: prog,
        reflow_anchor: None,
        jump_back_page: None,
        open_failed: false,
        needs_download: !downloaded,
        pdf: None,
        pdf_view_mode: if sb.format == "pdf" {
            PdfViewMode::Page
        } else {
            PdfViewMode::Text
        },
        pdf_zoom: PdfZoom::FitPage,
        pdf_part: 0,
        pdf_text_loaded: false,
        pdf_anchor: None,
    };
    // A downloaded book is paginated on open; its placeholder has no reader
    // page to show yet.
    if book.loaded {
        book.repaginate(viewport_w, viewport_h, typography);
    }
    book
}

fn placeholder_pdf_document(title: &str, author: &str, page_count: usize) -> BookDocument {
    let mut doc = BookDocument::from_paragraphs(
        title.to_string(),
        author.to_string(),
        title.to_string(),
        Vec::new(),
    );
    doc.format = BookFormat::Pdf;
    let _ = page_count;
    doc
}

fn synthetic_pdf_pages(page_count: usize) -> Vec<RenderedPage> {
    (0..page_count.max(1))
        .map(|i| RenderedPage {
            global_page_index: i,
            chapter_index: i,
            chapter_title: format!("Page {}", i + 1),
            locator: format!("pdf:page:{}", i + 1),
            paragraphs: Vec::new(),
        })
        .collect()
}

fn apply_pdf_preferences(
    books: &mut [Book],
    view_modes: &HashMap<String, String>,
    zooms: &HashMap<String, String>,
) {
    for book in books {
        if book.format == BookFormat::Pdf {
            if let Some(mode) = view_modes.get(&book.id) {
                book.pdf_view_mode = PdfViewMode::from_name(mode);
            }
            if let Some(zoom) = zooms.get(&book.id) {
                book.pdf_zoom = PdfZoom::from_name(zoom);
            }
        } else {
            book.pdf_view_mode = PdfViewMode::Text;
        }
    }
}

fn pdf_text_has_content(doc: &BookDocument) -> bool {
    doc.chapters.iter().any(|c| {
        c.paragraphs.iter().any(|p| {
            let t = p.trim();
            !t.is_empty()
                && t != "(Empty PDF document.)"
                && !(t.starts_with("[PDF Page ") && t.ends_with(']'))
        })
    })
}

impl Book {
    pub fn is_pdf(&self) -> bool {
        self.format == BookFormat::Pdf
    }

    pub fn is_pdf_page_view(&self) -> bool {
        self.is_pdf()
            && self.pdf.is_some()
            && self.pdf_view_mode == PdfViewMode::Page
            && !self.open_failed
    }

    pub fn pdf_page_count(&self) -> usize {
        self.pdf
            .as_ref()
            .map(|p| p.page_count.max(1))
            .unwrap_or_else(|| self.total_pages.max(1))
    }

    pub fn pdf_has_text(&self) -> bool {
        self.pdf.as_ref().is_some_and(|p| p.has_text())
    }

    pub fn pdf_text_ready(&self) -> bool {
        !self.is_pdf() || self.pdf_text_loaded
    }

    /// Title or chapter name shown for page `index` in the active view.
    pub fn page_title_at(&self, index: usize) -> String {
        if self.is_pdf_page_view() || (self.is_pdf() && !self.pdf_text_loaded) {
            return format!("Page {}", index + 1);
        }
        self.pages
            .get(index)
            .map(|p| p.chapter_title.clone())
            .unwrap_or_else(|| self.chapter_title.clone())
    }

    /// Source PDF page (0-based) shown by the current text page.
    pub fn current_pdf_page(&self) -> usize {
        let count = self.pdf_page_count();
        if self.is_pdf_page_view() || !self.pdf_text_loaded {
            return self.current_page.min(count.saturating_sub(1));
        }
        if let Some(page) = self.pages.get(self.current_page) {
            if let Some(page1) = locator_pdf_page(&page.locator) {
                return (page1 - 1).min(count.saturating_sub(1));
            }
            if let Some(first) = page.paragraphs.first() {
                if let Some(page1) = self.document.pdf_page_for_char(
                    page.chapter_index,
                    first.paragraph_index,
                    first.start_char,
                ) {
                    return (page1 - 1).min(count.saturating_sub(1));
                }
            }
        }
        self.current_page.min(count.saturating_sub(1))
    }

    fn rendered_page_covers_pdf_page(&self, page: &RenderedPage, target_page: usize) -> bool {
        if locator_pdf_page(&page.locator) == Some(target_page) {
            return true;
        }
        for pp in &page.paragraphs {
            let end = pp.start_char + pp.text.chars().count();
            let pages = self.document.pdf_pages_for_range(
                page.chapter_index,
                pp.paragraph_index,
                pp.start_char,
                end,
            );
            if pages.contains(&target_page) {
                return true;
            }
        }
        false
    }

    /// Text screen that holds source PDF page `pdf_idx` (0-based).
    pub fn text_page_for_pdf_page(&self, pdf_idx: usize) -> usize {
        if self.pages.is_empty() {
            return 0;
        }
        if !self.is_pdf() || !self.pdf_text_loaded {
            return pdf_idx.min(self.pages.len() - 1);
        }
        let target = pdf_idx + 1;
        if let Some(i) = self
            .pages
            .iter()
            .position(|p| self.rendered_page_covers_pdf_page(p, target))
        {
            return i;
        }
        if let Some(i) = self
            .pages
            .iter()
            .position(|p| locator_pdf_page(&p.locator).is_some_and(|n| n >= target))
        {
            return i;
        }
        self.pages.len() - 1
    }

    pub fn repaginate(&mut self, width: u32, height: u32, typo: &TypographySettings) {
        self.repaginate_with(width, height, typo, None);
    }

    /// Re-paginate and stay on the same text: the page that holds the first
    /// paragraph of the page shown before.
    pub fn repaginate_with(
        &mut self,
        width: u32,
        height: u32,
        typo: &TypographySettings,
        layout: Option<Layout<'_>>,
    ) {
        if self.is_pdf() {
            if !self.pdf_text_loaded {
                if self.pdf_view_mode == PdfViewMode::Page {
                    self.total_pages = self.pdf_page_count();
                    self.current_page = self.current_page.min(self.total_pages - 1);
                }
                return;
            }
            if self.pdf_view_mode == PdfViewMode::Page {
                // Keep the PDF page position while text pagination updates in
                // the background for a later switch to Text view.
                self.pages = Arc::new(Paginator::paginate_with(
                    &self.document,
                    width,
                    height,
                    typo,
                    layout,
                ));
                self.chapter_page_ranges = Arc::new(compute_chapter_page_ranges(
                    &self.pages,
                    &self.document.toc,
                    self.document.chapters.len(),
                ));
                self.total_pages = self.pdf_page_count();
                self.current_page = self.current_page.min(self.total_pages - 1);
                self.reflow_anchor = None;
                return;
            }
        }
        // Anchor on the first word shown, not the start of its paragraph: a
        // page that begins mid-paragraph would otherwise drift backwards on
        // every font change.
        let anchor = match self.reflow_anchor {
            Some((key, page)) if page == self.current_page => Some(key),
            _ => page_start_keys(&self.pages).get(self.current_page).copied(),
        };
        self.pages = Arc::new(Paginator::paginate_with(
            &self.document,
            width,
            height,
            typo,
            layout,
        ));
        self.chapter_page_ranges = Arc::new(compute_chapter_page_ranges(
            &self.pages,
            &self.document.toc,
            self.document.chapters.len(),
        ));
        self.total_pages = self.pages.len().max(1);
        if let Some(anchor) = anchor {
            if let Some(i) = page_start_keys(&self.pages)
                .iter()
                .rposition(|k| *k <= anchor)
            {
                self.current_page = i;
            }
        }
        self.reflow_anchor = anchor.map(|a| (a, self.current_page.min(self.total_pages - 1)));
        if self.current_page >= self.total_pages {
            self.current_page = self.total_pages - 1;
        }
        if self.is_pdf() && self.pdf_anchor.is_some_and(|(tp, _)| tp != usize::MAX) {
            let current = self.current_page;
            let updated = self.pages.get(current).and_then(|page| {
                let first = page.paragraphs.first()?;
                let page1 = self.document.pdf_page_for_char(
                    page.chapter_index,
                    first.paragraph_index,
                    first.start_char,
                )?;
                Some((current, page1.saturating_sub(1)))
            });
            self.pdf_anchor = updated;
        }
        if let Some(back) = self.jump_back_page {
            self.jump_back_page = Some(back.min(self.total_pages - 1));
        }
        if let Some(p) = self.pages.get(self.current_page) {
            self.chapter_title = p.chapter_title.clone();
        }
    }

    /// Inclusive `(first_page, last_page)` of the current chapter, computed
    /// once per pagination (O(1) lookup per frame).
    pub fn current_chapter_bounds(&self) -> (usize, usize) {
        let ch = self.active_page().map(|p| p.chapter_index).unwrap_or(0);
        self.chapter_page_ranges
            .get(ch)
            .copied()
            .unwrap_or((0, self.total_pages.saturating_sub(1)))
    }

    /// Returns `(pages_left, chapter_percent)` for the current chapter.
    /// A single-page chapter (or a book with no rendered pages) reports 0 pages
    /// left and 100 percent; the last page of any chapter does too.
    pub fn chapter_progress(&self) -> (usize, u8) {
        if let Some((pages_left, _, pct)) = self.chapter_progress_at(self.current_page) {
            return (pages_left, pct);
        }
        let (first, last) = self.current_chapter_bounds();
        let cur = self.current_page.clamp(first, last);
        let pages_left = last.saturating_sub(cur);
        let span = last.saturating_sub(first);
        let pct = ((cur - first) * 100)
            .checked_div(span)
            .map_or(100, |p| p.min(100) as u8);
        (pages_left, pct)
    }

    /// Chapter progress for an arbitrary rendered page: `(pages_left,
    /// chapter_pages, chapter_percent)`. `None` when the page does not exist
    /// (for example a PDF in Page view before text extraction).
    pub fn chapter_progress_at(&self, page_index: usize) -> Option<(usize, usize, u8)> {
        let page = self.pages.get(page_index)?;
        let (first, last) = self
            .chapter_page_ranges
            .get(page.chapter_index)
            .copied()
            .or_else(|| {
                let first = self
                    .pages
                    .iter()
                    .position(|p| p.chapter_index == page.chapter_index)?;
                let last = self
                    .pages
                    .iter()
                    .rposition(|p| p.chapter_index == page.chapter_index)?;
                Some((first, last))
            })?;
        if first > last || page_index < first || page_index > last {
            return None;
        }
        let chapter_pages = last - first + 1;
        let pages_left = last - page_index;
        let span = last - first;
        let pct = ((page_index - first) * 100)
            .checked_div(span)
            .map_or(100, |p| p.min(100) as u8);
        Some((pages_left, chapter_pages, pct))
    }

    /// Full-text in-memory search across the loaded book (#75).
    pub fn search(&self, query: &str, max_hits: usize) -> BookSearchResults {
        reader::search_book(&self.document, &self.pages, query, max_hits)
    }

    /// Page holding a chapter position. Falls back to the paragraph, then to
    /// the first page of the chapter when the exact offset is not on a page.
    pub fn page_for_position(
        &self,
        chapter_index: usize,
        paragraph_index: usize,
        char_offset: usize,
    ) -> Option<usize> {
        let paragraph_count = self
            .document
            .chapters
            .get(chapter_index)
            .map_or(0, |c| c.paragraphs.len());
        if paragraph_index >= paragraph_count {
            return self
                .pages
                .iter()
                .rposition(|page| page.chapter_index == chapter_index);
        }
        let mut chapter_start: Option<usize> = None;
        let mut paragraph_start: Option<usize> = None;
        let mut paragraph_end: Option<usize> = None;
        for (idx, page) in self.pages.iter().enumerate() {
            if page.chapter_index != chapter_index {
                continue;
            }
            chapter_start.get_or_insert(idx);
            for pp in &page.paragraphs {
                if pp.paragraph_index != paragraph_index {
                    continue;
                }
                let start = pp.start_char;
                let end = start + pp.text.chars().count();
                if char_offset >= start && char_offset < end {
                    return Some(idx);
                }
                if char_offset == end {
                    paragraph_end = Some(idx);
                }
                paragraph_start.get_or_insert(idx);
            }
        }
        paragraph_end.or(paragraph_start).or(chapter_start)
    }

    /// Open at the saved position after pagination. Progress pulled from
    /// Nostos carries a locator and a percent but no Ruelle page index (it is
    /// stored as page 0 of 1), so trusting `page_index` alone reopened such
    /// books on page 1 although the library showed e.g. 44 %.
    pub fn place_at_saved_progress(&mut self, prog: Option<&StoredProgress>) {
        let Some(prog) = prog else {
            return;
        };
        if self.is_pdf() && self.pdf.is_some() {
            let pdf_pages = self.pdf_page_count();
            let by_pdf = locator_pdf_page(&prog.locator)
                .map(|p| (p - 1).min(pdf_pages - 1))
                .or_else(|| {
                    if prog.percent > 0 {
                        Some((prog.percent as usize * (pdf_pages - 1)) / 100)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| prog.page_index.min(pdf_pages - 1));
            if self.pdf_view_mode == PdfViewMode::Page || !self.pdf_text_loaded {
                self.current_page = by_pdf;
                self.total_pages = pdf_pages;
                self.chapter_title = format!("Page {}", self.current_page + 1);
            } else {
                self.current_page = self.text_page_for_pdf_page(by_pdf);
                self.total_pages = self.pages.len().max(1);
                if let Some(p) = self.pages.get(self.current_page) {
                    self.chapter_title = p.chapter_title.clone();
                }
            }
            return;
        }
        let last = self.total_pages.saturating_sub(1);
        let by_percent = (prog.percent as usize * last) / 100;
        let same_layout = prog.total_pages == self.total_pages
            && prog.page_index < self.pages.len()
            && self
                .pages
                .get(prog.page_index)
                .is_some_and(|p| p.locator == prog.locator);
        let page = if same_layout {
            // The layout did not change, so the page index is exact even
            // when several pages share a paragraph-level locator.
            prog.page_index
        } else if let Some(i) = self.pages.iter().position(|p| p.locator == prog.locator) {
            i
        } else if let Some(i) = self.page_for_saved_locator(&prog.locator) {
            // The page frame changed (for example when the bottom notice
            // strip was reclaimed for text), so the old page start is now in
            // the middle of a page. Land on the page holding those words.
            i
        } else if prog.total_pages == self.total_pages && prog.total_pages > 1 {
            prog.page_index
        } else if let Some(chapter) = reader::cfi_spine_index(&prog.locator).and_then(|spine| {
            self.document
                .chapters
                .iter()
                .find(|c| c.spine_index == spine)
                .map(|c| c.index)
        }) {
            // A Nostos position names the chapter exactly; the percent only
            // picks the page inside it when it agrees.
            let first = self.pages.iter().position(|p| p.chapter_index == chapter);
            let last_in = self.pages.iter().rposition(|p| p.chapter_index == chapter);
            match (first, last_in) {
                (Some(a), Some(b)) if (a..=b).contains(&by_percent) => by_percent,
                (Some(a), _) => a,
                _ => by_percent,
            }
        } else if prog.percent > 0 {
            by_percent
        } else {
            prog.page_index
        };
        self.current_page = page.min(last);
        if let Some(p) = self.pages.get(self.current_page) {
            self.chapter_title = p.chapter_title.clone();
        }
    }

    /// Page holding the first words named by a version-2 page locator
    /// (`.../1:offset`). The page frame can change between releases, so the
    /// saved page locator may no longer start a page; the character offset
    /// still names the same text.
    fn page_for_saved_locator(&self, locator: &str) -> Option<usize> {
        let after = locator.split("/1:").nth(1)?;
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        let char_offset: usize = digits.parse().ok()?;
        let spine = reader::cfi_spine_index(locator)?;
        let chapter = self
            .document
            .chapters
            .iter()
            .find(|c| c.spine_index == spine)?;
        let paragraph = reader::cfi_paragraph_index(locator).unwrap_or(0);
        self.page_for_position(chapter.index, paragraph, char_offset)
    }

    /// Restore an old saved position after the page frame changed (the
    /// running head and footer moved to full-screen text). Re-paginate the
    /// old frame, find the first words of the old page, and land on the new
    /// page that holds those words instead of trusting the old page number.
    pub fn place_at_legacy_progress(
        &mut self,
        prog: &StoredProgress,
        old_pages: &[RenderedPage],
    ) -> bool {
        if old_pages.is_empty() || self.pages.is_empty() {
            return false;
        }
        let old_idx = prog.page_index.min(old_pages.len() - 1);
        let old = &old_pages[old_idx];
        let Some(first) = old.paragraphs.first() else {
            return false;
        };
        let (chapter, paragraph, start_char) =
            (old.chapter_index, first.paragraph_index, first.start_char);
        let mut found = None;
        for (i, page) in self.pages.iter().enumerate() {
            if page.chapter_index != chapter {
                continue;
            }
            for pp in &page.paragraphs {
                if pp.paragraph_index == paragraph && pp.start_char <= start_char {
                    found = Some(i);
                }
            }
        }
        let Some(page) = found else {
            return false;
        };
        self.current_page = page.min(self.total_pages.saturating_sub(1));
        if let Some(p) = self.pages.get(self.current_page) {
            self.chapter_title = p.chapter_title.clone();
        }
        if self.total_pages > 1 {
            self.percent = ((self.current_page * 100) / (self.total_pages - 1)).min(100) as u8;
        }
        true
    }

    pub fn active_page(&self) -> Option<&RenderedPage> {
        self.pages.get(self.current_page)
    }

    pub fn paragraphs(&self) -> Vec<String> {
        self.active_page()
            .map(|p| p.paragraphs.iter().map(|pp| pp.text.clone()).collect())
            .unwrap_or_default()
    }

    pub fn is_downloaded(&self) -> bool {
        !self.needs_download
    }

    pub fn is_finished(&self) -> bool {
        // The status wins once it is set, so a book marked "Reading" again
        // after its last page no longer shows as finished.
        if self.reading_status.is_empty() {
            self.percent >= 100
        } else {
            self.reading_status.eq_ignore_ascii_case("finished")
        }
    }

    /// "unread", "reading" or "finished", as the library menu shows it.
    pub fn status_key(&self) -> &'static str {
        if self.is_finished() {
            "finished"
        } else if self.reading_status.eq_ignore_ascii_case("reading") || self.percent > 0 {
            "reading"
        } else {
            "unread"
        }
    }

    /// A book currently being read or tagged `"kobo"` is never removed
    /// automatically (#82).
    pub fn is_protected_from_auto_removal(&self) -> bool {
        let reading = self.reading_status.eq_ignore_ascii_case("reading")
            || (self.percent > 0 && self.percent < 100);
        let kobo_tagged = self
            .shelf_tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("kobo"));
        reading || kobo_tagged
    }
}

/// Compute inclusive `(first_page, last_page)` per `chapter_index` once per
/// pagination, grouping untitled continuation files under their TOC section.
fn compute_chapter_page_ranges(
    pages: &[RenderedPage],
    toc: &[reader::TocEntry],
    chapter_count: usize,
) -> Vec<(usize, usize)> {
    let max_ch = pages
        .iter()
        .map(|p| p.chapter_index)
        .max()
        .map(|m| m + 1)
        .unwrap_or(0)
        .max(chapter_count)
        .max(1);
    let mut raw: Vec<Option<(usize, usize)>> = vec![None; max_ch];
    for (pi, p) in pages.iter().enumerate() {
        if let Some(slot) = raw.get_mut(p.chapter_index) {
            match slot {
                Some((_, last)) => *last = pi,
                None => *slot = Some((pi, pi)),
            }
        }
    }
    let last_global = pages.len().saturating_sub(1);
    let mut out: Vec<(usize, usize)> = raw
        .iter()
        .map(|opt| opt.unwrap_or((0, last_global)))
        .collect();

    // Merge continuation chapters that share a TOC section.
    if !toc.is_empty() {
        for (i, entry) in toc.iter().enumerate() {
            let start_ch = entry.chapter_index.min(max_ch);
            let end_ch = toc
                .get(i + 1)
                .map(|next| next.chapter_index.min(max_ch))
                .unwrap_or(max_ch);
            if start_ch >= end_ch {
                continue;
            }
            let mut section: Option<(usize, usize)> = None;
            for r in raw[start_ch..end_ch].iter().flatten() {
                section = Some(match section {
                    Some((a, b)) => (a.min(r.0), b.max(r.1)),
                    None => *r,
                });
            }
            if let Some(bounds) = section {
                for slot in &mut out[start_ch..end_ch] {
                    *slot = bounds;
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Topic {
    pub id: String,
    pub name: String,
    pub normalized_name: String,
    pub kind_id: Option<String>,
    pub description: Option<String>,
}

fn build_topic_index(topics: &[Topic]) -> std::collections::HashMap<String, usize> {
    topics
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), i))
        .collect()
}

fn count_highlights(
    highlights: &[Highlight],
) -> (
    std::collections::HashMap<String, usize>,
    std::collections::HashMap<String, usize>,
) {
    let mut by_book = std::collections::HashMap::new();
    let mut by_topic = std::collections::HashMap::new();
    for h in highlights {
        *by_book.entry(h.book_id.clone()).or_insert(0) += 1;
        for tid in &h.topic_ids {
            *by_topic.entry(tid.clone()).or_insert(0) += 1;
        }
    }
    (by_book, by_topic)
}

/// Mirror the status transition `RuelleStore::save_progress` makes in SQLite
/// so the live library entry does not disagree with a reopened state.
fn sync_reading_status_from_progress(book: &mut Book) {
    if book.percent >= 98 {
        book.reading_status = "finished".into();
    } else if !book.reading_status.eq_ignore_ascii_case("finished")
        && (book.percent > 0 || book.current_page > 0)
    {
        book.reading_status = "reading".into();
    }
}

/// Where a highlight resolved inside its loaded book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightPlace {
    /// A text range in one chapter. Character offsets are [start, end) in
    /// `Chapter::paragraphs[paragraph]`.
    Text {
        chapter_index: usize,
        start_paragraph: usize,
        start_char: usize,
        end_paragraph: usize,
        end_char: usize,
    },
    /// A PDF page anchor with no text mark (page note, bookmark, or unmatched
    /// quote). Opening it goes to this 1-based source page.
    PdfPage { page: usize },
    /// Unmatched text whose CFI names a chapter. Opening it goes to the
    /// chapter start and no mark is drawn.
    Chapter {
        chapter_index: usize,
        paragraph: Option<usize>,
    },
    /// No usable place in this book: never draw a mark or move the reader.
    NotFound,
}

impl HighlightPlace {
    /// Legacy single-paragraph span when this is a one-paragraph text range.
    pub fn single_paragraph_span(self) -> Option<Option<(usize, usize)>> {
        match self {
            Self::Text {
                start_paragraph,
                start_char,
                end_paragraph,
                end_char,
                ..
            } if start_paragraph == end_paragraph => {
                Some((start_char < end_char).then_some((start_char, end_char)))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Highlight {
    pub id: String,
    pub book_id: String,
    /// Chapter (`Chapter::index`) and paragraph within it. Both are needed:
    /// paragraph numbers repeat in every chapter.
    pub chapter_index: usize,
    pub paragraph_index: usize,
    /// Last paragraph in the same chapter covered by a multi-paragraph range.
    pub end_paragraph_index: usize,
    /// Optional sub-paragraph character span `[start_char..end_char)` inside
    /// `chapter.paragraphs[paragraph_index]`. `None` highlights the whole paragraph.
    /// For multi-paragraph highlights this holds the char offsets in the first
    /// and last paragraph; `place` is the source of truth.
    pub start_char: Option<usize>,
    pub end_char: Option<usize>,
    /// Resolved place (single or multi paragraph text, PDF page, chapter hint,
    /// or not found). Set only when the book loads; never persisted.
    pub place: HighlightPlace,
    pub selected_text: String,
    pub note: String,
    pub colour: HighlightColour,
    pub cfi_range: Option<String>,
    pub source_anchor_kind: SourceAnchorKind,
    pub source_anchor_value: Option<String>,
    pub context_before: Option<String>,
    pub context_after: Option<String>,
    pub topic_ids: Vec<String>,
    pub synced: bool,
}

impl Highlight {
    /// Span to draw in one paragraph of `chapter`: `None` outside the covered
    /// range, `Some(None)` for a whole paragraph, `Some(Some((start, end)))`
    /// for a partial paragraph. Unresolved and PDF-page marks draw nothing.
    pub fn mark_span_in(&self, chapter: usize, paragraph: usize) -> Option<Option<(usize, usize)>> {
        let HighlightPlace::Text {
            chapter_index,
            start_paragraph,
            start_char,
            end_paragraph,
            end_char,
        } = self.place
        else {
            return None;
        };
        if chapter_index != chapter || paragraph < start_paragraph || paragraph > end_paragraph {
            return None;
        }
        if start_paragraph == end_paragraph {
            if start_char >= end_char {
                return None;
            }
            if self.start_char.is_none() && self.end_char.is_none() {
                return Some(None);
            }
            return Some(Some((start_char, end_char)));
        }
        if paragraph == start_paragraph {
            if start_char == 0 {
                Some(None)
            } else {
                Some(Some((start_char, usize::MAX)))
            }
        } else if paragraph == end_paragraph {
            Some((end_char > 0).then_some((0, end_char)))
        } else {
            Some(None)
        }
    }

    fn set_place(&mut self, place: HighlightPlace, doc: Option<&BookDocument>) {
        self.place = place;
        match place {
            HighlightPlace::Text {
                chapter_index,
                start_paragraph,
                start_char,
                end_paragraph,
                end_char,
            } => {
                self.chapter_index = chapter_index;
                self.paragraph_index = start_paragraph;
                self.end_paragraph_index = end_paragraph;
                if start_paragraph == end_paragraph {
                    let len = doc
                        .and_then(|d| d.chapters.get(chapter_index))
                        .and_then(|c| c.paragraphs.get(start_paragraph))
                        .map(|p| p.chars().count())
                        .unwrap_or(end_char);
                    if start_char == 0 && end_char >= len {
                        self.start_char = None;
                        self.end_char = None;
                    } else {
                        self.start_char = Some(start_char);
                        self.end_char = Some(end_char);
                    }
                } else {
                    self.start_char = Some(start_char);
                    self.end_char = Some(end_char);
                }
            }
            HighlightPlace::PdfPage { page } => {
                let (chapter, paragraphs) = doc
                    .map(|d| pdf_page_hint(d, page))
                    .unwrap_or((None, Vec::new()));
                self.chapter_index = chapter.unwrap_or(0);
                self.paragraph_index = paragraphs.first().copied().unwrap_or(0);
                self.end_paragraph_index = self.paragraph_index;
                self.start_char = None;
                self.end_char = None;
            }
            HighlightPlace::Chapter {
                chapter_index,
                paragraph,
            } => {
                self.chapter_index = chapter_index;
                self.paragraph_index = paragraph.unwrap_or(0);
                self.end_paragraph_index = self.paragraph_index;
                self.start_char = None;
                self.end_char = None;
            }
            HighlightPlace::NotFound => {
                self.chapter_index = 0;
                self.paragraph_index = 0;
                self.end_paragraph_index = 0;
                self.start_char = None;
                self.end_char = None;
            }
        }
    }
}

/// Text target remembered by the open Definition sheet so the reader can
/// still save a highlight after a transient long-press highlight was removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionTarget {
    pub book_id: String,
    pub chapter_index: usize,
    pub paragraph_index: usize,
    pub start_char: Option<usize>,
    pub end_char: Option<usize>,
    pub raw_word: String,
    pub selected_text: String,
}

/// One temporary "Undo" after "Read from here" moved the saved place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceMovedUndo {
    pub book_id: String,
    pub previous: Option<StoredProgress>,
    pub previous_page: usize,
    pub previous_percent: u8,
    pub previous_status: String,
    pub previous_chapter_title: String,
    pub previous_saved_progress: Option<StoredProgress>,
}

/// Open-reader lookup session: jumps, notes and searches never move the saved
/// reading place until the reader explicitly chooses "Read from here".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LookupState {
    /// True while the reader is looking up away from the saved place.
    pub active: bool,
    /// True for a finished book opened for reference: never saves progress
    /// until the reader confirms "Read again".
    pub finished: bool,
    /// Exact saved progress snapshot before the lookup session (None for an
    /// unstarted book).
    pub saved_place: Option<StoredProgress>,
    pub saved_page: Option<usize>,
    pub saved_chapter_title: Option<String>,
    /// Set after five or more consecutive single-page turns in one direction.
    pub emphasize_read_from_here: bool,
    /// Clean confirmation overlay on a finished book before "Read again".
    pub confirm_read_again: bool,
    pub consecutive_turns: u8,
    /// +1 for NextPage, -1 for PrevPage, 0 before any turn.
    pub last_turn_direction: i8,
    /// One-time resume offer shown when the book opens at its saved place.
    pub resume_offer: Option<LookupResumeOffer>,
    /// Temporary "Place moved | Undo" strip after "Read from here".
    pub place_moved_undo: Option<PlaceMovedUndo>,
}

impl LookupState {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn has_strip(&self) -> bool {
        self.active || self.place_moved_undo.is_some() || self.resume_offer.is_some()
    }
}

/// `sync_kv` key holding the remembered edition choice per work (JSON map).
const EDITION_CHOICES_KEY: &str = "edition_choices";

pub struct AppState {
    pub store: RuelleStore,
    pub screen: Screen,
    pub library_filter: LibraryFilter,
    pub library_sort: LibrarySort,
    /// Explicit edition choice per work (work key -> book id), so the library
    /// remembers which edition the reader picked.
    pub edition_choices: HashMap<String, String>,
    pub library_search_open: bool,
    pub library_search_query: String,
    pub library_search_keyboard_open: bool,
    pub notes_filter: NotesFilter,
    pub books: Vec<Book>,
    pub active_book_index: usize,
    pub topic_kinds: Vec<TopicKindDto>,
    pub topics: Vec<Topic>,
    pub active_kind_filter: Option<String>,
    pub selected_topic_id: Option<String>,
    pub highlights: Vec<Highlight>,
    pub book_highlight_counts: std::collections::HashMap<String, usize>,
    pub topic_highlight_counts: std::collections::HashMap<String, usize>,
    topic_index: std::collections::HashMap<String, usize>,
    pub active_highlight_index: Option<usize>,
    pub active_pen: HighlightColour,

    // Reader sheets & overlays
    pub reader_overlay_open: bool,
    pub toc_open: bool,
    /// Library book whose reading-status menu is open (long-press a book).
    pub status_menu_book: Option<usize>,
    /// Page of the Contents panel; `None` opens on the current chapter.
    pub toc_page: Option<usize>,
    /// Page of the reader's Highlights panel.
    pub highlights_page: usize,
    pub typography_sheet_open: bool,
    pub highlights_panel_open: bool,
    pub annotation_sheet_open: bool,
    /// Highlight freshly auto-created by the current long-press, if any.
    /// Cleared as soon as the reader modifies it or closes the sheet.
    pub transient_highlight_id: Option<String>,
    /// Offline word definition sheet state (zero network I/O).
    pub dictionary: dictionary::DictionaryStore,
    pub definition_sheet_open: bool,
    pub definition_page: usize,
    pub definition_word: String,
    pub definition_lookup: Option<dictionary::DictionaryLookup>,
    pub definition_target: Option<DefinitionTarget>,
    /// Preview page chosen on the reader overlay progress bar before confirming (#73).
    pub scrubber_preview_page: Option<usize>,
    /// True while the "Go to page" number keypad is open inside the reader overlay (#73).
    pub goto_page_open: bool,
    pub goto_page_draft: String,
    pub typography: TypographySettings,
    /// Last Display sheet tab used (Text or Light).
    pub display_tab: DisplayTab,
    /// Last Settings tab used (Display, Sync, Books or Device).
    pub settings_tab: SettingsTab,
    /// Kept Page/Text choice per PDF book id ("page" or "text").
    pub pdf_view_modes: HashMap<String, String>,
    /// Kept Fit page/Fit width choice per PDF book id.
    pub pdf_zooms: HashMap<String, String>,
    /// Highlight waiting for PDF text extraction before jumping.
    pub pending_highlight: Option<usize>,
    /// Saved settings came from the release with running head/footer
    /// (`page_chrome`), so old reading positions are re-anchored by text.
    pub legacy_page_chrome: bool,

    // Book search (#75)
    pub book_search_query: String,
    pub book_search_results: BookSearchResults,
    pub book_search_page: usize,
    pub book_search_keyboard_open: bool,
    pub book_search_pending: bool,
    pub book_search_marker: Option<reader::SearchMarker>,
    search_job: Option<SearchJob>,
    search_generation: u64,
    /// Pagination the stored search results were computed against, so
    /// reopening search keeps results until typography actually changes.
    search_pages: Option<Arc<Vec<RenderedPage>>>,

    // Topic picker & margin note composer buffers
    pub topic_search_query: String,
    pub new_topic_kind_id: Option<String>,
    pub note_draft: String,

    // Sync, radio & device state
    pub battery_percent: u8,
    pub frontlight_percent: u8,
    pub warmth_percent: u8,
    pub nostos_connected: bool,
    pub nostos_server_url: String,
    pub device_name: String,
    pub auto_sync_progress: bool,
    pub sleep_screen_mode: SleepScreenMode,
    pub download_policy: DownloadPolicy,
    pub last_sync_label: String,
    /// Per-step results of the fixed Sync list (empty until a sync completes).
    pub sync_steps: Vec<String>,
    pub sync_in_progress: bool,
    pub sync_completed: bool,
    pub sync_error: Option<String>,
    /// Daemon step key reported over `sync_progress` while a sync runs.
    pub sync_progress_label: Option<String>,
    pub sync_low_space_message: Option<String>,
    pub wifi_active: bool,
    pub revert_confirmation_armed: bool,
    pub viewport_w: u32,
    pub viewport_h: u32,
    pub viewport_dpi: u16,
    /// Real-font line wrapping and page frame from the renderer, so pages
    /// hold exactly what fits on screen (`None` in headless use).
    pub line_measure: Option<Arc<dyn LineMeasure>>,
    pub page_frame: Option<PageFrame>,

    // Pagination, keyboard modes, pairing flow & status feedback
    pub library_page: usize,
    pub notes_page: usize,
    pub topics_page: usize,
    pub topic_detail_page: usize,
    pub storage_page: usize,
    pub storage_selected_book_ids: Vec<String>,
    pub pending_removal: Option<PendingRemoval>,
    /// With `kbd_symbols`, selects the second page of symbols.
    pub kbd_shift: bool,
    pub kbd_symbols: bool,
    /// Caret of the active text field.
    pub caret: text_edit::Caret,
    pub status_banner: Option<String>,
    pub pair_code: Option<String>,
    pub pair_id: Option<String>,
    pub pair_status: Option<String>,
    pub pair_editing_url: bool,
    pub wifi_networks: Vec<WifiNetworkDto>,
    pub update_state: UpdateState,
    pub wifi_ssid_draft: String,
    pub wifi_password_draft: String,
    pub wifi_editing: WifiEditField,
    pub wifi_status: Option<String>,
    pub remote_progress_dismissed_books: Vec<String>,
    /// Page turns since the last non-adjacent jump, for auto-hiding the
    /// "Back to p. N" strip after the reader has moved on.
    jump_back_turns: u8,
    /// Page turns while the Nostos remote-progress notice is shown.
    remote_progress_turns: u8,
    /// Lookup mode, resume offer, and temporary "Place moved | Undo" state.
    pub lookup: LookupState,
}

/// The "Back to p. N" strip goes away on its own after a few page turns.
pub const JUMP_BACK_AUTO_HIDE_TURNS: u8 = 3;
/// The Nostos remote-progress notice goes away after a few page turns too.
pub const REMOTE_PROGRESS_AUTO_HIDE_TURNS: u8 = 5;

impl AppState {
    /// Open a persistent Ruelle SQLite store on disk and hydrate `AppState`.
    pub fn open<P: AsRef<Path>>(
        db_path: P,
        viewport_w: u32,
        viewport_h: u32,
    ) -> store::Result<Self> {
        let store = RuelleStore::open(db_path)?;
        Self::from_store(store, viewport_w, viewport_h)
    }

    pub fn from_store(store: RuelleStore, viewport_w: u32, viewport_h: u32) -> store::Result<Self> {
        let typography_raw = store.get_kv("typography")?;
        let legacy_json = typography_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let legacy_page_chrome = legacy_json
            .as_ref()
            .and_then(|v| v.get("page_chrome").and_then(|b| b.as_bool()))
            == Some(true);
        // Pre-full-screen settings stored an explicit `page_chrome` switch and
        // the old footer choice. That chrome is retired; the reintroduced
        // Progress footer starts Off (pure page) for upgraded positions.
        let legacy_chrome_settings = legacy_json
            .as_ref()
            .is_some_and(|v| v.get("page_chrome").is_some());
        let mut typography = typography_raw
            .as_deref()
            .and_then(|json| serde_json::from_str::<TypographySettings>(json).ok())
            .unwrap_or_default();
        if legacy_chrome_settings {
            typography.footer_progress = FooterProgress::Off;
            if let Ok(json) = serde_json::to_string(&typography) {
                let _ = store.set_kv("typography", &json);
            }
        }
        let topic_kinds = store.list_topic_kinds()?;
        let stored_topics = store.list_topics(None)?;
        let topics: Vec<Topic> = stored_topics
            .into_iter()
            .map(|t| Topic {
                id: t.topic_id,
                name: t.name,
                normalized_name: t.normalized_name,
                kind_id: t.kind_id,
                description: t.description,
            })
            .collect();

        let stored_books = store.list_books()?;
        let mut progress = store.list_progress()?;
        let mut books = Vec::new();
        for sb in stored_books {
            let prog = progress.remove(&sb.id);
            books.push(lazy_book(sb, prog, viewport_w, viewport_h, &typography));
        }

        let stored_anns = store.list_highlight_rows()?;
        let book_index: std::collections::HashMap<&str, &Book> =
            books.iter().map(|b| (b.id.as_str(), b)).collect();
        let highlights: Vec<Highlight> = stored_anns
            .into_iter()
            .map(|a| {
                let book = book_index.get(a.book_id.as_str()).copied();
                highlight_from_stored(a, book)
            })
            .collect();
        let (book_highlight_counts, topic_highlight_counts) = count_highlights(&highlights);
        let topic_index = build_topic_index(&topics);

        let server_url = store
            .get_kv("server_url")?
            .unwrap_or_else(|| "https://app.nostos.page".into());
        let device_name = store
            .get_kv("device_name")?
            .unwrap_or_else(|| "Kobo Ruelle".into());
        let last_sync_label = store
            .get_kv("last_sync_at")?
            .unwrap_or_else(|| "Not synced yet".into());
        let nostos_connected = store.get_kv("paired")?.as_deref() == Some("1");
        let auto_sync_progress = store.get_kv("auto_sync_progress")?.as_deref() != Some("0");
        let active_pen = store
            .get_kv("default_pen")?
            .as_deref()
            .map(HighlightColour::from_name)
            .unwrap_or_default();
        let library_sort = store
            .get_kv("library_sort")?
            .as_deref()
            .map(LibrarySort::from_name)
            .unwrap_or_default();
        let sleep_screen_mode = store
            .get_kv("sleep_screen_mode")?
            .as_deref()
            .map(SleepScreenMode::from_name)
            .unwrap_or_default();
        let download_policy = store
            .get_kv("download_policy")?
            .as_deref()
            .map(DownloadPolicy::from_name)
            .unwrap_or_default();
        let edition_choices = store
            .get_kv(EDITION_CHOICES_KEY)?
            .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
            .unwrap_or_default();
        let display_tab = store
            .get_kv("display_tab")?
            .as_deref()
            .map(DisplayTab::from_name)
            .unwrap_or_default();
        let settings_tab = store
            .get_kv("settings_tab")?
            .as_deref()
            .map(SettingsTab::from_name)
            .unwrap_or_default();
        let frontlight_percent = store
            .get_kv("frontlight_percent")?
            .and_then(|v| v.parse::<u8>().ok())
            .map(|v| v.min(100))
            .unwrap_or(35);
        let warmth_percent = store
            .get_kv("warmth_percent")?
            .and_then(|v| v.parse::<u8>().ok())
            .map(|v| v.min(100))
            .unwrap_or(40);

        let pdf_view_modes = store
            .get_kv("pdf_view_modes")?
            .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
            .unwrap_or_default();
        let pdf_zooms = store
            .get_kv("pdf_zooms")?
            .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
            .unwrap_or_default();
        apply_pdf_preferences(&mut books, &pdf_view_modes, &pdf_zooms);

        let screen = if books.is_empty() && !nostos_connected {
            Screen::FirstRun
        } else {
            Screen::Library
        };

        Ok(Self {
            store,
            screen,
            library_filter: LibraryFilter::All,
            library_sort,
            edition_choices,
            library_search_open: false,
            library_search_query: String::new(),
            library_search_keyboard_open: true,
            notes_filter: NotesFilter::All,
            books,
            active_book_index: 0,
            topic_kinds,
            topics,
            active_kind_filter: None,
            selected_topic_id: None,
            highlights,
            book_highlight_counts,
            topic_highlight_counts,
            topic_index,
            active_highlight_index: None,
            active_pen,
            reader_overlay_open: false,
            toc_open: false,
            status_menu_book: None,
            toc_page: None,
            highlights_page: 0,
            typography_sheet_open: false,
            highlights_panel_open: false,
            annotation_sheet_open: false,
            transient_highlight_id: None,
            dictionary: dictionary::DictionaryStore::new(),
            definition_sheet_open: false,
            definition_page: 0,
            definition_word: String::new(),
            definition_lookup: None,
            definition_target: None,
            scrubber_preview_page: None,
            goto_page_open: false,
            goto_page_draft: String::new(),
            typography,
            display_tab,
            settings_tab,
            pdf_view_modes,
            pdf_zooms,
            pending_highlight: None,
            legacy_page_chrome,
            book_search_query: String::new(),
            book_search_results: BookSearchResults::default(),
            book_search_page: 0,
            book_search_keyboard_open: true,
            book_search_pending: false,
            book_search_marker: None,
            search_job: None,
            search_generation: 0,
            search_pages: None,
            topic_search_query: String::new(),
            new_topic_kind_id: None,
            note_draft: String::new(),
            battery_percent: 84,
            frontlight_percent,
            warmth_percent,
            nostos_connected,
            nostos_server_url: server_url,
            device_name,
            auto_sync_progress,
            sleep_screen_mode,
            download_policy,
            last_sync_label,
            sync_steps: Vec::new(),
            sync_in_progress: false,
            sync_completed: false,
            sync_error: None,
            sync_progress_label: None,
            sync_low_space_message: None,
            wifi_active: false,
            revert_confirmation_armed: false,
            viewport_w,
            viewport_h,
            viewport_dpi: 300,
            line_measure: None,
            page_frame: None,
            library_page: 0,
            notes_page: 0,
            topics_page: 0,
            topic_detail_page: 0,
            storage_page: 0,
            storage_selected_book_ids: Vec::new(),
            pending_removal: None,
            kbd_shift: false,
            kbd_symbols: false,
            caret: Default::default(),
            status_banner: None,
            pair_code: None,
            pair_id: None,
            pair_status: None,
            pair_editing_url: false,
            wifi_networks: Vec::new(),
            update_state: UpdateState::Idle,
            wifi_ssid_draft: String::new(),
            wifi_password_draft: String::new(),
            wifi_editing: WifiEditField::None,
            wifi_status: None,
            remote_progress_dismissed_books: Vec::new(),
            jump_back_turns: 0,
            remote_progress_turns: 0,
            lookup: LookupState::default(),
        })
    }

    /// Empty, unpaired offline state backed by an in-memory SQLite store.
    /// Useful for testing and verifying cold-start / empty-library UX.
    pub fn empty_offline() -> Self {
        let store = RuelleStore::open_in_memory().expect("in-memory sqlite");
        Self::from_store(store, 1072, 1448).expect("hydrate empty store")
    }

    /// Rich offline sample state backed by a live in-memory SQLite + FTS5 store,
    /// used by the simulator and unit tests.
    pub fn sample() -> Self {
        let store = RuelleStore::open_in_memory().expect("in-memory sqlite");
        let kinds = store.list_topic_kinds().expect("seeded topic kinds");
        let person_id = kinds[0].kind_id.clone();
        let idea_id = kinds[1].kind_id.clone();
        let place_id = kinds[2].kind_id.clone();
        let work_id = kinds[3].kind_id.clone();

        let seed_topics = [
            (
                "t-stoicism",
                "Stoicism",
                Some(idea_id.clone()),
                Some("Hellenistic school focused on virtue, stillness, and agency."),
            ),
            (
                "t-marcus",
                "Marcus Aurelius",
                Some(person_id.clone()),
                Some("Roman emperor and author of the Meditations."),
            ),
            (
                "t-homecoming",
                "Homecoming",
                Some(idea_id.clone()),
                Some("Nostos — returning home changed by the voyage."),
            ),
            (
                "t-solitude",
                "Solitude",
                Some(idea_id.clone()),
                Some("Montaigne's back shop of the mind: quiet space reserved for oneself."),
            ),
            ("t-ithaca", "Ithaca", Some(place_id.clone()), None),
            ("t-essays", "Essais", Some(work_id.clone()), None),
        ];

        for (id, name, kid, desc) in seed_topics {
            store
                .upsert_topic(&StoredTopic {
                    topic_id: id.into(),
                    name: name.into(),
                    normalized_name: normalize_topic_name(name),
                    description: desc.map(str::to_string),
                    kind_id: kid,
                    kind_source: Some(ruelle_protocol::TopicKindSource::Reader),
                    updated_at: "2026-12-06T10:00:00Z".into(),
                    deleted: false,
                    dirty: false,
                })
                .expect("seed topic");
        }

        let meditations_doc = BookDocument::from_paragraphs(
            "Meditations",
            "Marcus Aurelius",
            "Book IV — The Inner Citadel",
            vec![
                "Men seek retreats for themselves, houses in the country, sea-shores, and mountains; and thou too art wont to desire such things very much. But this is altogether a mark of the most common sort of men, for it is in thy power whenever thou shalt choose to retire into thyself.".into(),
                "For nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul, particularly when he has within him such thoughts that by looking into them he is immediately in perfect tranquillity.".into(),
                "Constantly then give to thyself this retreat, and renew thyself; and let thy principles be brief and fundamental, which, as soon as thou shalt recur to them, will be sufficient to cleanse the soul completely.".into(),
                "Remember how long thou hast been putting off these things, and how often thou hast received an opportunity from the gods, and yet dost not use it. Thou must now at last perceive of what universe thou art a part.".into(),
            ],
        );

        let essays_doc = BookDocument::from_paragraphs(
            "Essays",
            "Michel de Montaigne",
            "Of Solitude",
            vec![
                "We must reserve a back shop all our own, entirely free, in which to establish our real liberty and our principal retreat and solitude.".into(),
                "Here our ordinary conversation must be between us and ourselves, and so private that no outside association or communication can find a place.".into(),
            ],
        );

        let odyssey_doc = BookDocument::from_paragraphs(
            "The Odyssey",
            "Homer",
            "Book XIII — Return to Ithaca",
            vec![
                "Tell me, Muse, of the man of many turns, who wandered far and wide after he had sacked the sacred citadel of Troy.".into(),
                "Many were the men whose cities he saw and whose mind he learned, and many the woes he suffered in his heart upon the sea.".into(),
            ],
        );

        let bringhurst_doc = BookDocument::from_paragraphs(
            "The Elements of Typographic Style",
            "Robert Bringhurst",
            "Chapter 2 — Rhythm & Proportion",
            vec![
                "Typography exists to honor content. Like oratory, music, dance, calligraphy — like anything that lends its grace to language — typography is an art that can be deliberately misused.".into(),
            ],
        );

        let seed_books = [
            (
                "b-meditations",
                &meditations_doc,
                "reading",
                38u8,
                Some(44u8),
                "2026-12-06T12:04:00Z",
            ),
            (
                "b-essays",
                &essays_doc,
                "reading",
                14u8,
                None,
                "2026-12-06T12:03:00Z",
            ),
            (
                "b-odyssey",
                &odyssey_doc,
                "reading",
                76u8,
                None,
                "2026-12-06T12:02:00Z",
            ),
            (
                "b-notes-on-craft",
                &bringhurst_doc,
                "finished",
                100u8,
                None,
                "2026-12-06T12:01:00Z",
            ),
        ];

        let mut books = Vec::new();
        let typo = TypographySettings::default();
        for (id, doc, status, pct, remote_pct, opened_at) in seed_books {
            store
                .upsert_book(&StoredBook {
                    id: id.into(),
                    title: doc.title.clone(),
                    author: doc.author.clone(),
                    format: "epub".into(),
                    file_path: None,
                    file_sha256: format!("sha-{id}"),
                    file_size: 102_400,
                    cover_sha256: None,
                    shelf_tags: vec![],
                    reading_status: status.into(),
                    updated_at: opened_at.into(),
                    deleted: false,
                    work_id: None,
                    has_file: true,
                })
                .expect("seed book");
            store
                .save_progress(&StoredProgress {
                    book_id: id.into(),
                    locator: "epubcfi(/6/2!/4/2)".into(),
                    chapter_index: 0,
                    page_index: 0,
                    total_pages: 1,
                    percent: pct,
                    updated_at: opened_at.into(),
                    remote_locator: remote_pct.map(|_| "epubcfi(/6/4!/4/6)".into()),
                    remote_percent: remote_pct,
                    remote_updated_at: remote_pct.map(|_| "2026-12-06T14:20:00Z".into()),
                    dirty: false,

                    reopen_pending: false,
                })
                .expect("seed progress");

            let mut b = Book {
                id: id.into(),
                work_id: None,
                has_file: true,
                title: doc.title.clone(),
                author: doc.author.clone(),
                format: BookFormat::Epub,
                file_path: None,
                file_size: 1_240_000,
                reading_status: status.into(),
                shelf_tags: if id == "b-meditations" {
                    vec!["kobo".into()]
                } else {
                    vec![]
                },
                percent: pct,
                current_page: 0,
                total_pages: 1,
                chapter_title: doc.chapters[0].title.clone(),
                remote_percent: remote_pct,
                remote_locator: remote_pct.map(|_| "epubcfi(/6/4!/4/6)".into()),
                last_opened_at: opened_at.into(),
                document: Arc::new(doc.clone()),
                pages: Arc::new(Vec::new()),
                chapter_page_ranges: Arc::new(Vec::new()),
                loaded: true,
                saved_progress: None,
                reflow_anchor: None,
                jump_back_page: None,
                open_failed: false,
                needs_download: false,
                pdf: None,
                pdf_view_mode: PdfViewMode::Text,
                pdf_zoom: PdfZoom::FitPage,
                pdf_part: 0,
                pdf_text_loaded: true,
                pdf_anchor: None,
            };
            b.repaginate(1072, 1448, &typo);
            books.push(b);
        }

        let seed_anns = [
            (
                "h-1",
                "b-meditations",
                1usize,
                "nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul",
                "Direct echo of Montaigne's back shop — compare with [[Solitude]] and [[Stoicism]].",
                HighlightColour::Sage,
                vec!["t-stoicism", "t-solitude", "t-marcus"],
                true,
            ),
            (
                "h-2",
                "b-essays",
                0usize,
                "reserve a back shop all our own, entirely free",
                "The exact metaphor behind a quiet reading alcove.",
                HighlightColour::Amber,
                vec!["t-solitude", "t-essays"],
                true,
            ),
            (
                "h-3",
                "b-odyssey",
                0usize,
                "the man of many turns, who wandered far and wide",
                "Root of Nostos — returning home changed.",
                HighlightColour::Blue,
                vec!["t-homecoming", "t-ithaca"],
                false,
            ),
        ];

        let mut highlights = Vec::new();
        for (id, book_id, para, quote, note, colour, tids, dirty) in seed_anns {
            let topic_ids: Vec<String> = tids.into_iter().map(str::to_string).collect();
            let (start_char, end_char) =
                resolve_highlight_span(&books, book_id, 0, para, None, quote);
            let cfi = format!(
                "epubcfi(/6/2!/4/{},/1:{},/1:{})",
                (para + 1) * 2,
                start_char.unwrap_or(0),
                end_char.unwrap_or_else(|| quote.chars().count())
            );
            store
                .upsert_annotation(&StoredAnnotation {
                    note_id: id.into(),
                    book_id: book_id.into(),
                    kind: NoteKind::Note,
                    selected_text: Some(quote.into()),
                    content: note.into(),
                    highlight_colour: colour,
                    cfi_range: Some(cfi.clone()),
                    source_anchor_kind: SourceAnchorKind::EpubCfi,
                    source_anchor_value: Some(format!("epubcfi(/6/2!/4/{})", (para + 1) * 2)),
                    context_before: None,
                    context_after: None,
                    passage_title: None,
                    passage_end: None,
                    topic_ids: topic_ids.clone(),
                    created_at: "2026-12-06T11:00:00Z".into(),
                    updated_at: "2026-12-06T11:30:00Z".into(),
                    base_updated_at: (!dirty).then(|| "2026-12-06T11:30:00Z".into()),
                    deleted_at: None,
                    dirty,
                })
                .expect("seed annotation");
            let place_start = start_char.unwrap_or(0);
            let place_end = end_char.unwrap_or_else(|| quote.chars().count());
            highlights.push(Highlight {
                id: id.into(),
                book_id: book_id.into(),
                chapter_index: 0,
                paragraph_index: para,
                end_paragraph_index: para,
                start_char,
                end_char,
                place: HighlightPlace::Text {
                    chapter_index: 0,
                    start_paragraph: para,
                    start_char: place_start,
                    end_paragraph: para,
                    end_char: place_end,
                },
                selected_text: quote.into(),
                note: note.into(),
                colour,
                cfi_range: Some(cfi.clone()),
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: Some(format!("epubcfi(/6/2!/4/{})", (para + 1) * 2)),
                context_before: None,
                context_after: None,
                topic_ids,
                synced: !dirty,
            });
        }

        let topics: Vec<Topic> = store
            .list_topics(None)
            .expect("list topics")
            .into_iter()
            .map(|t| Topic {
                id: t.topic_id,
                name: t.name,
                normalized_name: t.normalized_name,
                kind_id: t.kind_id,
                description: t.description,
            })
            .collect();
        let (book_highlight_counts, topic_highlight_counts) = count_highlights(&highlights);
        let topic_index = build_topic_index(&topics);

        Self {
            store,
            screen: Screen::FirstRun,
            library_filter: LibraryFilter::All,
            library_sort: LibrarySort::Recent,
            edition_choices: HashMap::new(),
            library_search_open: false,
            library_search_query: String::new(),
            library_search_keyboard_open: true,
            notes_filter: NotesFilter::All,
            books,
            active_book_index: 0,
            topic_kinds: kinds,
            topics,
            active_kind_filter: None,
            selected_topic_id: Some("t-solitude".into()),
            highlights,
            book_highlight_counts,
            topic_highlight_counts,
            topic_index,
            active_highlight_index: Some(0),
            active_pen: HighlightColour::default(),
            reader_overlay_open: false,
            toc_open: false,
            status_menu_book: None,
            toc_page: None,
            highlights_page: 0,
            typography_sheet_open: false,
            highlights_panel_open: false,
            annotation_sheet_open: true,
            transient_highlight_id: None,
            dictionary: dictionary::DictionaryStore::new(),
            definition_sheet_open: false,
            definition_page: 0,
            definition_word: String::new(),
            definition_lookup: None,
            definition_target: None,
            scrubber_preview_page: None,
            goto_page_open: false,
            goto_page_draft: String::new(),
            typography: typo,
            display_tab: DisplayTab::Text,
            settings_tab: SettingsTab::Display,
            pdf_view_modes: HashMap::new(),
            pdf_zooms: HashMap::new(),
            pending_highlight: None,
            legacy_page_chrome: false,
            book_search_query: String::new(),
            book_search_results: BookSearchResults::default(),
            book_search_page: 0,
            book_search_keyboard_open: true,
            book_search_pending: false,
            book_search_marker: None,
            search_job: None,
            search_generation: 0,
            search_pages: None,
            topic_search_query: String::new(),
            new_topic_kind_id: None,
            note_draft: String::new(),
            battery_percent: 84,
            frontlight_percent: 35,
            warmth_percent: 40,
            nostos_connected: true,
            nostos_server_url: "https://app.nostos.page".into(),
            device_name: "Kobo Libra".into(),
            auto_sync_progress: true,
            sleep_screen_mode: SleepScreenMode::BookCover,
            download_policy: DownloadPolicy::All,
            last_sync_label: "2h ago".into(),
            sync_steps: Vec::new(),
            sync_in_progress: false,
            sync_completed: false,
            sync_error: None,
            sync_progress_label: None,
            sync_low_space_message: None,
            wifi_active: false,
            revert_confirmation_armed: false,
            viewport_w: 1072,
            viewport_h: 1448,
            viewport_dpi: 300,
            line_measure: None,
            page_frame: None,
            library_page: 0,
            notes_page: 0,
            topics_page: 0,
            topic_detail_page: 0,
            storage_page: 0,
            storage_selected_book_ids: Vec::new(),
            pending_removal: None,
            kbd_shift: false,
            kbd_symbols: false,
            caret: Default::default(),
            status_banner: None,
            pair_code: None,
            pair_id: None,
            pair_status: None,
            pair_editing_url: false,
            wifi_networks: Vec::new(),
            update_state: UpdateState::Idle,
            wifi_ssid_draft: String::new(),
            wifi_password_draft: String::new(),
            wifi_editing: WifiEditField::None,
            wifi_status: None,
            remote_progress_dismissed_books: Vec::new(),
            jump_back_turns: 0,
            remote_progress_turns: 0,
            lookup: LookupState::default(),
        }
    }

    /// Import an EPUB or PDF file from disk into the SQLite store & active library.
    pub fn import_book_file<P: AsRef<Path>>(&mut self, path: P) -> Result<usize, String> {
        let doc = BookDocument::open(&path).map_err(|e| e.to_string())?;
        let (file_sha256, file_size) = reader::hash_file(&path).map_err(|e| e.to_string())?;
        if let Ok(Some(existing)) = self.store.find_book_by_sha256(&file_sha256) {
            if let Some(pos) = self.books.iter().position(|b| b.id == existing.id) {
                return Ok(pos);
            }
        }
        let id = Uuid::now_v7().to_string();
        let file_path = path.as_ref().to_string_lossy().into_owned();
        let now = Utc::now().to_rfc3339();
        let stored = StoredBook {
            id: id.clone(),
            title: doc.title.clone(),
            author: doc.author.clone(),
            format: doc.format.as_str().into(),
            file_path: Some(file_path.clone()),
            file_sha256,
            file_size,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "unread".into(),
            updated_at: now.clone(),
            deleted: false,
            work_id: None,
            has_file: true,
        };
        self.store.upsert_book(&stored).map_err(|e| e.to_string())?;

        let format = doc.format;
        let book = Book {
            id,
            work_id: None,
            has_file: true,
            title: doc.title.clone(),
            author: doc.author.clone(),
            format,
            file_path: Some(file_path),
            file_size,
            reading_status: "unread".into(),
            shelf_tags: vec![],
            percent: 0,
            current_page: 0,
            total_pages: 1,
            chapter_title: doc
                .chapters
                .first()
                .map(|c| c.title.clone())
                .unwrap_or_default(),
            remote_percent: None,
            remote_locator: None,
            last_opened_at: now,
            document: Arc::new(doc),
            pages: Arc::new(Vec::new()),
            chapter_page_ranges: Arc::new(Vec::new()),
            loaded: true,
            saved_progress: None,
            reflow_anchor: None,
            jump_back_page: None,
            open_failed: false,
            needs_download: false,
            pdf: None,
            pdf_view_mode: if format == BookFormat::Pdf {
                PdfViewMode::Page
            } else {
                PdfViewMode::Text
            },
            pdf_zoom: PdfZoom::FitPage,
            pdf_part: 0,
            pdf_text_loaded: false,
            pdf_anchor: None,
        };
        self.books.insert(0, book);
        self.repaginate_book(0);
        Ok(0)
    }

    pub fn scaled_typography(&self) -> TypographySettings {
        self.typography.scaled_for_dpi(self.viewport_dpi)
    }

    pub fn set_viewport(&mut self, width: u32, height: u32) {
        self.set_viewport_with_dpi(width, height, self.viewport_dpi);
    }

    pub fn set_viewport_with_dpi(&mut self, width: u32, height: u32, dpi: u16) {
        let dpi = dpi.clamp(160, 400);
        if self.viewport_w == width && self.viewport_h == height && self.viewport_dpi == dpi {
            return;
        }
        self.viewport_w = width;
        self.viewport_h = height;
        self.viewport_dpi = dpi;
        self.repaginate_all();
        self.request_active_pdf_page();
    }

    /// Install the renderer's real-font line wrapping.
    pub fn set_line_measure(&mut self, measure: Arc<dyn LineMeasure>) {
        self.line_measure = Some(measure);
        self.repaginate_all();
    }

    /// Update where body text sits on the page; re-paginates when it moved.
    pub fn set_page_frame(&mut self, frame: PageFrame) {
        if self.page_frame != Some(frame) {
            self.page_frame = Some(frame);
            self.repaginate_all();
        }
    }

    fn repaginate_book(&mut self, idx: usize) {
        let scaled = self.scaled_typography();
        let measure = self.line_measure.clone();
        let layout = match (measure.as_deref(), self.page_frame) {
            (Some(measure), Some(frame)) => Some(Layout { measure, frame }),
            _ => None,
        };
        let (w, h) = (self.viewport_w, self.viewport_h);
        if let Some(b) = self.books.get_mut(idx) {
            b.repaginate_with(w, h, &scaled, layout);
        }
    }

    pub fn repaginate_all(&mut self) {
        let has_measure = self.line_measure.is_some();
        for i in 0..self.books.len() {
            // Unloaded downloaded books paginate when opened; there is no
            // reader page to reflow in a placeholder.
            if has_measure && !self.books[i].loaded && self.books[i].file_path.is_some() {
                continue;
            }
            self.repaginate_book(i);
        }
        if self.lookup.active {
            if let (Some(saved), Some(book)) = (
                self.lookup.saved_place.clone(),
                self.books.get(self.active_book_index),
            ) {
                let mut probe = book.clone();
                probe.place_at_saved_progress(Some(&saved));
                self.lookup.saved_page = Some(probe.current_page);
            }
        }
    }

    pub fn pending_sync_count(&self) -> usize {
        self.highlights.iter().filter(|h| !h.synced).count()
    }

    pub fn active_book(&self) -> Option<&Book> {
        self.books.get(self.active_book_index)
    }

    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status_banner = Some(message.into());
    }

    pub fn clear_status(&mut self) {
        self.status_banner = None;
    }

    /// Close and clear the offline definition sheet without touching reading
    /// position, pagination, or network state.
    pub fn clear_definition(&mut self) {
        self.definition_sheet_open = false;
        self.definition_page = 0;
        self.definition_word.clear();
        self.definition_lookup = None;
        self.definition_target = None;
    }

    pub fn sync_state(&self) -> SyncState {
        if self.sync_in_progress {
            SyncState::Running
        } else if let Some(reason) = &self.sync_error {
            SyncState::Failed(reason.clone())
        } else if self.sync_completed {
            SyncState::Done
        } else {
            SyncState::Idle
        }
    }

    pub fn begin_sync(&mut self) {
        self.sync_in_progress = true;
        self.sync_completed = false;
        self.sync_error = None;
        self.sync_steps.clear();
        self.sync_low_space_message = None;
        self.sync_progress_label = Some(ruelle_protocol::SYNC_STEP_WIFI.to_string());
        self.status_banner = None;
    }

    /// Store the latest daemon step key; higher steps fill the fixed list.
    pub fn set_sync_progress(&mut self, step: Option<&str>) -> bool {
        let next = step.map(str::to_string);
        if self.sync_progress_label != next {
            self.sync_progress_label = next;
            true
        } else {
            false
        }
    }

    pub fn sync_progress_step(&self) -> Option<usize> {
        let key = self.sync_progress_label.as_deref()?.split(' ').next()?;
        SYNC_STEP_KEYS.iter().position(|k| *k == key)
    }

    /// Count of the running step, such as "2 of 10" books.
    pub fn sync_progress_count(&self) -> Option<&str> {
        self.sync_progress_label
            .as_deref()?
            .split_once(' ')
            .map(|(_, count)| count)
    }

    pub fn finish_sync(&mut self, summary: &SyncSummaryDto) {
        self.sync_in_progress = false;
        self.sync_progress_label = None;
        self.sync_error = None;
        self.sync_completed = true;
        self.sync_steps = sync_step_results(summary);
        self.sync_low_space_message = summary.low_space_notice.clone();
        self.status_banner = None;
    }

    pub fn record_sync_summary(&mut self, summary: &SyncSummaryDto) {
        self.sync_progress_label = None;
        self.sync_error = None;
        self.sync_completed = true;
        self.sync_steps = sync_step_results(summary);
        self.sync_low_space_message = summary.low_space_notice.clone();
    }

    pub fn fail_sync(&mut self, reason: impl Into<String>) {
        self.sync_in_progress = false;
        self.sync_completed = false;
        self.sync_error = Some(reason.into());
        self.sync_steps.clear();
        self.status_banner = None;
    }

    pub fn toggle_auto_sync_progress(&mut self) {
        self.auto_sync_progress = !self.auto_sync_progress;
        let _ = self.store.set_kv(
            "auto_sync_progress",
            if self.auto_sync_progress { "1" } else { "0" },
        );
    }

    pub fn set_nostos_server_url(&mut self, url: String) {
        self.nostos_server_url = url;
        let _ = self.store.set_kv("server_url", &self.nostos_server_url);
    }

    /// Re-hydrate books, topics, highlights, and Nostos pairing/sync metadata
    /// from SQLite after an out-of-process `ruelled` sync, USB session, or re-index.
    pub fn reload_from_store(&mut self) -> store::Result<()> {
        if self.lookup.active {
            self.leave_lookup_restore(true);
        } else {
            self.lookup = LookupState::default();
        }
        let prev_book_id = self.active_book().map(|b| b.id.clone());
        let prev_hl_id = self
            .active_highlight_index
            .and_then(|i| self.highlights.get(i))
            .map(|h| h.id.clone());

        self.topic_kinds = self.store.list_topic_kinds()?;
        self.topics = self
            .store
            .list_topics(None)?
            .into_iter()
            .map(|t| Topic {
                id: t.topic_id,
                name: t.name,
                normalized_name: t.normalized_name,
                kind_id: t.kind_id,
                description: t.description,
            })
            .collect();
        self.topic_index = build_topic_index(&self.topics);

        let stored_books = self.store.list_books()?;
        let mut progress = self.store.list_progress()?;
        let mut books = Vec::new();
        let scaled = self.scaled_typography();
        for sb in stored_books {
            let prog = progress.remove(&sb.id);
            books.push(lazy_book(
                sb,
                prog,
                self.viewport_w,
                self.viewport_h,
                &scaled,
            ));
        }
        self.books = books;

        let stored_anns = self.store.list_highlight_rows()?;
        let book_index: std::collections::HashMap<&str, &Book> =
            self.books.iter().map(|b| (b.id.as_str(), b)).collect();
        self.highlights = stored_anns
            .into_iter()
            .map(|a| {
                let book = book_index.get(a.book_id.as_str()).copied();
                highlight_from_stored(a, book)
            })
            .collect();

        let (book_highlight_counts, topic_highlight_counts) = count_highlights(&self.highlights);
        self.book_highlight_counts = book_highlight_counts;
        self.topic_highlight_counts = topic_highlight_counts;

        if let Some(url) = self.store.get_kv("server_url")? {
            if !url.trim().is_empty() {
                self.nostos_server_url = url;
            }
        }
        if let Some(last) = self.store.get_kv("last_sync_at")? {
            self.last_sync_label = last;
        }
        self.nostos_connected = self.store.get_kv("paired")?.as_deref() == Some("1");
        self.auto_sync_progress = self.store.get_kv("auto_sync_progress")?.as_deref() != Some("0");
        self.library_sort = self
            .store
            .get_kv("library_sort")?
            .as_deref()
            .map(LibrarySort::from_name)
            .unwrap_or_default();
        self.sleep_screen_mode = self
            .store
            .get_kv("sleep_screen_mode")?
            .as_deref()
            .map(SleepScreenMode::from_name)
            .unwrap_or_default();
        self.download_policy = self
            .store
            .get_kv("download_policy")?
            .as_deref()
            .map(DownloadPolicy::from_name)
            .unwrap_or_default();
        self.edition_choices = self
            .store
            .get_kv(EDITION_CHOICES_KEY)?
            .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
            .unwrap_or_default();
        self.pdf_view_modes = self
            .store
            .get_kv("pdf_view_modes")?
            .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
            .unwrap_or_default();
        self.pdf_zooms = self
            .store
            .get_kv("pdf_zooms")?
            .and_then(|json| serde_json::from_str::<HashMap<String, String>>(&json).ok())
            .unwrap_or_default();
        apply_pdf_preferences(&mut self.books, &self.pdf_view_modes, &self.pdf_zooms);
        self.storage_selected_book_ids
            .retain(|id| self.books.iter().any(|b| &b.id == id && b.is_downloaded()));
        self.pending_removal = None;

        let still_there = prev_book_id
            .as_ref()
            .and_then(|id| self.books.iter().position(|b| &b.id == id));
        if still_there.is_none() && prev_book_id.is_some() && self.screen == Screen::Reader {
            // The open book was removed (deleted in Nostos): do not show a
            // different book in its place.
            self.screen = Screen::Library;
            self.set_status("This book was removed from your library.");
        }
        self.active_book_index = still_there.unwrap_or(0);
        self.active_highlight_index =
            prev_hl_id.and_then(|id| self.highlights.iter().position(|h| h.id == id));
        if self.screen.in_book() && !self.books.is_empty() {
            self.ensure_book_loaded(self.active_book_index);
        }
        if self.books.is_empty() && self.screen == Screen::Reader {
            self.screen = Screen::Library;
        }
        Ok(())
    }

    /// Jump straight to a highlight's book and page and open its Annotation Sheet.
    pub fn open_highlight(&mut self, highlight_idx: usize) -> bool {
        let Some(hl) = self.highlights.get(highlight_idx).cloned() else {
            return false;
        };
        let Some(book_idx) = self.books.iter().position(|b| b.id == hl.book_id) else {
            return false;
        };
        let same_active = self.active_book_index == book_idx;
        if self.lookup.active && !same_active {
            self.leave_lookup_restore(true);
        }
        let came_from_reader_same =
            !self.lookup.active && self.screen == Screen::Reader && same_active;
        self.ensure_book_loaded_inner(book_idx, false);
        self.enter_lookup_for_reference(book_idx, came_from_reader_same);
        let page_only = hl.selected_text.trim().is_empty()
            && matches!(
                hl.place,
                HighlightPlace::PdfPage { .. } | HighlightPlace::NotFound
            );
        if self.books[book_idx].is_pdf() && self.books[book_idx].pdf.is_some() && !page_only {
            if !self.books[book_idx].pdf_has_text() {
                return false;
            }
            let text_ready = self.books[book_idx].pdf_text_loaded;
            if let Some(pdf) = self.books[book_idx].pdf.clone() {
                pdf.request_text();
            }
            self.active_book_index = book_idx;
            {
                let book = &mut self.books[book_idx];
                // Opening a text highlight shows Text for this visit only; the
                // kept Page/Text choice in `pdf_view_modes` stays untouched.
                book.pdf_view_mode = PdfViewMode::Text;
                book.pdf_part = 0;
                book.total_pages = book.pages.len().max(1);
            }
            if !text_ready {
                self.pending_highlight = Some(highlight_idx);
                self.screen = Screen::Reader;
                self.reader_overlay_open = false;
                self.toc_open = false;
                self.typography_sheet_open = false;
                self.highlights_panel_open = false;
                self.annotation_sheet_open = false;
                self.scrubber_preview_page = None;
                self.goto_page_open = false;
                self.goto_page_draft.clear();
                return true;
            }
        }
        self.jump_to_highlight_now(highlight_idx)
    }

    fn jump_to_highlight_now(&mut self, highlight_idx: usize) -> bool {
        let Some(book_id) = self
            .highlights
            .get(highlight_idx)
            .map(|h| h.book_id.clone())
        else {
            return false;
        };
        let Some(book_idx) = self.books.iter().position(|b| b.id == book_id) else {
            return false;
        };
        let same_book = self.screen == Screen::Reader && self.active_book_index == book_idx;
        if self.lookup.active && self.active_book_index != book_idx {
            self.leave_lookup_restore(true);
        }
        if !self.lookup.active {
            self.enter_lookup_for_reference(book_idx, same_book);
        }
        self.ensure_book_loaded_inner(book_idx, false);
        self.active_book_index = book_idx;
        let Some(hl) = self.highlights.get(highlight_idx).cloned() else {
            return false;
        };
        let place = hl.place;
        if let Some(book) = self.books.get_mut(book_idx) {
            match place {
                HighlightPlace::Text {
                    chapter_index,
                    start_paragraph,
                    start_char,
                    end_paragraph,
                    end_char,
                } => {
                    if book.is_pdf() && book.pdf.is_some() {
                        book.pdf_view_mode = PdfViewMode::Text;
                        book.pdf_part = 0;
                        book.total_pages = book.pages.len().max(1);
                    }
                    // A long passage covers several pages; only some show its words.
                    let shows_words = |p: &RenderedPage| {
                        p.chapter_index == chapter_index
                            && p.paragraphs.iter().any(|pp| {
                                let para = pp.paragraph_index;
                                if para < start_paragraph || para > end_paragraph {
                                    return false;
                                }
                                let start = if para == start_paragraph {
                                    start_char
                                } else {
                                    0
                                };
                                let end = if para == end_paragraph {
                                    end_char
                                } else {
                                    usize::MAX
                                };
                                pp.start_char < end
                                    && pp.start_char + pp.text.chars().count() > start
                            })
                    };
                    let from = book.current_page;
                    let page = if same_book && book.pages.get(from).is_some_and(shows_words) {
                        Some(from)
                    } else {
                        book.pages.iter().position(shows_words)
                    };
                    if let Some(page_idx) = page {
                        if same_book && page_idx.abs_diff(from) >= Self::JUMP_BACK_THRESHOLD {
                            book.jump_back_page = Some(from);
                            self.jump_back_turns = 0;
                        }
                        book.current_page = page_idx;
                        book.chapter_title = book.pages[page_idx].chapter_title.clone();
                    }
                }
                HighlightPlace::PdfPage { page } => {
                    if book.is_pdf() && book.pdf.is_some() {
                        let page_idx = page
                            .saturating_sub(1)
                            .min(book.pdf_page_count().saturating_sub(1));
                        if book.pdf_view_mode == PdfViewMode::Page || !book.pdf_text_loaded {
                            book.pdf_view_mode = PdfViewMode::Page;
                            book.pdf_part = 0;
                            book.total_pages = book.pdf_page_count();
                            book.current_page = page_idx;
                            book.chapter_title = format!("Page {}", page_idx + 1);
                        } else {
                            book.current_page = book.text_page_for_pdf_page(page_idx);
                            book.total_pages = book.pages.len().max(1);
                            if let Some(p) = book.pages.get(book.current_page) {
                                book.chapter_title = p.chapter_title.clone();
                            }
                        }
                    }
                }
                HighlightPlace::Chapter { chapter_index, .. } => {
                    if let Some(page_idx) = book
                        .pages
                        .iter()
                        .position(|p| p.chapter_index == chapter_index)
                    {
                        let from = book.current_page;
                        if same_book && page_idx.abs_diff(from) >= Self::JUMP_BACK_THRESHOLD {
                            book.jump_back_page = Some(from);
                            self.jump_back_turns = 0;
                        }
                        book.current_page = page_idx;
                        book.chapter_title = book.pages[page_idx].chapter_title.clone();
                    }
                }
                HighlightPlace::NotFound => {}
            }
        }
        self.active_highlight_index = Some(highlight_idx);
        self.screen = Screen::Reader;
        self.reader_overlay_open = false;
        self.toc_open = false;
        self.typography_sheet_open = false;
        self.highlights_panel_open = false;
        self.scrubber_preview_page = None;
        self.goto_page_open = false;
        self.goto_page_draft.clear();
        self.annotation_sheet_open = true;
        if !matches!(place, HighlightPlace::NotFound) {
            self.persist_active_progress();
        }
        true
    }

    pub fn dismiss_remote_progress_for_active_book(&mut self) {
        if let Some(book) = self.books.get(self.active_book_index) {
            if !self.remote_progress_dismissed_books.contains(&book.id) {
                self.remote_progress_dismissed_books.push(book.id.clone());
            }
        }
        self.remote_progress_turns = 0;
    }

    pub fn should_show_remote_progress_banner(&self) -> Option<u8> {
        let book = self.active_book()?;
        if self.remote_progress_dismissed_books.contains(&book.id) {
            return None;
        }
        let remote = book.remote_percent?;
        (remote > book.percent).then_some(remote)
    }

    /// Parse and paginate book `idx` if needed, restoring its saved position,
    /// and drop every other book's document so only one is in memory.
    pub fn ensure_book_loaded(&mut self, idx: usize) {
        self.ensure_book_loaded_inner(idx, true);
    }

    fn ensure_book_loaded_inner(&mut self, idx: usize, allow_progress_writes: bool) {
        if idx >= self.books.len() {
            return;
        }
        for i in 0..self.books.len() {
            let b = &mut self.books[i];
            if i != idx && b.loaded && b.file_path.is_some() {
                b.document = Arc::new(placeholder_document(&b.title, &b.author, true));
                b.pages = Arc::new(Vec::new());
                b.current_page = 0;
                b.loaded = false;
                b.pdf = None;
                b.pdf_text_loaded = false;
                b.pdf_part = 0;
                b.pdf_anchor = None;
                b.saved_progress = self.store.get_progress(&b.id).ok().flatten();
                self.repaginate_book(i);
            }
        }
        if self.books[idx].loaded {
            return;
        }
        if self.books[idx].format == BookFormat::Pdf {
            self.load_pdf_book(idx);
            return;
        }
        let book = &mut self.books[idx];
        let path = book.file_path.clone().unwrap_or_default();
        book.open_failed = false;
        book.document = Arc::new(match BookDocument::open(&path) {
            Ok(doc) => doc,
            Err(e) => {
                book.open_failed = true;
                BookDocument::from_paragraphs(
                    book.title.clone(),
                    book.author.clone(),
                    book.title.clone(),
                    vec![
                        "Ruelle could not open this book.".into(),
                        format!("Details: {e}"),
                    ],
                )
            }
        });
        book.loaded = true;
        book.current_page = 0;
        self.repaginate_book(idx);
        let prog = self.books[idx].saved_progress.clone();
        let legacy_pages = if self.legacy_page_chrome
            && prog.as_ref().is_some_and(|p| p.total_pages > 1)
        {
            let scaled = self.scaled_typography();
            let frame =
                legacy_chrome_page_frame(self.viewport_h, self.viewport_dpi, scaled.font_size_px);
            let doc = self.books[idx].document.clone();
            let layout = self
                .line_measure
                .as_deref()
                .map(|measure| Layout { measure, frame });
            Some(Paginator::legacy_paginate_with(
                &doc,
                self.viewport_w,
                self.viewport_h,
                &scaled,
                layout,
            ))
        } else {
            None
        };
        let book = &mut self.books[idx];
        let finished_book = book.reading_status.eq_ignore_ascii_case("finished");
        let migrated = match (prog.as_ref(), legacy_pages.as_ref()) {
            (Some(saved), Some(old_pages)) if !finished_book => {
                book.place_at_legacy_progress(saved, old_pages)
            }
            _ => false,
        };
        if !migrated {
            book.place_at_saved_progress(prog.as_ref());
        } else if allow_progress_writes && !finished_book {
            if let (Some(saved), Some(page)) = (prog.as_ref(), book.active_page()) {
                // Keep the new pagination on disk so the next launch does not
                // migrate the same old position twice. The reader did not move,
                // so this must not win over a newer position from sync.
                let _ = self.store.save_progress(&StoredProgress {
                    book_id: book.id.clone(),
                    locator: page.locator.clone(),
                    chapter_index: page.chapter_index,
                    page_index: book.current_page,
                    total_pages: book.total_pages,
                    percent: book.percent,
                    updated_at: saved.updated_at.clone(),
                    remote_locator: saved.remote_locator.clone(),
                    remote_percent: saved.remote_percent,
                    remote_updated_at: saved.remote_updated_at.clone(),
                    dirty: saved.dirty,

                    reopen_pending: false,
                });
            }
        }
        // Saved reading positions from the paragraph-only locator format were
        // written by the legacy paginator. Map the old page's first words to
        // the new page; positions already using the `/1:` page locator stay.
        if allow_progress_writes
            && !migrated
            && !self.books[idx]
                .reading_status
                .eq_ignore_ascii_case("finished")
        {
            if let Some(saved) = prog.as_ref() {
                let old_locator = !saved.locator.contains("/1:");
                let locator_chapter_exists =
                    reader::cfi_spine_index(&saved.locator).is_some_and(|spine| {
                        self.books[idx]
                            .document
                            .chapters
                            .iter()
                            .any(|c| c.spine_index == spine)
                    });
                if old_locator
                    && locator_chapter_exists
                    && !self.books[idx].open_failed
                    && self.books[idx].format == BookFormat::Epub
                    && !self.books[idx].needs_download
                {
                    let doc = self.books[idx].document.clone();
                    let pages = self.books[idx].pages.clone();
                    let by_locator =
                        || reader::page_for_locator_start(&doc, &pages, &saved.locator);
                    let mapped = if saved.page_index == 0 {
                        by_locator()
                    } else {
                        let scaled = self.scaled_typography();
                        let frame = self.page_frame.unwrap_or(PageFrame {
                            first_baseline: 36.0 + scaled.font_size_px,
                            last_baseline: self.viewport_h as f32 - 36.0,
                            paragraph_gap: scaled.font_size_px * 0.52,
                        });
                        let layout = self
                            .line_measure
                            .as_deref()
                            .map(|measure| Layout { measure, frame });
                        let legacy_path = self.books[idx].file_path.clone().unwrap_or_default();
                        if let Ok(legacy_doc) =
                            BookDocument::open_epub_legacy_for_migration(&legacy_path)
                        {
                            let old_pages = Paginator::legacy_paginate_with(
                                &legacy_doc,
                                self.viewport_w,
                                self.viewport_h,
                                &scaled,
                                layout,
                            );
                            reader::legacy_page_index(&old_pages, saved.page_index, &saved.locator)
                                .and_then(|old| {
                                    reader::map_legacy_page_words_by_text(&pages, &old_pages, old)
                                })
                                .or_else(by_locator)
                        } else {
                            let old_pages = Paginator::legacy_paginate_with(
                                &doc,
                                self.viewport_w,
                                self.viewport_h,
                                &scaled,
                                layout,
                            );
                            reader::legacy_page_index(&old_pages, saved.page_index, &saved.locator)
                                .and_then(|old| {
                                    reader::map_legacy_page_words(&pages, &old_pages, old)
                                })
                                .or_else(by_locator)
                        }
                    };
                    if let Some(page_idx) = mapped {
                        let page_idx = page_idx.min(pages.len().saturating_sub(1));
                        let page = pages.get(page_idx).cloned();
                        let book = &mut self.books[idx];
                        book.current_page = page_idx;
                        if let Some(p) = page.as_ref() {
                            book.chapter_title = p.chapter_title.clone();
                        }
                        let denom = book.total_pages.saturating_sub(1).max(1);
                        book.percent = ((page_idx * 100) / denom).min(100) as u8;
                        // Rewrite legacy paragraph-only locators once in the
                        // new format even when they still land on page 0: the
                        // page count or locator can change under a new page
                        // frame, and saved progress must match the live page.
                        let page_locator = page.as_ref().map(|p| p.locator.clone());
                        let layout_changed = saved.total_pages != self.books[idx].total_pages
                            || page_locator.as_deref() != Some(saved.locator.as_str());
                        if saved.page_index != 0 || page_idx != saved.page_index || layout_changed {
                            let _ = self.store.save_progress(&StoredProgress {
                                book_id: self.books[idx].id.clone(),
                                locator: page_locator.unwrap_or_else(|| saved.locator.clone()),
                                chapter_index: page
                                    .as_ref()
                                    .map(|p| p.chapter_index)
                                    .unwrap_or(saved.chapter_index),
                                page_index: page_idx,
                                total_pages: self.books[idx].total_pages,
                                percent: self.books[idx].percent,
                                updated_at: saved.updated_at.clone(),
                                remote_locator: saved.remote_locator.clone(),
                                remote_percent: saved.remote_percent,
                                remote_updated_at: saved.remote_updated_at.clone(),
                                dirty: saved.dirty,

                                reopen_pending: false,
                            });
                        }
                    }
                }
            }
        }
        // Highlights could only be placed once the text exists.
        self.resolve_book_highlights(idx);
    }

    fn resolve_book_highlights(&mut self, idx: usize) {
        let Some(book) = self.books.get(idx) else {
            return;
        };
        let book_id = book.id.clone();
        let doc = book.document.clone();
        let format = book.format;
        let loaded = (book.loaded || book.file_path.is_none()) && !book.open_failed;
        let mut resolver = HighlightResolver::new(&doc, format, loaded);
        for hl in self.highlights.iter_mut().filter(|h| h.book_id == book_id) {
            let hint = locator_hint(
                Some(&doc),
                format == BookFormat::Pdf,
                hl.cfi_range.as_deref(),
                hl.source_anchor_kind,
                hl.source_anchor_value.as_deref(),
            );
            let place = resolver.resolve_with_hint(
                hint,
                &hl.selected_text,
                hl.context_before.as_deref(),
                hl.context_after.as_deref(),
            );
            hl.set_place(place, Some(&doc));
        }
    }

    fn load_pdf_book(&mut self, idx: usize) {
        let path = self.books[idx].file_path.clone().unwrap_or_default();
        let title = self.books[idx].title.clone();
        let author = self.books[idx].author.clone();
        let book_id = self.books[idx].id.clone();
        let saved_mode = self
            .pdf_view_modes
            .get(&book_id)
            .map(|s| PdfViewMode::from_name(s))
            .unwrap_or(PdfViewMode::Page);
        let saved_zoom = self
            .pdf_zooms
            .get(&book_id)
            .map(|s| PdfZoom::from_name(s))
            .unwrap_or(PdfZoom::FitPage);
        match PdfBook::open(&path) {
            Err(e) => {
                let b = &mut self.books[idx];
                b.loaded = true;
                b.open_failed = true;
                b.pdf = None;
                b.pdf_text_loaded = true;
                b.pdf_view_mode = PdfViewMode::Text;
                b.document = Arc::new(BookDocument::from_paragraphs(
                    b.title.clone(),
                    b.author.clone(),
                    b.title.clone(),
                    vec![
                        "Ruelle could not open this book. The file may be damaged or incomplete."
                            .into(),
                        "Copy it to the Kobo again, or for a Nostos book, remove the file over USB and sync to download it again."
                            .into(),
                        format!("Details: {e}"),
                    ],
                ));
                b.current_page = 0;
                b.pages = Arc::new(Vec::new());
                self.repaginate_book(idx);
                let prog = self.books[idx]
                    .saved_progress
                    .clone()
                    .or_else(|| self.store.get_progress(&book_id).ok().flatten());
                self.books[idx].saved_progress = prog.clone();
                let b = &mut self.books[idx];
                b.place_at_saved_progress(prog.as_ref());
            }
            Ok(pdf) => {
                let page_count = pdf.page_count;
                let has_text = pdf.has_text();
                let mode = if has_text && saved_mode == PdfViewMode::Text {
                    PdfViewMode::Text
                } else {
                    PdfViewMode::Page
                };
                let pdf = Arc::new(pdf);
                let b = &mut self.books[idx];
                b.loaded = true;
                b.open_failed = false;
                b.pdf = Some(pdf.clone());
                b.pdf_text_loaded = false;
                b.pdf_view_mode = mode;
                b.pdf_zoom = saved_zoom;
                b.pdf_part = 0;
                b.pdf_anchor = None;
                b.document = Arc::new(placeholder_pdf_document(&title, &author, page_count));
                let pages = synthetic_pdf_pages(page_count);
                b.chapter_page_ranges =
                    Arc::new(compute_chapter_page_ranges(&pages, &[], page_count));
                b.pages = Arc::new(pages);
                b.total_pages = page_count;
                b.current_page = 0;
                let prog = b
                    .saved_progress
                    .clone()
                    .or_else(|| self.store.get_progress(&book_id).ok().flatten());
                b.saved_progress = prog.clone();
                b.place_at_saved_progress(prog.as_ref());
                if mode == PdfViewMode::Text {
                    pdf.request_text();
                }
            }
        }
    }

    pub fn open_book(&mut self, idx: usize) {
        if idx < self.books.len() {
            if self.lookup.active {
                self.leave_lookup_restore(true);
            }
            self.lookup = LookupState::default();
            self.cancel_book_search_job();
            self.book_search_marker = None;
            let switched = idx != self.active_book_index;
            self.ensure_book_loaded(idx);
            self.active_book_index = idx;
            if self.books[idx].saved_progress.is_none() {
                self.books[idx].saved_progress =
                    self.store.get_progress(&self.books[idx].id).ok().flatten();
            }
            let book_id = self.books[idx].id.clone();
            let now = self
                .store
                .touch_book_opened(&book_id)
                .unwrap_or_else(|_| Utc::now().to_rfc3339());
            self.books[idx].last_opened_at = now;
            self.screen = Screen::Reader;
            self.jump_back_turns = 0;
            self.remote_progress_turns = 0;
            self.reader_overlay_open = false;
            self.toc_open = false;
            self.typography_sheet_open = false;
            self.highlights_panel_open = false;
            self.annotation_sheet_open = false;
            self.scrubber_preview_page = None;
            self.goto_page_open = false;
            self.goto_page_draft.clear();
            if switched {
                self.book_search_query.clear();
                self.book_search_results = BookSearchResults::default();
                self.book_search_page = 0;
                self.book_search_pending = false;
                self.search_pages = None;
            }
            if self.books[idx].is_pdf() && self.books[idx].pdf.is_some() {
                if !self.books[idx].pdf_has_text() {
                    self.books[idx].pdf_view_mode = PdfViewMode::Page;
                }
                self.books[idx].pdf_part = 0;
                if self.books[idx].pdf_view_mode == PdfViewMode::Text {
                    if let Some(pdf) = self.books[idx].pdf.clone() {
                        pdf.request_text();
                    }
                }
                if self.books[idx].is_pdf_page_view() {
                    self.books[idx].total_pages = self.books[idx].pdf_page_count();
                    self.books[idx].current_page = self.books[idx]
                        .current_page
                        .min(self.books[idx].total_pages.saturating_sub(1));
                } else if self.books[idx].pdf_text_loaded {
                    self.books[idx].total_pages = self.books[idx].pages.len().max(1);
                    self.books[idx].current_page = self.books[idx]
                        .current_page
                        .min(self.books[idx].total_pages.saturating_sub(1));
                }
            }
            if self.books[idx]
                .reading_status
                .eq_ignore_ascii_case("finished")
            {
                self.enter_finished_lookup_on_open(idx);
            } else if let Ok(Some(offer)) = self.store.take_lookup_resume_offer(&book_id) {
                if offer.book_id == book_id {
                    self.lookup.resume_offer = Some(offer);
                }
            }
            self.request_active_pdf_page();
        }
    }

    fn persist_pdf_view_modes(&self) {
        if let Ok(json) = serde_json::to_string(&self.pdf_view_modes) {
            let _ = self.store.set_kv("pdf_view_modes", &json);
        }
    }

    fn persist_pdf_zooms(&self) {
        if let Ok(json) = serde_json::to_string(&self.pdf_zooms) {
            let _ = self.store.set_kv("pdf_zooms", &json);
        }
    }

    fn pdf_screen_key(&self, idx: usize) -> Option<pdf_page::PdfPageKey> {
        let book = self.books.get(idx)?;
        if !book.is_pdf_page_view() {
            return None;
        }
        let (w, h) = (self.viewport_w, self.viewport_h);
        if w == 0 || h == 0 {
            return None;
        }
        let pdf = book.pdf.as_ref()?;
        let parts = pdf.parts_for_page(book.current_page, w, h, book.pdf_zoom);
        let part = book.pdf_part.min(parts.saturating_sub(1));
        Some(pdf.key_for(book.current_page, part, w, h, book.pdf_zoom))
    }

    /// Ask the background renderer for the current PDF page and its neighbours.
    pub fn request_active_pdf_page(&mut self) {
        let idx = self.active_book_index;
        let (w, h) = (self.viewport_w, self.viewport_h);
        if w == 0 || h == 0 {
            return;
        }
        let Some(book) = self.books.get(idx) else {
            return;
        };
        if !book.is_pdf_page_view() {
            return;
        }
        let Some(pdf) = book.pdf.clone() else {
            return;
        };
        let (page, zoom) = (book.current_page, book.pdf_zoom);
        let parts = pdf.parts_for_page(page, w, h, zoom);
        let part = book.pdf_part.min(parts.saturating_sub(1));
        if let Some(book) = self.books.get_mut(idx) {
            book.pdf_part = part;
        }
        pdf.request_page(page, part, w, h, zoom);
    }

    /// Choose Page or Text for the active PDF and keep it per book.
    pub fn set_pdf_view_mode(&mut self, mode: PdfViewMode) -> bool {
        let idx = self.active_book_index;
        let Some(book) = self.books.get(idx) else {
            return false;
        };
        if !book.is_pdf() || book.pdf.is_none() || book.open_failed {
            return false;
        }
        if mode == PdfViewMode::Text && !book.pdf_has_text() {
            return false;
        }
        if book.pdf_view_mode == mode {
            return true;
        }
        let Some(pdf) = book.pdf.clone() else {
            return false;
        };
        let book_id = book.id.clone();
        let pdf_page = book.current_pdf_page();
        let had_place = book.saved_progress.is_some() || book.percent > 0 || book.current_page > 0;
        if mode == PdfViewMode::Text {
            let text_ready = book.pdf_text_loaded;
            let text_page = if text_ready {
                Some(book.text_page_for_pdf_page(pdf_page))
            } else {
                None
            };
            let book = &mut self.books[idx];
            book.pdf_view_mode = PdfViewMode::Text;
            book.pdf_part = 0;
            if let Some(text_page) = text_page {
                book.current_page = text_page;
                book.total_pages = book.pages.len().max(1);
                book.pdf_anchor = Some((text_page, pdf_page));
                if let Some(p) = book.pages.get(text_page) {
                    book.chapter_title = p.chapter_title.clone();
                }
            } else {
                book.current_page = pdf_page.min(book.total_pages.saturating_sub(1));
                book.pdf_anchor = Some((usize::MAX, pdf_page));
                pdf.request_text();
            }
        } else {
            let book = &mut self.books[idx];
            let anchored = book
                .pdf_anchor
                .filter(|(tp, _)| *tp == book.current_page)
                .map(|(_, p)| p);
            let target = anchored.unwrap_or(pdf_page);
            book.pdf_view_mode = PdfViewMode::Page;
            book.pdf_part = 0;
            book.total_pages = pdf.page_count.max(1);
            book.current_page = target.min(book.total_pages.saturating_sub(1));
            book.pdf_anchor = None;
            book.chapter_title = book.page_title_at(book.current_page);
        }
        self.pdf_view_modes
            .insert(book_id, mode.as_str().to_string());
        self.persist_pdf_view_modes();
        if had_place || self.lookup.active {
            self.persist_active_progress();
        }
        self.request_active_pdf_page();
        true
    }

    pub fn set_pdf_zoom(&mut self, zoom: PdfZoom) -> bool {
        let idx = self.active_book_index;
        let Some(book) = self.books.get(idx) else {
            return false;
        };
        if !book.is_pdf() || book.pdf.is_none() || book.open_failed {
            return false;
        }
        if book.pdf_zoom == zoom {
            return true;
        }
        let book_id = book.id.clone();
        self.books[idx].pdf_zoom = zoom;
        self.books[idx].pdf_part = 0;
        self.pdf_zooms.insert(book_id, zoom.as_str().to_string());
        self.persist_pdf_zooms();
        self.request_active_pdf_page();
        true
    }

    /// Apply a finished background text extraction to book `idx`.
    fn apply_pdf_text_result(&mut self, idx: usize, result: Result<BookDocument, String>) -> bool {
        let Some(book) = self.books.get(idx) else {
            return false;
        };
        if !book.is_pdf() || book.pdf.is_none() {
            return false;
        }
        let mode = book.pdf_view_mode;
        let pdf_page = book
            .current_page
            .min(book.pdf_page_count().saturating_sub(1));
        let book_id = book.id.clone();
        let (doc, ok) = match result {
            Ok(doc) => {
                let ok = pdf_text_has_content(&doc);
                (doc, ok)
            }
            Err(e) => (
                BookDocument::from_paragraphs(
                    book.title.clone(),
                    book.author.clone(),
                    book.title.clone(),
                    vec![
                        "Ruelle could not read the text in this PDF. The page images still open in Page view."
                            .into(),
                        format!("Details: {e}"),
                    ],
                ),
                false,
            ),
        };
        if let Some(pdf) = book.pdf.as_ref() {
            pdf.set_has_text(ok);
        }
        {
            let book = &mut self.books[idx];
            book.document = Arc::new(doc);
            book.pdf_text_loaded = true;
            book.current_page = if mode == PdfViewMode::Page {
                pdf_page
            } else {
                0
            };
        }
        self.repaginate_book(idx);
        {
            let book = &mut self.books[idx];
            if mode == PdfViewMode::Page {
                book.total_pages = book.pdf_page_count();
                book.current_page = pdf_page.min(book.total_pages.saturating_sub(1));
                book.chapter_title = book.page_title_at(book.current_page);
            } else if ok {
                let restored = if book.pdf_anchor.is_none() {
                    book.saved_progress.as_ref().and_then(|prog| {
                        (prog.total_pages == book.pages.len()
                            && prog.page_index < book.pages.len()
                            && book
                                .pages
                                .get(prog.page_index)
                                .is_some_and(|p| p.locator == prog.locator))
                        .then_some(prog.page_index)
                    })
                } else {
                    None
                };
                let text_page = restored.unwrap_or_else(|| book.text_page_for_pdf_page(pdf_page));
                book.current_page = text_page;
                book.total_pages = book.pages.len().max(1);
                if book.pdf_anchor.is_some_and(|(tp, _)| tp == usize::MAX) {
                    book.pdf_anchor = Some((text_page, pdf_page));
                }
                if let Some(p) = book.pages.get(text_page) {
                    book.chapter_title = p.chapter_title.clone();
                }
            } else {
                // No extractable text: fall back to Page view.
                book.pdf_view_mode = PdfViewMode::Page;
                book.pdf_part = 0;
                book.total_pages = book.pdf_page_count();
                book.current_page = pdf_page.min(book.total_pages.saturating_sub(1));
                book.chapter_title = format!("Page {}", book.current_page + 1);
            }
        }
        if idx == self.active_book_index {
            // Background text extraction must not turn an unstarted book into
            // a started one (a saved place at page 1 with 0 %).
            let book = &self.books[idx];
            let has_place =
                book.saved_progress.is_some() || book.percent > 0 || book.current_page > 0;
            if has_place || self.lookup.active {
                self.persist_open_book();
            }
        }
        self.resolve_book_highlights(idx);
        if let Some(hi) = self.pending_highlight {
            if self
                .highlights
                .get(hi)
                .is_some_and(|h| h.book_id == book_id)
            {
                self.pending_highlight = None;
                self.jump_to_highlight_now(hi);
            }
        }
        if idx == self.active_book_index
            && self.screen == Screen::BookSearch
            && !self.book_search_query.trim().is_empty()
        {
            self.run_book_search();
        }
        self.request_active_pdf_page();
        true
    }

    /// Poll background PDF rendering/text extraction and book search without
    /// blocking. Returns true when the visible state changed.
    pub fn poll_background(&mut self) -> bool {
        let mut changed = self.poll_book_search();
        let mut results = Vec::new();
        for (i, book) in self.books.iter().enumerate() {
            if let Some(pdf) = book.pdf.as_ref() {
                if let Some(res) = pdf.take_text_result() {
                    results.push((i, res));
                }
            }
        }
        for (i, res) in results {
            if self.apply_pdf_text_result(i, res) {
                changed = true;
            }
        }
        let idx = self.active_book_index;
        if let Some(key) = self.pdf_screen_key(idx) {
            if let Some(pdf) = self.books.get(idx).and_then(|b| b.pdf.clone()) {
                if pdf.poll_page(&key) {
                    changed = true;
                }
            }
        }
        self.request_active_pdf_page();
        changed
    }

    /// Open book search. Reopening keeps the previous query and result page.
    pub fn open_book_search(&mut self) {
        self.reader_overlay_open = false;
        self.toc_open = false;
        self.typography_sheet_open = false;
        self.highlights_panel_open = false;
        self.scrubber_preview_page = None;
        self.goto_page_open = false;
        self.goto_page_draft.clear();
        self.screen = Screen::BookSearch;
        self.book_search_keyboard_open = true;
        if let Some(book) = self.active_book() {
            if book.is_pdf() && !book.pdf_text_loaded {
                if let Some(pdf) = book.pdf.as_ref() {
                    pdf.request_text();
                }
            }
        }
        let trimmed = self.book_search_query.trim().to_string();
        if !trimmed.is_empty() {
            let same_results = self.book_search_results.query == trimmed;
            let same_pages = self.search_pages.as_ref().is_some_and(|pages| {
                self.active_book()
                    .is_some_and(|book| Arc::ptr_eq(pages, &book.pages))
            });
            if !(same_results
                && same_pages
                && self.search_job.is_none()
                && !self.book_search_pending)
            {
                self.start_book_search(false);
            }
        } else {
            self.cancel_book_search_job();
            self.book_search_results = BookSearchResults::default();
            self.book_search_page = 0;
            self.book_search_marker = None;
            self.search_pages = None;
        }
    }

    pub fn run_book_search(&mut self) {
        self.start_book_search(true);
    }

    fn start_book_search(&mut self, reset_page: bool) {
        let trimmed = self.book_search_query.trim().to_string();
        if trimmed.is_empty() {
            self.cancel_book_search_job();
            self.book_search_results = BookSearchResults::default();
            self.book_search_page = 0;
            self.book_search_marker = None;
            self.search_pages = None;
            return;
        }
        let query_changed = self.book_search_results.query != trimmed;
        self.cancel_book_search_job();
        if reset_page {
            self.book_search_page = 0;
        }
        if query_changed || reset_page {
            self.book_search_marker = None;
        }
        let waiting_text = self
            .active_book()
            .is_some_and(|b| b.is_pdf() && !b.pdf_text_loaded);
        if waiting_text {
            if let Some(pdf) = self.active_book().and_then(|b| b.pdf.as_ref()) {
                pdf.request_text();
            }
            self.book_search_results = BookSearchResults::default();
            self.book_search_page = 0;
            self.search_pages = None;
            return;
        }
        let Some(book) = self.books.get(self.active_book_index) else {
            self.book_search_results = BookSearchResults::default();
            self.book_search_pending = false;
            return;
        };
        let doc = book.document.clone();
        let pages = book.pages.clone();
        // While the same pages are searched, the last results stay on screen
        // until the new ones arrive, so typing does not blank the list.
        let same_pages = self
            .search_pages
            .replace(pages.clone())
            .is_some_and(|old| Arc::ptr_eq(&old, &pages));
        if !same_pages {
            self.book_search_results = BookSearchResults::default();
        }
        let total_bytes: usize = doc
            .chapters
            .iter()
            .flat_map(|c| c.paragraphs.iter())
            .map(String::len)
            .sum();
        let id = self.search_generation;
        if total_bytes > ASYNC_SEARCH_BYTES {
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let thread_cancel = cancel.clone();
            let thread_doc = doc.clone();
            let thread_pages = pages.clone();
            let thread_query = trimmed.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("ruelle-search".into())
                .spawn(move || {
                    let should_cancel = || thread_cancel.load(std::sync::atomic::Ordering::Relaxed);
                    if let Some(results) = reader::search_book_cancellable(
                        &thread_doc,
                        &thread_pages,
                        &thread_query,
                        BOOK_SEARCH_MAX_HITS,
                        &should_cancel,
                    ) {
                        let _ = tx.send(SearchOutcome { id, results });
                    }
                });
            if let Ok(_handle) = spawned {
                self.search_job = Some(SearchJob { cancel, rx });
                self.book_search_pending = true;
                return;
            }
            // Thread creation failed: fall back to a foreground search.
            self.book_search_pending = false;
            self.book_search_results =
                reader::search_book(&doc, &pages, &trimmed, BOOK_SEARCH_MAX_HITS);
        } else {
            self.book_search_pending = false;
            self.book_search_results =
                reader::search_book(&doc, &pages, &trimmed, BOOK_SEARCH_MAX_HITS);
        }
    }

    fn cancel_book_search_job(&mut self) {
        self.search_generation = self.search_generation.wrapping_add(1);
        if let Some(job) = self.search_job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.book_search_pending = false;
    }

    /// Cancel a running background search (used when leaving the screen).
    pub fn cancel_book_search_job_now(&mut self) {
        self.cancel_book_search_job();
    }

    fn poll_book_search(&mut self) -> bool {
        if self.screen != Screen::BookSearch && self.search_job.is_some() {
            self.cancel_book_search_job();
            return true;
        }
        let Some(job) = self.search_job.as_ref() else {
            return false;
        };
        match job.rx.try_recv() {
            Ok(outcome) => {
                self.search_job = None;
                self.book_search_pending = false;
                if outcome.id == self.search_generation && self.screen == Screen::BookSearch {
                    self.book_search_results = outcome.results;
                }
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.search_job = None;
                self.book_search_pending = false;
                true
            }
        }
    }

    /// True while a background book search still runs.
    pub fn has_pending_search(&self) -> bool {
        self.search_job.is_some()
    }

    pub fn clear_book_search(&mut self) {
        self.cancel_book_search_job();
        self.book_search_query.clear();
        self.book_search_results = BookSearchResults::default();
        self.book_search_page = 0;
        self.book_search_keyboard_open = true;
        self.book_search_marker = None;
        self.search_pages = None;
    }

    pub fn select_book_search_hit(&mut self, hit_idx: usize) -> bool {
        let Some(hit) = self.book_search_results.hits.get(hit_idx).cloned() else {
            return false;
        };
        self.cancel_book_search_job();
        if let Some(book) = self.books.get_mut(self.active_book_index) {
            if book.is_pdf() && book.pdf.is_some() {
                book.pdf_view_mode = PdfViewMode::Text;
                book.pdf_part = 0;
                book.total_pages = book.pages.len().max(1);
            }
        }
        self.screen = Screen::Reader;
        self.jump_to_page(hit.page_index);
        self.book_search_marker = Some(reader::SearchMarker {
            chapter_index: hit.chapter_index,
            paragraph_index: hit.paragraph_index,
            start_char: hit.char_offset,
            end_char: hit.char_end.max(hit.char_offset + 1),
        });
        true
    }

    /// A page turn ages the transient reader strips: the jump-back chip
    /// clears after a few pages, and the remote-progress notice after a few
    /// more. The strips never cover text, so this only keeps the footer quiet.
    fn note_reader_page_turn(&mut self) {
        self.book_search_marker = None;
        if let Some(book) = self.books.get_mut(self.active_book_index) {
            if let Some(back) = book.jump_back_page {
                if book.current_page == back {
                    book.jump_back_page = None;
                    self.jump_back_turns = 0;
                } else {
                    self.jump_back_turns = self.jump_back_turns.saturating_add(1);
                    if self.jump_back_turns >= JUMP_BACK_AUTO_HIDE_TURNS {
                        book.jump_back_page = None;
                        self.jump_back_turns = 0;
                    }
                }
            } else {
                self.jump_back_turns = 0;
            }
        }
        if self.should_show_remote_progress_banner().is_some() {
            self.remote_progress_turns = self.remote_progress_turns.saturating_add(1);
            if self.remote_progress_turns >= REMOTE_PROGRESS_AUTO_HIDE_TURNS {
                self.dismiss_remote_progress_for_active_book();
                self.remote_progress_turns = 0;
            }
        } else {
            self.remote_progress_turns = 0;
        }
    }

    pub fn next_page(&mut self) -> bool {
        let (vw, vh) = (self.viewport_w, self.viewport_h);
        let Some(book) = self.books.get_mut(self.active_book_index) else {
            return false;
        };
        if book.is_pdf_page_view() {
            if let Some(pdf) = &book.pdf {
                let parts = pdf.parts_for_page(book.current_page, vw, vh, book.pdf_zoom);
                if book.pdf_part + 1 < parts {
                    book.pdf_part += 1;
                    self.request_active_pdf_page();
                    self.note_reader_page_turn();
                    return true;
                }
            }
        }
        if book.current_page + 1 >= book.total_pages {
            return false;
        }
        book.current_page += 1;
        if book.is_pdf_page_view() {
            book.pdf_part = 0;
        }
        if self.lookup.active {
            self.after_lookup_page_turn(1);
        } else {
            self.lookup.place_moved_undo = None;
            self.persist_active_progress();
        }
        self.request_active_pdf_page();
        self.note_reader_page_turn();
        true
    }

    pub fn prev_page(&mut self) -> bool {
        let (vw, vh) = (self.viewport_w, self.viewport_h);
        let Some(book) = self.books.get_mut(self.active_book_index) else {
            return false;
        };
        if book.is_pdf_page_view() && book.pdf_part > 0 {
            book.pdf_part -= 1;
            self.request_active_pdf_page();
            self.note_reader_page_turn();
            return true;
        }
        if book.current_page == 0 {
            return false;
        }
        book.current_page -= 1;
        if book.is_pdf_page_view() {
            book.pdf_part = if let Some(pdf) = &book.pdf {
                pdf.parts_for_page(book.current_page, vw, vh, book.pdf_zoom)
                    .saturating_sub(1)
            } else {
                0
            };
        }
        if self.lookup.active {
            self.after_lookup_page_turn(-1);
        } else {
            self.lookup.place_moved_undo = None;
            self.persist_active_progress();
        }
        self.request_active_pdf_page();
        self.note_reader_page_turn();
        true
    }

    /// Minimum page distance that triggers the "Back to p. N" chip (#74).
    pub const JUMP_BACK_THRESHOLD: usize = 3;

    /// Jump to `target_page` (0-indexed) in the active book, recording the
    /// previous page for the "Back to p. N" chip when moving at least 3 pages.
    pub fn jump_to_page(&mut self, target_page: usize) -> bool {
        let Some((from, target)) = self.books.get(self.active_book_index).map(|book| {
            (
                book.current_page,
                target_page.min(book.total_pages.saturating_sub(1)),
            )
        }) else {
            return false;
        };
        if target == from {
            return false;
        }
        if !self.lookup.active {
            self.enter_lookup_for_jump();
        }
        self.lookup.place_moved_undo = None;
        let Some(book) = self.books.get_mut(self.active_book_index) else {
            return false;
        };
        if target.abs_diff(from) >= Self::JUMP_BACK_THRESHOLD {
            book.jump_back_page = Some(from);
            self.jump_back_turns = 0;
        }
        book.current_page = target;
        if book.is_pdf_page_view() {
            book.pdf_part = 0;
        }
        if self.lookup.active {
            if book.is_pdf_page_view() {
                book.chapter_title = format!("Page {}", book.current_page + 1);
            } else if let Some(p) = book.pages.get(book.current_page) {
                book.chapter_title = p.chapter_title.clone();
            }
        }
        self.reader_overlay_open = false;
        self.toc_open = false;
        self.typography_sheet_open = false;
        self.highlights_panel_open = false;
        self.scrubber_preview_page = None;
        self.goto_page_open = false;
        self.goto_page_draft.clear();
        self.persist_active_progress();
        self.request_active_pdf_page();
        true
    }

    /// Return to the saved pre-jump page and clear the chip (#74).
    pub fn jump_back(&mut self) -> bool {
        let Some(book) = self.books.get_mut(self.active_book_index) else {
            return false;
        };
        let Some(target) = book.jump_back_page.take() else {
            return false;
        };
        book.current_page = target.min(book.total_pages.saturating_sub(1));
        book.pdf_part = 0;
        self.jump_back_turns = 0;
        self.persist_active_progress();
        self.request_active_pdf_page();
        true
    }

    pub fn dismiss_jump_back(&mut self) {
        if let Some(book) = self.books.get_mut(self.active_book_index) {
            book.jump_back_page = None;
        }
        self.jump_back_turns = 0;
    }

    pub fn jump_to_chapter(&mut self, chapter_index: usize) {
        let pdf_target = self.books.get(self.active_book_index).and_then(|book| {
            if book.is_pdf_page_view() {
                book.document
                    .chapters
                    .get(chapter_index)
                    .map(|c| c.spine_index.min(book.pdf_page_count().saturating_sub(1)))
            } else {
                None
            }
        });
        if let Some(target) = pdf_target {
            if let Some(book) = self.books.get_mut(self.active_book_index) {
                book.pdf_part = 0;
            }
            if !self.jump_to_page(target) {
                self.toc_open = false;
                self.reader_overlay_open = false;
                self.scrubber_preview_page = None;
                self.goto_page_open = false;
                self.goto_page_draft.clear();
            }
            return;
        }
        let pos = self.books.get(self.active_book_index).and_then(|book| {
            book.pages
                .iter()
                .position(|p| p.chapter_index == chapter_index)
        });
        if let Some(pos) = pos {
            if !self.jump_to_page(pos) {
                self.toc_open = false;
                self.reader_overlay_open = false;
                self.scrubber_preview_page = None;
                self.goto_page_open = false;
                self.goto_page_draft.clear();
            }
        }
    }

    /// Follow an in-book link to a chapter position, with the same Back chip
    /// as any other non-adjacent jump.
    pub fn follow_link(
        &mut self,
        chapter_index: usize,
        paragraph_index: usize,
        char_offset: usize,
    ) -> bool {
        let Some(target) = self
            .books
            .get(self.active_book_index)
            .and_then(|book| book.page_for_position(chapter_index, paragraph_index, char_offset))
        else {
            return false;
        };
        self.jump_to_page(target)
    }

    pub fn accept_remote_progress_for_active_book(&mut self) -> bool {
        let Some(book) = self.books.get_mut(self.active_book_index) else {
            return false;
        };
        let Some(remote_pct) = book.remote_percent.take() else {
            return false;
        };
        book.remote_locator = None;
        let from = book.current_page;
        let target_page = ((remote_pct as usize * book.total_pages.saturating_sub(1)) / 100)
            .min(book.total_pages.saturating_sub(1));
        if target_page.abs_diff(from) >= Self::JUMP_BACK_THRESHOLD {
            book.jump_back_page = Some(from);
            self.jump_back_turns = 0;
        }
        book.current_page = target_page;
        book.percent = remote_pct;
        self.remote_progress_turns = 0;
        if let Some(page) = book.pages.get(book.current_page) {
            book.chapter_title = page.chapter_title.clone();
        }
        let _ = self.store.accept_remote_progress(&book.id);
        self.request_active_pdf_page();
        true
    }

    /// Saves the position after a reflow. Outside the reader this must not
    /// run: a position read on another device would lose to this one.
    fn persist_open_book(&mut self) {
        if self.screen.in_book() {
            self.persist_active_progress();
        }
    }

    fn persist_active_progress(&mut self) {
        if self.lookup.active {
            let idx = self.active_book_index;
            if let Some(book) = self.books.get_mut(idx) {
                if book.is_pdf_page_view() {
                    book.chapter_title = format!("Page {}", book.current_page + 1);
                } else if let Some(p) = book.pages.get(book.current_page) {
                    book.chapter_title = p.chapter_title.clone();
                }
            }
            return;
        }
        let Some(book) = self.books.get_mut(self.active_book_index) else {
            return;
        };
        if book.is_pdf_page_view() {
            let total = book.pdf_page_count();
            book.total_pages = total;
            book.current_page = book.current_page.min(total.saturating_sub(1));
            let denom = total.saturating_sub(1).max(1);
            book.percent = ((book.current_page * 100) / denom).min(100) as u8;
            if book.file_path.is_none() || !book.loaded || book.open_failed {
                return;
            }
            let page_num = book.current_page + 1;
            let chapter_index = book
                .document
                .chapters
                .iter()
                .rposition(|c| c.spine_index <= book.current_page)
                .unwrap_or(0);
            let chapter_title = if book.pdf_text_loaded {
                book.document
                    .chapters
                    .get(chapter_index)
                    .map(|c| c.title.clone())
                    .unwrap_or_else(|| format!("Page {page_num}"))
            } else {
                format!("Page {page_num}")
            };
            book.chapter_title = chapter_title;
            let now = Utc::now().to_rfc3339();
            book.last_opened_at = now.clone();
            let progress = StoredProgress {
                book_id: book.id.clone(),
                locator: format!("pdf:page:{page_num}"),
                chapter_index,
                page_index: book.current_page,
                total_pages: total,
                percent: book.percent,
                updated_at: now,
                remote_locator: book.remote_locator.clone(),
                remote_percent: book.remote_percent,
                remote_updated_at: None,
                dirty: true,
                reopen_pending: false,
            };
            if self.store.save_progress(&progress).is_ok() {
                book.saved_progress = Some(progress);
            }
            sync_reading_status_from_progress(book);
            return;
        }
        // The running head follows the page even when nothing is saved.
        if let Some(p) = book.pages.get(book.current_page) {
            book.chapter_title = p.chapter_title.clone();
        }
        if book.loaded && !book.open_failed && !book.needs_download && book.total_pages > 1 {
            let denom = book.total_pages.saturating_sub(1).max(1);
            book.percent = ((book.current_page * 100) / denom).min(100) as u8;
        }
        // A book that is not on the Kobo shows a one-page placeholder; saving
        // "page 1 of 1" would push 0 % to Nostos over the real position.
        if book.file_path.is_none() || !book.loaded || book.open_failed {
            return;
        }
        let page = book.pages.get(book.current_page).cloned();
        let (mut locator, chapter_index, chapter_title) = match page {
            Some(p) => (p.locator, p.chapter_index, p.chapter_title),
            None => ("epubcfi(/6/2!/4/2)".into(), 0, book.chapter_title.clone()),
        };
        if book.is_pdf() {
            if let Some((tp, pdf_page)) = book.pdf_anchor {
                if tp == book.current_page {
                    locator = format!("pdf:page:{}", pdf_page + 1);
                }
            }
        }
        book.chapter_title = chapter_title;
        let denom = book.total_pages.saturating_sub(1).max(1);
        let pct = ((book.current_page * 100) / denom).min(100) as u8;
        book.percent = pct;
        let now = Utc::now().to_rfc3339();
        book.last_opened_at = now.clone();
        let progress = StoredProgress {
            book_id: book.id.clone(),
            locator,
            chapter_index,
            page_index: book.current_page,
            total_pages: book.total_pages,
            percent: pct,
            updated_at: now,
            remote_locator: book.remote_locator.clone(),
            remote_percent: book.remote_percent,
            remote_updated_at: None,
            dirty: true,
            reopen_pending: false,
        };
        if self.store.save_progress(&progress).is_ok() {
            book.saved_progress = Some(progress);
        }
        sync_reading_status_from_progress(book);
    }

    pub fn highlights_for_book(&self, book_id: &str) -> usize {
        self.book_highlight_counts
            .get(book_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn highlights_for_topic(&self, topic_id: &str) -> usize {
        self.topic_highlight_counts
            .get(topic_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn book_title(&self, book_id: &str) -> &str {
        self.books
            .iter()
            .find(|b| b.id == book_id)
            .map(|b| b.title.as_str())
            .unwrap_or("Unknown Book")
    }

    pub fn kind_name(&self, kind_id: Option<&str>) -> Option<&str> {
        let id = kind_id?;
        self.topic_kinds
            .iter()
            .find(|k| k.kind_id == id)
            .map(|k| k.name.as_str())
    }

    pub fn topic_name(&self, topic_id: &str) -> Option<&str> {
        if let Some(&index) = self.topic_index.get(topic_id) {
            if let Some(topic) = self.topics.get(index) {
                if topic.id == topic_id {
                    return Some(topic.name.as_str());
                }
            }
        }
        self.topics
            .iter()
            .find(|t| t.id == topic_id)
            .map(|t| t.name.as_str())
    }

    pub fn set_library_sort(&mut self, sort: LibrarySort) {
        self.library_sort = sort;
        self.library_page = 0;
        let _ = self.store.set_kv("library_sort", sort.as_str());
    }

    pub fn cycle_library_sort(&mut self) {
        self.set_library_sort(self.library_sort.next());
    }

    pub fn open_library_search(&mut self) {
        self.library_search_open = true;
        self.library_search_keyboard_open = true;
        self.library_page = 0;
        self.kbd_shift = false;
        self.kbd_symbols = false;
    }

    pub fn close_library_search(&mut self) {
        self.library_search_open = false;
        self.library_search_query.clear();
        self.library_search_keyboard_open = true;
        self.library_page = 0;
        self.kbd_shift = false;
        self.kbd_symbols = false;
    }

    pub fn clear_library_search(&mut self) {
        self.library_search_query.clear();
        self.library_page = 0;
    }

    /// Whether an edition can appear in the library (a paper book with no
    /// local file stays in the store only for its notes).
    fn edition_visible(book: &Book) -> bool {
        book.has_file || book.file_path.is_some()
    }

    fn nonempty_work_id(book: &Book) -> Option<&str> {
        book.work_id
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
    }

    fn edition_work_key(book: &Book) -> String {
        match Self::nonempty_work_id(book) {
            Some(work) => format!("w:{work}"),
            None => format!("b:{}", book.id),
        }
    }

    #[inline]
    fn edition_format_rank(book: &Book) -> u8 {
        match book.format {
            BookFormat::Epub => 0,
            BookFormat::Pdf => 1,
        }
    }

    fn work_group_for_index(&self, idx: usize) -> Vec<usize> {
        let Some(book) = self.books.get(idx) else {
            return Vec::new();
        };
        let Some(work) = Self::nonempty_work_id(book) else {
            return vec![idx];
        };
        self.books
            .iter()
            .enumerate()
            .filter(|(_, b)| Self::nonempty_work_id(b) == Some(work))
            .map(|(i, _)| i)
            .collect()
    }

    fn preferred_edition_index(&self, group: &[usize]) -> Option<usize> {
        let visible: Vec<usize> = group
            .iter()
            .copied()
            .filter(|&i| self.books.get(i).is_some_and(Self::edition_visible))
            .collect();
        if visible.is_empty() {
            return None;
        }
        let key = visible
            .first()
            .and_then(|&i| self.books.get(i))
            .map(Self::edition_work_key)?;
        if let Some(chosen) = self.edition_choices.get(&key) {
            if let Some(&idx) = visible.iter().find(|&&i| self.books[i].id == *chosen) {
                return Some(idx);
            }
        }
        let local: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|&i| self.books[i].file_path.is_some())
            .collect();
        if !local.is_empty() {
            // Most recently opened local edition; EPUB before PDF on ties.
            return local.into_iter().min_by(|&a, &b| {
                self.books[b]
                    .last_opened_at
                    .cmp(&self.books[a].last_opened_at)
                    .then_with(|| {
                        Self::edition_format_rank(&self.books[a])
                            .cmp(&Self::edition_format_rank(&self.books[b]))
                    })
                    .then_with(|| a.cmp(&b))
            });
        }
        // No local file: EPUB before PDF.
        visible.into_iter().min_by(|&a, &b| {
            Self::edition_format_rank(&self.books[a])
                .cmp(&Self::edition_format_rank(&self.books[b]))
                .then_with(|| a.cmp(&b))
        })
    }

    /// One library entry per work, shown as its preferred edition. Books
    /// with `has_file = false` and no local file stay out of the shelf.
    pub fn library_entries(&self) -> Vec<(usize, &Book)> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for book in &self.books {
            if let Some(work) = Self::nonempty_work_id(book) {
                *counts.entry(work).or_insert(0) += 1;
            }
        }
        let mut multi: HashMap<&str, Vec<usize>> = HashMap::new();
        for (idx, book) in self.books.iter().enumerate() {
            if let Some(work) = Self::nonempty_work_id(book) {
                if counts.get(work).copied().unwrap_or(0) > 1 {
                    multi.entry(work).or_default().push(idx);
                }
            }
        }
        let chosen: HashMap<&str, Option<usize>> = multi
            .iter()
            .map(|(work, group)| (*work, self.preferred_edition_index(group)))
            .collect();
        let mut out = Vec::with_capacity(self.books.len());
        let mut emitted: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (idx, book) in self.books.iter().enumerate() {
            match Self::nonempty_work_id(book) {
                Some(work) => {
                    if counts.get(work).copied().unwrap_or(0) == 1 {
                        if Self::edition_visible(book) {
                            out.push((idx, book));
                        }
                    } else if emitted.insert(work) {
                        if let Some(Some(preferred)) = chosen.get(work) {
                            out.push((*preferred, &self.books[*preferred]));
                        }
                    }
                }
                None => {
                    if Self::edition_visible(book) {
                        out.push((idx, book));
                    }
                }
            }
        }
        out
    }

    /// Visible editions of the work containing `book_id`, ordered EPUB then PDF.
    pub fn editions_for_book(&self, book_id: &str) -> Vec<usize> {
        let Some(start) = self.books.iter().position(|b| b.id == book_id) else {
            return Vec::new();
        };
        let mut out: Vec<usize> = self
            .work_group_for_index(start)
            .into_iter()
            .filter(|&i| Self::edition_visible(&self.books[i]))
            .collect();
        out.sort_by(|&a, &b| {
            Self::edition_format_rank(&self.books[a])
                .cmp(&Self::edition_format_rank(&self.books[b]))
                .then_with(|| self.books[a].id.cmp(&self.books[b].id))
        });
        out
    }

    /// The edition currently shown for the work that contains `book_id`.
    pub fn preferred_edition_of_book(&self, book_id: &str) -> Option<usize> {
        let idx = self.books.iter().position(|b| b.id == book_id)?;
        let group = self.work_group_for_index(idx);
        self.preferred_edition_index(&group)
    }

    /// Remember an edition chosen by the reader for its work.
    pub fn select_edition(&mut self, book_id: &str) -> bool {
        let Some(book) = self
            .books
            .iter()
            .find(|b| b.id == book_id && Self::edition_visible(b))
        else {
            return false;
        };
        let key = Self::edition_work_key(book);
        let chosen = book.id.clone();
        self.edition_choices.insert(key, chosen);
        if let Ok(json) = serde_json::to_string(&self.edition_choices) {
            let _ = self.store.set_kv(EDITION_CHOICES_KEY, &json);
        }
        true
    }

    /// Highlights on any edition of the work represented by `book_idx`.
    pub fn highlights_for_entry(&self, book_idx: usize) -> usize {
        let Some(book) = self.books.get(book_idx) else {
            return 0;
        };
        let Some(work) = Self::nonempty_work_id(book) else {
            return self.highlights_for_book(&book.id);
        };
        // Most works have one visible edition; never scan every highlight
        // against every book for the common case.
        let mut editions = self
            .books
            .iter()
            .filter(|b| Self::nonempty_work_id(b) == Some(work));
        let first = editions.next();
        let second = editions.next();
        if let (Some(first), None) = (first, second) {
            return self.highlights_for_book(&first.id);
        }
        let ids: std::collections::HashSet<&str> = self
            .books
            .iter()
            .filter(|b| Self::nonempty_work_id(b) == Some(work))
            .map(|b| b.id.as_str())
            .collect();
        self.highlights
            .iter()
            .filter(|h| ids.contains(h.book_id.as_str()))
            .count()
    }

    /// The library entry shown in "Continue reading" (one per work).
    pub fn continue_reading_book(&self) -> Option<usize> {
        if self.active_book_index < self.books.len() {
            let active_work = self.work_group_for_index(self.active_book_index);
            if let Some(idx) = self.preferred_edition_index(&active_work) {
                let book = &self.books[idx];
                if book.percent > 0 && book.percent < 100 {
                    return Some(idx);
                }
            }
        }
        self.library_entries()
            .into_iter()
            .find(|(_, book)| book.percent > 0 && book.percent < 100)
            .map(|(idx, _)| idx)
    }

    pub fn filtered_books(&self) -> Vec<(usize, &Book)> {
        let needle = reader::fold_for_search(self.library_search_query.trim());
        let highlight_counts: Option<(Vec<usize>, Vec<usize>)> =
            (self.library_filter == LibraryFilter::Highlights).then(|| {
                // Key each book by the representative index of its work, so
                // counting highlights never allocates a key per highlight.
                let mut work_rep: HashMap<&str, usize> = HashMap::new();
                let mut book_key: Vec<usize> = Vec::with_capacity(self.books.len());
                let mut key_by_id: HashMap<&str, usize> = HashMap::with_capacity(self.books.len());
                for (i, b) in self.books.iter().enumerate() {
                    let key = match Self::nonempty_work_id(b) {
                        Some(work) => *work_rep.entry(work).or_insert(i),
                        None => i,
                    };
                    book_key.push(key);
                    key_by_id.insert(b.id.as_str(), key);
                }
                let mut counts = vec![0usize; self.books.len()];
                for h in &self.highlights {
                    if let Some(&key) = key_by_id.get(h.book_id.as_str()) {
                        counts[key] += 1;
                    }
                }
                (book_key, counts)
            });
        let mut list: Vec<(usize, &Book)> = self
            .library_entries()
            .into_iter()
            .filter(|(idx, b)| match self.library_filter {
                LibraryFilter::All => true,
                LibraryFilter::Reading => b.percent > 0 && b.percent < 100,
                LibraryFilter::Unread => b.percent == 0,
                LibraryFilter::Highlights => {
                    highlight_counts.as_ref().is_some_and(|(keys, counts)| {
                        keys.get(*idx)
                            .and_then(|&key| counts.get(key))
                            .is_some_and(|&count| count > 0)
                    })
                }
            })
            .collect();

        match self.library_sort {
            LibrarySort::Recent => {
                if !needle.is_empty() {
                    list.retain(|(_, b)| {
                        reader::fold_for_search(&b.title).contains(&needle)
                            || reader::fold_for_search(&b.author).contains(&needle)
                    });
                }
                list.sort_by(|(ia, a), (ib, b)| {
                    b.last_opened_at
                        .cmp(&a.last_opened_at)
                        .then_with(|| ia.cmp(ib))
                });
                list
            }
            LibrarySort::Title => {
                let mut keyed: Vec<(usize, &Book, String, String)> = list
                    .into_iter()
                    .map(|(i, b)| {
                        (
                            i,
                            b,
                            reader::fold_for_search(&b.title),
                            reader::fold_for_search(&b.author),
                        )
                    })
                    .collect();
                if !needle.is_empty() {
                    keyed.retain(|(_, _, title, author)| {
                        title.contains(&needle) || author.contains(&needle)
                    });
                }
                keyed.sort_by(|(ia, _, ta, aa), (ib, _, tb, ab)| {
                    ta.cmp(tb).then_with(|| aa.cmp(ab)).then_with(|| ia.cmp(ib))
                });
                keyed.into_iter().map(|(i, b, _, _)| (i, b)).collect()
            }
            LibrarySort::Author => {
                let mut keyed: Vec<(usize, &Book, String, String)> = list
                    .into_iter()
                    .map(|(i, b)| {
                        (
                            i,
                            b,
                            reader::fold_for_search(&b.author),
                            reader::fold_for_search(&b.title),
                        )
                    })
                    .collect();
                if !needle.is_empty() {
                    keyed.retain(|(_, _, author, title)| {
                        author.contains(&needle) || title.contains(&needle)
                    });
                }
                keyed.sort_by(|(ia, _, aa, ta), (ib, _, ab, tb)| {
                    aa.cmp(ab).then_with(|| ta.cmp(tb)).then_with(|| ia.cmp(ib))
                });
                keyed.into_iter().map(|(i, b, _, _)| (i, b)).collect()
            }
        }
    }

    /// Highlight indices for the Notes view, newest first, matching the
    /// active `NotesFilter`.
    pub fn filtered_notes(&self) -> Vec<usize> {
        self.highlights
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, h)| match self.notes_filter {
                NotesFilter::All => true,
                NotesFilter::WithNotes => !h.note.trim().is_empty(),
                NotesFilter::Unsynced => !h.synced,
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Search topics via SQLite FTS5 prefix search (falling back cleanly to
    /// in-memory normalized substring matching for non-FTS queries).
    pub fn filtered_topics(&self, query: &str) -> Vec<&Topic> {
        let kind = self.active_kind_filter.as_deref();
        if query.trim().is_empty() {
            let mut out: Vec<&Topic> = self
                .topics
                .iter()
                .filter(|t| kind.is_none_or(|k| t.kind_id.as_deref() == Some(k)))
                .collect();
            out.sort_by(|a, b| a.normalized_name.cmp(&b.normalized_name));
            return out;
        }
        if let Ok(rows) = self.store.search_topics_fts(query, kind) {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let found = self
                    .topic_index
                    .get(&row.topic_id)
                    .and_then(|&idx| self.topics.get(idx))
                    .filter(|t| t.id == row.topic_id)
                    .or_else(|| self.topics.iter().find(|t| t.id == row.topic_id));
                if let Some(t) = found {
                    out.push(t);
                }
            }
            if !out.is_empty() || query.trim().is_empty() {
                return out;
            }
        }
        let norm_query = normalize_topic_name(query);
        self.topics
            .iter()
            .filter(|t| {
                if let Some(k) = kind {
                    if t.kind_id.as_deref() != Some(k) {
                        return false;
                    }
                }
                norm_query.is_empty() || t.normalized_name.contains(&norm_query)
            })
            .collect()
    }

    /// Returns inline `[[Topic]]` autocomplete suggestions if the caret in the
    /// note draft follows an unclosed `[[prefix`.
    pub fn wikilink_autocomplete(&self) -> Option<(String, Vec<&Topic>)> {
        let before = &self.note_draft[..self.note_caret()];
        let open = before.rfind("[[")?;
        let tail = &before[open + 2..];
        if tail.contains("]]") || tail.contains('\n') {
            return None;
        }
        let matches: Vec<&Topic> = self.filtered_topics(tail).into_iter().take(5).collect();
        Some((tail.to_string(), matches))
    }

    /// Replace the `[[...` token at the caret with `[[topic_name]]` and put
    /// the caret after it.
    pub fn insert_wikilink_completion(&mut self, topic_name: &str) {
        let caret = self.note_caret();
        let Some(open) = self.note_draft[..caret].rfind("[[") else {
            return;
        };
        // When the caret is inside a finished link, replace all of the link.
        let rest = &self.note_draft[caret..];
        let end = match rest.find("]]") {
            Some(i) if !rest[..i].contains("[[") && !rest[..i].contains('\n') => caret + i + 2,
            _ => caret,
        };
        let mut link = format!("[[{topic_name}]]");
        let spaced = self.note_draft[end..].starts_with(' ');
        if !spaced {
            link.push(' ');
        }
        self.note_draft.replace_range(open..end, &link);
        self.move_caret(text_edit::CaretMove::To(
            open + link.len() + usize::from(spaced),
        ));
    }

    /// Ensure a topic exists by Nostos's normalized identity in both SQLite and
    /// memory; returns its ID.
    pub fn ensure_topic(&mut self, name: &str, kind_id: Option<String>) -> String {
        let norm = normalize_topic_name(name);
        if let Some(existing) = self.topics.iter().find(|t| t.normalized_name == norm) {
            return existing.id.clone();
        }
        match self.store.ensure_topic(name, kind_id.as_deref(), None) {
            Ok(stored) => {
                let id = stored.topic_id.clone();
                self.topic_index.insert(id.clone(), self.topics.len());
                self.topics.push(Topic {
                    id: stored.topic_id,
                    name: stored.name,
                    normalized_name: stored.normalized_name,
                    kind_id: stored.kind_id,
                    description: stored.description,
                });
                id
            }
            Err(e) => {
                self.status_banner = Some(format!("Topic not saved: {e}"));
                // The store could not be written (locked, read-only or full).
                // Keep the reader usable with an in-memory topic.
                let id = Uuid::now_v7().to_string();
                self.topic_index.insert(id.clone(), self.topics.len());
                self.topics.push(Topic {
                    id: id.clone(),
                    name: name.trim().to_string(),
                    normalized_name: norm,
                    kind_id,
                    description: None,
                });
                id
            }
        }
    }

    /// Add a highlight with optional margin note; durably persists to SQLite WAL
    /// and automatically parses `[[Topic]]` wikilinks.
    pub fn add_highlight(
        &mut self,
        book_id: String,
        (chapter_index, paragraph_index): (usize, usize),
        selected_text: String,
        note: String,
        colour: HighlightColour,
        topic_ids: Vec<String>,
    ) -> usize {
        self.add_highlight_span(
            book_id,
            (chapter_index, paragraph_index),
            None,
            selected_text,
            note,
            colour,
            topic_ids,
        )
    }

    /// Add a highlight covering either a sub-paragraph character span (`Some((start, end))`)
    /// or the whole paragraph (`None`), generating an exact EPUB CFI anchor (#76).
    #[allow(clippy::too_many_arguments)]
    pub fn add_highlight_span(
        &mut self,
        book_id: String,
        (chapter_index, paragraph_index): (usize, usize),
        span: Option<(usize, usize)>,
        selected_text: String,
        note: String,
        colour: HighlightColour,
        mut topic_ids: Vec<String>,
    ) -> usize {
        for linked_name in extract_wikilink_topics(&note) {
            let tid = self.ensure_topic(&linked_name, None);
            if !topic_ids.contains(&tid) {
                topic_ids.push(tid);
            }
        }

        let (start_char, end_char, anchor, place_start, place_end) = match span {
            Some((s, e)) => {
                let (s, e) = if s <= e { (s, e) } else { (e, s) };
                let anchor = self.books.iter().find(|b| b.id == book_id).map(|b| {
                    b.document
                        .build_anchor(chapter_index, paragraph_index, s, e)
                });
                (Some(s), Some(e), anchor, s, e)
            }
            None => {
                let para_text = self
                    .books
                    .iter()
                    .find(|b| b.id == book_id)
                    .and_then(|b| {
                        b.document
                            .chapters
                            .get(chapter_index)
                            .and_then(|c| c.paragraphs.get(paragraph_index))
                    })
                    .filter(|text| !text.is_empty())
                    .cloned()
                    .unwrap_or_else(|| selected_text.clone());
                let len = para_text.chars().count();
                let anchor = self.books.iter().find(|b| b.id == book_id).map(|b| {
                    b.document
                        .build_anchor(chapter_index, paragraph_index, 0, len)
                });
                (None, None, anchor, 0, len)
            }
        };

        let final_selected = anchor
            .as_ref()
            .map(|a| a.selected_text.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or(selected_text);

        let stored = self.store.create_annotation(NewAnnotation {
            book_id: book_id.clone(),
            kind: NoteKind::Note,
            selected_text: Some(final_selected.clone()),
            content: note.clone(),
            highlight_colour: colour,
            cfi_range: anchor.as_ref().and_then(|a| a.cfi_range.clone()),
            source_anchor_kind: anchor
                .as_ref()
                .map(|a| a.source_anchor_kind)
                .unwrap_or(SourceAnchorKind::EpubCfi),
            source_anchor_value: anchor.as_ref().and_then(|a| a.source_anchor_value.clone()),
            context_before: anchor.as_ref().and_then(|a| a.context_before.clone()),
            context_after: anchor.as_ref().and_then(|a| a.context_after.clone()),
            passage_title: None,
            passage_end: None,
            topic_ids: topic_ids.clone(),
        });
        let (id, cfi_range, stored_topic_ids) = match stored {
            Ok(stored) => (stored.note_id, stored.cfi_range, stored.topic_ids),
            Err(e) => {
                self.status_banner = Some(format!("Highlight not saved: {e}"));
                (
                    Uuid::now_v7().to_string(),
                    anchor.as_ref().and_then(|a| a.cfi_range.clone()),
                    topic_ids,
                )
            }
        };

        *self
            .book_highlight_counts
            .entry(book_id.clone())
            .or_insert(0) += 1;
        for tid in &stored_topic_ids {
            *self.topic_highlight_counts.entry(tid.clone()).or_insert(0) += 1;
        }
        let source_anchor_kind = anchor
            .as_ref()
            .map(|a| a.source_anchor_kind)
            .unwrap_or(SourceAnchorKind::Unknown);
        let source_anchor_value = anchor.as_ref().and_then(|a| a.source_anchor_value.clone());
        let context_before = anchor.as_ref().and_then(|a| a.context_before.clone());
        let context_after = anchor.as_ref().and_then(|a| a.context_after.clone());
        self.highlights.push(Highlight {
            id,
            book_id,
            chapter_index,
            paragraph_index,
            end_paragraph_index: paragraph_index,
            start_char,
            end_char,
            place: HighlightPlace::Text {
                chapter_index,
                start_paragraph: paragraph_index,
                start_char: place_start,
                end_paragraph: paragraph_index,
                end_char: place_end,
            },
            selected_text: final_selected,
            note,
            colour,
            cfi_range,
            source_anchor_kind,
            source_anchor_value,
            context_before,
            context_after,
            topic_ids: stored_topic_ids,
            synced: false,
        });
        let idx = self.highlights.len() - 1;
        self.active_highlight_index = Some(idx);
        self.annotation_sheet_open = true;
        idx
    }

    /// Update the active highlight to a refined sub-paragraph character span (#76).
    pub fn update_active_highlight_span(
        &mut self,
        (chapter_index, paragraph_index): (usize, usize),
        span: Option<(usize, usize)>,
    ) -> bool {
        let Some(idx) = self.active_highlight_index else {
            return false;
        };
        let Some(book_id) = self.highlights.get(idx).map(|h| h.book_id.clone()) else {
            return false;
        };
        let Some(book) = self.books.iter().find(|b| b.id == book_id) else {
            return false;
        };
        let para_len = book
            .document
            .chapters
            .get(chapter_index)
            .and_then(|c| c.paragraphs.get(paragraph_index))
            .map(|p| p.chars().count())
            .unwrap_or(0);
        let (s, e, stored_span) = match span {
            Some((a, b)) => {
                let lo = a.min(b).min(para_len);
                let hi = a.max(b).min(para_len);
                if lo >= hi {
                    return false;
                }
                let whole = lo == 0 && hi == para_len;
                (lo, hi, if whole { None } else { Some((lo, hi)) })
            }
            None => (0, para_len, None),
        };
        let anchor = book
            .document
            .build_anchor(chapter_index, paragraph_index, s, e);
        if let Some(hl) = self.highlights.get_mut(idx) {
            hl.chapter_index = chapter_index;
            hl.paragraph_index = paragraph_index;
            hl.end_paragraph_index = paragraph_index;
            hl.start_char = stored_span.map(|(x, _)| x);
            hl.end_char = stored_span.map(|(_, y)| y);
            hl.place = HighlightPlace::Text {
                chapter_index,
                start_paragraph: paragraph_index,
                start_char: s,
                end_paragraph: paragraph_index,
                end_char: e,
            };
            hl.selected_text = anchor.selected_text.clone();
            hl.cfi_range = anchor.cfi_range.clone();
            hl.source_anchor_kind = anchor.source_anchor_kind;
            hl.source_anchor_value = anchor.source_anchor_value.clone();
            hl.context_before = anchor.context_before.clone();
            hl.context_after = anchor.context_after.clone();
            hl.synced = false;
            if let Err(e) = self.store.update_annotation_anchor(
                &hl.id,
                &anchor.selected_text,
                anchor.cfi_range.as_deref(),
                anchor.source_anchor_kind,
                anchor.source_anchor_value.as_deref(),
                anchor.context_before.as_deref(),
                anchor.context_after.as_deref(),
            ) {
                self.status_banner = Some(format!("Highlight not saved: {e}"));
            }
            return true;
        }
        false
    }

    pub fn set_active_highlight_colour(&mut self, colour: HighlightColour) {
        self.active_pen = colour;
        let _ = self.store.set_kv("default_pen", colour.as_str());
        if let Some(idx) = self.active_highlight_index {
            let mut failure = None;
            if let Some(h) = self.highlights.get_mut(idx) {
                h.colour = colour;
                h.synced = false;
                if let Err(e) = self.store.update_annotation_colour(&h.id, colour) {
                    failure = Some(format!("Highlight not saved: {e}"));
                }
            }
            if let Some(message) = failure {
                self.status_banner = Some(message);
            }
        }
    }

    pub fn toggle_topic_on_active_highlight(&mut self, topic_id: &str) {
        let Some(idx) = self.active_highlight_index else {
            return;
        };
        let Some(h) = self.highlights.get_mut(idx) else {
            return;
        };
        if let Some(pos) = h.topic_ids.iter().position(|id| id == topic_id) {
            h.topic_ids.remove(pos);
            if let Some(count) = self.topic_highlight_counts.get_mut(topic_id) {
                *count = count.saturating_sub(1);
            }
            if let Err(e) = self.store.detach_topic(&h.id, topic_id) {
                self.status_banner = Some(format!("Topic not saved: {e}"));
            }
        } else {
            h.topic_ids.push(topic_id.to_string());
            *self
                .topic_highlight_counts
                .entry(topic_id.to_string())
                .or_insert(0) += 1;
            if let Err(e) = self.store.attach_topic(&h.id, topic_id) {
                self.status_banner = Some(format!("Topic not saved: {e}"));
            }
        }
        h.synced = false;
    }

    pub fn commit_note_draft(&mut self) {
        let draft = self.note_draft.trim().to_string();
        let linked = extract_wikilink_topics(&draft);
        let mut new_tids = Vec::new();
        for name in linked {
            new_tids.push(self.ensure_topic(&name, None));
        }
        let mut added_topics = Vec::new();
        let mut failure = None;
        if let Some(idx) = self.active_highlight_index {
            if let Some(h) = self.highlights.get_mut(idx) {
                h.note = draft.clone();
                for tid in new_tids {
                    if !h.topic_ids.contains(&tid) {
                        h.topic_ids.push(tid.clone());
                        added_topics.push(tid);
                    }
                }
                h.synced = false;
                if let Err(e) = self.store.update_annotation_note(&h.id, &draft) {
                    failure = Some(format!("Highlight not saved: {e}"));
                }
            } else {
                failure = Some("Highlight not saved: no longer exists".to_string());
            }
        } else {
            failure = Some("Highlight not saved: no longer exists".to_string());
        }
        if let Some(message) = failure {
            self.status_banner = Some(message);
        }
        for tid in added_topics {
            *self.topic_highlight_counts.entry(tid).or_insert(0) += 1;
        }
        self.screen = Screen::Reader;
        self.annotation_sheet_open = true;
    }

    pub fn delete_active_highlight(&mut self) {
        let Some(idx) = self.active_highlight_index else {
            self.annotation_sheet_open = false;
            return;
        };
        let Some(removed) = self.highlights.get(idx).cloned() else {
            self.active_highlight_index = None;
            self.annotation_sheet_open = false;
            return;
        };
        match self.store.soft_delete_annotation(&removed.id) {
            // Sync may have removed it already: that is what the reader wants.
            Ok(()) | Err(store::StoreError::NotFound) => {
                self.active_highlight_index = None;
                self.highlights.remove(idx);
                if let Some(count) = self.book_highlight_counts.get_mut(&removed.book_id) {
                    *count = count.saturating_sub(1);
                }
                for tid in &removed.topic_ids {
                    if let Some(count) = self.topic_highlight_counts.get_mut(tid) {
                        *count = count.saturating_sub(1);
                    }
                }
                self.annotation_sheet_open = false;
            }
            Err(e) => {
                self.status_banner = Some(format!("Highlight not saved: {e}"));
            }
        }
    }

    fn persist_typography(&self) {
        if let Ok(json) = serde_json::to_string(&self.typography) {
            let _ = self.store.set_kv("typography", &json);
        }
    }

    pub fn adjust_typography(&mut self, f: impl FnOnce(&mut TypographySettings)) {
        f(&mut self.typography);
        self.persist_typography();
        self.repaginate_all();
        self.persist_open_book();
    }

    /// Typography change that also changes the renderer's page frame (font
    /// size): store the new frame before the single repagination instead of
    /// repaginating once here and again in the next frame.
    pub fn adjust_typography_with_page_frame(
        &mut self,
        f: impl FnOnce(&mut TypographySettings),
        frame: impl FnOnce(&TypographySettings) -> PageFrame,
    ) {
        f(&mut self.typography);
        self.page_frame = Some(frame(&self.typography));
        self.persist_typography();
        self.repaginate_all();
        self.persist_open_book();
    }

    /// Light or dark page palette for the whole interface. Saved in the same
    /// settings record as typography.
    pub fn set_night_mode(&mut self, dark: bool) {
        if self.typography.night_mode != dark {
            self.typography.night_mode = dark;
            self.persist_typography();
        }
    }

    pub fn set_display_tab(&mut self, tab: DisplayTab) {
        if self.display_tab != tab {
            self.display_tab = tab;
            let _ = self.store.set_kv("display_tab", tab.as_str());
        }
    }

    pub fn set_settings_tab(&mut self, tab: SettingsTab) {
        if self.settings_tab != tab {
            self.settings_tab = tab;
            let _ = self.store.set_kv("settings_tab", tab.as_str());
        }
    }

    pub fn set_frontlight_percent(&mut self, percent: u8) {
        let percent = percent.min(100);
        if self.frontlight_percent != percent {
            self.frontlight_percent = percent;
            let _ = self
                .store
                .set_kv("frontlight_percent", &percent.to_string());
        }
    }

    pub fn set_warmth_percent(&mut self, percent: u8) {
        let percent = percent.min(100);
        if self.warmth_percent != percent {
            self.warmth_percent = percent;
            let _ = self.store.set_kv("warmth_percent", &percent.to_string());
        }
    }

    /// Persist the current light values after a slider drag ends.
    pub fn save_light(&self) {
        let _ = self
            .store
            .set_kv("frontlight_percent", &self.frontlight_percent.to_string());
        let _ = self
            .store
            .set_kv("warmth_percent", &self.warmth_percent.to_string());
    }

    /// Marks a book "unread" (Not started), "reading" or "finished" by hand.
    /// The change goes to Nostos with the next sync. "unread" also moves the
    /// place back to the first page.
    pub fn set_book_reading_status(&mut self, idx: usize, status: &str) {
        if !matches!(status, "unread" | "reading" | "finished") {
            return;
        }
        if self.lookup.active && self.active_book_index == idx {
            self.lookup = LookupState::default();
        }
        let Some(book) = self.books.get_mut(idx) else {
            return;
        };
        let now = Utc::now().to_rfc3339();
        if self
            .store
            .set_reading_status(&book.id, status, &now)
            .is_err()
        {
            return;
        }
        book.reading_status = status.to_string();
        if status == "unread" {
            book.percent = 0;
            book.current_page = 0;
            book.remote_percent = None;
            book.remote_locator = None;
            book.reflow_anchor = None;
            book.jump_back_page = None;
            self.jump_back_turns = 0;
            if let Some(p) = book.pages.first() {
                book.chapter_title = p.chapter_title.clone();
            }
        }
        book.saved_progress = self.store.get_progress(&book.id).ok().flatten();
    }

    // ---- Lookup mode -------------------------------------------------------

    pub fn lookup_state(&self) -> &LookupState {
        &self.lookup
    }

    fn saved_progress_snapshot(&self, idx: usize) -> Option<StoredProgress> {
        let book = self.books.get(idx)?;
        if let Some(progress) = &book.saved_progress {
            return Some(progress.clone());
        }
        self.store.get_progress(&book.id).ok().flatten()
    }

    fn synth_saved_place(&self, idx: usize) -> Option<StoredProgress> {
        let book = self.books.get(idx)?;
        let page = book.pages.get(book.current_page);
        let locator = if book.is_pdf_page_view() {
            format!("pdf:page:{}", book.current_page + 1)
        } else {
            page.map(|p| p.locator.clone()).unwrap_or_default()
        };
        Some(StoredProgress {
            book_id: book.id.clone(),
            locator,
            chapter_index: page.map(|p| p.chapter_index).unwrap_or(0),
            page_index: book.current_page,
            total_pages: book.total_pages.max(1),
            percent: book.percent,
            updated_at: book.last_opened_at.clone(),
            remote_locator: book.remote_locator.clone(),
            remote_percent: book.remote_percent,
            remote_updated_at: None,
            dirty: false,
            reopen_pending: false,
        })
    }

    fn progress_for_current_page(&self, idx: usize) -> Option<StoredProgress> {
        let book = self.books.get(idx)?;
        if !book.loaded || book.open_failed || book.needs_download {
            return None;
        }
        let now = Utc::now().to_rfc3339();
        if book.is_pdf_page_view() {
            let total = book.pdf_page_count().max(1);
            let page = book.current_page.min(total.saturating_sub(1));
            let denom = total.saturating_sub(1).max(1);
            let percent = ((page * 100) / denom).min(100) as u8;
            let chapter_index = book
                .document
                .chapters
                .iter()
                .rposition(|c| c.spine_index <= page)
                .unwrap_or(0);
            return Some(StoredProgress {
                book_id: book.id.clone(),
                locator: format!("pdf:page:{}", page + 1),
                chapter_index,
                page_index: page,
                total_pages: total,
                percent,
                updated_at: now,
                remote_locator: book.remote_locator.clone(),
                remote_percent: book.remote_percent,
                remote_updated_at: None,
                dirty: true,
                reopen_pending: false,
            });
        }
        let page = book.pages.get(book.current_page);
        let mut locator = page
            .map(|p| p.locator.clone())
            .unwrap_or_else(|| "epubcfi(/6/2!/4/2)".into());
        if book.is_pdf() {
            if let Some((tp, pdf_page)) = book.pdf_anchor {
                if tp == book.current_page {
                    locator = format!("pdf:page:{}", pdf_page + 1);
                }
            }
        }
        let chapter_index = page.map(|p| p.chapter_index).unwrap_or(0);
        let total = book.total_pages.max(1);
        let denom = total.saturating_sub(1).max(1);
        let percent = ((book.current_page * 100) / denom).min(100) as u8;
        Some(StoredProgress {
            book_id: book.id.clone(),
            locator,
            chapter_index,
            page_index: book.current_page,
            total_pages: total,
            percent,
            updated_at: now,
            remote_locator: book.remote_locator.clone(),
            remote_percent: book.remote_percent,
            remote_updated_at: None,
            dirty: true,
            reopen_pending: false,
        })
    }

    fn restore_to_saved_place(
        &mut self,
        idx: usize,
        saved: Option<&StoredProgress>,
        page_hint: Option<usize>,
    ) {
        let Some(book) = self.books.get_mut(idx) else {
            return;
        };
        if let Some(p) = saved {
            let target = if book.total_pages == p.total_pages
                && book
                    .pages
                    .get(p.page_index)
                    .is_some_and(|pg| pg.locator == p.locator)
            {
                Some(p.page_index)
            } else if let Some(i) = book.pages.iter().position(|pg| pg.locator == p.locator) {
                Some(i)
            } else if let Some(i) = page_hint {
                Some(i)
            } else {
                let mut probe = book.clone();
                probe.place_at_saved_progress(Some(p));
                Some(probe.current_page)
            };
            if let Some(target) = target {
                let last = if book.is_pdf_page_view() {
                    book.pdf_page_count().saturating_sub(1)
                } else {
                    book.total_pages.saturating_sub(1)
                };
                book.current_page = target.min(last);
            }
            book.percent = p.percent;
            book.saved_progress = Some(p.clone());
        } else {
            let last = book.total_pages.saturating_sub(1);
            book.current_page = page_hint.unwrap_or(0).min(last);
            book.percent = 0;
            book.saved_progress = None;
        }
        if book.is_pdf_page_view() {
            book.chapter_title = format!("Page {}", book.current_page + 1);
        } else if let Some(pg) = book.pages.get(book.current_page) {
            book.chapter_title = pg.chapter_title.clone();
        } else if book.is_pdf() {
            book.chapter_title = book.page_title_at(book.current_page);
        }
        book.reflow_anchor = None;
    }

    fn flush_current_progress_if_needed(&mut self, idx: usize) {
        if self.lookup.active || self.active_book_index != idx {
            return;
        }
        let needs = {
            let Some(book) = self.books.get(idx) else {
                return;
            };
            if !book.loaded || book.open_failed || book.needs_download {
                return;
            }
            let Some(saved) = &book.saved_progress else {
                return;
            };
            match self.progress_for_current_page(idx) {
                Some(current) => {
                    saved.page_index != current.page_index
                        || saved.total_pages != current.total_pages
                        || saved.locator != current.locator
                }
                None => false,
            }
        };
        if needs {
            self.persist_active_progress();
        }
    }

    fn lookup_strip_state(&self, idx: usize) -> (bool, bool) {
        let finished = self
            .books
            .get(idx)
            .is_some_and(|b| b.reading_status.eq_ignore_ascii_case("finished"));
        let snapshot = self.saved_progress_snapshot(idx);
        let started = finished
            || snapshot.is_some()
            || self
                .books
                .get(idx)
                .is_some_and(|b| b.percent > 0 || b.current_page > 0);
        (finished, started)
    }

    fn enter_lookup_for_reference(&mut self, idx: usize, came_from_reader_same: bool) {
        if idx >= self.books.len() {
            return;
        }
        if self.lookup.active && self.active_book_index == idx {
            return;
        }
        if self.lookup.active {
            self.leave_lookup_restore(true);
        }
        self.ensure_book_loaded_inner(idx, false);
        if came_from_reader_same && !self.lookup.active {
            self.flush_current_progress_if_needed(idx);
        }
        let (finished, started) = self.lookup_strip_state(idx);
        let snapshot = self.saved_progress_snapshot(idx);
        let saved_page = if started {
            if came_from_reader_same {
                Some(self.books[idx].current_page)
            } else if let Some(p) = &snapshot {
                let mut probe = self.books[idx].clone();
                probe.place_at_saved_progress(Some(p));
                Some(probe.current_page)
            } else {
                Some(self.books[idx].current_page)
            }
        } else {
            None
        };
        let saved_place = if started {
            snapshot.or_else(|| self.synth_saved_place(idx))
        } else {
            None
        };
        let saved_chapter_title = saved_page
            .and_then(|p| self.books[idx].pages.get(p))
            .map(|p| p.chapter_title.clone())
            .or_else(|| Some(self.books[idx].chapter_title.clone()));
        self.active_book_index = idx;
        self.lookup = LookupState {
            active: true,
            finished,
            saved_place,
            saved_page,
            saved_chapter_title,
            ..Default::default()
        };
    }

    fn enter_lookup_for_jump(&mut self) {
        if self.lookup.active {
            return;
        }
        let idx = self.active_book_index;
        if idx >= self.books.len() {
            return;
        }
        let (finished, has_place) = {
            let book = &self.books[idx];
            let finished = book.reading_status.eq_ignore_ascii_case("finished");
            let has_place = self.saved_progress_snapshot(idx).is_some()
                || book.percent > 0
                || book.current_page > 0
                || finished;
            (finished, has_place)
        };
        if !has_place {
            return;
        }
        if !finished {
            self.flush_current_progress_if_needed(idx);
        }
        let snapshot = self.saved_progress_snapshot(idx);
        let saved_place = if finished || has_place {
            snapshot.or_else(|| self.synth_saved_place(idx))
        } else {
            None
        };
        let saved_page = saved_place.as_ref().map(|_| self.books[idx].current_page);
        let saved_chapter_title = saved_page
            .and_then(|p| self.books[idx].pages.get(p))
            .map(|p| p.chapter_title.clone());
        self.lookup = LookupState {
            active: true,
            finished,
            saved_place,
            saved_page,
            saved_chapter_title,
            ..Default::default()
        };
    }

    fn enter_finished_lookup_on_open(&mut self, idx: usize) {
        if idx >= self.books.len() {
            return;
        }
        let snapshot = self.saved_progress_snapshot(idx);
        let saved_place = snapshot.or_else(|| self.synth_saved_place(idx));
        let saved_page = Some(self.books[idx].current_page);
        let saved_chapter_title = saved_page
            .and_then(|p| self.books[idx].pages.get(p))
            .map(|p| p.chapter_title.clone())
            .or_else(|| Some(self.books[idx].chapter_title.clone()));
        self.lookup = LookupState {
            active: true,
            finished: true,
            saved_place,
            saved_page,
            saved_chapter_title,
            ..Default::default()
        };
    }

    fn enter_lookup_for_resume(&mut self, idx: usize) {
        self.ensure_book_loaded_inner(idx, false);
        self.active_book_index = idx;
        let (finished, started) = self.lookup_strip_state(idx);
        let snapshot = self.saved_progress_snapshot(idx);
        let saved_place = if started {
            snapshot.or_else(|| self.synth_saved_place(idx))
        } else {
            None
        };
        let saved_page = if started {
            Some(self.books[idx].current_page)
        } else {
            None
        };
        let saved_chapter_title = saved_page
            .and_then(|p| self.books[idx].pages.get(p))
            .map(|p| p.chapter_title.clone());
        self.lookup = LookupState {
            active: true,
            finished,
            saved_place,
            saved_page,
            saved_chapter_title,
            ..Default::default()
        };
    }

    fn leave_lookup_restore(&mut self, store_resume_offer: bool) {
        if !self.lookup.active {
            return;
        }
        let idx = self.active_book_index;
        if store_resume_offer && !self.lookup.finished && self.lookup.emphasize_read_from_here {
            if let Some(book) = self.books.get(idx) {
                let progress = self.progress_for_current_page(idx);
                let percent = progress.as_ref().map(|p| p.percent).unwrap_or_else(|| {
                    let total = book.total_pages.max(1);
                    let denom = total.saturating_sub(1).max(1);
                    ((book.current_page * 100) / denom).min(100) as u8
                });
                let offer = LookupResumeOffer {
                    book_id: book.id.clone(),
                    page_index: book.current_page,
                    percent,
                    locator: progress.map(|p| p.locator),
                };
                let _ = self.store.set_lookup_resume_offer(&offer);
            }
        }
        let saved = self.lookup.saved_place.clone();
        let page_hint = self.lookup.saved_page;
        self.restore_to_saved_place(idx, saved.as_ref(), page_hint);
        if let Some(book) = self.books.get_mut(idx) {
            book.jump_back_page = None;
        }
        self.jump_back_turns = 0;
        self.lookup = LookupState::default();
    }

    /// Finish any active lookup session when the book closes (restoring the
    /// saved place without writing progress and keeping a sustained-read
    /// resume offer when the reader turned five or more pages).
    pub fn close_active_book(&mut self) {
        if self.lookup.active {
            self.leave_lookup_restore(true);
        } else if self.lookup.place_moved_undo.is_some() || self.lookup.resume_offer.is_some() {
            self.lookup = LookupState::default();
        }
    }

    /// Restore the saved place before sleep: lookup never moves it.
    /// Finished books remain in finished lookup mode across sleep/wake so
    /// turning pages after waking still requires an explicit "Read again".
    pub fn leave_reader_for_sleep(&mut self) {
        if self.lookup.active {
            if self.lookup.finished {
                let idx = self.active_book_index;
                let saved = self.lookup.saved_place.clone();
                let page_hint = self.lookup.saved_page;
                self.restore_to_saved_place(idx, saved.as_ref(), page_hint);
                if let Some(book) = self.books.get_mut(idx) {
                    book.jump_back_page = None;
                }
                self.jump_back_turns = 0;
                self.lookup.confirm_read_again = false;
                self.lookup.consecutive_turns = 0;
                self.lookup.last_turn_direction = 0;
                self.lookup.emphasize_read_from_here = false;
            } else {
                self.leave_lookup_restore(true);
            }
        } else if self.lookup.place_moved_undo.is_some() {
            self.lookup.place_moved_undo = None;
        }
    }

    /// "Go back": return to the exact saved place with zero progress writes.
    pub fn lookup_go_back(&mut self) -> bool {
        if !self.lookup.active {
            return false;
        }
        let idx = self.active_book_index;
        let saved = self.lookup.saved_place.clone();
        let page_hint = self.lookup.saved_page;
        self.restore_to_saved_place(idx, saved.as_ref(), page_hint);
        if let Some(book) = self.books.get_mut(idx) {
            book.jump_back_page = None;
        }
        self.jump_back_turns = 0;
        self.lookup = LookupState::default();
        true
    }

    /// "Read from here": commit the current lookup page as the new saved
    /// place and offer a temporary Undo for the previous saved place.
    pub fn lookup_read_from_here(&mut self) -> bool {
        if !self.lookup.active || self.lookup.finished {
            return false;
        }
        let idx = self.active_book_index;
        let Some(mut next) = self.progress_for_current_page(idx) else {
            return false;
        };
        next.updated_at = Utc::now().to_rfc3339();
        next.dirty = true;
        next.reopen_pending = false;
        let previous = self.lookup.saved_place.clone();
        let previous_page = self.lookup.saved_page.unwrap_or(0);
        let previous_percent = previous.as_ref().map(|p| p.percent).unwrap_or(0);
        let previous_status = self.books[idx].reading_status.clone();
        let previous_chapter_title = self.lookup.saved_chapter_title.clone().unwrap_or_default();
        let previous_saved_progress = previous
            .clone()
            .or_else(|| self.books[idx].saved_progress.clone());
        if self.store.save_progress(&next).is_err() {
            return false;
        }
        if let Some(book) = self.books.get_mut(idx) {
            let page = book.pages.get(book.current_page);
            if let Some(p) = page {
                book.chapter_title = p.chapter_title.clone();
            } else if book.is_pdf_page_view() {
                book.chapter_title = format!("Page {}", book.current_page + 1);
            }
            book.percent = next.percent;
            book.last_opened_at = next.updated_at.clone();
            book.saved_progress = Some(next.clone());
            book.jump_back_page = None;
            sync_reading_status_from_progress(book);
        }
        self.jump_back_turns = 0;
        self.lookup = LookupState {
            place_moved_undo: Some(PlaceMovedUndo {
                book_id: next.book_id.clone(),
                previous,
                previous_page,
                previous_percent,
                previous_status,
                previous_chapter_title,
                previous_saved_progress,
            }),
            ..Default::default()
        };
        true
    }

    /// Undo a "Read from here" and write the previous saved place back.
    pub fn place_moved_undo(&mut self) -> bool {
        let Some(undo) = self.lookup.place_moved_undo.take() else {
            return false;
        };
        let idx = self
            .books
            .iter()
            .position(|b| b.id == undo.book_id)
            .unwrap_or(self.active_book_index);
        let Some(book) = self.books.get_mut(idx) else {
            return false;
        };
        let last = if book.is_pdf_page_view() {
            book.pdf_page_count().saturating_sub(1)
        } else {
            book.total_pages.saturating_sub(1)
        };
        book.current_page = undo.previous_page.min(last);
        book.percent = undo.previous_percent;
        book.reading_status = undo.previous_status.clone();
        book.saved_progress = undo.previous_saved_progress.clone();
        if !undo.previous_chapter_title.is_empty() {
            book.chapter_title = undo.previous_chapter_title.clone();
        } else if let Some(pg) = book.pages.get(book.current_page) {
            book.chapter_title = pg.chapter_title.clone();
        }
        book.jump_back_page = None;
        book.reflow_anchor = None;
        match &undo.previous {
            Some(prev) => {
                let mut restored = prev.clone();
                restored.updated_at = Utc::now().to_rfc3339();
                restored.dirty = true;
                restored.reopen_pending = false;
                if self.store.save_progress(&restored).is_ok() {
                    let _ = self
                        .store
                        .set_book_status_only(&undo.book_id, &undo.previous_status);
                    if let Some(book) = self.books.get_mut(idx) {
                        book.saved_progress = Some(restored);
                    }
                }
            }
            None => {
                let _ = self.store.delete_progress(&undo.book_id);
                let _ = self
                    .store
                    .set_book_status_only(&undo.book_id, &undo.previous_status);
            }
        }
        true
    }

    pub fn dismiss_place_moved_undo(&mut self) -> bool {
        self.lookup.place_moved_undo.take().is_some()
    }

    pub fn lookup_request_read_again(&mut self) -> bool {
        if self.lookup.active && self.lookup.finished {
            self.lookup.confirm_read_again = true;
            true
        } else {
            false
        }
    }

    pub fn lookup_cancel_read_again(&mut self) -> bool {
        let was = self.lookup.confirm_read_again;
        self.lookup.confirm_read_again = false;
        was
    }

    /// Confirm "Read again" on a finished book: clear finished atomically,
    /// set `reopen_pending`, keep the new place for sync, and leave lookup.
    pub fn lookup_confirm_read_again(&mut self) -> bool {
        if !self.lookup.active || !self.lookup.finished || !self.lookup.confirm_read_again {
            return false;
        }
        let idx = self.active_book_index;
        let Some(mut next) = self.progress_for_current_page(idx) else {
            return false;
        };
        next.updated_at = Utc::now().to_rfc3339();
        next.dirty = true;
        next.reopen_pending = true;
        if self.store.reopen_book_progress(&next).is_err() {
            return false;
        }
        if let Some(book) = self.books.get_mut(idx) {
            if let Some(pg) = book.pages.get(book.current_page) {
                book.chapter_title = pg.chapter_title.clone();
            } else if book.is_pdf_page_view() {
                book.chapter_title = format!("Page {}", book.current_page + 1);
            }
            book.percent = next.percent;
            book.reading_status = "reading".into();
            book.last_opened_at = next.updated_at.clone();
            book.saved_progress = Some(next);
            book.jump_back_page = None;
        }
        self.jump_back_turns = 0;
        self.lookup = LookupState::default();
        true
    }

    pub fn resume_offer_continue(&mut self) -> bool {
        let Some(offer) = self.lookup.resume_offer.take() else {
            return false;
        };
        let Some(idx) = self.books.iter().position(|b| b.id == offer.book_id) else {
            return false;
        };
        if idx != self.active_book_index && self.screen != Screen::Reader {
            return false;
        }
        self.enter_lookup_for_resume(idx);
        if let Some(book) = self.books.get_mut(idx) {
            let last = if book.is_pdf_page_view() {
                book.pdf_page_count().saturating_sub(1)
            } else {
                book.total_pages.saturating_sub(1)
            };
            book.current_page = offer.page_index.min(last);
            if book.is_pdf_page_view() {
                book.chapter_title = format!("Page {}", book.current_page + 1);
            } else if let Some(pg) = book.pages.get(book.current_page) {
                book.chapter_title = pg.chapter_title.clone();
            }
            book.jump_back_page = None;
        }
        true
    }

    pub fn resume_offer_dismiss(&mut self) -> bool {
        self.lookup.resume_offer.take().is_some()
    }

    fn after_lookup_page_turn(&mut self, direction: i8) {
        if !self.lookup.active {
            return;
        }
        let idx = self.active_book_index;
        if let Some(book) = self.books.get_mut(idx) {
            if book.is_pdf_page_view() {
                book.chapter_title = format!("Page {}", book.current_page + 1);
            } else if let Some(p) = book.pages.get(book.current_page) {
                book.chapter_title = p.chapter_title.clone();
            }
        }
        if self.lookup.last_turn_direction == direction {
            self.lookup.consecutive_turns = self.lookup.consecutive_turns.saturating_add(1);
        } else {
            self.lookup.last_turn_direction = direction;
            self.lookup.consecutive_turns = 1;
        }
        if self.lookup.consecutive_turns >= 5 {
            self.lookup.emphasize_read_from_here = true;
        }
        if !self.lookup.finished {
            if let Some(saved_page) = self.lookup.saved_page {
                let landed = self.books.get(idx).map(|b| b.current_page);
                if landed == Some(saved_page) && self.lookup.saved_place.is_some() {
                    let saved = self.lookup.saved_place.clone();
                    if let Some(book) = self.books.get_mut(idx) {
                        if let Some(p) = &saved {
                            book.percent = p.percent;
                            book.saved_progress = Some(p.clone());
                        }
                        if let Some(pg) = book.pages.get(book.current_page) {
                            book.chapter_title = pg.chapter_title.clone();
                        }
                    }
                    self.lookup = LookupState::default();
                }
            }
        }
    }

    pub fn set_full_refresh_interval(&mut self, pages: u32) {
        self.typography.set_full_refresh_interval(pages);
        self.persist_typography();
    }

    /// Persist the quiet footer preference without repaginating. `Book` and
    /// `Chapter` share one page frame; switching between `Off` and a visible
    /// footer changes the frame, so the shell calls `adjust_typography` for
    /// that transition to keep the first visible words on screen.
    pub fn set_footer_progress(&mut self, mode: FooterProgress) {
        if self.typography.footer_progress != mode {
            self.typography.footer_progress = mode;
            self.persist_typography();
        }
    }

    pub fn toggle_sleep_screen_mode(&mut self) {
        self.sleep_screen_mode = self.sleep_screen_mode.toggle();
        let _ = self
            .store
            .set_kv("sleep_screen_mode", self.sleep_screen_mode.as_str());
    }

    pub fn set_download_policy(&mut self, policy: DownloadPolicy) {
        self.download_policy = policy;
        let _ = self
            .store
            .set_kv("download_policy", self.download_policy.as_str());
    }

    pub fn toggle_download_policy(&mut self) {
        self.set_download_policy(self.download_policy.toggle());
    }

    /// Downloaded books sorted largest-first (with title tie-breaker) for the
    /// Storage manager (#82).
    pub fn downloaded_books(&self) -> Vec<(usize, &Book)> {
        let mut out: Vec<(usize, &Book)> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| b.is_downloaded())
            .collect();
        out.sort_by(|(_, a), (_, b)| {
            b.file_size
                .cmp(&a.file_size)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });
        out
    }

    pub fn downloaded_bytes(&self) -> u64 {
        self.books
            .iter()
            .filter(|b| b.is_downloaded())
            .fold(0u64, |total, b| total.saturating_add(b.file_size))
    }

    pub fn storage_probe_path(&self) -> std::path::PathBuf {
        for b in &self.books {
            if let Some(ref p) = b.file_path {
                if let Some(parent) = Path::new(p).parent() {
                    if parent.exists() {
                        return parent.to_path_buf();
                    }
                }
            }
        }
        let onboard = Path::new("/mnt/onboard");
        if onboard.exists() {
            onboard.to_path_buf()
        } else {
            std::path::PathBuf::from(".")
        }
    }

    pub fn toggle_storage_select(&mut self, book_id: &str) {
        if let Some(pos) = self
            .storage_selected_book_ids
            .iter()
            .position(|id| id == book_id)
        {
            self.storage_selected_book_ids.remove(pos);
        } else if self
            .books
            .iter()
            .any(|b| b.id == book_id && b.is_downloaded())
        {
            self.storage_selected_book_ids.push(book_id.to_string());
        }
    }

    /// Book IDs that can be removed now: downloaded and not currently open
    /// in the reader screen.
    pub fn removal_candidates(&self, ids: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for id in ids {
            let Some(idx) = self.books.iter().position(|b| &b.id == id) else {
                continue;
            };
            let book = &self.books[idx];
            if !book.is_downloaded() {
                continue;
            }
            if self.screen == Screen::Reader && idx == self.active_book_index {
                continue;
            }
            out.push(id.clone());
        }
        out
    }

    pub fn removal_bytes(&self, ids: &[String]) -> u64 {
        ids.iter()
            .filter_map(|id| self.books.iter().find(|b| &b.id == id))
            .fold(0u64, |total, b| total.saturating_add(b.file_size))
    }

    /// Ask to remove downloads: one book removes at once, several wait for
    /// the reader's confirmation.
    pub fn request_remove_downloads(&mut self, ids: &[String]) -> Option<usize> {
        let ids = self.removal_candidates(ids);
        if ids.len() > 1 {
            let bytes_freed = self.removal_bytes(&ids);
            self.pending_removal = Some(PendingRemoval {
                book_ids: ids,
                bytes_freed,
            });
            return None;
        }
        Some(self.remove_downloaded_books(&ids))
    }

    pub fn confirm_pending_removal(&mut self) -> usize {
        let Some(pending) = self.pending_removal.take() else {
            return 0;
        };
        self.remove_downloaded_books(&pending.book_ids)
    }

    pub fn cancel_pending_removal(&mut self) {
        self.pending_removal = None;
    }

    /// Remove local files for the given book IDs while keeping the book rows,
    /// reading progress, highlights, notes, and the removal mark in the store.
    /// An open book is never removed.
    pub fn remove_downloaded_books(&mut self, ids: &[String]) -> usize {
        let mut removed = 0usize;
        let scaled = self.scaled_typography();
        let (vw, vh) = (self.viewport_w, self.viewport_h);
        for id in ids {
            let Some(idx) = self.books.iter().position(|b| &b.id == id) else {
                continue;
            };
            if self.screen == Screen::Reader && idx == self.active_book_index {
                continue;
            }
            if !self.books[idx].is_downloaded() {
                continue;
            }
            let path = self.books[idx].file_path.take();
            if let Some(path) = path {
                let p = Path::new(&path);
                if p.exists() {
                    let _ = std::fs::remove_file(p);
                }
            }
            let _ = self.store.clear_book_file(&self.books[idx].id);
            let _ = self
                .store
                .set_book_removed_from_device(&self.books[idx].id, true);
            let book = &mut self.books[idx];
            book.needs_download = true;
            book.loaded = true;
            book.open_failed = false;
            book.pdf = None;
            book.pdf_text_loaded = false;
            book.document = Arc::new(placeholder_document(&book.title, &book.author, false));
            book.repaginate(vw, vh, &scaled);
            removed += 1;
        }
        self.storage_selected_book_ids
            .retain(|id| !ids.iter().any(|r| r == id));
        if removed > 0 {
            self.sync_low_space_message = None;
        }
        removed
    }

    /// Downloaded finished books eligible for "Remove finished books"
    /// (skipping books currently reading, tagged `"kobo"`, or open).
    pub fn finished_download_ids(&self) -> Vec<String> {
        self.books
            .iter()
            .enumerate()
            .filter(|(idx, b)| {
                b.is_downloaded()
                    && b.is_finished()
                    && !b.is_protected_from_auto_removal()
                    && !(self.screen == Screen::Reader && *idx == self.active_book_index)
            })
            .map(|(_, b)| b.id.clone())
            .collect()
    }

    /// Count finished downloaded books eligible for removal.
    pub fn removable_finished_count(&self) -> usize {
        self.finished_download_ids().len()
    }

    /// Remove finished books (the shell asks for confirmation when several
    /// qualify). Never removes books currently being read or tagged `"kobo"`.
    pub fn remove_finished_downloads(&mut self) -> usize {
        let ids = self.finished_download_ids();
        self.remove_downloaded_books(&ids)
    }

    /// Book to feature on the sleep screen (#78): always the same work and
    /// edition as "Continue reading" in the library.
    pub fn sleep_screen_book(&self) -> Option<&Book> {
        self.continue_reading_book()
            .and_then(|idx| self.books.get(idx))
    }
}

/// Human-readable byte count for the Storage manager (`"520 KB"`, `"1.4 MB"`, `"6.4 GB"`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        if b >= 100.0 * MB {
            format!("{:.0} MB", b / MB)
        } else {
            format!("{:.1} MB", b / MB)
        }
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Free and total bytes on the filesystem containing `path`, using `statvfs`.
/// Walks up to the first existing ancestor if `path` does not exist yet.
pub fn disk_space_bytes(path: &Path) -> Option<(u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let mut probe = path;
    while !probe.exists() {
        probe = probe.parent()?;
    }
    let c_path = CString::new(probe.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    let free = (stat.f_bavail as u64).saturating_mul(frsize);
    #[allow(clippy::unnecessary_cast)]
    let total = (stat.f_blocks as u64).saturating_mul(frsize);
    Some((free, total))
}

/// Chapter and paragraph of a stored highlight: by its text when the book
/// is loaded, otherwise from its CFI (spine step → chapter, `/4/N` → paragraph).
/// "just now", "12 min ago", "3 h ago", "yesterday", "9 Dec" or
/// "9 Dec 2025" for a stored RFC 3339 time; anything else is shown as is.
pub fn friendly_time(raw: &str, now: chrono::DateTime<Utc>) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(raw.trim()) else {
        return raw.to_string();
    };
    let t = t.with_timezone(&Utc);
    let secs = (now - t).num_seconds();
    if secs < 60 {
        return "just now".into();
    }
    if secs < 3600 {
        return format!("{} min ago", secs / 60);
    }
    if secs < 24 * 3600 {
        return format!("{} h ago", secs / 3600);
    }
    if secs < 48 * 3600 {
        return "yesterday".into();
    }
    if t.format("%Y").to_string() == now.format("%Y").to_string() {
        t.format("%-d %b").to_string()
    } else {
        t.format("%-d %b %Y").to_string()
    }
}

/// Page frame used by the release with the running head and progress footer.
/// Kept for migrating old reading positions to the full-screen layout.
fn legacy_chrome_page_frame(viewport_h: u32, dpi: u16, font_px: f32) -> PageFrame {
    let scale = dpi.clamp(160, 400) as f32 / 300.0;
    let px = |v: f32| (v * scale).round();
    PageFrame {
        first_baseline: px(150.0),
        last_baseline: viewport_h as f32 - (px(112.0) + px(8.0)),
        paragraph_gap: font_px * 0.52,
    }
}

/// (chapter, paragraph, words of that paragraph on earlier pages) for the
/// first text on each page: a position that survives repagination.
fn page_start_keys(pages: &[RenderedPage]) -> Vec<(usize, usize, usize)> {
    let mut keys = Vec::with_capacity(pages.len());
    // Paragraph that ended the previous page, and how many of its words had
    // been shown by then.
    let mut carry: Option<((usize, usize), usize)> = None;
    for p in pages {
        let Some(first) = p.paragraphs.first() else {
            keys.push((p.chapter_index, 0, 0));
            carry = None;
            continue;
        };
        let id = (p.chapter_index, first.paragraph_index);
        let before = match carry {
            Some((cid, n)) if cid == id => n,
            _ => 0,
        };
        keys.push((id.0, id.1, before));
        let last = p.paragraphs.last().unwrap_or(first);
        let last_id = (p.chapter_index, last.paragraph_index);
        let shown = last.text.split_whitespace().count();
        let last_before = if p.paragraphs.len() == 1 { before } else { 0 };
        carry = Some((last_id, last_before + shown));
    }
    keys
}

/// Minimum folded selection length for a book text search.
const MIN_MATCH_CHARS: usize = 4;

fn is_match_hyphen(ch: char) -> bool {
    matches!(ch, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{2043}')
}

fn is_tight_punct(ch: char) -> bool {
    matches!(ch, ',' | ';' | ':' | '.' | '!' | '?')
}

fn fold_match_into(input: &str, out: &mut String, mut map: Option<&mut Vec<u32>>) -> usize {
    out.clear();
    if let Some(m) = map.as_deref_mut() {
        m.clear();
    }
    let mut last_was_space = true;
    let mut skip_space_after_hyphen = false;
    let mut scratch = String::new();
    let mut char_index = 0usize;
    for ch in input.chars() {
        let ci = char_index;
        char_index += 1;
        if skip_space_after_hyphen {
            if ch.is_whitespace() {
                continue;
            }
            skip_space_after_hyphen = false;
        }
        if ch == '\u{00AD}' || ch == '\u{200B}' {
            continue;
        }
        if is_match_hyphen(ch) {
            skip_space_after_hyphen = true;
            continue;
        }
        scratch.clear();
        let mut next_space = last_was_space;
        reader::fold_search_char(ch, &mut scratch, &mut next_space);
        if scratch.is_empty() {
            last_was_space = next_space;
            continue;
        }
        if is_tight_punct(ch) && out.ends_with(' ') {
            out.pop();
            if let Some(m) = map.as_deref_mut() {
                m.pop();
            }
        }
        out.push_str(&scratch);
        if let Some(m) = map.as_deref_mut() {
            for _ in 0..scratch.len() {
                m.push(ci as u32);
            }
        }
        last_was_space = scratch.ends_with(' ');
    }
    while out.ends_with(' ') {
        out.pop();
        if let Some(m) = map.as_deref_mut() {
            m.pop();
        }
    }
    char_index
}

fn fold_match_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    fold_match_into(input, &mut out, None);
    out
}

fn plain_ascii_plain(input: &str) -> bool {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !input.is_ascii() {
        return false;
    }
    if bytes[0] == b' ' || bytes[bytes.len() - 1] == b' ' {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'-' {
            return false;
        }
        if b == b' ' {
            if i == 0 || bytes[i - 1] == b' ' {
                return false;
            }
            if bytes
                .get(i + 1)
                .is_some_and(|&n| matches!(n, b',' | b';' | b':' | b'.' | b'!' | b'?'))
            {
                return false;
            }
        } else if !(0x21..=0x7e).contains(&b) {
            return false;
        }
    }
    true
}

struct FoldedPara {
    text: String,
    /// Per folded byte: source char offset. `None` for plain ASCII (folded
    /// byte offset equals source char offset).
    map: Option<Vec<u32>>,
    source_chars: usize,
}

impl FoldedPara {
    fn new(src: &str) -> Self {
        if plain_ascii_plain(src) {
            return Self {
                text: src.to_ascii_lowercase(),
                map: None,
                source_chars: src.len(),
            };
        }
        let mut text = String::with_capacity(src.len());
        let mut map = Vec::with_capacity(src.len());
        let source_chars = fold_match_into(src, &mut text, Some(&mut map));
        Self {
            text,
            map: Some(map),
            source_chars,
        }
    }

    fn source_start(&self, folded_byte: usize) -> Option<usize> {
        match &self.map {
            Some(map) => map.get(folded_byte).map(|&v| v as usize),
            None => (folded_byte < self.source_chars).then_some(folded_byte),
        }
    }

    fn source_end(&self, folded_end: usize) -> Option<usize> {
        let last = folded_end.checked_sub(1)?;
        match &self.map {
            Some(map) => map.get(last).map(|&v| v as usize + 1),
            None => (last < self.source_chars).then_some(last + 1),
        }
    }
}

fn is_wrapper_quote(ch: char) -> bool {
    matches!(
        ch,
        '"' | '\''
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{201E}'
            | '\u{201F}'
            | '\u{00AB}'
            | '\u{00BB}'
            | '\u{2039}'
            | '\u{203A}'
    )
}

fn strip_loose_wrappers(mut s: &str) -> &str {
    s = s.trim();
    // One pair of quotes wrapped around the whole selection is a web-reader
    // artifact; quotes inside it (dialogue) belong to the book text.
    if let (Some(first), Some(last)) = (s.chars().next(), s.chars().next_back()) {
        if is_wrapper_quote(first)
            && is_wrapper_quote(last)
            && s.len() >= first.len_utf8() + last.len_utf8()
        {
            s = s[first.len_utf8()..s.len() - last.len_utf8()].trim();
        }
    }
    loop {
        let mut changed = false;
        if let Some(rest) = s.strip_prefix("...") {
            s = rest.trim_start();
            changed = true;
        } else if let Some(rest) = s.strip_prefix('\u{2026}') {
            s = rest.trim_start();
            changed = true;
        }
        if let Some(rest) = s.strip_suffix("...") {
            s = rest.trim_end();
            changed = true;
        } else if let Some(rest) = s.strip_suffix('\u{2026}') {
            s = rest.trim_end();
            changed = true;
        }
        if !changed {
            return s;
        }
    }
}

struct SelectionNeedles {
    primary: String,
    alt: Option<String>,
}

impl SelectionNeedles {
    fn new(selected: &str) -> Self {
        let trimmed = selected.trim();
        let loose_raw = strip_loose_wrappers(selected);
        let mut primary = fold_match_string(trimmed);
        let alt = if loose_raw != trimmed {
            let loose = fold_match_string(loose_raw);
            if primary.is_empty() {
                primary = loose;
                None
            } else {
                (!loose.is_empty() && loose != primary).then_some(loose)
            }
        } else {
            None
        };
        Self { primary, alt }
    }

    fn iter(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.primary.as_str()).chain(self.alt.as_deref())
    }

    fn max_len(&self) -> usize {
        self.iter().map(str::len).max().unwrap_or(0)
    }

    fn any_long_enough(&self, context_active: bool) -> bool {
        context_active || self.iter().any(|n| n.chars().count() >= MIN_MATCH_CHARS)
    }
}

struct ContextNeedle {
    before: String,
    after: String,
}

impl ContextNeedle {
    fn new(before: Option<&str>, after: Option<&str>) -> Self {
        Self {
            before: fold_match_string(before.unwrap_or("").trim()),
            after: fold_match_string(after.unwrap_or("").trim()),
        }
    }

    fn active(&self) -> bool {
        !self.before.is_empty() || !self.after.is_empty()
    }
}

fn context_matches(text: &str, start: usize, end: usize, ctx: &ContextNeedle) -> bool {
    if !ctx.before.is_empty() && !text[..start].trim_end().ends_with(&ctx.before) {
        return false;
    }
    if !ctx.after.is_empty() && !text[end..].trim_start().starts_with(&ctx.after) {
        return false;
    }
    true
}

#[derive(Default)]
struct LocatorHint {
    chapter: Option<usize>,
    /// Candidate paragraph indices, most specific last.
    paragraphs: Vec<usize>,
    pdf_page: Option<usize>,
    exact_span: Option<(usize, usize)>,
}

fn push_cfi_step_hint(token: &str, out: &mut Vec<usize>) {
    let digits: String = token.chars().take_while(|c| c.is_ascii_digit()).collect();
    if let Ok(step) = digits.parse::<usize>() {
        if step >= 2 && step.is_multiple_of(2) {
            let para = step / 2 - 1;
            if !out.contains(&para) {
                out.push(para);
            }
        }
    }
}

fn cfi_paragraph_hints(cfi: &str) -> Vec<usize> {
    let Some(after) = cfi.split('!').nth(1) else {
        return Vec::new();
    };
    let mut hints = Vec::new();
    let first = after.split(',').next().unwrap_or("");
    let mut base_seen = false;
    for tok in first.split('/') {
        if tok.is_empty() {
            continue;
        }
        if !base_seen {
            let digits: String = tok.chars().take_while(|c| c.is_ascii_digit()).collect();
            base_seen = true;
            if digits == "4" {
                continue;
            }
        }
        if tok.contains(':') {
            continue;
        }
        push_cfi_step_hint(tok, &mut hints);
    }
    if hints.is_empty() {
        for seg in after.split(',').skip(1) {
            let mut any = false;
            for tok in seg.split('/') {
                if tok.is_empty() {
                    continue;
                }
                if tok.contains(':') {
                    break;
                }
                push_cfi_step_hint(tok, &mut hints);
                any = true;
            }
            if any && !hints.is_empty() {
                break;
            }
        }
    }
    hints
}

fn koreader_doc_fragment(loc: &str) -> Option<usize> {
    let start = loc.find("DocFragment[")? + "DocFragment[".len();
    let digits: String = loc[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<usize>().ok()?.checked_sub(1)
}

fn xpointer_paragraph_hints(loc: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in loc.split('|') {
        let Some(pos) = part.find("p[") else {
            continue;
        };
        let digits: String = part[pos + 2..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n > 0 && !out.contains(&(n - 1)) {
                out.push(n - 1);
            }
        }
    }
    out
}

fn pdf_page_hint(doc: &BookDocument, page: usize) -> (Option<usize>, Vec<usize>) {
    let mut fallback_chapter = None;
    for (ci, chapter) in doc.chapters.iter().enumerate() {
        let mut paras = Vec::new();
        if let Some(chapter_spans) = doc.pdf_page_map.get(ci) {
            for (pi, spans) in chapter_spans.iter().enumerate() {
                if spans.iter().any(|s| s.page == page) {
                    paras.push(pi);
                }
            }
        }
        if !paras.is_empty() {
            return (Some(ci), paras);
        }
        let next_start = doc
            .chapters
            .get(ci + 1)
            .map(|c| c.spine_index)
            .unwrap_or(usize::MAX);
        if chapter.spine_index < page && page - 1 < next_start {
            fallback_chapter = Some(ci);
        }
    }
    if let Some(ci) = fallback_chapter {
        return (Some(ci), Vec::new());
    }
    if let Some(ci) = doc.chapters.iter().position(|c| c.spine_index + 1 == page) {
        return (Some(ci), Vec::new());
    }
    (None, Vec::new())
}

fn locator_hint(
    doc: Option<&BookDocument>,
    is_pdf_book: bool,
    cfi_range: Option<&str>,
    anchor_kind: SourceAnchorKind,
    anchor_value: Option<&str>,
) -> LocatorHint {
    let Some(loc) = highlight_locator(cfi_range, anchor_kind, anchor_value) else {
        return LocatorHint::default();
    };
    let mut hint = LocatorHint::default();
    let is_pdf_doc = is_pdf_book || doc.is_some_and(|d| d.format == BookFormat::Pdf);
    if is_pdf_doc {
        if let Some(page) = pdf_locator_page(&loc) {
            hint.pdf_page = Some(page);
            if let Some(doc) = doc {
                let (chapter, paragraphs) = pdf_page_hint(doc, page);
                hint.chapter = chapter;
                hint.paragraphs = paragraphs;
            }
            return hint;
        }
    }
    if let Some(spine) = koreader_doc_fragment(&loc) {
        if let Some(doc) = doc {
            if let Some(ch) = doc.chapters.iter().find(|c| c.spine_index == spine) {
                hint.chapter = Some(ch.index);
            }
        }
        hint.paragraphs = xpointer_paragraph_hints(&loc);
        return hint;
    }
    hint.exact_span = parse_cfi_char_span(&loc);
    if let Some(spine) = reader::cfi_spine_index(&loc) {
        if let Some(doc) = doc {
            if let Some(ch) = doc.chapters.iter().find(|c| c.spine_index == spine) {
                hint.chapter = Some(ch.index);
            }
        }
    }
    hint.paragraphs = cfi_paragraph_hints(&loc);
    hint
}

fn fallback_place(hint: &LocatorHint) -> HighlightPlace {
    if let Some(page) = hint.pdf_page {
        HighlightPlace::PdfPage { page }
    } else if let Some(chapter_index) = hint.chapter {
        HighlightPlace::Chapter {
            chapter_index,
            paragraph: hint.paragraphs.last().copied(),
        }
    } else {
        HighlightPlace::NotFound
    }
}

#[derive(Clone)]
struct FlowPara {
    index: usize,
    start: usize,
    end: usize,
    folded: Arc<FoldedPara>,
}

struct ChapterFlow {
    text: String,
    paras: Vec<FlowPara>,
}

fn flow_source_start(flow: &ChapterFlow, byte: usize) -> Option<(usize, usize)> {
    let idx = flow.paras.partition_point(|p| p.start <= byte);
    let p = flow.paras.get(idx.checked_sub(1)?)?;
    if byte >= p.end {
        return None;
    }
    let local = byte - p.start;
    Some((p.index, p.folded.source_start(local)?))
}

fn flow_source_end(flow: &ChapterFlow, end: usize) -> Option<(usize, usize)> {
    let last = end.checked_sub(1)?;
    let idx = flow.paras.partition_point(|p| p.start <= last);
    let p = flow.paras.get(idx.checked_sub(1)?)?;
    if last >= p.end {
        return None;
    }
    let local_end = last - p.start + 1;
    Some((p.index, p.folded.source_end(local_end)?))
}

type MatchScore = (u8, u8, usize, usize);

#[derive(Clone, Copy)]
struct TextMatch {
    chapter_index: usize,
    start_paragraph: usize,
    start_char: usize,
    end_paragraph: usize,
    end_char: usize,
}

impl TextMatch {
    fn place(self) -> HighlightPlace {
        HighlightPlace::Text {
            chapter_index: self.chapter_index,
            start_paragraph: self.start_paragraph,
            start_char: self.start_char,
            end_paragraph: self.end_paragraph,
            end_char: self.end_char,
        }
    }
}

fn near_paragraphs(hints: &[usize], para_count: usize) -> Vec<usize> {
    if hints.is_empty() || para_count == 0 {
        return Vec::new();
    }
    let mut ranked = Vec::new();
    for (hi, &hp) in hints.iter().enumerate().rev() {
        if hp >= para_count {
            continue;
        }
        let priority = hints.len() - 1 - hi;
        let lo = hp.saturating_sub(2);
        let hi_p = (hp + 2).min(para_count - 1);
        for p in lo..=hi_p {
            ranked.push((p.abs_diff(hp), priority, p));
        }
    }
    ranked.sort_unstable();
    let mut out = Vec::new();
    for (_, _, p) in ranked {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Shortest passage the letters-only search accepts.
const MIN_COMPACT_CHARS: usize = 12;

/// Finds a long passage by its first and last letters when a few characters
/// between them differ. The length may differ by about a tenth.
fn find_by_ends(text: &str, needle: &str) -> Option<(usize, usize)> {
    const END: usize = 24;
    if needle.chars().count() < END * 3 {
        return None;
    }
    let head = &needle[..needle.char_indices().nth(END)?.0];
    let tail = &needle[needle.char_indices().rev().nth(END - 1)?.0..];
    let slack = needle.len() / 10 + 8;
    let mut from = 0;
    while let Some(rel) = text[from..].find(head) {
        let start = from + rel;
        from = start + head.len();
        let want = start + needle.len();
        let end = text[from..]
            .match_indices(tail)
            .map(|(at, _)| from + at + tail.len())
            .take_while(|&end| end <= want + slack)
            .min_by_key(|&end| end.abs_diff(want));
        if let Some(end) = end.filter(|&end| end + slack >= want) {
            return Some((start, end));
        }
    }
    None
}

/// Maps bytes `from..to` of a chapter's letters back to its paragraphs.
fn match_of_letters(
    chapter_index: usize,
    flow: &ChapterFlow,
    letters: &str,
    from: usize,
    to: usize,
) -> Option<TextMatch> {
    let before = letters[..from].chars().count();
    let count = letters[from..to].chars().count();
    let mut kept = flow
        .text
        .char_indices()
        .filter(|(_, c)| c.is_alphanumeric())
        .skip(before)
        .take(count);
    let (first, _) = kept.next()?;
    let (last, last_char) = kept.last()?;
    let (start_paragraph, start_char) = flow_source_start(flow, first)?;
    let (end_paragraph, end_char) = flow_source_end(flow, last + last_char.len_utf8())?;
    Some(TextMatch {
        chapter_index,
        start_paragraph,
        start_char,
        end_paragraph,
        end_char,
    })
}

struct HighlightResolver<'a> {
    doc: &'a BookDocument,
    format: BookFormat,
    loaded: bool,
    para_cache: Vec<Vec<Option<Arc<FoldedPara>>>>,
    flow_cache: Vec<Option<Arc<ChapterFlow>>>,
    /// Letters and digits of each chapter, made when the last search step runs.
    compact_cache: Vec<Option<Arc<String>>>,
}

impl<'a> HighlightResolver<'a> {
    fn new(doc: &'a BookDocument, format: BookFormat, loaded: bool) -> Self {
        Self {
            doc,
            format,
            loaded,
            para_cache: doc
                .chapters
                .iter()
                .map(|c| vec![None; c.paragraphs.len()])
                .collect(),
            flow_cache: vec![None; doc.chapters.len()],
            compact_cache: vec![None; doc.chapters.len()],
        }
    }

    fn fold_para(&mut self, chapter: usize, paragraph: usize) -> Option<Arc<FoldedPara>> {
        if let Some(folded) = self
            .para_cache
            .get(chapter)
            .and_then(|v| v.get(paragraph))
            .and_then(|o| o.as_ref())
        {
            return Some(folded.clone());
        }
        let src = self.doc.chapters.get(chapter)?.paragraphs.get(paragraph)?;
        let folded = Arc::new(FoldedPara::new(src));
        if let Some(slot) = self
            .para_cache
            .get_mut(chapter)
            .and_then(|v| v.get_mut(paragraph))
        {
            *slot = Some(folded.clone());
        }
        Some(folded)
    }

    fn ensure_flow(&mut self, chapter: usize) -> Option<Arc<ChapterFlow>> {
        if let Some(Some(flow)) = self.flow_cache.get(chapter) {
            return Some(flow.clone());
        }
        let para_count = self.doc.chapters.get(chapter)?.paragraphs.len();
        let mut text = String::new();
        let mut paras = Vec::new();
        for p in 0..para_count {
            let folded = self.fold_para(chapter, p)?;
            if folded.text.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            let start = text.len();
            text.push_str(&folded.text);
            let end = text.len();
            paras.push(FlowPara {
                index: p,
                start,
                end,
                folded,
            });
        }
        let flow = Arc::new(ChapterFlow { text, paras });
        if let Some(slot) = self.flow_cache.get_mut(chapter) {
            *slot = Some(flow.clone());
        }
        Some(flow)
    }

    fn match_covers_pdf_page(&self, m: &TextMatch, page: usize) -> bool {
        if self.doc.pdf_page_map.is_empty() {
            return self
                .doc
                .chapters
                .get(m.chapter_index)
                .is_some_and(|c| c.spine_index + 1 == page);
        }
        let Some(chapter_spans) = self.doc.pdf_page_map.get(m.chapter_index) else {
            return false;
        };
        for p in m.start_paragraph..=m.end_paragraph {
            let Some(spans) = chapter_spans.get(p) else {
                continue;
            };
            let start = if p == m.start_paragraph {
                m.start_char
            } else {
                0
            };
            let end = if p == m.end_paragraph {
                m.end_char
            } else {
                usize::MAX
            };
            if spans
                .iter()
                .any(|s| s.page == page && s.end_char > start && s.start_char < end.max(start + 1))
            {
                return true;
            }
        }
        false
    }

    fn score_match(
        &self,
        m: &TextMatch,
        hint: &LocatorHint,
        ctx: &ContextNeedle,
        text: &str,
        start: usize,
        end: usize,
    ) -> (u8, u8, usize, usize) {
        let page_miss = match hint.pdf_page {
            Some(page)
                if self.format == BookFormat::Pdf && !self.match_covers_pdf_page(m, page) =>
            {
                1
            }
            _ => 0,
        };
        let context_miss = if ctx.active() && !context_matches(text, start, end, ctx) {
            1
        } else {
            0
        };
        let chapter_dist = hint.chapter.map_or(0, |hc| hc.abs_diff(m.chapter_index));
        let para_dist = if hint.chapter.is_none_or(|hc| hc == m.chapter_index) {
            hint.paragraphs
                .iter()
                .map(|&p| p.abs_diff(m.start_paragraph))
                .min()
                .unwrap_or(0)
        } else {
            0
        };
        (page_miss, context_miss, chapter_dist, para_dist)
    }

    fn search_flow_best(
        &self,
        chapter: usize,
        flow: &ChapterFlow,
        needles: &SelectionNeedles,
        hint: &LocatorHint,
        ctx: &ContextNeedle,
        start_limit: Option<(usize, usize)>,
    ) -> Option<(TextMatch, MatchScore)> {
        for needle in needles.iter() {
            if needle.is_empty() {
                continue;
            }
            let mut best: Option<(MatchScore, TextMatch)> = None;
            let mut from = 0usize;
            while from <= flow.text.len() {
                let Some(rel) = flow.text[from..].find(needle) else {
                    break;
                };
                let start = from + rel;
                let end = start + needle.len();
                from = end.max(start + 1);
                if let Some((_, limit)) = start_limit {
                    if start >= limit {
                        break;
                    }
                }
                let Some((sp, sc)) = flow_source_start(flow, start) else {
                    continue;
                };
                let Some((ep, ec)) = flow_source_end(flow, end) else {
                    continue;
                };
                if let Some((want_para, _)) = start_limit {
                    if sp != want_para {
                        continue;
                    }
                }
                if sp == ep && ec <= sc {
                    continue;
                }
                let m = TextMatch {
                    chapter_index: chapter,
                    start_paragraph: sp,
                    start_char: sc,
                    end_paragraph: ep,
                    end_char: ec,
                };
                let score = self.score_match(&m, hint, ctx, &flow.text, start, end);
                if best.as_ref().is_none_or(|(bs, _)| score < *bs) {
                    best = Some((score, m));
                }
            }
            if let Some((score, m)) = best {
                return Some((m, score));
            }
        }
        None
    }

    fn search_flow(
        &self,
        chapter: usize,
        flow: &ChapterFlow,
        needles: &SelectionNeedles,
        hint: &LocatorHint,
        ctx: &ContextNeedle,
        start_limit: Option<(usize, usize)>,
    ) -> Option<TextMatch> {
        self.search_flow_best(chapter, flow, needles, hint, ctx, start_limit)
            .map(|(m, _)| m)
    }

    fn match_starting_at(
        &mut self,
        chapter: usize,
        paragraph: usize,
        needles: &SelectionNeedles,
        hint: &LocatorHint,
        ctx: &ContextNeedle,
    ) -> Option<(TextMatch, MatchScore)> {
        let first = self.fold_para(chapter, paragraph)?;
        if first.text.is_empty() {
            return None;
        }
        let first_len = first.text.len();
        let need = first_len
            .saturating_add(needles.max_len())
            .saturating_add(1);
        let para_count = self.doc.chapters.get(chapter)?.paragraphs.len();
        let mut text = String::with_capacity(need);
        let mut paras = Vec::new();
        let mut pi = paragraph;
        loop {
            let folded = if pi == paragraph {
                first.clone()
            } else {
                self.fold_para(chapter, pi)?
            };
            if !folded.text.is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                let start = text.len();
                text.push_str(&folded.text);
                let end = text.len();
                paras.push(FlowPara {
                    index: pi,
                    start,
                    end,
                    folded,
                });
            }
            if text.len() >= need || pi + 1 >= para_count {
                break;
            }
            pi += 1;
        }
        let flow = ChapterFlow { text, paras };
        self.search_flow_best(
            chapter,
            &flow,
            needles,
            hint,
            ctx,
            Some((paragraph, first_len)),
        )
    }

    fn resolve_with_hint(
        &mut self,
        hint: LocatorHint,
        selected_text: &str,
        context_before: Option<&str>,
        context_after: Option<&str>,
    ) -> HighlightPlace {
        let fallback = fallback_place(&hint);
        if !self.loaded || self.doc.chapters.is_empty() {
            return fallback;
        }
        let needles = SelectionNeedles::new(selected_text);
        let ctx = ContextNeedle::new(context_before, context_after);
        if needles.primary.is_empty() && needles.alt.is_none() {
            return fallback;
        }
        // Exact Ruelle CFI spans resolve without scanning if they still match
        // the selected words; this keeps one-paragraph highlights exact.
        if let (Some(ch), Some((start, end))) = (hint.chapter, hint.exact_span) {
            if let Some(chapter) = self.doc.chapters.get(ch) {
                let tries: Vec<usize> = if hint.paragraphs.is_empty() {
                    vec![0]
                } else {
                    hint.paragraphs.clone()
                };
                for p in tries {
                    let Some(para) = chapter.paragraphs.get(p) else {
                        continue;
                    };
                    let len = para.chars().count();
                    if start < end && end <= len {
                        let slice: String = para.chars().skip(start).take(end - start).collect();
                        let folded = fold_match_string(&slice);
                        if needles.iter().any(|n| !n.is_empty() && n == folded) {
                            return HighlightPlace::Text {
                                chapter_index: ch,
                                start_paragraph: p,
                                start_char: start,
                                end_paragraph: p,
                                end_char: end,
                            };
                        }
                    }
                }
            }
        }
        if !needles.any_long_enough(ctx.active()) {
            return fallback;
        }
        if let Some(ch) = hint.chapter.filter(|&ch| ch < self.doc.chapters.len()) {
            let para_count = self.doc.chapters[ch].paragraphs.len();
            let mut near_best: Option<(MatchScore, TextMatch)> = None;
            for p in near_paragraphs(&hint.paragraphs, para_count) {
                if let Some((m, score)) = self.match_starting_at(ch, p, &needles, &hint, &ctx) {
                    if !ctx.active() && hint.pdf_page.is_none() {
                        return m.place();
                    }
                    if near_best.as_ref().is_none_or(|(bs, _)| score < *bs) {
                        near_best = Some((score, m));
                    }
                    if score.0 == 0 && score.1 == 0 && score.3 == 0 {
                        return m.place();
                    }
                }
            }
            if let Some((score, m)) = &near_best {
                if !ctx.active() || score.1 == 0 || (hint.pdf_page.is_some() && score.0 == 0) {
                    return m.place();
                }
            }
            if let Some(flow) = self.ensure_flow(ch) {
                if let Some(m) = self.search_flow(ch, &flow, &needles, &hint, &ctx, None) {
                    return m.place();
                }
            }
            if let Some((_, m)) = near_best {
                return m.place();
            }
        }
        let mut order: Vec<usize> = (0..self.doc.chapters.len()).collect();
        if let Some(hc) = hint.chapter.filter(|&hc| hc < self.doc.chapters.len()) {
            order.sort_by_key(|&ch| (ch.abs_diff(hc), ch));
        }
        let hint_chapter_searched = hint.chapter.is_some_and(|hc| hc < self.doc.chapters.len());
        let has_text_hint = hint.chapter.is_some() || !hint.paragraphs.is_empty();
        let mut best: Option<(MatchScore, TextMatch)> = None;
        for ch in order {
            if hint_chapter_searched && Some(ch) == hint.chapter {
                continue;
            }
            if let Some(flow) = self.ensure_flow(ch) {
                if let Some((m, score)) =
                    self.search_flow_best(ch, &flow, &needles, &hint, &ctx, None)
                {
                    if !ctx.active() && hint.pdf_page.is_none() && !has_text_hint {
                        return m.place();
                    }
                    if best.as_ref().is_none_or(|(bs, _)| score < *bs) {
                        best = Some((score, m));
                    }
                }
            }
        }
        if let Some((_, m)) = best {
            return m.place();
        }
        // Last: letters and digits only, for other quote marks, spaces around
        // inline tags and footnote numbers inside the passage.
        let compact: Vec<String> = needles
            .iter()
            .map(|n| {
                n.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
            })
            .filter(|n| n.chars().count() >= MIN_COMPACT_CHARS)
            .collect();
        let mut order: Vec<usize> = (0..self.doc.chapters.len()).collect();
        if let Some(hc) = hint.chapter {
            order.sort_by_key(|&ch| ch.abs_diff(hc));
        }
        for exact in [true, false] {
            for &ch in &order {
                let Some(flow) = self.ensure_flow(ch) else {
                    continue;
                };
                let letters = self.compact_cache[ch]
                    .get_or_insert_with(|| {
                        Arc::new(flow.text.chars().filter(|c| c.is_alphanumeric()).collect())
                    })
                    .clone();
                for needle in &compact {
                    let found = if exact {
                        letters
                            .find(needle.as_str())
                            .map(|at| (at, at + needle.len()))
                    } else {
                        find_by_ends(&letters, needle)
                    };
                    if let Some(m) =
                        found.and_then(|(from, to)| match_of_letters(ch, &flow, &letters, from, to))
                    {
                        return m.place();
                    }
                }
            }
        }
        fallback
    }
}

fn resolve_highlight_place_for_book(
    book: Option<&Book>,
    cfi_range: Option<&str>,
    anchor_kind: SourceAnchorKind,
    anchor_value: Option<&str>,
    selected_text: &str,
    context_before: Option<&str>,
    context_after: Option<&str>,
) -> HighlightPlace {
    let hint = locator_hint(
        book.map(|b| b.document.as_ref()),
        book.is_some_and(|b| b.is_pdf()),
        cfi_range,
        anchor_kind,
        anchor_value,
    );
    let Some(book) = book.filter(|b| b.loaded || b.file_path.is_none()) else {
        return fallback_place(&hint);
    };
    if book.open_failed {
        return fallback_place(&hint);
    }
    let mut resolver = HighlightResolver::new(&book.document, book.format, true);
    resolver.resolve_with_hint(hint, selected_text, context_before, context_after)
}

fn highlight_from_stored(a: StoredHighlightRow, book: Option<&Book>) -> Highlight {
    let selected = a.selected_text.unwrap_or_default();
    let place = resolve_highlight_place_for_book(
        book,
        a.cfi_range.as_deref(),
        a.source_anchor_kind,
        a.source_anchor_value.as_deref(),
        &selected,
        a.context_before.as_deref(),
        a.context_after.as_deref(),
    );
    let mut hl = Highlight {
        id: a.note_id,
        book_id: a.book_id,
        chapter_index: 0,
        paragraph_index: 0,
        end_paragraph_index: 0,
        start_char: None,
        end_char: None,
        place: HighlightPlace::NotFound,
        selected_text: selected,
        note: a.content,
        colour: a.highlight_colour,
        cfi_range: a.cfi_range,
        source_anchor_kind: a.source_anchor_kind,
        source_anchor_value: a.source_anchor_value,
        context_before: a.context_before,
        context_after: a.context_after,
        topic_ids: a.topic_ids,
        synced: !a.dirty,
    };
    hl.set_place(place, book.map(|b| b.document.as_ref()));
    hl
}

fn legacy_highlight_fields(
    place: HighlightPlace,
    book: Option<&Book>,
) -> (usize, usize, Option<usize>, Option<usize>) {
    let mut hl = Highlight {
        id: String::new(),
        book_id: String::new(),
        chapter_index: 0,
        paragraph_index: 0,
        end_paragraph_index: 0,
        start_char: None,
        end_char: None,
        place: HighlightPlace::NotFound,
        selected_text: String::new(),
        note: String::new(),
        colour: HighlightColour::default(),
        cfi_range: None,
        source_anchor_kind: SourceAnchorKind::Unknown,
        source_anchor_value: None,
        context_before: None,
        context_after: None,
        topic_ids: Vec::new(),
        synced: true,
    };
    hl.set_place(place, book.map(|b| b.document.as_ref()));
    (
        hl.chapter_index,
        hl.paragraph_index,
        hl.start_char,
        hl.end_char,
    )
}

#[cfg(test)]
fn resolve_highlight_position(
    books: &[Book],
    book_id: &str,
    cfi_range: Option<&str>,
    selected: &str,
) -> (usize, usize) {
    let book = books.iter().find(|b| b.id == book_id);
    let place = resolve_highlight_place_for_book(
        book,
        cfi_range,
        SourceAnchorKind::Unknown,
        None,
        selected,
        None,
        None,
    );
    let (chapter, para, _, _) = legacy_highlight_fields(place, book);
    (chapter, para)
}

fn resolve_highlight_span(
    books: &[Book],
    book_id: &str,
    _chapter_idx: usize,
    _para_idx: usize,
    cfi_range: Option<&str>,
    selected_text: &str,
) -> (Option<usize>, Option<usize>) {
    let book = books.iter().find(|b| b.id == book_id);
    let place = resolve_highlight_place_for_book(
        book,
        cfi_range,
        SourceAnchorKind::Unknown,
        None,
        selected_text,
        None,
        None,
    );
    let (_, _, start, end) = legacy_highlight_fields(place, book);
    (start, end)
}

fn highlight_locator(
    cfi_range: Option<&str>,
    anchor_kind: SourceAnchorKind,
    anchor_value: Option<&str>,
) -> Option<String> {
    if let Some(cfi) = cfi_range.filter(|c| !c.trim().is_empty()) {
        return Some(cfi.to_string());
    }
    let value = anchor_value.filter(|v| !v.trim().is_empty())?;
    if anchor_kind == SourceAnchorKind::PdfPage {
        if value.starts_with("pdf") || value.starts_with('{') {
            Some(value.to_string())
        } else {
            Some(format!("pdf:page:{value}"))
        }
    } else {
        Some(value.to_string())
    }
}

/// Parse character offsets from an EPUB range CFI (`..., /9:384, /11:401)`
/// or the compact `/1:start,/1:end` form Ruelle writes.
fn parse_cfi_char_span(cfi: &str) -> Option<(usize, usize)> {
    let mut offsets = Vec::new();
    for (i, ch) in cfi.char_indices() {
        if ch != ':' || i == 0 {
            continue;
        }
        let Some(prev) = cfi[..i].chars().next_back() else {
            continue;
        };
        if !prev.is_ascii_digit() {
            continue;
        }
        let rest = &cfi[i + 1..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(off) = digits.parse::<usize>() {
            offsets.push(off);
        }
    }
    (offsets.len() >= 2).then(|| (offsets[0], offsets[1]))
}

/// Best guess from a stored locator alone: an EPUB CFI names the spine item
/// and the top-level element; a Nostos PDF locator names the page.
#[cfg(test)]
fn locator_position(book: Option<&Book>, locator: Option<&str>) -> (usize, usize) {
    let Some(loc) = locator else {
        return (0, 0);
    };
    let hint = locator_hint(
        book.map(|b| b.document.as_ref()),
        book.is_some_and(|b| b.is_pdf()),
        Some(loc),
        SourceAnchorKind::Unknown,
        None,
    );
    let paragraph = if hint.pdf_page.is_some() {
        hint.paragraphs.first().copied()
    } else {
        hint.paragraphs.last().copied()
    };
    (hint.chapter.unwrap_or(0), paragraph.unwrap_or(0))
}

/// PDF page number (1-based) from a Ruelle `pdf:page:N` locator or Nostos
/// JSON `{"pageNumber":274,"rects":[...]}`.
fn pdf_locator_page(loc: &str) -> Option<usize> {
    if let Some(rest) = loc.strip_prefix("pdf:page:") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return digits.parse().ok().filter(|&n| n > 0);
    }
    if let Some(rest) = loc.strip_prefix("pdf:") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n > 0 {
                return Some(n);
            }
        }
    }
    if loc.trim().chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = loc.trim().parse::<usize>() {
            if n > 0 {
                return Some(n);
            }
        }
    }
    let after = loc.split("\"pageNumber\"").nth(1)?;
    let rest = after.trim_start_matches([':', ' ', '\t', '\n', '\r']);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().filter(|&n| n > 0)
}

/// Alias used by new PDF view mapping code.
fn locator_pdf_page(loc: &str) -> Option<usize> {
    pdf_locator_page(loc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_notes_lists_newest_first_and_filters() {
        let mut state = AppState::sample();
        let all = state.filtered_notes();
        assert_eq!(all.len(), state.highlights.len());
        assert!(all.windows(2).all(|w| w[0] > w[1]), "newest first");

        state.highlights[0].note.clear();
        state.notes_filter = NotesFilter::WithNotes;
        let with_notes = state.filtered_notes();
        assert!(!with_notes.contains(&0));
        assert!(with_notes
            .iter()
            .all(|&i| !state.highlights[i].note.trim().is_empty()));

        state.notes_filter = NotesFilter::Unsynced;
        let unsynced = state.filtered_notes();
        assert!(unsynced.iter().all(|&i| !state.highlights[i].synced));
        assert_eq!(
            unsynced.len(),
            state.highlights.iter().filter(|h| !h.synced).count()
        );
    }

    #[test]
    fn default_highlight_pen_is_sage_and_persists_last_used() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        {
            let mut state = AppState::open(&db, 1072, 1448).unwrap();
            assert_eq!(state.active_pen, HighlightColour::Sage);
            state.set_active_highlight_colour(HighlightColour::Amber);
            assert_eq!(state.active_pen, HighlightColour::Amber);
        }
        let reloaded = AppState::open(&db, 1072, 1448).unwrap();
        assert_eq!(reloaded.active_pen, HighlightColour::Amber);
    }

    #[test]
    fn adding_highlight_links_existing_and_new_wikilink_topics_and_persists() {
        let mut state = AppState::sample();
        let initial_topics = state.topics.len();

        let idx = state.add_highlight(
            "b-meditations".into(),
            (0, 2),
            "renew thyself".into(),
            "Ties [[stoicism]] to [[Inner Citadel]]".into(),
            HighlightColour::Rose,
            vec![],
        );

        let h = &state.highlights[idx];
        assert!(!h.synced);
        assert_eq!(h.colour, HighlightColour::Rose);
        assert!(h.topic_ids.contains(&"t-stoicism".to_string()));
        assert_eq!(state.topics.len(), initial_topics + 1);
        assert!(state
            .topics
            .iter()
            .any(|t| t.normalized_name == "INNER CITADEL"));

        // Verify persisted inside SQLite WAL store.
        let from_db = state.store.get_annotation(&h.id).unwrap().unwrap();
        assert_eq!(from_db.highlight_colour, HighlightColour::Rose);
        assert_eq!(from_db.topic_ids.len(), 2);
    }

    #[test]
    fn topics_filter_by_kind_and_fts_prefix() {
        let mut state = AppState::sample();
        let idea_id = state.topic_kinds[1].kind_id.clone();
        state.active_kind_filter = Some(idea_id);
        let ideas = state.filtered_topics("");
        assert_eq!(ideas.len(), 3);

        let matching = state.filtered_topics("sto");
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].name, "Stoicism");
    }

    #[test]
    fn wikilink_autocomplete_triggers_and_inserts() {
        let mut state = AppState::sample();
        state.note_draft = "Compare with [[Sol".into();
        let (prefix, matches) = state.wikilink_autocomplete().unwrap();
        assert_eq!(prefix, "Sol");
        assert_eq!(matches[0].name, "Solitude");

        state.insert_wikilink_completion("Solitude");
        assert_eq!(state.note_draft, "Compare with [[Solitude]] ");
        assert!(state.wikilink_autocomplete().is_none());
    }

    #[test]
    fn empty_library_is_safe_and_starts_on_first_run() {
        let mut state = AppState::empty_offline();
        assert_eq!(state.screen, Screen::FirstRun);
        assert!(state.active_book().is_none());
        assert!(!state.next_page());
        assert!(!state.prev_page());
        assert!(state.should_show_remote_progress_banner().is_none());
    }

    #[test]
    fn reload_from_store_hydrates_newly_added_books_and_topics() {
        let mut state = AppState::empty_offline();
        assert!(state.books.is_empty());

        state
            .store
            .upsert_book(&StoredBook {
                id: "b-new".into(),
                title: "Walden".into(),
                author: "Henry David Thoreau".into(),
                format: "epub".into(),
                file_path: None,
                file_sha256: "sha-walden".into(),
                file_size: 42_000,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "unread".into(),
                updated_at: "2026-12-07T00:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            })
            .unwrap();
        state.store.set_kv("paired", "1").unwrap();
        state.reload_from_store().unwrap();

        assert!(state.nostos_connected);
        assert_eq!(state.books.len(), 1);
        assert_eq!(state.books[0].title, "Walden");
    }

    #[test]
    fn open_highlight_jumps_to_book_and_opens_annotation_sheet() {
        let mut state = AppState::sample();
        state.screen = Screen::TopicDetail;
        state.annotation_sheet_open = false;

        // h-2 belongs to Essays (book index 1)
        assert!(state.open_highlight(1));
        assert_eq!(state.screen, Screen::Reader);
        assert_eq!(state.active_book().unwrap().id, "b-essays");
        assert_eq!(state.active_highlight_index, Some(1));
        assert!(state.annotation_sheet_open);
    }

    #[test]
    fn opening_a_highlight_shows_the_page_with_its_words() {
        let mut state = AppState::sample();
        state.open_highlight(1);
        let hl = state.highlights[1].clone();
        let book_idx = state.active_book_index;
        let template = state.books[book_idx].pages[0].clone();
        // One paragraph on three pages of 100 characters.
        let pages: Vec<RenderedPage> = (0..3)
            .map(|i| RenderedPage {
                global_page_index: i,
                chapter_index: hl.chapter_index,
                paragraphs: vec![crate::reader::PageParagraph {
                    paragraph_index: hl.paragraph_index,
                    start_char: i * 100,
                    text: "x".repeat(100),
                }],
                ..template.clone()
            })
            .collect();
        state.books[book_idx].total_pages = pages.len();
        state.books[book_idx].pages = Arc::new(pages);
        state.highlights[1].start_char = Some(150);
        state.highlights[1].end_char = Some(230);
        let hl_ch = state.highlights[1].chapter_index;
        let hl_p = state.highlights[1].paragraph_index;
        state.highlights[1].place = HighlightPlace::Text {
            chapter_index: hl_ch,
            start_paragraph: hl_p,
            start_char: 150,
            end_paragraph: hl_p,
            end_char: 230,
        };

        // From a list: the page where the words begin.
        state.books[book_idx].current_page = 0;
        state.screen = Screen::Notes;
        assert!(state.open_highlight(1));
        assert_eq!(state.books[book_idx].current_page, 1);
        // Tapped on the page with its last words: stay there.
        state.books[book_idx].current_page = 2;
        assert!(state.open_highlight(1));
        assert_eq!(state.books[book_idx].current_page, 2);
    }

    #[test]
    fn dismiss_remote_progress_hides_banner() {
        let mut state = AppState::sample();
        state.open_book(0);
        assert_eq!(state.should_show_remote_progress_banner(), Some(44));
        state.dismiss_remote_progress_for_active_book();
        assert_eq!(state.should_show_remote_progress_banner(), None);
    }

    #[test]
    fn book_opens_at_progress_pulled_from_nostos_not_page_one() {
        let state = AppState::sample();
        let mut book = state.books[0].clone();
        let template = book.pages[0].clone();
        book.pages = Arc::new(
            (0..50)
                .map(|i| RenderedPage {
                    global_page_index: i,
                    locator: format!("ruelle-page-{i}"),
                    ..template.clone()
                })
                .collect(),
        );
        book.total_pages = book.pages.len();
        book.current_page = 0;
        // What record_remote_progress stores for a book first seen via sync.
        let pulled = StoredProgress {
            book_id: book.id.clone(),
            locator: "nostos:locator-not-a-ruelle-page".into(),
            chapter_index: 0,
            page_index: 0,
            total_pages: 1,
            percent: 44,
            updated_at: "2026-12-09T10:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,

            reopen_pending: false,
        };
        book.place_at_saved_progress(Some(&pulled));
        assert_eq!(book.current_page, 44 * (book.total_pages - 1) / 100);
        assert!(book.current_page > 0);

        // A Ruelle page locator wins over the percent.
        let target = book.pages[3].locator.clone();
        let local = StoredProgress {
            locator: target,
            page_index: 3,
            total_pages: book.total_pages,
            percent: 1,
            ..pulled
        };
        book.place_at_saved_progress(Some(&local));
        assert_eq!(book.current_page, 3);
    }

    fn two_chapter_book_with_skipped_cover() -> Book {
        let mut doc =
            BookDocument::from_paragraphs("T", "A", "One", vec!["alpha".into(), "beta".into()]);
        // Spine: 0 = cover (skipped, no text), 1 = chapter one, 2 = chapter two.
        doc.chapters[0].spine_index = 1;
        doc.chapters.push(reader::Chapter {
            index: 1,
            spine_index: 2,
            title: "Two".into(),
            href: "two.xhtml".into(),
            paragraphs: vec!["gamma".into(), "delta".into()],
        });
        let mut book = AppState::sample().books[0].clone();
        book.document = Arc::new(doc);
        book.current_page = 0;
        book.repaginate(1072, 1448, &TypographySettings::default());
        book
    }

    #[test]
    fn highlight_anchor_and_locators_use_the_spine_position() {
        let book = two_chapter_book_with_skipped_cover();
        let anchor = book.document.build_anchor(1, 1, 0, 5);
        assert_eq!(anchor.selected_text, "delta");
        assert!(anchor.cfi_range.unwrap().starts_with("epubcfi(/6/6!/4/4"));
        assert!(book.pages.iter().any(|p| p.locator == "epubcfi(/6/4!/4/2)"));
        assert!(book.pages.iter().any(|p| p.locator == "epubcfi(/6/6!/4/2)"));
    }

    #[test]
    fn stored_highlight_resolves_to_its_own_chapter() {
        let book = two_chapter_book_with_skipped_cover();
        let books = vec![book];
        let id = books[0].id.clone();
        assert_eq!(
            resolve_highlight_position(&books, &id, None, "delta"),
            (1, 1)
        );
        assert_eq!(
            resolve_highlight_position(&books, &id, None, "alpha"),
            (0, 0)
        );
        // Unknown text: fall back to the CFI.
        assert_eq!(
            resolve_highlight_position(&books, &id, Some("epubcfi(/6/6!/4/4,/1:0,/1:5)"), "zzz"),
            (1, 1)
        );
    }

    #[test]
    fn old_pdf_ligature_highlights_resolve_to_expanded_text() {
        let mut book = two_chapter_book_with_skipped_cover();
        let mut doc = (*book.document).clone();
        doc.chapters[1].paragraphs = vec!["the first line of the page".into()];
        book.document = Arc::new(doc);
        let books = vec![book];
        let id = books[0].id.clone();
        assert_eq!(
            resolve_highlight_position(&books, &id, None, "\u{fb01}rst line"),
            (1, 0)
        );
        let span = resolve_highlight_span(&books, &id, 1, 0, None, "\u{fb01}rst line");
        assert_eq!(span, (Some(4), Some(14)));
    }

    #[test]
    fn nostos_cfi_opens_the_named_chapter() {
        let mut book = two_chapter_book_with_skipped_cover();
        let prog = StoredProgress {
            book_id: book.id.clone(),
            locator: "epubcfi(/6/6!/4/2[ch05]/2[page_112]/2/1:0)".into(),
            chapter_index: 0,
            page_index: 0,
            total_pages: 1,
            percent: 3, // would point into chapter one by percent alone
            updated_at: "2026-12-09T10:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,

            reopen_pending: false,
        };
        book.place_at_saved_progress(Some(&prog));
        assert_eq!(book.pages[book.current_page].chapter_index, 1);
    }

    #[test]
    fn nostos_selections_match_despite_quotes_and_paragraph_breaks() {
        let mut book = two_chapter_book_with_skipped_cover();
        let mut doc = (*book.document).clone();
        doc.chapters[1].paragraphs = vec![
            "Zarathustra said this to his heart, and went on.".into(),
            "Then he came to the town \u{2018}by the forest\u{2019}.".into(),
        ];
        book.document = Arc::new(doc);
        let books = vec![book];
        let id = books[0].id.clone();
        // Spans two paragraphs.
        assert_eq!(
            resolve_highlight_position(
                &books,
                &id,
                None,
                "Zarathustra said this to his heart, and went on.\nThen he came"
            ),
            (1, 0)
        );
        // Straight quotes and wrapping quote marks from Nostos.
        assert_eq!(
            resolve_highlight_position(
                &books,
                &id,
                None,
                "\"Then he came to the town 'by the forest'.\""
            ),
            (1, 1)
        );
    }

    #[test]
    fn locators_alone_place_pdf_pages_and_cfi_ranges() {
        let book = two_chapter_book_with_skipped_cover();
        assert_eq!(
            pdf_locator_page("{\"pageNumber\":274,\"rects\":[]}"),
            Some(274)
        );
        assert_eq!(
            locator_position(Some(&book), Some("epubcfi(/6/6!/4,/4/1:0,/4/1:5)")),
            (1, 1)
        );
        assert_eq!(
            locator_position(Some(&book), Some("epubcfi(/6/4!/4/2/1:0)")),
            (0, 0)
        );
        assert_eq!(locator_position(Some(&book), None), (0, 0));
    }

    #[test]
    fn reader_returns_to_library_when_the_open_book_is_removed() {
        let store = RuelleStore::open_in_memory().unwrap();
        for id in ["a", "b"] {
            store
                .upsert_book(&store::StoredBook {
                    id: id.into(),
                    title: id.to_uppercase(),
                    author: "X".into(),
                    format: "epub".into(),
                    file_path: Some(format!("/nonexistent/{id}.epub")),
                    file_sha256: id.into(),
                    file_size: 1,
                    cover_sha256: None,
                    shelf_tags: vec![],
                    reading_status: "reading".into(),
                    updated_at: "2026-12-09T00:00:00Z".into(),
                    deleted: false,
                    work_id: None,
                    has_file: true,
                })
                .unwrap();
        }
        let mut state = AppState::from_store(store, 1072, 1448).unwrap();
        let b = state.books.iter().position(|x| x.id == "b").unwrap();
        state.open_book(b);
        assert_eq!(state.screen, Screen::Reader);
        let mut gone = state
            .store
            .list_books()
            .unwrap()
            .into_iter()
            .find(|x| x.id == "b")
            .unwrap();
        gone.deleted = true;
        state.store.upsert_book(&gone).unwrap();
        state.reload_from_store().unwrap();
        assert!(
            state.books.iter().all(|x| x.id != "b"),
            "deleted books are hidden"
        );
        assert_eq!(state.screen, Screen::Library);
        assert!(state.status_banner.is_some());
    }

    #[test]
    fn font_round_trip_keeps_a_mid_paragraph_page() {
        let long: String = (0..4000).map(|i| format!("w{i} ")).collect();
        let doc = BookDocument::from_paragraphs(
            "T",
            "A",
            "One",
            vec!["intro".into(), long.trim().into(), "outro".into()],
        );
        let mut book = AppState::sample().books[0].clone();
        book.document = Arc::new(doc);
        let typo = TypographySettings::default();
        book.repaginate(1072, 1448, &typo);
        // A page in the middle of the long paragraph.
        let mid = book.total_pages / 2;
        assert_eq!(book.pages[mid].paragraphs[0].paragraph_index, 1);
        book.current_page = mid;
        let first_word = book.pages[mid].paragraphs[0]
            .text
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
        let mut bigger = typo.clone();
        bigger.increase_font();
        book.repaginate(1072, 1448, &bigger);
        book.repaginate(1072, 1448, &typo);
        assert!(
            book.current_page.abs_diff(mid) <= 1,
            "{} vs {mid}",
            book.current_page
        );
        let shown: Vec<&str> = book.pages[book.current_page]
            .paragraphs
            .iter()
            .flat_map(|p| p.text.split_whitespace())
            .collect();
        assert!(shown.contains(&first_word.as_str()) || book.current_page == mid);
    }

    #[test]
    fn old_typography_json_loads_and_rewrites_without_page_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("old.db");
        {
            let store = RuelleStore::open(&db).unwrap();
            store
                .set_kv(
                    "typography",
                    r#"{"font_size_px":52.0,"line_height":1.6,"margin_px":88,"typeface":"sans","full_refresh_interval":12,"night_mode":true,"footer_progress":"chapter","page_chrome":true}"#,
                )
                .unwrap();
        }
        let state = AppState::open(&db, 1072, 1448).unwrap();
        assert_eq!(state.typography.font_size_px, 52.0);
        assert_eq!(state.typography.margin_px, 88);
        assert_eq!(state.typography.full_refresh_interval, 12);
        assert!(state.typography.night_mode);
        assert_eq!(
            state.typography.footer_progress,
            FooterProgress::Off,
            "old page chrome migrates to the pure-page default"
        );
        assert!(state.legacy_page_chrome);
        let store = RuelleStore::open(&db).unwrap();
        let saved = store.get_kv("typography").unwrap().unwrap();
        assert!(!saved.contains("page_chrome"));
        assert!(saved.contains(r#""footer_progress":"off""#), "{saved}");
    }

    #[test]
    fn chapter_progress_handles_single_page_chapters_last_pages_and_empty_books() {
        let page = |i: usize, chapter: usize| RenderedPage {
            global_page_index: i,
            chapter_index: chapter,
            chapter_title: format!("Chapter {chapter}"),
            locator: format!("epubcfi(/6/{}!/4/2/1:0)", chapter * 2 + 2),
            paragraphs: Vec::new(),
        };
        let mut book = AppState::sample().books[0].clone();

        // Single-page chapter: 0 pages left, 100%.
        book.pages = Arc::new(vec![page(0, 0), page(1, 1)]);
        book.chapter_page_ranges = Arc::new(vec![(0, 0), (1, 1)]);
        book.total_pages = 2;
        book.current_page = 0;
        assert_eq!(book.chapter_progress(), (0, 100));
        assert_eq!(book.chapter_progress_at(1), Some((0, 1, 100)));

        // Three-page chapter: start, middle, and last page.
        book.pages = Arc::new(vec![page(0, 0), page(1, 0), page(2, 0)]);
        book.chapter_page_ranges = Arc::new(vec![(0, 2)]);
        book.total_pages = 3;
        book.current_page = 0;
        assert_eq!(book.chapter_progress(), (2, 0));
        assert_eq!(book.chapter_progress_at(1), Some((1, 3, 50)));
        book.current_page = 2;
        assert_eq!(book.chapter_progress(), (0, 100));
        assert_eq!(book.chapter_progress_at(2), Some((0, 3, 100)));
        assert_eq!(book.chapter_progress_at(5), None);

        // Empty or unchaptered PDF book (no rendered pages): safe fallback.
        book.pages = Arc::new(Vec::new());
        book.chapter_page_ranges = Arc::new(Vec::new());
        book.total_pages = 0;
        book.current_page = 0;
        assert_eq!(book.chapter_progress(), (0, 100));
        assert_eq!(book.chapter_progress_at(0), None);
        book.total_pages = 1;
        assert_eq!(book.chapter_progress(), (0, 100));
    }

    struct HalfWidthMeasure;
    impl LineMeasure for HalfWidthMeasure {
        fn wrap(
            &self,
            text: &str,
            _typeface: reader::Typeface,
            font_px: f32,
            max_w: f32,
        ) -> Vec<String> {
            let mut lines = Vec::new();
            let mut cur = String::new();
            for word in text.split_whitespace() {
                let candidate = if cur.is_empty() {
                    word.to_string()
                } else {
                    format!("{cur} {word}")
                };
                if candidate.chars().count() as f32 * font_px * 0.4 <= max_w || cur.is_empty() {
                    cur = candidate;
                } else {
                    lines.push(std::mem::take(&mut cur));
                    cur = word.to_string();
                }
            }
            if !cur.is_empty() {
                lines.push(cur);
            }
            lines
        }
    }

    #[test]
    fn legacy_chrome_progress_lands_on_the_same_text_after_update() {
        let para: String = (0..400).map(|i| format!("word{i} ")).collect::<String>() + "tail";
        let doc = BookDocument::from_paragraphs("T", "A", "One", vec![para.clone(), para]);
        let typo = TypographySettings::default();
        let measure = HalfWidthMeasure;
        let old_frame = legacy_chrome_page_frame(1448, 300, typo.font_size_px);
        let old_pages = Paginator::paginate_with(
            &doc,
            1072,
            1448,
            &typo,
            Some(Layout {
                measure: &measure,
                frame: old_frame,
            }),
        );
        assert!(old_pages.len() >= 4);
        let old_idx = old_pages.len() / 2;
        let old_first = old_pages[old_idx].paragraphs[0].clone();
        let old_words: Vec<&str> = old_first.text.split_whitespace().take(3).collect();

        let new_frame = PageFrame {
            first_baseline: 36.0 + typo.font_size_px,
            last_baseline: 1448.0 - 36.0,
            paragraph_gap: typo.font_size_px * 0.52,
        };
        let new_pages = Paginator::paginate_with(
            &doc,
            1072,
            1448,
            &typo,
            Some(Layout {
                measure: &measure,
                frame: new_frame,
            }),
        );
        let mut book = Book {
            work_id: None,
            has_file: true,
            id: "b-old".into(),
            title: "T".into(),
            author: "A".into(),
            format: BookFormat::Epub,
            file_path: None,
            file_size: 1,
            reading_status: "reading".into(),
            shelf_tags: vec![],
            percent: 0,
            current_page: 0,
            total_pages: 1,
            chapter_title: "One".into(),
            remote_percent: None,
            remote_locator: None,
            last_opened_at: "2026-12-06T12:00:00Z".into(),
            document: Arc::new(doc),
            pages: Arc::new(Vec::new()),
            chapter_page_ranges: Arc::new(Vec::new()),
            jump_back_page: None,
            loaded: true,
            saved_progress: None,
            reflow_anchor: None,
            open_failed: false,
            needs_download: false,
            pdf: None,
            pdf_view_mode: PdfViewMode::Text,
            pdf_zoom: PdfZoom::FitPage,
            pdf_part: 0,
            pdf_text_loaded: true,
            pdf_anchor: None,
        };
        book.repaginate(1072, 1448, &typo);
        book.pages = Arc::new(new_pages);
        book.total_pages = book.pages.len();
        let prog = StoredProgress {
            book_id: book.id.clone(),
            locator: old_pages[old_idx].locator.clone(),
            chapter_index: old_pages[old_idx].chapter_index,
            page_index: old_idx,
            total_pages: old_pages.len(),
            percent: (old_idx * 100 / (old_pages.len() - 1)) as u8,
            updated_at: "2026-12-06T12:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,

            reopen_pending: false,
        };
        assert!(book.place_at_legacy_progress(&prog, &old_pages));
        let shown = book
            .pages
            .iter()
            .flat_map(|p| p.paragraphs.iter())
            .find(|p| p.text.contains(&old_words.join(" ")));
        assert!(
            book.active_page()
                .unwrap()
                .paragraphs
                .iter()
                .any(|p| p.text.contains(&old_words.join(" "))),
            "new page {:?} should contain old first words {:?} (found anywhere: {:?})",
            book.active_page().unwrap().paragraphs,
            old_words,
            shown.map(|p| &p.text)
        );
        let _ = old_first;
    }

    #[test]
    fn saved_page_locator_lands_on_the_same_text_after_the_page_frame_changes() {
        let mut book = AppState::sample().books[0].clone();
        book.document = Arc::new(BookDocument::from_paragraphs(
            "T",
            "A",
            "One",
            vec!["a".repeat(400)],
        ));
        book.pages = Arc::new(vec![
            RenderedPage {
                global_page_index: 0,
                chapter_index: 0,
                chapter_title: "One".into(),
                locator: "epubcfi(/6/2!/4/2/1:0)".into(),
                paragraphs: vec![crate::reader::PageParagraph {
                    paragraph_index: 0,
                    start_char: 0,
                    text: "a".repeat(200),
                }],
            },
            RenderedPage {
                global_page_index: 1,
                chapter_index: 0,
                chapter_title: "One".into(),
                locator: "epubcfi(/6/2!/4/2/1:200)".into(),
                paragraphs: vec![crate::reader::PageParagraph {
                    paragraph_index: 0,
                    start_char: 200,
                    text: "a".repeat(200),
                }],
            },
        ]);
        book.total_pages = 2;
        book.current_page = 0;
        // Saved before the page frame grew: page 1 started at char 150.
        let saved = StoredProgress {
            book_id: book.id.clone(),
            locator: "epubcfi(/6/2!/4/2/1:150)".into(),
            chapter_index: 0,
            page_index: 1,
            total_pages: 3,
            percent: 50,
            updated_at: "2026-12-21T10:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,

            reopen_pending: false,
        };
        book.place_at_saved_progress(Some(&saved));
        assert_eq!(book.current_page, 0, "char 150 now lives on the first page");
        assert!(book.pages[0]
            .paragraphs
            .iter()
            .any(|p| { p.start_char <= 150 && 150 < p.start_char + p.text.chars().count() }));
    }

    #[test]
    fn sync_times_read_naturally() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-09T22:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let f = |r: &str| friendly_time(r, now);
        assert_eq!(f("2026-12-09T21:59:30Z"), "just now");
        assert_eq!(f("2026-12-09T21:48:00+00:00"), "12 min ago");
        assert_eq!(f("2026-12-09T18:55:18.798554489+00:00"), "3 h ago");
        assert_eq!(f("2026-12-08T20:00:00Z"), "yesterday");
        assert_eq!(f("2026-11-02T10:00:00Z"), "2 Nov");
        assert_eq!(f("2025-11-02T10:00:00Z"), "2 Nov 2025");
        assert_eq!(f("Never"), "Never");
    }

    #[allow(clippy::too_many_arguments)]
    fn seed_stored_book(
        store: &RuelleStore,
        id: &str,
        title: &str,
        format: &str,
        file_path: Option<&str>,
        work_id: Option<&str>,
        has_file: bool,
        updated_at: &str,
    ) {
        store
            .upsert_book(&StoredBook {
                id: id.into(),
                title: title.into(),
                author: "Author".into(),
                format: format.into(),
                file_path: file_path.map(str::to_string),
                file_sha256: format!("sha-{id}"),
                file_size: 1024,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "unread".into(),
                updated_at: updated_at.into(),
                deleted: false,
                work_id: work_id.map(str::to_string),
                has_file,
            })
            .unwrap();
    }

    fn seed_highlight(store: &RuelleStore, book_id: &str, content: &str, topics: Vec<String>) {
        store
            .create_annotation(NewAnnotation {
                book_id: book_id.into(),
                kind: NoteKind::Note,
                selected_text: Some("a line".into()),
                content: content.into(),
                highlight_colour: HighlightColour::Sage,
                cfi_range: None,
                source_anchor_kind: SourceAnchorKind::Unknown,
                source_anchor_value: None,
                context_before: None,
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: topics,
            })
            .unwrap();
    }

    #[test]
    fn old_server_books_without_work_id_are_each_their_own_work() {
        let store = RuelleStore::open_in_memory().unwrap();
        seed_stored_book(
            &store,
            "b-1",
            "Same Title",
            "epub",
            None,
            None,
            true,
            "2026-12-06T12:00:00Z",
        );
        seed_stored_book(
            &store,
            "b-2",
            "Same Title",
            "pdf",
            None,
            None,
            true,
            "2026-12-06T12:01:00Z",
        );
        let state = AppState::from_store(store, 1072, 1448).unwrap();
        let ids: Vec<&str> = state
            .library_entries()
            .into_iter()
            .map(|(_, b)| b.id.as_str())
            .collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"b-1") && ids.contains(&"b-2"));
        assert_eq!(state.filtered_books().len(), 2);
    }

    #[test]
    fn work_prefers_local_most_recent_then_local_then_epub_then_pdf() {
        let store = RuelleStore::open_in_memory().unwrap();
        seed_stored_book(
            &store,
            "w-local-old-pdf",
            "Local Recency",
            "pdf",
            Some("/non/old.pdf"),
            Some("w-local"),
            true,
            "2026-12-01T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "w-local-new-epub",
            "Local Recency",
            "epub",
            Some("/non/new.epub"),
            Some("w-local"),
            true,
            "2026-12-03T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "w-format-pdf",
            "Remote Format",
            "pdf",
            None,
            Some("w-format"),
            true,
            "2026-12-05T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "w-format-epub",
            "Remote Format",
            "epub",
            None,
            Some("w-format"),
            true,
            "2026-12-04T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "w-local-beats-remote-epub",
            "Local Beats Remote",
            "epub",
            None,
            Some("w-local-remote"),
            true,
            "2026-12-06T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "w-local-beats-remote-pdf",
            "Local Beats Remote",
            "pdf",
            Some("/non/only.pdf"),
            Some("w-local-remote"),
            true,
            "2026-11-01T10:00:00Z",
        );
        let state = AppState::from_store(store, 1072, 1448).unwrap();
        let shown = |title: &str| {
            state
                .library_entries()
                .into_iter()
                .find(|(_, b)| b.title == title)
                .map(|(_, b)| b.id.as_str())
        };
        assert_eq!(shown("Local Recency"), Some("w-local-new-epub"));
        assert_eq!(shown("Remote Format"), Some("w-format-epub"));
        assert_eq!(
            shown("Local Beats Remote"),
            Some("w-local-beats-remote-pdf")
        );
    }

    #[test]
    fn deleted_editions_do_not_appear_or_get_chosen() {
        let store = RuelleStore::open_in_memory().unwrap();
        seed_stored_book(
            &store,
            "b-keep",
            "Work",
            "epub",
            Some("/non/keep.epub"),
            Some("w-delete"),
            true,
            "2026-12-01T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "b-gone",
            "Work",
            "pdf",
            Some("/non/gone.pdf"),
            Some("w-delete"),
            true,
            "2026-12-05T10:00:00Z",
        );
        let mut gone = store.get_book("b-gone").unwrap().unwrap();
        gone.deleted = true;
        store.upsert_book(&gone).unwrap();
        let state = AppState::from_store(store, 1072, 1448).unwrap();
        let entries = state.library_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1.id, "b-keep");
        assert_eq!(state.editions_for_book("b-keep"), vec![entries[0].0]);
    }

    #[test]
    fn paper_only_works_stay_out_of_library_but_keep_notes_and_counts() {
        let store = RuelleStore::open_in_memory().unwrap();
        seed_stored_book(
            &store,
            "b-paper",
            "Paper Only",
            "pdf",
            None,
            Some("w-paper"),
            false,
            "2026-12-06T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "b-mixed-paper",
            "Mixed Work",
            "pdf",
            None,
            Some("w-mixed"),
            false,
            "2026-12-06T10:01:00Z",
        );
        seed_stored_book(
            &store,
            "b-mixed-epub",
            "Mixed Work",
            "epub",
            None,
            Some("w-mixed"),
            true,
            "2026-12-06T10:02:00Z",
        );
        let topic = store.ensure_topic("Memory", None, None).unwrap();
        seed_highlight(
            &store,
            "b-paper",
            "note on paper",
            vec![topic.topic_id.clone()],
        );
        seed_highlight(
            &store,
            "b-mixed-paper",
            "note on hidden edition",
            vec![topic.topic_id.clone()],
        );

        let mut state = AppState::from_store(store, 1072, 1448).unwrap();
        let entries = state.library_entries();
        assert_eq!(entries.len(), 1, "paper-only work hidden, mixed work shown");
        assert_eq!(entries[0].1.id, "b-mixed-epub");
        assert_eq!(state.highlights_for_entry(entries[0].0), 1);
        assert_eq!(
            state.filtered_notes().len(),
            2,
            "notes from hidden editions stay"
        );
        assert_eq!(state.highlights_for_topic(&topic.topic_id), 2);
        assert_eq!(state.book_title("b-paper"), "Paper Only");

        state.library_filter = LibraryFilter::Highlights;
        let highlighted: Vec<&str> = state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.id.as_str())
            .collect();
        assert_eq!(highlighted, vec!["b-mixed-epub"]);
    }

    #[test]
    fn edition_choice_is_remembered_for_the_work() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        {
            let store = RuelleStore::open(&db).unwrap();
            seed_stored_book(
                &store,
                "b-pdf",
                "Work",
                "pdf",
                Some("/non/work.pdf"),
                Some("w-choice"),
                true,
                "2026-12-05T10:00:00Z",
            );
            seed_stored_book(
                &store,
                "b-epub",
                "Work",
                "epub",
                Some("/non/work.epub"),
                Some("w-choice"),
                true,
                "2026-12-01T10:00:00Z",
            );
            let mut state = AppState::from_store(store, 1072, 1448).unwrap();
            assert_eq!(state.library_entries()[0].1.id, "b-pdf");
            assert!(state.select_edition("b-epub"));
            assert_eq!(state.library_entries()[0].1.id, "b-epub");
        }
        let reopened = AppState::open(&db, 1072, 1448).unwrap();
        assert_eq!(reopened.library_entries()[0].1.id, "b-epub");
        assert_eq!(reopened.editions_for_book("b-epub").len(), 2);
    }

    #[test]
    fn library_filters_search_sort_and_continue_use_one_entry_per_work() {
        let store = RuelleStore::open_in_memory().unwrap();
        seed_stored_book(
            &store,
            "b-work-pdf",
            "Zeta",
            "pdf",
            Some("/non/zeta.pdf"),
            Some("w-zeta"),
            true,
            "2026-12-02T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "b-work-epub",
            "Zeta",
            "epub",
            None,
            Some("w-zeta"),
            true,
            "2026-12-03T10:00:00Z",
        );
        seed_stored_book(
            &store,
            "b-alpha",
            "Alpha",
            "epub",
            None,
            None,
            true,
            "2026-12-01T10:00:00Z",
        );
        store
            .save_progress(&StoredProgress {
                book_id: "b-work-pdf".into(),
                locator: "pdf:3".into(),
                chapter_index: 0,
                page_index: 2,
                total_pages: 10,
                percent: 30,
                updated_at: "2026-12-02T10:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: false,

                reopen_pending: false,
            })
            .unwrap();
        let mut state = AppState::from_store(store, 1072, 1448).unwrap();
        // Local PDF is preferred for this work over the newer remote EPUB.
        assert_eq!(state.library_entries().len(), 2);

        state.library_search_query = "zeta".into();
        let found = state.filtered_books();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.id, "b-work-pdf");
        state.library_search_query.clear();

        state.library_sort = LibrarySort::Title;
        let titles: Vec<&str> = state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.title.as_str())
            .collect();
        assert_eq!(titles, vec!["Alpha", "Zeta"]);

        state.library_filter = LibraryFilter::Reading;
        let reading: Vec<&str> = state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.id.as_str())
            .collect();
        assert_eq!(reading, vec!["b-work-pdf"]);

        state.library_filter = LibraryFilter::Unread;
        let unread: Vec<&str> = state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.id.as_str())
            .collect();
        assert_eq!(unread, vec!["b-alpha"]);

        // Active book without progress falls back to the work in progress.
        state.library_filter = LibraryFilter::All;
        let alpha_idx = state.books.iter().position(|b| b.id == "b-alpha").unwrap();
        state.active_book_index = alpha_idx;
        let hero_idx = state.continue_reading_book().unwrap();
        assert_eq!(state.books[hero_idx].id, "b-work-pdf");
    }

    #[test]
    fn sleep_screen_uses_the_same_book_as_continue_reading() {
        let mut state = AppState::sample();
        // The most recently opened book is finished; Continue reading still
        // points at the work in progress (Meditations).
        let finished = state
            .books
            .iter()
            .position(|b| b.is_finished())
            .expect("finished sample book");
        state.screen = Screen::Library;
        state.active_book_index = finished;
        state.books[finished].last_opened_at = "2026-12-06T23:00:00Z".into();
        let continue_idx = state
            .continue_reading_book()
            .expect("continue reading book");
        let sleep_book = state.sleep_screen_book().expect("sleep book");
        assert_eq!(sleep_book.id, state.books[continue_idx].id);
        assert_ne!(sleep_book.id, state.books[finished].id);
    }

    #[test]
    fn sync_step_results_use_plain_words_and_keep_the_fixed_order() {
        let summary = SyncSummaryDto {
            topics_pushed: 1,
            topics_pulled: 2,
            topics_remapped: 1,
            annotations_pushed: 3,
            annotations_pulled: 12,
            progress_pushed: 0,
            progress_pulled: 0,
            books_updated: 0,
            books_downloaded: 2,
            books_skipped_space: 0,
            books_failed: 0,
            cancelled: false,
            low_space_notice: None,
            steps: Vec::new(),
        };
        let results = sync_step_results(&summary);
        assert_eq!(results.len(), SYNC_STEP_LABELS.len());
        assert_eq!(results[0], "Connected");
        assert_eq!(results[1], "Nothing new");
        assert_eq!(results[2], "1 topic sent, 2 received");
        assert_eq!(results[3], "3 notes sent, 12 received");
        assert_eq!(results[4], "Nothing new");
        assert_eq!(results[5], "2 books downloaded");
        assert_eq!(results[6], "Off");
        for text in &results {
            for forbidden in ["pushed", "pulled", "remapped", "will retry"] {
                assert!(!text.contains(forbidden), "{text} contains {forbidden}");
            }
        }
    }

    #[test]
    fn removing_several_books_waits_for_confirmation_and_keeps_unsynced_changes() {
        let mut state = AppState::sample();
        state.screen = Screen::Storage;
        // Make two books finished and downloaded, with unsynced highlight and
        // progress on one of them.
        for idx in [1, 2] {
            state.books[idx].reading_status = "finished".into();
            state.books[idx].percent = 100;
        }
        let book_id = state.books[1].id.clone();
        state.add_highlight(
            book_id.clone(),
            (0, 0),
            "kept".into(),
            "kept note".into(),
            HighlightColour::Sage,
            vec![],
        );
        state
            .store
            .save_progress(&StoredProgress {
                book_id: book_id.clone(),
                locator: "epubcfi(/6/2!/4/2)".into(),
                chapter_index: 0,
                page_index: 0,
                total_pages: 1,
                percent: 100,
                updated_at: "2026-12-06T12:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: true,

                reopen_pending: false,
            })
            .unwrap();
        let ids = vec![state.books[1].id.clone(), state.books[2].id.clone()];
        let bytes: u64 = state.books[1].file_size + state.books[2].file_size;
        assert_eq!(state.request_remove_downloads(&ids), None);
        let pending = state.pending_removal.clone().expect("confirmation");
        assert_eq!(pending.count(), 2);
        assert_eq!(pending.bytes_freed, bytes);
        assert!(state.books[1].is_downloaded() && state.books[2].is_downloaded());

        // Cancel leaves them on the device.
        state.cancel_pending_removal();
        assert!(state.pending_removal.is_none());
        assert!(state.books[1].is_downloaded());

        // Confirm removes them, marks the store, and keeps notes/progress.
        assert_eq!(state.request_remove_downloads(&ids), None);
        assert_eq!(state.confirm_pending_removal(), 2);
        assert!(state.pending_removal.is_none());
        assert!(state.books[1].needs_download && state.books[2].needs_download);
        assert!(state.store.is_book_removed_from_device(&book_id).unwrap());
        let annotations = state.store.list_annotations_for_book(&book_id).unwrap();
        assert!(annotations.iter().any(|a| a.content.contains("kept note")));
        let progress = state.store.get_progress(&book_id).unwrap().unwrap();
        assert_eq!(progress.percent, 100);
        assert!(progress.dirty, "unsynced progress is kept");

        // An open book is never removed.
        state.screen = Screen::Reader;
        state.active_book_index = 3;
        let open_id = state.books[3].id.clone();
        assert_eq!(
            state.remove_downloaded_books(std::slice::from_ref(&open_id)),
            0
        );
        assert!(state.books[3].is_downloaded());
    }

    fn lookup_test_state(started_page: Option<usize>) -> AppState {
        let mut state = AppState::sample();
        state.screen = Screen::Library;
        state.books[0].remote_percent = None;
        let paragraphs: Vec<String> = (0..90)
            .map(|i| {
                format!(
                    "Lookup paragraph {i}: the reader turns pages without ever losing the saved place in this book."
                )
            })
            .collect();
        let doc =
            BookDocument::from_paragraphs("Meditations", "Marcus Aurelius", "Book IV", paragraphs);
        let typo = state.typography.clone();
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
        assert!(total >= 12, "fixture needs enough pages, got {total}");
        let book_id = state.books[0].id.clone();
        match started_page {
            Some(page) => {
                let page = page.min(total - 1);
                let p = state.books[0].pages[page].clone();
                let percent = ((page * 100) / (total - 1)).min(100) as u8;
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
                let book = &mut state.books[0];
                book.current_page = page;
                book.percent = percent;
                book.chapter_title = p.chapter_title;
                book.saved_progress = Some(prog);
                book.reading_status = "reading".into();
                state
                    .store
                    .set_book_status_only(&book_id, "reading")
                    .unwrap();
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
                book.chapter_title = book
                    .pages
                    .first()
                    .map(|p| p.chapter_title.clone())
                    .unwrap_or_default();
            }
        }
        state
    }

    fn mark_book_finished(state: &mut AppState, page: usize) {
        let book_id = state.books[0].id.clone();
        let total = state.books[0].total_pages;
        let p = state.books[0].pages[page].clone();
        let prog = StoredProgress {
            book_id: book_id.clone(),
            locator: p.locator,
            chapter_index: p.chapter_index,
            page_index: page.min(total - 1),
            total_pages: total,
            percent: 100,
            updated_at: "2026-12-21T10:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,
            reopen_pending: false,
        };
        state.store.save_progress(&prog).unwrap();
        state
            .store
            .set_book_status_only(&book_id, "finished")
            .unwrap();
        let book = &mut state.books[0];
        book.current_page = page.min(total - 1);
        book.percent = 100;
        book.saved_progress = Some(prog);
        book.reading_status = "finished".into();
        book.chapter_title = p.chapter_title;
    }

    #[test]
    fn lookup_jumps_preserve_the_saved_place_and_write_zero_progress() {
        let mut state = lookup_test_state(Some(5));
        state.open_book(0);
        assert!(
            !state.lookup.active,
            "direct library open is normal reading"
        );
        assert_eq!(state.books[0].current_page, 5);
        let book_id = state.books[0].id.clone();
        let saved = state.store.get_progress(&book_id).unwrap().unwrap();
        assert!(!saved.dirty);

        // An in-reader jump captures the saved place and enters lookup.
        assert!(state.jump_to_page(9));
        assert!(state.lookup.active);
        assert_eq!(state.lookup.saved_page, Some(5));
        assert_eq!(state.lookup.saved_place.as_ref().unwrap().page_index, 5);
        // Local state is off the saved page, but SQLite and dirty rows stay put.
        assert_eq!(state.books[0].current_page, 9);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());

        // Single-page turns during lookup also write nothing.
        assert!(state.next_page());
        assert_eq!(state.books[0].current_page, 10);
        assert!(state.prev_page());
        assert_eq!(state.books[0].current_page, 9);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());

        // Subsequent jumps keep the ORIGINAL saved place.
        assert!(state.jump_to_page(12));
        assert!(state.lookup.active);
        assert_eq!(state.lookup.saved_page, Some(5));
        assert_eq!(state.lookup.saved_place.as_ref().unwrap().page_index, 5);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);

        // Go back restores the exact saved place with zero writes.
        assert!(state.lookup_go_back());
        assert!(!state.lookup.active);
        assert_eq!(state.books[0].current_page, 5);
        assert_eq!(state.books[0].percent, saved.percent);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());
    }

    #[test]
    fn lookup_auto_returns_on_single_page_turn_but_not_on_jumps() {
        let mut state = lookup_test_state(Some(5));
        state.open_book(0);
        assert!(state.jump_to_page(7));
        assert!(state.lookup.active);
        // A jump landing on the saved page keeps lookup active.
        assert!(state.jump_to_page(5));
        assert!(state.lookup.active);
        // Normal page turns back to the saved page quietly exit lookup.
        assert!(state.next_page());
        assert_eq!(state.books[0].current_page, 6);
        assert!(state.lookup.active);
        assert!(state.prev_page());
        assert_eq!(state.books[0].current_page, 5);
        assert!(!state.lookup.active);
        assert_eq!(
            state.books[0].percent,
            state.books[0].saved_progress.as_ref().unwrap().percent
        );
        let book_id = state.books[0].id.clone();
        assert!(state.store.dirty_progress().unwrap().is_empty());
        assert_eq!(
            state
                .store
                .get_progress(&book_id)
                .unwrap()
                .unwrap()
                .page_index,
            5
        );
    }

    #[test]
    fn read_from_here_commits_place_and_undo_restores_it() {
        let mut state = lookup_test_state(Some(5));
        state.open_book(0);
        let book_id = state.books[0].id.clone();
        let saved = state.store.get_progress(&book_id).unwrap().unwrap();

        assert!(state.jump_to_page(10));
        assert!(state.lookup.active);
        assert!(state.lookup_read_from_here());
        assert!(!state.lookup.active);
        assert!(state.lookup.place_moved_undo.is_some());
        let committed = state.store.get_progress(&book_id).unwrap().unwrap();
        assert_eq!(committed.page_index, 10);
        assert_eq!(committed.locator, state.books[0].pages[10].locator);
        assert!(committed.dirty);
        assert!(!committed.reopen_pending);
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "reading"
        );

        // Undo writes the previous saved place back to SQLite.
        assert!(state.place_moved_undo());
        assert!(state.lookup.place_moved_undo.is_none());
        let undone = state.store.get_progress(&book_id).unwrap().unwrap();
        assert_eq!(undone.page_index, saved.page_index);
        assert_eq!(undone.locator, saved.locator);
        assert_eq!(undone.percent, saved.percent);
        assert!(undone.dirty);
        assert_eq!(state.books[0].current_page, saved.page_index);
        assert_eq!(state.books[0].percent, saved.percent);

        // Any normal page turn clears the temporary Undo state.
        assert!(state.jump_to_page(10));
        assert!(state.lookup.active);
        assert!(state.lookup_read_from_here());
        assert!(state.lookup.place_moved_undo.is_some());
        assert!(state.next_page());
        assert!(state.lookup.place_moved_undo.is_none());
        assert_eq!(
            state
                .store
                .get_progress(&book_id)
                .unwrap()
                .unwrap()
                .page_index,
            11
        );
    }

    #[test]
    fn finished_book_stays_finished_in_lookup_and_read_again_confirms() {
        let mut state = lookup_test_state(Some(5));
        mark_book_finished(&mut state, 5);
        let book_id = state.books[0].id.clone();
        state.open_book(0);
        assert!(state.lookup.active);
        assert!(state.lookup.finished);
        assert_eq!(state.lookup.saved_page, Some(5));
        let saved = state.store.get_progress(&book_id).unwrap().unwrap();
        assert!(!saved.dirty);
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "finished",
            "opening a finished book must not dirty or alter its status"
        );

        // Page turns and jumps keep finished lookup and write zero progress.
        assert!(state.next_page());
        assert!(state.jump_to_page(10));
        assert!(state.lookup.active && state.lookup.finished);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "finished"
        );

        // Sleeping restores the saved page while keeping finished lookup active across wake.
        state.leave_reader_for_sleep();
        assert!(state.lookup.active && state.lookup.finished);
        assert_eq!(state.books[0].current_page, 5);
        assert!(state.next_page());
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());
        assert_eq!(state.books[0].reading_status, "finished");
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());

        // Reopening enters finished lookup again.
        state.open_book(0);
        assert!(state.lookup.active && state.lookup.finished);
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "finished"
        );
        assert!(!state.store.get_progress(&book_id).unwrap().unwrap().dirty);

        // Read again asks for confirmation; Cancel changes nothing.
        assert!(state.jump_to_page(10));
        assert!(state.lookup_request_read_again());
        assert!(state.lookup.confirm_read_again);
        assert!(state.lookup_cancel_read_again());
        assert!(!state.lookup.confirm_read_again);
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "finished"
        );
        assert!(state
            .store
            .dirty_progress()
            .unwrap()
            .iter()
            .all(|p| p.book_id != book_id));

        // Confirming Read again clears finished and marks reopen_pending.
        assert!(state.lookup_request_read_again());
        assert!(state.lookup_confirm_read_again());
        assert!(!state.lookup.active);
        assert_eq!(state.books[0].reading_status, "reading");
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "reading"
        );
        let reopened = state.store.get_progress(&book_id).unwrap().unwrap();
        assert_eq!(reopened.page_index, 10);
        assert_eq!(reopened.locator, state.books[0].pages[10].locator);
        assert!(reopened.dirty);
        assert!(reopened.reopen_pending);
        assert!(state
            .store
            .dirty_progress()
            .unwrap()
            .iter()
            .any(|p| { p.book_id == book_id && p.reopen_pending }));
    }

    #[test]
    fn sustained_lookup_stores_a_once_only_resume_offer() {
        let mut state = lookup_test_state(Some(5));
        state.open_book(0);
        let book_id = state.books[0].id.clone();
        let saved = state.store.get_progress(&book_id).unwrap().unwrap();
        assert!(state.jump_to_page(8));
        for expected in 9..=13 {
            assert!(state.next_page());
            assert_eq!(state.books[0].current_page, expected);
        }
        assert!(state.lookup.active);
        assert!(state.lookup.emphasize_read_from_here);
        assert_eq!(state.lookup.consecutive_turns, 5);
        assert!(state.store.dirty_progress().unwrap().is_empty());

        // Closing without acting restores the saved place and keeps the offer.
        state.close_active_book();
        assert!(!state.lookup.active);
        assert_eq!(state.books[0].current_page, 5);
        assert_eq!(state.books[0].percent, saved.percent);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());
        let key = format!("lookup_resume_offer:{book_id}");
        assert!(state.store.get_kv(&key).unwrap().is_some());

        // Next open shows it once and consumes the local KV entry.
        state.open_book(0);
        assert_eq!(state.books[0].current_page, 5);
        let offer = state.lookup.resume_offer.clone().expect("resume offer");
        assert_eq!(offer.page_index, 13);
        assert!(!state.lookup.active);
        assert!(state.store.get_kv(&key).unwrap().is_none());
        assert!(state.store.dirty_progress().unwrap().is_empty());

        // Continue enters lookup at the offered page, still not moving place.
        assert!(state.resume_offer_continue());
        assert!(state.lookup.active);
        assert_eq!(state.books[0].current_page, 13);
        assert_eq!(state.lookup.saved_page, Some(5));
        let during = state.store.get_progress(&book_id).unwrap().unwrap();
        assert_eq!(during.page_index, saved.page_index);
        assert_eq!(during.locator, saved.locator);
        assert_eq!(during.percent, saved.percent);
        assert!(!during.dirty);
        assert!(!during.reopen_pending);
        assert!(state.store.dirty_progress().unwrap().is_empty());
        assert!(state.lookup_go_back());
        assert_eq!(state.books[0].current_page, 5);

        // Dismiss clears another offer without moving the saved place.
        state
            .store
            .set_lookup_resume_offer(&LookupResumeOffer {
                book_id: book_id.clone(),
                page_index: 11,
                percent: 50,
                locator: None,
            })
            .unwrap();
        state.open_book(0);
        assert!(state.lookup.resume_offer.is_some());
        assert_eq!(state.books[0].current_page, 5);
        assert!(state.resume_offer_dismiss());
        assert!(state.lookup.resume_offer.is_none());
        assert!(!state.lookup.active);
        assert_eq!(state.books[0].current_page, 5);
        state.open_book(0);
        assert!(state.lookup.resume_offer.is_none(), "offer is once-only");
    }

    #[test]
    fn reference_open_lookup_handles_started_and_unstarted_books() {
        // Started book: opening a highlight from Notes preserves 5 / 56 %.
        let mut state = lookup_test_state(Some(5));
        let book_id = state.books[0].id.clone();
        let saved = state.store.get_progress(&book_id).unwrap().unwrap();
        let para_idx = state.books[0].document.chapters[0].paragraphs.len() - 1;
        let para = state.books[0].document.chapters[0].paragraphs[para_idx].clone();
        let hl_idx = state.add_highlight(
            book_id.clone(),
            (0, para_idx),
            para,
            String::new(),
            HighlightColour::Sage,
            vec![],
        );
        state.annotation_sheet_open = false;
        state.screen = Screen::Notes;
        assert!(state.open_highlight(hl_idx));
        assert!(state.lookup.active);
        assert!(!state.lookup.finished);
        assert_eq!(state.lookup.saved_page, Some(5));
        assert_eq!(state.lookup.saved_place.as_ref().unwrap().page_index, 5);
        assert!(state.books[0].current_page > 5);
        assert_eq!(state.store.get_progress(&book_id).unwrap().unwrap(), saved);
        assert!(state.store.dirty_progress().unwrap().is_empty());
        assert!(state.lookup_go_back());
        assert_eq!(state.books[0].current_page, 5);

        // Unstarted book: lookup has no saved place and writes zero rows.
        let mut state = lookup_test_state(None);
        let book_id = state.books[0].id.clone();
        let para_idx = state.books[0].document.chapters[0].paragraphs.len() - 1;
        let para = state.books[0].document.chapters[0].paragraphs[para_idx].clone();
        let hl_idx = state.add_highlight(
            book_id.clone(),
            (0, para_idx),
            para,
            String::new(),
            HighlightColour::Sage,
            vec![],
        );
        state.annotation_sheet_open = false;
        state.screen = Screen::Library;
        assert!(state.open_highlight(hl_idx));
        assert!(state.lookup.active);
        assert!(state.lookup.saved_place.is_none());
        assert!(state.lookup.saved_page.is_none());
        assert_eq!(state.books[0].percent, 0);
        assert!(state.store.get_progress(&book_id).unwrap().is_none());
        assert!(state.store.dirty_progress().unwrap().is_empty());
        assert!(state.lookup_go_back());
        assert!(!state.lookup.active);
        assert_eq!(state.books[0].current_page, 0);
        assert!(state.store.get_progress(&book_id).unwrap().is_none());

        // Unstarted book opened directly from Library: jumps are normal reading.
        let mut state = lookup_test_state(None);
        let book_id = state.books[0].id.clone();
        state.open_book(0);
        assert!(state.jump_to_page(5));
        assert!(!state.lookup.active);
        let saved = state.store.get_progress(&book_id).unwrap().unwrap();
        assert_eq!(saved.page_index, 5);
        assert!(saved.dirty);
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "reading"
        );
    }

    #[test]
    fn touch_book_opened_never_marks_finished_or_started_progress_dirty() {
        let mut state = lookup_test_state(Some(5));
        let book_id = state.books[0].id.clone();
        state.store.touch_book_opened(&book_id).unwrap();
        let prog = state.store.get_progress(&book_id).unwrap().unwrap();
        assert!(!prog.dirty);
        assert!(!prog.reopen_pending);
        assert!(state.store.dirty_progress().unwrap().is_empty());

        mark_book_finished(&mut state, 5);
        state.store.touch_book_opened(&book_id).unwrap();
        let prog = state.store.get_progress(&book_id).unwrap().unwrap();
        assert!(!prog.dirty);
        assert!(!prog.reopen_pending);
        assert_eq!(
            state
                .store
                .get_book(&book_id)
                .unwrap()
                .unwrap()
                .reading_status,
            "finished"
        );
        assert!(state.store.dirty_progress().unwrap().is_empty());
    }
}
