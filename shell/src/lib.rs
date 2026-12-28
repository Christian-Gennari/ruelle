//! Ruelle OS e-ink UI shell.
//!
//! Pure-Rust vector + typography renderer (`tiny-skia` + `ab_glyph`) that runs
//! identically against `ruelle-sim` on Linux and against real Kobo framebuffers.
//! Zero network I/O lives in this crate (all sync happens via `ruelled`).

pub mod draw;
mod screens;
mod ui;

pub use draw::{draw_ruelle_mark, FontPack};

use ruelle_core::reader::Typeface;
use ruelle_core::text_edit::{CaretMove, TextEdit};
use ruelle_core::{
    AppState, DisplayTab, FooterProgress, LibraryFilter, LibrarySort, NotesFilter, PdfViewMode,
    PdfZoom, Screen, SettingsTab, WifiEditField,
};
use ruelle_platform::{Display, DisplaySpec, HardwareButton, InputEvent, Rect, RefreshMode};
use ruelle_protocol::{HighlightColour, SyncReason};
use std::time::Instant;
use tiny_skia::Pixmap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenLibrary,
    OpenPair,
    OpenTopics,
    OpenTopicDetail(String),
    OpenSync,
    OpenSettings,
    OpenWifi,
    ScanWifi,
    SelectWifiNetwork(usize),
    EditWifiField(WifiEditField),
    ConnectWifi,
    OpenBook(usize),
    SetLibraryFilter(LibraryFilter),
    CycleLibrarySort,
    SetLibrarySort(LibrarySort),
    ToggleLibrarySearch,
    CloseLibrarySearch,
    ClearLibrarySearch,
    ToggleLibrarySearchKeyboard,
    LibraryPrevPage,
    LibraryNextPage,
    FilterKind(Option<usize>),
    TopicsPrevPage,
    TopicsNextPage,
    TopicDetailPrevPage,
    TopicDetailNextPage,
    OpenNotes,
    SetNotesFilter(NotesFilter),
    NotesPrevPage,
    NotesNextPage,
    NextPage,
    PrevPage,
    ToggleReaderOverlay,
    CloseReaderOverlay,
    CloseReaderModal,
    ScrubberPreview(usize),
    ConfirmScrubberJump,
    OpenGoToPage,
    CloseGoToPage,
    GoToPageDigit(char),
    GoToPageBackspace,
    ConfirmGoToPage,
    JumpBack,
    DismissJumpBack,
    LookupGoBack,
    LookupReadFromHere,
    LookupReadAgain,
    LookupConfirmReadAgain,
    LookupCancelReadAgain,
    PlaceMovedUndo,
    DismissPlaceMovedUndo,
    ResumeOfferContinue,
    ResumeOfferDismiss,
    ToggleToc,
    TocPrevPage,
    TocNextPage,
    HighlightsPrevPage,
    HighlightsNextPage,
    JumpToChapter(usize),
    FollowLink {
        chapter_index: usize,
        paragraph_index: usize,
        char_offset: usize,
    },
    ToggleTypography,
    FontLarger,
    FontSmaller,
    CycleMargin,
    CycleLineHeight,
    ToggleTypeface,
    SetTypeface(Typeface),
    SetFullRefreshInterval(u32),
    CycleFullRefreshInterval,
    SetFooterProgress(FooterProgress),
    SetNightMode(bool),
    ToggleNightMode,
    SetDisplayTab(DisplayTab),
    SetSettingsTab(SettingsTab),
    SetPdfViewMode(PdfViewMode),
    SetPdfZoom(PdfZoom),
    SetFontSizeStop(usize),
    SetLineHeightStop(usize),
    SetMarginStop(usize),
    SetBrightness(u8),
    SetWarmth(u8),
    /// Long-press on a library book: Not started / Reading / Finished.
    OpenStatusMenu(usize),
    CloseStatusMenu,
    SetReadingStatus(usize, &'static str),
    /// Choose which edition of a work is shown and remembered.
    SelectEdition(String),
    ToggleHighlightsPanel,
    OpenHighlight(usize),
    HighlightParagraph(usize),
    CloseAnnotationSheet,
    /// Look up the active single-word highlight offline and open the Definition sheet.
    DefineActiveWord,
    /// Save the pending word highlight shown in the open Definition sheet.
    HighlightDefinitionWord,
    CloseDefinition,
    DefinitionPrevPage,
    DefinitionNextPage,
    SelectPen(HighlightColour),
    DeleteActiveHighlight,
    OpenTopicPicker,
    ToggleTopicOnActive(String),
    CreateSearchedTopic(Option<String>),
    CloseTopicPicker,
    OpenNoteComposer,
    KeyChar(char),
    KeyBackspace,
    ToggleShift,
    ToggleSymbols,
    KeyWikilinkPrefix,
    CaretLeft,
    CaretRight,
    /// Hold on Delete: remove the word before the caret.
    KeyDeleteWord,
    /// Hold on an arrow key: move the caret by one word.
    CaretWordLeft,
    CaretWordRight,
    /// Long press on a letter key: show its accented letters.
    ShowAccents(char),
    DismissAccents,
    InsertWikilink(String),
    CommitNote,
    CancelNote,
    JumpToRemoteProgress,
    DismissRemoteProgress,
    ToggleAutoSyncProgress,
    ToggleSleepScreenMode,
    FrontlightDelta(i8),
    WarmthDelta(i8),
    ExportMarkdown,
    ConnectUsb,
    CheckForUpdate,
    InstallUpdate,
    ReindexBooks,
    TogglePairUrlEdit,
    StartPair,
    PollPair,
    UnpairNostos,
    DismissStatusBanner,
    ArmRevertToNickel,
    ConfirmRevertToNickel,
    CancelRevertToNickel,
    RunSyncNow,
    CancelSync,
    OpenStorage,
    ToggleDownloadPolicy,
    ToggleStorageSelect(String),
    RemoveSelectedDownloads,
    RemoveFinishedDownloads,
    ConfirmRemoveDownloads,
    CancelRemoveDownloads,
    StoragePrevPage,
    StorageNextPage,
    OpenBookSearch,
    CloseBookSearch,
    ClearBookSearch,
    ToggleBookSearchKeyboard,
    BookSearchPrevPage,
    BookSearchNextPage,
    SelectBookSearchHit(usize),
    HighlightSpan {
        chapter_index: usize,
        paragraph_index: usize,
        start_char: usize,
        end_char: usize,
    },
    StartWordSelection,
    CancelWordSelection,
    CommitWordSelection,
    SelectWholeParagraph,
    /// Absorbs taps inside an open panel without dismissing it or turning pages.
    Noop,
}

#[derive(Debug, Clone)]
struct HitZone {
    /// Touch area, at least the minimum tap size.
    rect: Rect,
    /// Area the screen asked for, before it was enlarged.
    drawn: Rect,
    action: Action,
}

#[derive(Debug, Clone, Copy)]
pub struct WordBox {
    pub rect: Rect,
    pub chapter_index: usize,
    pub paragraph_index: usize,
    pub start_char: usize,
    pub end_char: usize,
}

/// Sliders in the reader's Display sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SliderKind {
    FontSize,
    Brightness,
    Warmth,
}

/// Geometry of one slider: the visual track, its generous touch rect and the
/// row rectangle refreshed with FastMono while dragging.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SliderZone {
    pub kind: SliderKind,
    pub track_x: f32,
    pub track_w: f32,
    pub touch: Rect,
    pub row: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WordSelection {
    pub chapter_index: usize,
    pub paragraph_index: usize,
    pub anchor_start: usize,
    pub anchor_end: usize,
    pub focus_start: usize,
    pub focus_end: usize,
    /// True during long-press+drag; false during tap-start / tap-end selection.
    pub dragged: bool,
}

impl WordSelection {
    pub(crate) fn char_range(&self) -> (usize, usize) {
        (
            self.anchor_start.min(self.focus_start),
            self.anchor_end.max(self.focus_end),
        )
    }
}

/// Side-effect signals emitted by `Shell` for the outer platform/daemon loop
/// (e.g., asking `ruelled` over local IPC to run sync, pair, mount USB, export
/// Markdown, or revert safely to stock Kobo Nickel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellSignal {
    /// `BookClosed` only sends progress and notes; `Manual` also downloads.
    RequestSync {
        reason: SyncReason,
    },
    RequestCancelSync,
    RequestStartPair {
        server_url: String,
        device_name: String,
    },
    RequestPollPair {
        server_url: String,
        pair_id: String,
    },
    RequestUnpair,
    /// Download one Nostos book that is not on the Kobo yet, then open it.
    RequestDownloadBook {
        book_id: String,
    },
    RequestUsbConnect,
    RequestCheckUpdate,
    RequestInstallUpdate {
        version: String,
    },
    RequestReindexBooks,
    RequestExportMarkdown,
    RequestRevertToNickel,
    RequestWifiListSaved,
    RequestWifiScan,
    RequestWifiConnect {
        ssid: String,
        password: String,
    },
    FrontlightChanged {
        brightness: u8,
        warmth: u8,
    },
}

/// Physical DPI scaling metrics referenced to a 300 PPI Kobo panel
/// (`1 pt = 4.167 px`, `1 mm = 11.811 px` at 300 PPI).
///
/// Scales cleanly to 300 PPI (Clara BW/Colour, Libra 2/Colour, Sage),
/// 227 PPI (Elipsa 2E), and 212 PPI (Nia) so typography and touch targets
/// preserve real-world physical size across every Kobo screen.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Metrics {
    scale: f32,
}

impl Metrics {
    fn for_dpi(dpi: u16) -> Self {
        Self {
            scale: dpi.clamp(160, 400) as f32 / 300.0,
        }
    }

    /// Physical pixel dimension converted from a 300-PPI reference layout pixel.
    #[inline]
    pub(crate) fn px(self, ref_300: f32) -> f32 {
        (ref_300 * self.scale).round()
    }

    /// Physical font size converted from a 300-PPI reference pixel size.
    #[inline]
    pub(crate) fn sp(self, ref_300: f32) -> f32 {
        ref_300 * self.scale
    }

    /// Screen horizontal margin: ~5.2% of display width, at least 44 reference px.
    #[inline]
    pub(crate) fn margin(self, width: f32) -> f32 {
        (width * 0.052).round().max(self.px(44.0))
    }

    /// Standard e-ink QWERTY keyboard height (four 108 px key rows).
    #[inline]
    pub(crate) fn keyboard_h(self) -> f32 {
        self.px(480.0)
    }
}

/// Bounding box of the pixels that differ between two RGBA frames, padded a
/// little so anti-aliased glyph edges are always inside the refreshed area.
/// `None` when the frames are identical.
fn changed_rect(old: &[u8], new: &[u8], width: u32, height: u32) -> Option<Rect> {
    let row = width as usize * 4;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (y, (a, b)) in old.chunks_exact(row).zip(new.chunks_exact(row)).enumerate() {
        if a == b {
            continue;
        }
        let first = a.iter().zip(b).position(|(p, q)| p != q)? / 4;
        let last = row / 4
            - 1
            - a.iter()
                .rev()
                .zip(b.iter().rev())
                .position(|(p, q)| p != q)?
                / 4;
        x0 = x0.min(first);
        x1 = x1.max(last);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    if x0 == usize::MAX {
        return None;
    }
    const PAD: usize = 8;
    let x0 = x0.saturating_sub(PAD);
    let y0 = y0.saturating_sub(PAD);
    let x1 = (x1 + PAD).min(width as usize - 1);
    let y1 = (y1 + PAD).min(height as usize - 1);
    Some(Rect {
        x: x0 as u32,
        y: y0 as u32,
        width: (x1 - x0 + 1) as u32,
        height: (y1 - y0 + 1) as u32,
    })
}

/// Wraps body text with the same fonts and algorithm as the reader screen,
/// so pagination never puts more on a page than can be drawn.
struct FontLineMeasure {
    serif: ab_glyph::FontArc,
    serif_italic: ab_glyph::FontArc,
    serif_bold: ab_glyph::FontArc,
    sans: ab_glyph::FontArc,
    sans_bold: ab_glyph::FontArc,
    mono: ab_glyph::FontArc,
    libron: ab_glyph::FontArc,
    libron_italic: ab_glyph::FontArc,
    libron_bold: ab_glyph::FontArc,
    libron_bold_italic: ab_glyph::FontArc,
}

impl ruelle_core::reader::LineMeasure for FontLineMeasure {
    fn wrap(
        &self,
        text: &str,
        typeface: ruelle_core::reader::Typeface,
        font_px: f32,
        max_w: f32,
    ) -> Vec<String> {
        let font = match typeface {
            ruelle_core::reader::Typeface::Serif => &self.serif,
            ruelle_core::reader::Typeface::Sans => &self.sans,
            ruelle_core::reader::Typeface::Libron => &self.libron,
        };
        draw::wrap_text(font, text, font_px, max_w)
    }

    fn rich_layout_supported(&self) -> bool {
        true
    }

    fn layout_rich(
        &self,
        request: &ruelle_core::layout::RichLayoutRequest<'_>,
    ) -> Option<Vec<ruelle_core::layout::LaidItem>> {
        Some(draw::layout_rich(
            request,
            &self.serif,
            &self.serif_italic,
            &self.serif_bold,
            &self.sans,
            &self.sans_bold,
            &self.mono,
            &self.libron,
            &self.libron_italic,
            &self.libron_bold,
            &self.libron_bold_italic,
        ))
    }

    fn measure_rich(
        &self,
        request: &ruelle_core::layout::RichLayoutRequest<'_>,
        byte_start: usize,
        byte_end: usize,
        char_start: u32,
        _char_end: u32,
    ) -> f32 {
        draw::measure_rich_range(
            request,
            byte_start,
            byte_end,
            char_start,
            &self.serif,
            &self.serif_italic,
            &self.serif_bold,
            &self.sans,
            &self.sans_bold,
            &self.mono,
            &self.libron,
            &self.libron_italic,
            &self.libron_bold,
            &self.libron_bold_italic,
        )
    }

    fn measure_face(&self, text: &str, face: ruelle_core::layout::FontFace, size_px: f32) -> f32 {
        use ruelle_core::layout::FontFace;
        let font = match face {
            FontFace::Serif => &self.serif,
            FontFace::SerifItalic => &self.serif_italic,
            FontFace::SerifBold => &self.serif_bold,
            FontFace::Sans => &self.sans,
            FontFace::SansBold => &self.sans_bold,
            FontFace::Mono => &self.mono,
            FontFace::Libron => &self.libron,
            FontFace::LibronItalic => &self.libron_italic,
            FontFace::LibronBold => &self.libron_bold,
            FontFace::LibronBoldItalic => &self.libron_bold_italic,
        };
        draw::measure_text(font, text, size_px)
    }
}

/// Cached per-highlight passage heights for the Notes screen. `content` is a
/// hash of everything the heights depend on, so an edit, a topic change, or a
/// sync can never leave a stale page split behind.
struct NotesLayout {
    width: u32,
    font_scale: u32,
    content: u64,
    heights: Vec<f32>,
}

/// Text of the active field on the screen, so a finger can place the caret.
pub(crate) struct TextZone {
    pub touch: Rect,
    /// Bottom edge of each line, with the byte index and x of its caret stops.
    pub lines: Vec<(f32, Vec<(usize, f32)>)>,
}

impl TextZone {
    fn index_at(&self, x: i32, y: i32) -> Option<usize> {
        let (_, stops) = self
            .lines
            .iter()
            .find(|(bottom, _)| (y as f32) < *bottom)
            .or(self.lines.last())?;
        stops
            .iter()
            .min_by(|a, b| (a.1 - x as f32).abs().total_cmp(&(b.1 - x as f32).abs()))
            .map(|(i, _)| *i)
    }
}

pub struct Shell {
    pub state: AppState,
    fonts: FontPack,
    hit_zones: Vec<HitZone>,
    paragraph_zones: Vec<(Rect, usize)>,
    pub(crate) word_boxes: Vec<WordBox>,
    pub(crate) active_selection: Option<WordSelection>,
    pub(crate) word_select_mode: bool,
    word_select_editing_active: bool,
    /// Interactive progress scrubber bar rect when the reader overlay is open (#73).
    pub(crate) scrubber_track: Option<Rect>,
    pending_signals: Vec<ShellSignal>,
    partial_count: u32,
    /// Where and when (event time in milliseconds) the finger went down.
    touch_start: Option<(i32, i32, i64)>,
    /// Time base for events without a kernel time (simulator, tests).
    started: Instant,
    /// Base letter whose accent row is open on the keyboard.
    accent_key: Option<char>,
    /// Reusable RGBA frame buffers: the last frame sent to the display (for
    /// diffing) and a work buffer to draw the next frame into.
    last_pixmap: Option<Pixmap>,
    work_pixmap: Option<Pixmap>,
    /// Area last refreshed with FastMono that still needs a grayscale Partial
    /// pass so anti-aliased glyphs do not stay grey or ghost on the panel.
    fast_mono_dirty: Option<Rect>,
    /// Whether the active display has a warm frontlight channel.
    pub(crate) has_warmth: bool,
    /// Sliders drawn by the current render.
    pub(crate) slider_zones: Vec<SliderZone>,
    /// Slider currently being dragged, if any.
    active_slider: Option<SliderKind>,
    /// Live draft value while dragging a slider (font size value or percent).
    slider_draft: Option<(SliderKind, f32)>,
    /// Page count of the Library rendered last (layout stability checks).
    pub(crate) last_library_total_pages: usize,
    /// Count label and number of books shown in the Library's current filter.
    pub(crate) last_library_count_label: String,
    pub(crate) last_library_filtered_count: usize,
    notes_layout: Option<NotesLayout>,
    /// Text runs recorded during the last render (debug builds only).
    #[cfg(debug_assertions)]
    text_boxes: Vec<draw::DrawTextBox>,
    pub(crate) text_zone: Option<TextZone>,
    /// Last finger position that placed the caret in the current touch.
    caret_touch: Option<(i32, i32)>,
    /// First visible character (one-line fields) or line (margin note) of the
    /// active text field.
    pub(crate) text_scroll: usize,
    /// Highlight whose uncommitted note draft is in `state.note_draft`, so
    /// leaving and reopening the same note keeps what was typed until Cancel.
    note_draft_target: Option<String>,
}

fn copy_frame_rect<D: Display>(display: &mut D, frame: &[u8], width: u32, height: u32, rect: Rect) {
    let pixels = display.pixels_mut();
    if rect.x == 0 && rect.y == 0 && rect.width == width && rect.height == height {
        pixels.copy_from_slice(frame);
        return;
    }
    let stride = width as usize * 4;
    let x0 = rect.x as usize * 4;
    let len = rect.width as usize * 4;
    let y_end = (rect.y + rect.height) as usize;
    for y in rect.y as usize..y_end {
        let start = y * stride + x0;
        pixels[start..start + len].copy_from_slice(&frame[start..start + len]);
    }
}

/// Which Partial refreshes count towards the full-refresh interval.
#[derive(Clone, Copy)]
enum CountPartial {
    Always,
    /// Only a change of at least half the screen.
    Large,
    Never,
}

fn clamp_rect(rect: Rect, width: u32, height: u32) -> Rect {
    let x = rect.x.min(width);
    let y = rect.y.min(height);
    Rect {
        x,
        y,
        width: rect.width.min(width - x),
        height: rect.height.min(height - y),
    }
}

fn rect_contains(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.width <= outer.x + outer.width
        && inner.y + inner.height <= outer.y + outer.height
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

impl Shell {
    const SWIPE_THRESHOLD_REF_PX: f32 = 72.0; // ~6.1 mm at 300 PPI
    const LONG_PRESS_JITTER_REF_PX: f32 = 36.0; // ~3.0 mm at 300 PPI
    const LONG_PRESS_MS: i64 = 450;

    pub fn new(mut state: AppState, fonts: FontPack) -> Self {
        state.set_line_measure(std::sync::Arc::new(FontLineMeasure {
            serif: fonts.serif.clone(),
            serif_italic: fonts.serif_italic.clone(),
            serif_bold: fonts.display.clone(),
            sans: fonts.sans.clone(),
            sans_bold: fonts.sans_bold.clone(),
            mono: fonts.mono.clone(),
            libron: fonts.libron.clone(),
            libron_italic: fonts.libron_italic.clone(),
            libron_bold: fonts.libron_bold.clone(),
            libron_bold_italic: fonts.libron_bold_italic.clone(),
        }));
        Self {
            state,
            fonts,
            hit_zones: Vec::new(),
            paragraph_zones: Vec::new(),
            word_boxes: Vec::new(),
            active_selection: None,
            word_select_mode: false,
            word_select_editing_active: false,
            scrubber_track: None,
            pending_signals: Vec::new(),
            partial_count: 0,
            touch_start: None,
            started: Instant::now(),
            accent_key: None,
            last_pixmap: None,
            work_pixmap: None,
            fast_mono_dirty: None,
            has_warmth: true,
            slider_zones: Vec::new(),
            active_slider: None,
            slider_draft: None,
            last_library_total_pages: 1,
            last_library_count_label: String::new(),
            last_library_filtered_count: 0,
            notes_layout: None,
            #[cfg(debug_assertions)]
            text_boxes: Vec::new(),
            text_zone: None,
            caret_touch: None,
            text_scroll: 0,
            note_draft_target: None,
        }
    }

    pub fn take_signals(&mut self) -> Vec<ShellSignal> {
        std::mem::take(&mut self.pending_signals)
    }

    /// Full RGBA frame last sent to the display (for audit tests and previews).
    #[doc(hidden)]
    pub fn rendered_frame(&self) -> Option<&[u8]> {
        self.last_pixmap.as_ref().map(Pixmap::data)
    }

    /// Text runs recorded during the last render (debug builds only).
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn recorded_text_boxes(&self) -> &[draw::DrawTextBox] {
        &self.text_boxes
    }

    /// Poll background PDF rendering/text extraction without blocking and
    /// repaint when the visible state changed. Call from the event loop.
    pub fn poll_background<D: Display>(&mut self, display: &mut D) -> bool {
        if self.state.poll_background() {
            self.render(display, RefreshMode::Partial);
            true
        } else {
            false
        }
    }

    fn adjust_typography<D: Display>(
        &mut self,
        display: &D,
        f: impl FnOnce(&mut ruelle_core::reader::TypographySettings),
    ) {
        let spec = display.spec();
        let m = Metrics::for_dpi(spec.dpi);
        let dpi = spec.dpi;
        self.state
            .adjust_typography_with_page_frame(f, move |typo| {
                let scaled = typo.scaled_for_dpi(dpi);
                screens::reader_page_frame(
                    m,
                    spec.height as f32,
                    scaled.font_size_px,
                    typo.footer_progress,
                )
            });
    }

    /// Render after a UI interaction. Small changes refresh only the changed
    /// pixels with the clean grayscale partial waveform. A change of half the
    /// screen or more outside a book leaves the same ghosts as a page turn,
    /// so it counts towards the full-refresh interval; other changes do not.
    pub fn render<D: Display>(&mut self, display: &mut D, requested_mode: RefreshMode) {
        self.render_with(display, requested_mode, CountPartial::Large);
    }

    /// Render a reader page turn: partial page turns count towards the
    /// user's full-refresh interval, chapter crossings and other Full
    /// requests reset it.
    fn render_page<D: Display>(&mut self, display: &mut D, requested_mode: RefreshMode) {
        self.render_with(display, requested_mode, CountPartial::Always);
    }

    /// Refresh after a keystroke or a light/warmth step. Uses the clean grayscale
    /// partial waveform on just the changed pixels (A2/DU turn anti-aliased
    /// glyphs ragged and leave ghosts on delete) and never flashes the screen.
    fn render_typing<D: Display>(&mut self, display: &mut D) {
        self.render_with(display, RefreshMode::Partial, CountPartial::Never);
    }

    fn render_with<D: Display>(
        &mut self,
        display: &mut D,
        requested_mode: RefreshMode,
        count_partial: CountPartial,
    ) {
        self.render_inner(display, requested_mode, count_partial, None);
    }

    /// One FastMono refresh of only the dragged slider's row. The page and
    /// the rest of the sheet do not flash while the value moves.
    fn render_fast_region<D: Display>(&mut self, display: &mut D, rect: Rect) {
        self.render_inner(
            display,
            RefreshMode::FastMono,
            CountPartial::Never,
            Some(rect),
        );
    }

    fn render_inner<D: Display>(
        &mut self,
        display: &mut D,
        requested_mode: RefreshMode,
        count_partial: CountPartial,
        forced_fast: Option<Rect>,
    ) {
        let spec = display.spec();
        self.has_warmth = spec.has_warmth;
        self.state
            .set_viewport_with_dpi(spec.width, spec.height, spec.dpi);
        let m = Metrics::for_dpi(spec.dpi);
        let typo = self.state.scaled_typography();
        self.state.set_page_frame(screens::reader_page_frame(
            m,
            spec.height as f32,
            typo.font_size_px,
            self.state.typography.footer_progress,
        ));
        self.state.poll_background();
        if self.state.sync_caret() {
            self.text_scroll = 0;
        }

        draw::set_dark_mode(self.state.typography.night_mode);
        display.set_dark(self.state.typography.night_mode);
        let mut pixmap = match self.work_pixmap.take() {
            Some(pixmap) if pixmap.width() == spec.width && pixmap.height() == spec.height => {
                pixmap
            }
            _ => Pixmap::new(spec.width, spec.height).expect("valid display dimensions"),
        };
        pixmap.fill(draw::ink::paper());
        self.hit_zones.clear();
        self.paragraph_zones.clear();
        self.word_boxes.clear();
        self.scrubber_track = None;
        self.slider_zones.clear();
        self.text_zone = None;
        #[cfg(debug_assertions)]
        draw::begin_text_audit();

        match self.state.screen {
            Screen::FirstRun => self.draw_first_run(&mut pixmap, m, spec.is_color),
            Screen::Pair => self.draw_pair(&mut pixmap, m, spec.is_color),
            Screen::Library => {
                self.draw_library(&mut pixmap, m, spec.is_color);
                self.draw_status_menu(&mut pixmap, m);
            }
            Screen::Topics => self.draw_topics(&mut pixmap, m, spec.is_color),
            Screen::TopicDetail => self.draw_topic_detail(&mut pixmap, m, spec.is_color),
            Screen::Reader => self.draw_reader(&mut pixmap, m, spec.dpi, spec.is_color),
            Screen::BookSearch => self.draw_book_search(&mut pixmap, m, spec.is_color),
            Screen::TopicPicker => self.draw_topic_picker(&mut pixmap, m, spec.is_color),
            Screen::NoteComposer => self.draw_note_composer(&mut pixmap, m, spec.is_color),
            Screen::Notes => self.draw_notes(&mut pixmap, m, spec.is_color),
            Screen::Sync => self.draw_sync(&mut pixmap, m, spec.is_color),
            Screen::Settings => self.draw_settings(&mut pixmap, m, spec.is_color),
            Screen::Storage => self.draw_storage(&mut pixmap, m, spec.is_color),
            Screen::Wifi => self.draw_wifi(&mut pixmap, m, spec.is_color),
        }

        // Render dismissible status / error toast banner on top-level & pair screens
        if !matches!(
            self.state.screen,
            Screen::FirstRun | Screen::BookSearch | Screen::TopicPicker | Screen::NoteComposer
        ) {
            let with_nav = matches!(
                self.state.screen,
                Screen::Library | Screen::Topics | Screen::TopicDetail | Screen::Notes
            ) && !(self.state.screen == Screen::Library
                && self.state.library_search_open
                && self.state.library_search_keyboard_open);
            self.draw_status_banner(&mut pixmap, m, with_nav);
        }
        #[cfg(debug_assertions)]
        {
            self.text_boxes = draw::take_text_audit();
        }

        let frame = pixmap.data();
        let last_ok = self
            .last_pixmap
            .as_ref()
            .is_some_and(|p| p.width() == spec.width && p.height() == spec.height);
        let changed = if last_ok {
            let previous = self.last_pixmap.as_ref().map(Pixmap::data).unwrap_or(&[]);
            changed_rect(previous, frame, spec.width, spec.height)
        } else {
            Some(Rect::full(spec.width, spec.height))
        };

        // A dragged slider updates its own row with FastMono. Only flush when
        // the row's pixels actually changed, and keep track of the area so the
        // release cleanly refreshes it with Partial.
        if let Some(rect) = forced_fast {
            if let Some(changed) = changed {
                let rect = clamp_rect(rect, spec.width, spec.height);
                if rect_contains(rect, changed) {
                    copy_frame_rect(display, frame, spec.width, spec.height, rect);
                    display.flush(rect, RefreshMode::FastMono);
                    self.fast_mono_dirty = Some(match self.fast_mono_dirty {
                        Some(old) => union_rect(old, rect),
                        None => rect,
                    });
                    let old = self.last_pixmap.replace(pixmap);
                    self.work_pixmap = old;
                    return;
                }
                // A change outside the row cannot be shown with the row-only
                // FastMono update: fall back to a clean Partial refresh.
                let rect = union_rect(changed, self.fast_mono_dirty.take().unwrap_or(changed));
                self.flush_frame(display, &spec, pixmap, rect, RefreshMode::Partial);
                return;
            }
            self.work_pixmap = Some(pixmap);
            return;
        }

        // No changed pixels: only a pending FastMono row still needs one
        // grayscale pass to clear its anti-aliased content.
        let clean_rect = self.fast_mono_dirty.take();
        let Some(changed) = changed else {
            if let Some(rect) = clean_rect {
                self.flush_frame(display, &spec, pixmap, rect, RefreshMode::Partial);
            } else {
                self.work_pixmap = Some(pixmap);
            }
            return;
        };

        let mut mode = requested_mode;
        let counts = match count_partial {
            CountPartial::Always => true,
            CountPartial::Large => {
                let area = changed.width as u64 * changed.height as u64;
                // In a book the page turns and the way out clean the panel,
                // so opening a sheet never flashes.
                self.state.screen != Screen::Reader
                    && area * 2 >= spec.width as u64 * spec.height as u64
            }
            CountPartial::Never => false,
        };
        if mode == RefreshMode::Partial && counts {
            let interval = self.state.typography.full_refresh_interval;
            if interval > 0 {
                self.partial_count += 1;
                if self.partial_count >= interval {
                    self.partial_count = 0;
                    mode = RefreshMode::Full;
                }
            }
        }
        if mode == RefreshMode::Full {
            self.partial_count = 0;
        }
        let rect = if mode == RefreshMode::Full {
            Rect::full(spec.width, spec.height)
        } else {
            match clean_rect {
                Some(rect) => union_rect(changed, rect),
                None => changed,
            }
        };
        self.flush_frame(display, &spec, pixmap, rect, mode);
    }

    fn flush_frame<D: Display>(
        &mut self,
        display: &mut D,
        spec: &DisplaySpec,
        pixmap: Pixmap,
        rect: Rect,
        mode: RefreshMode,
    ) {
        let rect = clamp_rect(rect, spec.width, spec.height);
        copy_frame_rect(display, pixmap.data(), spec.width, spec.height, rect);
        display.flush(rect, mode);
        let old = self.last_pixmap.replace(pixmap);
        self.work_pixmap = old;
    }

    /// Render a calm full-refresh sleep screen right before suspending Kobo
    /// hardware to RAM (or for visual preview in `ruelle-sim`).
    pub fn render_sleep_screen<D: Display>(&mut self, display: &mut D) {
        self.state.leave_reader_for_sleep();
        let spec = display.spec();
        let m = Metrics::for_dpi(spec.dpi);
        let mut pixmap = match self.work_pixmap.take() {
            Some(pixmap) if pixmap.width() == spec.width && pixmap.height() == spec.height => {
                pixmap
            }
            _ => Pixmap::new(spec.width, spec.height).expect("valid display dimensions"),
        };
        self.hit_zones.clear();
        self.slider_zones.clear();
        self.text_zone = None;
        self.word_boxes.clear();
        #[cfg(debug_assertions)]
        draw::begin_text_audit();
        self.paint_sleep(&mut pixmap, m, spec.is_color);
        #[cfg(debug_assertions)]
        {
            self.text_boxes = draw::take_text_audit();
        }
        display.set_dark(false);
        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), RefreshMode::Full);
        self.last_pixmap = None;
        self.fast_mono_dirty = None;
        self.work_pixmap = Some(pixmap);
    }

    /// Render a clear full-refresh screen while `/mnt/onboard` is exported to
    /// the host computer over USB Mass Storage.
    pub fn render_usb_screen<D: Display>(&mut self, display: &mut D) {
        let spec = display.spec();
        let m = Metrics::for_dpi(spec.dpi);
        draw::set_dark_mode(self.state.typography.night_mode);
        display.set_dark(self.state.typography.night_mode);
        let mut pixmap = match self.work_pixmap.take() {
            Some(pixmap) if pixmap.width() == spec.width && pixmap.height() == spec.height => {
                pixmap
            }
            _ => Pixmap::new(spec.width, spec.height).expect("valid display dimensions"),
        };
        self.hit_zones.clear();
        self.slider_zones.clear();
        self.text_zone = None;
        self.word_boxes.clear();
        #[cfg(debug_assertions)]
        draw::begin_text_audit();
        self.paint_usb(&mut pixmap, m);
        #[cfg(debug_assertions)]
        {
            self.text_boxes = draw::take_text_audit();
        }
        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), RefreshMode::Full);
        self.last_pixmap = None;
        self.fast_mono_dirty = None;
        self.work_pixmap = Some(pixmap);
    }

    pub fn handle_input<D: Display>(&mut self, event: InputEvent, display: &mut D) -> bool {
        let now = self.started.elapsed().as_millis() as i64;
        self.handle_input_at(event, now, display)
    }

    /// The control under a tap. The last drawn control is on top, but the
    /// margin that makes a small control easy to hit never covers a neighbour.
    fn zone_at(&self, x: i32, y: i32, skip: impl Fn(&Action) -> bool) -> Option<Action> {
        let mut hits = self
            .hit_zones
            .iter()
            .rev()
            .filter(|z| z.rect.contains(x, y) && !skip(&z.action));
        let top = hits.next()?;
        if top.drawn.contains(x, y) {
            if matches!(top.action, Action::OpenHighlight(_)) {
                // With overlapping highlights (one inside another), the
                // smallest mark under the finger is the specific one.
                let specific = self
                    .hit_zones
                    .iter()
                    .filter(|z| {
                        matches!(z.action, Action::OpenHighlight(_))
                            && z.rect.contains(x, y)
                            && z.drawn.contains(x, y)
                            && !skip(&z.action)
                    })
                    .min_by_key(|z| z.drawn.width as u64 * z.drawn.height as u64);
                if let Some(zone) = specific {
                    return Some(zone.action.clone());
                }
            }
            return Some(top.action.clone());
        }
        let contains = |outer: Rect, inner: Rect| {
            outer.x <= inner.x
                && outer.y <= inner.y
                && outer.x + outer.width >= inner.x + inner.width
                && outer.y + outer.height >= inner.y + inner.height
        };
        // A panel or row behind the control is not a neighbour.
        let neighbour = hits
            .find(|z| z.drawn.contains(x, y))
            .filter(|z| !matches!(z.action, Action::Noop) && !contains(z.drawn, top.drawn));
        Some(neighbour.unwrap_or(top).action.clone())
    }

    fn highlight_at(&self, x: i32, y: i32) -> Option<Action> {
        self.hit_zones
            .iter()
            .filter(|z| matches!(z.action, Action::OpenHighlight(_)) && z.rect.contains(x, y))
            .min_by_key(|z| z.drawn.width as u64 * z.drawn.height as u64)
            .map(|z| z.action.clone())
    }

    /// `at_ms` is when the event happened, not when it is handled: a tap that
    /// waited for a slow screen update must not become a long press.
    pub fn handle_input_at<D: Display>(
        &mut self,
        event: InputEvent,
        at_ms: i64,
        display: &mut D,
    ) -> bool {
        let m = Metrics::for_dpi(display.spec().dpi);
        let swipe_threshold = m.px(Self::SWIPE_THRESHOLD_REF_PX) as i32;
        let long_press_jitter = m.px(Self::LONG_PRESS_JITTER_REF_PX) as i32;
        match event {
            InputEvent::TouchDown { x, y } => {
                if let Some(zone) = self
                    .slider_zones
                    .iter()
                    .copied()
                    .rev()
                    .find(|z| z.touch.contains(x, y))
                {
                    self.active_slider = Some(zone.kind);
                    let value = self.slider_value_at(&zone, x as f32);
                    self.apply_slider_live(zone.kind, value);
                    self.render_fast_region(display, zone.row);
                    return true;
                }
                self.touch_start = Some((x, y, at_ms));
                self.caret_touch = None;
                if self.in_text_zone(x, y) {
                    self.place_caret(x, y, display);
                    return true;
                }
                false
            }
            InputEvent::TouchMove { x, y } => {
                if self.caret_touch.is_some() {
                    self.place_caret(x, y, display);
                    return true;
                }
                if let Some(kind) = self.active_slider {
                    if let Some(zone) = self.slider_zones.iter().copied().find(|z| z.kind == kind) {
                        let value = self.slider_value_at(&zone, x as f32);
                        self.apply_slider_live(kind, value);
                        self.render_fast_region(display, zone.row);
                        return true;
                    }
                }
                if self.state.screen == Screen::Reader
                    && !self.reader_has_modal()
                    && !self.word_select_mode
                {
                    if let Some((sx, sy, started)) = self.touch_start {
                        if self.active_selection.is_none() && at_ms - started >= Self::LONG_PRESS_MS
                        {
                            if let Some(start_word) = self.word_at(sx, sy) {
                                self.active_selection = Some(WordSelection {
                                    chapter_index: start_word.chapter_index,
                                    paragraph_index: start_word.paragraph_index,
                                    anchor_start: start_word.start_char,
                                    anchor_end: start_word.end_char,
                                    focus_start: start_word.start_char,
                                    focus_end: start_word.end_char,
                                    dragged: true,
                                });
                            }
                        }
                        if let Some(sel) = self.active_selection {
                            if let Some(word) = self.word_in_paragraph_near(
                                sel.chapter_index,
                                sel.paragraph_index,
                                x,
                                y,
                            ) {
                                if word.start_char != sel.focus_start
                                    || word.end_char != sel.focus_end
                                {
                                    if let Some(cur) = &mut self.active_selection {
                                        cur.focus_start = word.start_char;
                                        cur.focus_end = word.end_char;
                                        cur.dragged = true;
                                    }
                                    self.render_typing(display);
                                    return true;
                                }
                            }
                        }
                    }
                }
                false
            }
            InputEvent::TouchUp { x, y } => {
                let start = self.touch_start.take();
                if self.caret_touch.is_some() || (start.is_none() && self.in_text_zone(x, y)) {
                    self.place_caret(x, y, display);
                    self.caret_touch = None;
                    return true;
                }
                // Slider drag or tap in the Display sheet.
                if let Some(kind) = self.active_slider.take() {
                    if let Some(zone) = self.slider_zones.iter().copied().find(|z| z.kind == kind) {
                        let value = self.slider_value_at(&zone, x as f32);
                        self.apply_slider_live(kind, value);
                    }
                    self.finish_slider(display, kind);
                    return true;
                }
                if let Some(zone) = self
                    .slider_zones
                    .iter()
                    .copied()
                    .rev()
                    .find(|z| z.touch.contains(x, y))
                {
                    let value = self.slider_value_at(&zone, x as f32);
                    self.apply_slider_live(zone.kind, value);
                    self.finish_slider(display, zone.kind);
                    return true;
                }
                // Commit a long-press+drag word-span highlight (#76).
                if let Some(mut sel) = self.active_selection.filter(|s| s.dragged) {
                    self.active_selection = None;
                    let stationary = start.is_some_and(|(sx, sy, _)| {
                        (x - sx).abs() < long_press_jitter && (y - sy).abs() < long_press_jitter
                    });
                    let single_anchor_word =
                        sel.focus_start == sel.anchor_start && sel.focus_end == sel.anchor_end;
                    if stationary && single_anchor_word {
                        let existing = start
                            .and_then(|(sx, sy, _)| self.highlight_at(sx, sy))
                            .or_else(|| self.highlight_at(x, y));
                        if let Some(open) = existing {
                            self.apply_action(open, display);
                            return true;
                        }
                    } else if let Some(word) =
                        self.word_in_paragraph_near(sel.chapter_index, sel.paragraph_index, x, y)
                    {
                        sel.focus_start = word.start_char;
                        sel.focus_end = word.end_char;
                    }
                    let (start_char, end_char) = sel.char_range();
                    self.highlight_long_pressed_span(
                        sel.chapter_index,
                        sel.paragraph_index,
                        start_char,
                        end_char,
                        display,
                    );
                    return true;
                }
                // Tap-start -> tap-end word selection mode (#76).
                if self.word_select_mode && self.state.screen == Screen::Reader {
                    let hit = self.zone_at(x, y, |_| false);
                    if let Some(action) = hit {
                        self.apply_action(action, display);
                        return true;
                    }
                    if let Some(word) = self.word_at(x, y) {
                        if let Some(sel) = self.active_selection {
                            if word.chapter_index == sel.chapter_index
                                && word.paragraph_index == sel.paragraph_index
                            {
                                let start_char = sel.anchor_start.min(word.start_char);
                                let end_char = sel.anchor_end.max(word.end_char);
                                self.active_selection = None;
                                self.word_select_mode = false;
                                self.apply_action(
                                    Action::HighlightSpan {
                                        chapter_index: sel.chapter_index,
                                        paragraph_index: sel.paragraph_index,
                                        start_char,
                                        end_char,
                                    },
                                    display,
                                );
                                return true;
                            }
                        }
                        self.active_selection = Some(WordSelection {
                            chapter_index: word.chapter_index,
                            paragraph_index: word.paragraph_index,
                            anchor_start: word.start_char,
                            anchor_end: word.end_char,
                            focus_start: word.start_char,
                            focus_end: word.end_char,
                            dragged: false,
                        });
                        self.render_typing(display);
                        return true;
                    }
                    return false;
                }
                // Taps or drags on the interactive progress scrubber preview the
                // target page without triggering a swipe-dismiss (#73).
                if let Some(track) = self.scrubber_track {
                    let started_in_track = start.is_some_and(|(sx, sy, _)| track.contains(sx, sy));
                    if track.contains(x, y) || started_in_track {
                        if let Some(book) = self.state.active_book() {
                            let last = book.total_pages.saturating_sub(1);
                            let frac = ((x as f32 - track.x as f32) / track.width.max(1) as f32)
                                .clamp(0.0, 1.0);
                            let target = (frac * last as f32).round() as usize;
                            self.apply_action(Action::ScrubberPreview(target), display);
                            return true;
                        }
                    }
                }
                if let Some((sx, sy, started)) = start {
                    let dx = x - sx;
                    let dy = y - sy;
                    // Long-press on a word then dragging straight to another word
                    // (even if the touchscreen sent only TouchDown + TouchUp) creates a span (#76).
                    if self.state.screen == Screen::Reader
                        && !self.reader_has_modal()
                        && at_ms - started >= Self::LONG_PRESS_MS
                        && (dx.abs() >= long_press_jitter || dy.abs() >= long_press_jitter)
                    {
                        if let Some(start_word) = self.word_at(sx, sy) {
                            if let Some(end_word) = self.word_in_paragraph_near(
                                start_word.chapter_index,
                                start_word.paragraph_index,
                                x,
                                y,
                            ) {
                                let start_char = start_word.start_char.min(end_word.start_char);
                                let end_char = start_word.end_char.max(end_word.end_char);
                                self.highlight_long_pressed_span(
                                    start_word.chapter_index,
                                    start_word.paragraph_index,
                                    start_char,
                                    end_char,
                                    display,
                                );
                                return true;
                            }
                        }
                    }
                    // Horizontal swipe navigation
                    if dx.abs() >= swipe_threshold && dx.abs() > dy.abs() * 2 {
                        let swipe_left = dx < 0;
                        if let Some(act) = self.swipe_action(swipe_left) {
                            self.apply_action(act, display);
                            return true;
                        }
                    }
                    // Long-press on a letter key opens its accented letters
                    if dx.abs() < long_press_jitter
                        && dy.abs() < long_press_jitter
                        && at_ms - started >= Self::LONG_PRESS_MS
                    {
                        let key = self.zone_at(x, y, |_| false);
                        if let Some(Action::KeyChar(c)) = key {
                            let base = c.to_ascii_lowercase();
                            if !ui::accent_variants(base, false).is_empty() {
                                self.apply_action(Action::ShowAccents(base), display);
                                return true;
                            }
                        }
                        let by_word = match key {
                            Some(Action::KeyBackspace) => Some(Action::KeyDeleteWord),
                            Some(Action::CaretLeft) => Some(Action::CaretWordLeft),
                            Some(Action::CaretRight) => Some(Action::CaretWordRight),
                            _ => None,
                        };
                        if let Some(action) = by_word {
                            self.apply_action(action, display);
                            return true;
                        }
                        if let Some(Action::OpenBook(idx)) = key {
                            if self.state.screen == Screen::Library {
                                self.apply_action(Action::OpenStatusMenu(idx), display);
                                return true;
                            }
                        }
                    }
                    // Long-press without drag on reader text opens an existing highlight
                    // or selects the single word under the finger.
                    if self.state.screen == Screen::Reader
                        && !self.reader_has_modal()
                        && dx.abs() < long_press_jitter
                        && dy.abs() < long_press_jitter
                        && at_ms - started >= Self::LONG_PRESS_MS
                    {
                        if let Some(open) = self
                            .highlight_at(sx, sy)
                            .or_else(|| self.highlight_at(x, y))
                        {
                            self.apply_action(open, display);
                            return true;
                        }
                        if let Some(word) = self.word_at(sx, sy).or_else(|| self.word_at(x, y)) {
                            self.highlight_long_pressed_span(
                                word.chapter_index,
                                word.paragraph_index,
                                word.start_char,
                                word.end_char,
                                display,
                            );
                            return true;
                        }
                    }
                }

                // A tap at the page edge always turns the page, also on
                // highlighted words; a long press opens them there.
                let width = display.spec().width as i32;
                let at_page_edge = self.state.screen == Screen::Reader
                    && !self.reader_has_modal()
                    && (x < width / 6 || x >= width - width / 6);
                let hit = self.zone_at(x, y, |a| {
                    at_page_edge && matches!(a, Action::OpenHighlight(_))
                });
                if let Some(action) = hit {
                    self.apply_action(action, display);
                    return true;
                }
                false
            }
            InputEvent::ButtonPress(HardwareButton::PageNext) => match self.state.screen {
                Screen::Reader if self.reader_has_modal() => {
                    self.apply_action(Action::CloseReaderModal, display);
                    true
                }
                Screen::Reader => {
                    self.apply_action(Action::NextPage, display);
                    true
                }
                Screen::Library => {
                    self.apply_action(Action::LibraryNextPage, display);
                    true
                }
                Screen::Topics => {
                    self.apply_action(Action::TopicsNextPage, display);
                    true
                }
                Screen::TopicDetail => {
                    self.apply_action(Action::TopicDetailNextPage, display);
                    true
                }
                Screen::Notes => {
                    self.apply_action(Action::NotesNextPage, display);
                    true
                }
                Screen::BookSearch => {
                    self.apply_action(Action::BookSearchNextPage, display);
                    true
                }
                _ => false,
            },
            InputEvent::ButtonPress(HardwareButton::PagePrev) => match self.state.screen {
                Screen::Reader if self.reader_has_modal() => {
                    self.apply_action(Action::CloseReaderModal, display);
                    true
                }
                Screen::Reader => {
                    self.apply_action(Action::PrevPage, display);
                    true
                }
                Screen::Library => {
                    self.apply_action(Action::LibraryPrevPage, display);
                    true
                }
                Screen::Topics => {
                    self.apply_action(Action::TopicsPrevPage, display);
                    true
                }
                Screen::TopicDetail => {
                    self.apply_action(Action::TopicDetailPrevPage, display);
                    true
                }
                Screen::Notes => {
                    self.apply_action(Action::NotesPrevPage, display);
                    true
                }
                Screen::BookSearch => {
                    self.apply_action(Action::BookSearchPrevPage, display);
                    true
                }
                _ => false,
            },
            InputEvent::KeyChar(ch) => {
                self.apply_action(Action::KeyChar(ch), display);
                true
            }
            _ => false,
        }
    }

    fn in_text_zone(&self, x: i32, y: i32) -> bool {
        self.accent_key.is_none()
            && self
                .text_zone
                .as_ref()
                .is_some_and(|z| z.touch.contains(x, y))
    }

    fn place_caret<D: Display>(&mut self, x: i32, y: i32, display: &mut D) {
        if self.caret_touch.replace((x, y)) == Some((x, y)) {
            return;
        }
        if let Some(i) = self.text_zone.as_ref().and_then(|z| z.index_at(x, y)) {
            self.move_caret(CaretMove::To(i), display);
        }
    }

    fn move_caret<D: Display>(&mut self, to: CaretMove, display: &mut D) {
        if self.state.move_caret(to) {
            self.render_typing(display);
        }
    }

    fn slider_value_at(&self, zone: &SliderZone, x: f32) -> f32 {
        let frac = ((x - zone.track_x) / zone.track_w.max(1.0)).clamp(0.0, 1.0);
        match zone.kind {
            SliderKind::FontSize => {
                let last = ruelle_core::reader::FONT_SIZE_STOPS.len() - 1;
                let idx = (frac * last as f32).round() as usize;
                ruelle_core::reader::FONT_SIZE_STOPS[idx.min(last)]
            }
            SliderKind::Brightness | SliderKind::Warmth => (frac * 100.0).round().clamp(0.0, 100.0),
        }
    }

    pub(crate) fn slider_display_value(&self, kind: SliderKind) -> f32 {
        if let Some((k, v)) = self.slider_draft {
            if k == kind {
                return v;
            }
        }
        match kind {
            SliderKind::FontSize => self.state.typography.font_size_px,
            SliderKind::Brightness => self.state.frontlight_percent as f32,
            SliderKind::Warmth => self.state.warmth_percent as f32,
        }
    }

    fn apply_slider_live(&mut self, kind: SliderKind, value: f32) {
        match kind {
            SliderKind::FontSize => {
                self.slider_draft = Some((kind, value));
            }
            SliderKind::Brightness => {
                let next = value.round().clamp(0.0, 100.0) as u8;
                self.slider_draft = Some((kind, next as f32));
                if self.state.frontlight_percent != next {
                    self.state.frontlight_percent = next;
                    self.push_frontlight_signal();
                }
            }
            SliderKind::Warmth => {
                let next = value.round().clamp(0.0, 100.0) as u8;
                self.slider_draft = Some((kind, next as f32));
                if self.state.warmth_percent != next {
                    self.state.warmth_percent = next;
                    self.push_frontlight_signal();
                }
            }
        }
    }

    fn push_frontlight_signal(&mut self) {
        self.pending_signals.push(ShellSignal::FrontlightChanged {
            brightness: self.state.frontlight_percent,
            warmth: self.state.warmth_percent,
        });
    }

    fn finish_slider<D: Display>(&mut self, display: &mut D, kind: SliderKind) {
        let value = self.slider_display_value(kind);
        match kind {
            SliderKind::FontSize => {
                let idx = ruelle_core::reader::nearest_stop_index(
                    value,
                    &ruelle_core::reader::FONT_SIZE_STOPS,
                );
                self.adjust_typography(display, |t| t.set_font_size_stop(idx));
            }
            SliderKind::Brightness => {
                let next = value.round().clamp(0.0, 100.0) as u8;
                if self.state.frontlight_percent != next {
                    self.state.set_frontlight_percent(next);
                    self.push_frontlight_signal();
                }
                self.state.save_light();
            }
            SliderKind::Warmth => {
                let next = value.round().clamp(0.0, 100.0) as u8;
                if self.state.warmth_percent != next {
                    self.state.set_warmth_percent(next);
                    self.push_frontlight_signal();
                }
                self.state.save_light();
            }
        }
        self.slider_draft = None;
        self.active_slider = None;
        self.render(display, RefreshMode::Partial);
    }

    fn reader_has_modal(&self) -> bool {
        self.state.lookup.confirm_read_again
            || self.state.reader_overlay_open
            || self.state.toc_open
            || self.state.typography_sheet_open
            || self.state.highlights_panel_open
            || self.state.annotation_sheet_open
            || self.state.definition_sheet_open
            || self.word_select_mode
    }

    fn clear_word_selection_state(&mut self) {
        self.word_select_mode = false;
        self.word_select_editing_active = false;
        self.active_selection = None;
        self.state.transient_highlight_id = None;
        self.state.clear_definition();
    }

    fn word_target_is_highlighted(&self, target: &ruelle_core::DefinitionTarget) -> bool {
        self.state.highlights.iter().any(|hl| {
            hl.book_id == target.book_id
                && hl.chapter_index == target.chapter_index
                && hl.paragraph_index == target.paragraph_index
                && hl.start_char == target.start_char
                && hl.end_char == target.end_char
        })
    }

    fn swipe_action(&self, swipe_left: bool) -> Option<Action> {
        match self.state.screen {
            Screen::Reader if self.reader_has_modal() => Some(Action::CloseReaderModal),
            Screen::Reader => Some(if swipe_left {
                Action::NextPage
            } else {
                Action::PrevPage
            }),
            Screen::Library if self.state.status_menu_book.is_some() => {
                Some(Action::CloseStatusMenu)
            }
            Screen::Library => Some(if swipe_left {
                Action::LibraryNextPage
            } else {
                Action::LibraryPrevPage
            }),
            Screen::Topics => Some(if swipe_left {
                Action::TopicsNextPage
            } else {
                Action::TopicsPrevPage
            }),
            Screen::TopicDetail => Some(if swipe_left {
                Action::TopicDetailNextPage
            } else {
                Action::TopicDetailPrevPage
            }),
            Screen::Notes => Some(if swipe_left {
                Action::NotesNextPage
            } else {
                Action::NotesPrevPage
            }),
            Screen::BookSearch => Some(if swipe_left {
                Action::BookSearchNextPage
            } else {
                Action::BookSearchPrevPage
            }),
            _ => None,
        }
    }

    fn highlight_long_pressed_span<D: Display>(
        &mut self,
        chapter_index: usize,
        paragraph_index: usize,
        start_char: usize,
        end_char: usize,
        display: &mut D,
    ) {
        let highlights_before = self.state.highlights.len();
        self.apply_action(
            Action::HighlightSpan {
                chapter_index,
                paragraph_index,
                start_char,
                end_char,
            },
            display,
        );
        if self.state.highlights.len() > highlights_before {
            self.state.transient_highlight_id = self
                .state
                .active_highlight_index
                .and_then(|idx| self.state.highlights.get(idx))
                .map(|hl| hl.id.clone());
        }
    }

    fn paragraph_at(&self, x: i32, y: i32) -> Option<usize> {
        self.paragraph_zones
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, idx)| *idx)
    }

    fn word_at(&self, x: i32, y: i32) -> Option<WordBox> {
        if let Some(w) = self.word_boxes.iter().find(|w| w.rect.contains(x, y)) {
            return Some(*w);
        }
        // Forgiving fallback: nearest word within the same paragraph band.
        let para_idx = self.paragraph_at(x, y)?;
        let ch_idx = self
            .state
            .active_book()
            .and_then(|b| b.active_page())
            .map(|p| p.chapter_index)?;
        self.word_in_paragraph_near(ch_idx, para_idx, x, y)
    }

    fn word_in_paragraph_near(
        &self,
        chapter_index: usize,
        paragraph_index: usize,
        x: i32,
        y: i32,
    ) -> Option<WordBox> {
        let words: Vec<WordBox> = self
            .word_boxes
            .iter()
            .copied()
            .filter(|w| w.chapter_index == chapter_index && w.paragraph_index == paragraph_index)
            .collect();
        if let Some(w) = words.iter().find(|w| w.rect.contains(x, y)) {
            return Some(*w);
        }
        let top = words.iter().map(|w| w.rect.y).min()?;
        let bottom = words
            .iter()
            .map(|w| w.rect.y + w.rect.height)
            .max()
            .unwrap_or(top);
        let line_h = words.iter().map(|w| w.rect.height).max().unwrap_or(0) as i32;
        let clamp_margin = (line_h / 3).max(4);
        // A finger that crossed into another paragraph clamps the selection
        // to the first or last word of the paragraph where it started.
        if y < top as i32 - clamp_margin {
            return words.iter().min_by_key(|w| w.start_char).copied();
        }
        if y >= bottom as i32 + clamp_margin {
            return words.iter().max_by_key(|w| w.end_char).copied();
        }
        let mut best: Option<(i64, WordBox)> = None;
        for w in words {
            let cx = (w.rect.x + w.rect.width / 2) as i64;
            let cy = (w.rect.y + w.rect.height / 2) as i64;
            // Weight vertical distance more strongly so words on the target line win.
            let dx = x as i64 - cx;
            let dy = (y as i64 - cy) * 4;
            let d2 = dx * dx + dy * dy;
            if best.is_none_or(|(bd, _)| d2 < bd) {
                best = Some((d2, w));
            }
        }
        best.map(|(_, w)| w)
    }

    /// Expose a named target center for scripted simulator tests.
    pub fn hit_center(&self, target: &Action) -> Option<(i32, i32)> {
        self.hit_zones
            .iter()
            .find(|z| &z.action == target)
            .map(|z| {
                (
                    (z.rect.x + z.rect.width / 2) as i32,
                    (z.rect.y + z.rect.height / 2) as i32,
                )
            })
    }

    /// Registered touch targets from the last render, in registration order.
    /// Used by the simulator's random-use test to tap real controls.
    pub fn hit_areas(&self) -> Vec<(Rect, Action)> {
        self.hit_zones
            .iter()
            .map(|z| (z.rect, z.action.clone()))
            .collect()
    }

    /// Touch rectangles of the Display sheet sliders from the last render.
    pub fn slider_touch_areas(&self) -> Vec<Rect> {
        self.slider_zones.iter().map(|z| z.touch).collect()
    }

    /// Word rectangles on the reader page from the last render.
    pub fn word_areas(&self) -> Vec<Rect> {
        self.word_boxes.iter().map(|w| w.rect).collect()
    }

    /// Word hit boxes (with paragraph character offsets) from the last render.
    #[doc(hidden)]
    pub fn word_boxes(&self) -> &[WordBox] {
        &self.word_boxes
    }

    pub fn apply_action<D: Display>(&mut self, action: Action, display: &mut D) {
        if !matches!(action, Action::ShowAccents(_)) {
            self.accent_key = None;
        }
        let leaves_book = matches!(
            action,
            Action::OpenLibrary
                | Action::OpenPair
                | Action::OpenTopics
                | Action::OpenTopicDetail(_)
                | Action::OpenNotes
                | Action::OpenSync
                | Action::OpenSettings
                | Action::OpenWifi
                | Action::OpenStorage
        );
        if leaves_book && self.state.screen.in_book() {
            self.state.close_active_book();
        }
        match action {
            Action::ShowAccents(base) => {
                self.accent_key = Some(base);
                self.render_typing(display);
            }
            Action::DismissAccents => {
                self.render_typing(display);
            }
            Action::OpenLibrary => {
                let was_reader = self.state.screen == Screen::Reader;
                self.clear_word_selection_state();
                self.state.cancel_book_search_job_now();
                self.state.screen = Screen::Library;
                self.state.reader_overlay_open = false;
                self.state.toc_open = false;
                self.state.typography_sheet_open = false;
                self.state.highlights_panel_open = false;
                self.state.annotation_sheet_open = false;
                self.state.scrubber_preview_page = None;
                self.state.goto_page_open = false;
                self.state.goto_page_draft.clear();
                self.state.pair_editing_url = false;
                if was_reader && self.state.auto_sync_progress && self.state.nostos_connected {
                    self.pending_signals.push(ShellSignal::RequestSync {
                        reason: SyncReason::BookClosed,
                    });
                }
                // A page of text leaves ghosts behind the covers.
                let mode = if was_reader {
                    RefreshMode::Full
                } else {
                    RefreshMode::Partial
                };
                self.render(display, mode);
            }
            Action::OpenPair => {
                self.clear_word_selection_state();
                self.state.screen = Screen::Pair;
                self.state.pair_editing_url = false;
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopics => {
                self.clear_word_selection_state();
                self.state.screen = Screen::Topics;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopicDetail(tid) => {
                self.clear_word_selection_state();
                self.state.selected_topic_id = Some(tid);
                self.state.topic_detail_page = 0;
                self.state.screen = Screen::TopicDetail;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenSync => {
                self.clear_word_selection_state();
                self.state.clear_status();
                self.state.screen = Screen::Sync;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenSettings => {
                self.clear_word_selection_state();
                self.state.revert_confirmation_armed = false;
                self.state.wifi_editing = WifiEditField::None;
                self.state.screen = Screen::Settings;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenWifi => {
                self.clear_word_selection_state();
                self.state.screen = Screen::Wifi;
                self.state.wifi_editing = WifiEditField::None;
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.state.wifi_status = Some("Loading Wi-Fi networks…".into());
                self.pending_signals.push(ShellSignal::RequestWifiListSaved);
                self.render(display, RefreshMode::Partial);
            }
            Action::ScanWifi => {
                self.state.wifi_editing = WifiEditField::None;
                self.state.wifi_status = Some("Scanning nearby Wi-Fi networks…".into());
                self.pending_signals.push(ShellSignal::RequestWifiScan);
                self.render(display, RefreshMode::Partial);
            }
            Action::SelectWifiNetwork(idx) => {
                if let Some(net) = self.state.wifi_networks.get(idx).cloned() {
                    let changed = self.state.wifi_ssid_draft != net.ssid;
                    self.state.wifi_ssid_draft = net.ssid.clone();
                    if changed {
                        self.state.wifi_password_draft.clear();
                    }
                    if !net.saved && net.secured {
                        self.state.wifi_editing = WifiEditField::Password;
                        self.state.kbd_shift = false;
                        self.state.kbd_symbols = false;
                        self.state.wifi_status =
                            Some(format!("Password required for {}", net.ssid));
                    } else {
                        self.state.wifi_editing = WifiEditField::None;
                        self.state.wifi_status = Some(if net.saved {
                            format!("Saved network {}", net.ssid)
                        } else {
                            format!("Open network {}", net.ssid)
                        });
                    }
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::EditWifiField(field) => {
                self.state.wifi_editing = field;
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::ConnectWifi => {
                let ssid = self.state.wifi_ssid_draft.trim().to_string();
                if ssid.is_empty() {
                    self.state.wifi_status = Some("No network selected".into());
                    self.render(display, RefreshMode::Partial);
                } else {
                    let password = self.state.wifi_password_draft.clone();
                    self.state.wifi_editing = WifiEditField::None;
                    self.state.wifi_status = Some(format!("Connecting to {ssid}…"));
                    self.pending_signals
                        .push(ShellSignal::RequestWifiConnect { ssid, password });
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::OpenBook(idx)
                if self.state.books.get(idx).is_some_and(|b| b.needs_download) =>
            {
                self.clear_word_selection_state();
                let book = &self.state.books[idx];
                let (id, title) = (book.id.clone(), book.title.clone());
                self.state.status_menu_book = None;
                self.state.set_status(format!("Downloading {title}…"));
                self.pending_signals
                    .push(ShellSignal::RequestDownloadBook { book_id: id });
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenBook(idx) => {
                self.clear_word_selection_state();
                self.state.status_menu_book = None;
                // Parsing a large book takes seconds on the Kobo CPU: show
                // that something is happening instead of a frozen library.
                let needs_load = self
                    .state
                    .books
                    .get(idx)
                    .is_some_and(|b| !b.loaded && b.file_path.is_some());
                let previous = self.state.status_banner.clone();
                if needs_load {
                    let title = self.state.books[idx].title.clone();
                    self.state.set_status(format!("Opening {title}…"));
                    self.render(display, RefreshMode::Partial);
                }
                self.state.open_book(idx);
                if needs_load {
                    self.state.status_banner = previous;
                }
                self.render(display, RefreshMode::Full);
            }
            Action::SetLibraryFilter(f) => {
                self.state.library_filter = f;
                self.state.library_page = 0;
                self.render(display, RefreshMode::Partial);
            }
            Action::CycleLibrarySort => {
                self.state.cycle_library_sort();
                self.render_typing(display);
            }
            Action::SetLibrarySort(sort) => {
                self.state.set_library_sort(sort);
                self.render_typing(display);
            }
            Action::ToggleLibrarySearch => {
                if self.state.library_search_open {
                    self.state.close_library_search();
                } else {
                    self.state.open_library_search();
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseLibrarySearch => {
                self.state.close_library_search();
                self.render(display, RefreshMode::Partial);
            }
            Action::ClearLibrarySearch => {
                self.state.clear_library_search();
                self.render_typing(display);
            }
            Action::ToggleLibrarySearchKeyboard => {
                self.state.library_search_keyboard_open = !self.state.library_search_keyboard_open;
                self.render(display, RefreshMode::Partial);
            }
            Action::LibraryPrevPage => {
                if self.state.library_page > 0 {
                    self.state.library_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::LibraryNextPage => {
                self.state.library_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::FilterKind(kind_idx) => {
                self.state.active_kind_filter =
                    kind_idx.and_then(|i| self.state.topic_kinds.get(i).map(|k| k.kind_id.clone()));
                self.state.topics_page = 0;
                self.render(display, RefreshMode::Partial);
            }
            Action::TopicsPrevPage => {
                if self.state.topics_page > 0 {
                    self.state.topics_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::TopicsNextPage => {
                self.state.topics_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::TopicDetailPrevPage => {
                if self.state.topic_detail_page > 0 {
                    self.state.topic_detail_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::TopicDetailNextPage => {
                self.state.topic_detail_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenNotes => {
                self.clear_word_selection_state();
                self.state.screen = Screen::Notes;
                self.render(display, RefreshMode::Partial);
            }
            Action::SetNotesFilter(f) => {
                self.state.notes_filter = f;
                self.state.notes_page = 0;
                self.render(display, RefreshMode::Partial);
            }
            Action::NotesPrevPage => {
                if self.state.notes_page > 0 {
                    self.state.notes_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::NotesNextPage => {
                self.state.notes_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::NextPage => {
                let prev_ch = self
                    .state
                    .active_book()
                    .and_then(|b| b.active_page())
                    .map(|p| p.chapter_index);
                let pdf_page = self
                    .state
                    .active_book()
                    .is_some_and(|b| b.is_pdf_page_view());
                if self.state.next_page() {
                    let next_ch = self
                        .state
                        .active_book()
                        .and_then(|b| b.active_page())
                        .map(|p| p.chapter_index);
                    // A PDF page has no book chapter; its synthetic page
                    // rows must not flip the waveform to a flashing Full.
                    let mode = if !pdf_page && prev_ch != next_ch {
                        RefreshMode::Full
                    } else {
                        RefreshMode::Partial
                    };
                    self.render_page(display, mode);
                }
            }
            Action::PrevPage => {
                let prev_ch = self
                    .state
                    .active_book()
                    .and_then(|b| b.active_page())
                    .map(|p| p.chapter_index);
                let pdf_page = self
                    .state
                    .active_book()
                    .is_some_and(|b| b.is_pdf_page_view());
                if self.state.prev_page() {
                    let next_ch = self
                        .state
                        .active_book()
                        .and_then(|b| b.active_page())
                        .map(|p| p.chapter_index);
                    let mode = if !pdf_page && prev_ch != next_ch {
                        RefreshMode::Full
                    } else {
                        RefreshMode::Partial
                    };
                    self.render_page(display, mode);
                }
            }
            Action::ToggleReaderOverlay => {
                self.state.reader_overlay_open = !self.state.reader_overlay_open;
                if !self.state.reader_overlay_open {
                    self.state.toc_open = false;
                    self.state.typography_sheet_open = false;
                    self.state.highlights_panel_open = false;
                    self.state.scrubber_preview_page = None;
                    self.state.goto_page_open = false;
                    self.state.goto_page_draft.clear();
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseReaderOverlay => {
                self.state.reader_overlay_open = false;
                self.state.toc_open = false;
                self.state.typography_sheet_open = false;
                self.state.highlights_panel_open = false;
                self.state.scrubber_preview_page = None;
                self.state.goto_page_open = false;
                self.state.goto_page_draft.clear();
                self.slider_draft = None;
                self.active_slider = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseReaderModal => {
                self.state.lookup.confirm_read_again = false;
                self.state.reader_overlay_open = false;
                self.state.toc_open = false;
                self.state.typography_sheet_open = false;
                self.state.highlights_panel_open = false;
                self.state.annotation_sheet_open = false;
                self.state.clear_definition();
                self.state.transient_highlight_id = None;
                self.state.scrubber_preview_page = None;
                self.state.goto_page_open = false;
                self.state.goto_page_draft.clear();
                self.clear_word_selection_state();
                self.slider_draft = None;
                self.active_slider = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::ScrubberPreview(page) => {
                let last = self
                    .state
                    .active_book()
                    .map(|b| b.total_pages.saturating_sub(1))
                    .unwrap_or(0);
                self.state.scrubber_preview_page = Some(page.min(last));
                self.render_typing(display);
            }
            Action::ConfirmScrubberJump => {
                if let Some(target) = self.state.scrubber_preview_page {
                    if self.state.jump_to_page(target) {
                        self.render(display, RefreshMode::Full);
                    } else {
                        self.apply_action(Action::CloseReaderOverlay, display);
                    }
                }
            }
            Action::OpenGoToPage => {
                self.state.goto_page_open = true;
                self.state.goto_page_draft.clear();
                self.state.toc_open = false;
                self.state.highlights_panel_open = false;
                self.state.typography_sheet_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseGoToPage => {
                self.state.goto_page_open = false;
                self.state.goto_page_draft.clear();
                self.render(display, RefreshMode::Partial);
            }
            Action::GoToPageDigit(ch) => {
                if ch.is_ascii_digit() && self.state.goto_page_draft.len() < 6 {
                    if self.state.goto_page_draft == "0" {
                        self.state.goto_page_draft.clear();
                    }
                    self.state.goto_page_draft.push(ch);
                    self.render_typing(display);
                }
            }
            Action::GoToPageBackspace => {
                if self.state.goto_page_draft.pop().is_some() {
                    self.render_typing(display);
                }
            }
            Action::ConfirmGoToPage => {
                let total = self.state.active_book().map(|b| b.total_pages).unwrap_or(1);
                if let Ok(page_1based) = self.state.goto_page_draft.parse::<usize>() {
                    if page_1based >= 1 && page_1based <= total {
                        if self.state.jump_to_page(page_1based - 1) {
                            self.render(display, RefreshMode::Full);
                        } else {
                            self.apply_action(Action::CloseReaderOverlay, display);
                        }
                    }
                }
            }
            Action::JumpBack => {
                if self.state.jump_back() {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::DismissJumpBack => {
                self.state.dismiss_jump_back();
                self.render(display, RefreshMode::Partial);
            }
            Action::LookupGoBack => {
                if self.state.lookup_go_back() {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::LookupReadFromHere => {
                if self.state.lookup_read_from_here() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::LookupReadAgain => {
                if self.state.lookup_request_read_again() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::LookupConfirmReadAgain => {
                if self.state.lookup_confirm_read_again() {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::LookupCancelReadAgain => {
                if self.state.lookup_cancel_read_again() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::PlaceMovedUndo => {
                if self.state.place_moved_undo() {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::DismissPlaceMovedUndo => {
                if self.state.dismiss_place_moved_undo() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::ResumeOfferContinue => {
                if self.state.resume_offer_continue() {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::ResumeOfferDismiss => {
                if self.state.resume_offer_dismiss() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::ToggleToc => {
                self.state.toc_open = !self.state.toc_open;
                self.state.toc_page = None;
                self.state.typography_sheet_open = false;
                self.state.highlights_panel_open = false;
                self.state.goto_page_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::HighlightsPrevPage => {
                self.state.highlights_page = self.state.highlights_page.saturating_sub(1);
                self.render(display, RefreshMode::Partial);
            }
            Action::HighlightsNextPage => {
                // Clamped to the last page while drawing.
                self.state.highlights_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::TocPrevPage => {
                if let Some(p) = self.state.toc_page {
                    self.state.toc_page = Some(p.saturating_sub(1));
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::TocNextPage => {
                // Clamped to the last page while drawing.
                self.state.toc_page = Some(self.state.toc_page.unwrap_or(0) + 1);
                self.render(display, RefreshMode::Partial);
            }
            Action::JumpToChapter(ch) => {
                self.state.jump_to_chapter(ch);
                self.render(display, RefreshMode::Full);
            }
            Action::FollowLink {
                chapter_index,
                paragraph_index,
                char_offset,
            } => {
                if self
                    .state
                    .follow_link(chapter_index, paragraph_index, char_offset)
                {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::ToggleTypography => {
                self.state.typography_sheet_open = !self.state.typography_sheet_open;
                self.state.toc_open = false;
                self.state.highlights_panel_open = false;
                self.state.goto_page_open = false;
                if !self.state.typography_sheet_open {
                    self.slider_draft = None;
                    self.active_slider = None;
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::SetDisplayTab(tab) => {
                self.state.set_display_tab(tab);
                self.slider_draft = None;
                self.active_slider = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::SetSettingsTab(tab) => {
                self.state.set_settings_tab(tab);
                self.state.revert_confirmation_armed = false;
                self.slider_draft = None;
                self.active_slider = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::SetPdfViewMode(mode) => {
                if self.state.set_pdf_view_mode(mode) {
                    self.slider_draft = None;
                    self.active_slider = None;
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::SetPdfZoom(zoom) => {
                if self.state.set_pdf_zoom(zoom) {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::FontLarger => {
                self.adjust_typography(display, |t| t.increase_font());
                self.slider_draft = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::FontSmaller => {
                self.adjust_typography(display, |t| t.decrease_font());
                self.slider_draft = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::SetFontSizeStop(index) => {
                self.adjust_typography(display, |t| t.set_font_size_stop(index));
                self.slider_draft = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::CycleMargin => {
                self.adjust_typography(display, |t| t.cycle_margin());
                self.render(display, RefreshMode::Partial);
            }
            Action::SetMarginStop(index) => {
                self.adjust_typography(display, |t| t.set_margin_stop(index));
                self.render(display, RefreshMode::Partial);
            }
            Action::CycleLineHeight => {
                self.adjust_typography(display, |t| t.cycle_line_height());
                self.render(display, RefreshMode::Partial);
            }
            Action::SetLineHeightStop(index) => {
                self.adjust_typography(display, |t| t.set_line_height_stop(index));
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleTypeface => {
                self.adjust_typography(display, |t| {
                    t.typeface = match t.typeface {
                        Typeface::Libron => Typeface::Serif,
                        Typeface::Serif => Typeface::Sans,
                        Typeface::Sans => Typeface::Libron,
                    };
                });
                self.render(display, RefreshMode::Partial);
            }
            Action::SetTypeface(face) => {
                self.adjust_typography(display, |t| t.typeface = face);
                self.render(display, RefreshMode::Partial);
            }
            Action::SetBrightness(percent) => {
                let next = percent.min(100);
                if self.state.frontlight_percent != next {
                    self.state.set_frontlight_percent(next);
                    self.push_frontlight_signal();
                    self.render_typing(display);
                }
            }
            Action::SetWarmth(percent) => {
                let next = percent.min(100);
                if self.state.warmth_percent != next {
                    self.state.set_warmth_percent(next);
                    self.push_frontlight_signal();
                    self.render_typing(display);
                }
            }
            Action::OpenStatusMenu(idx) => {
                self.state.status_menu_book = Some(idx);
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseStatusMenu => {
                self.state.status_menu_book = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::SetReadingStatus(idx, status) => {
                self.state.set_book_reading_status(idx, status);
                self.state.status_menu_book = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::SelectEdition(book_id) => {
                if self.state.select_edition(&book_id) {
                    self.state.status_menu_book = None;
                    let download = self
                        .state
                        .books
                        .iter()
                        .find(|b| b.id == book_id && b.needs_download)
                        .map(|b| (b.id.clone(), b.title.clone()));
                    if let Some((id, title)) = download {
                        self.state.set_status(format!("Downloading {title}…"));
                        self.pending_signals
                            .push(ShellSignal::RequestDownloadBook { book_id: id });
                    }
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::SetFullRefreshInterval(pages) => {
                self.state.set_full_refresh_interval(pages);
                self.partial_count = 0;
                self.render_typing(display);
            }
            Action::CycleFullRefreshInterval => {
                let next = match self.state.typography.full_refresh_interval {
                    1 => 6,
                    6 => 12,
                    12 => 0,
                    _ => 1,
                };
                self.state.set_full_refresh_interval(next);
                self.partial_count = 0;
                self.render_typing(display);
            }
            Action::SetFooterProgress(mode) => {
                let current = self.state.typography.footer_progress;
                if current != mode {
                    // Book and Chapter share one compact strip frame, so only
                    // showing/hiding the footer reflows; keep the first visible
                    // words anchored when it does.
                    if current.is_visible() != mode.is_visible() {
                        // Anchor on the words currently at the top of the page
                        // rather than an older pre-reflow anchor, so toggling
                        // back also keeps the visible words on screen.
                        if let Some(book) = self.state.books.get_mut(self.state.active_book_index) {
                            book.reflow_anchor = None;
                        }
                        self.adjust_typography(display, |t| t.footer_progress = mode);
                    } else {
                        self.state.set_footer_progress(mode);
                    }
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::SetNightMode(dark) => {
                self.state.set_night_mode(dark);
                self.render(display, RefreshMode::Full);
            }
            Action::ToggleNightMode => {
                let next = !self.state.typography.night_mode;
                self.state.set_night_mode(next);
                self.render(display, RefreshMode::Full);
            }
            Action::ToggleHighlightsPanel => {
                self.state.highlights_page = 0;
                self.state.highlights_panel_open = !self.state.highlights_panel_open;
                self.state.toc_open = false;
                self.state.typography_sheet_open = false;
                self.state.goto_page_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenHighlight(idx) => {
                if self.state.open_highlight(idx) {
                    self.clear_word_selection_state();
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::HighlightParagraph(para_idx) => {
                if self.state.active_book().is_some_and(|b| b.open_failed) {
                    return;
                }
                self.state.transient_highlight_id = None;
                let Some(book) = self.state.active_book().cloned() else {
                    return;
                };
                let chapter_idx = book.active_page().map(|p| p.chapter_index).unwrap_or(0);
                if let Some(existing_idx) = self.state.highlights.iter().position(|h| {
                    h.book_id == book.id
                        && matches!(
                            h.place,
                            ruelle_core::HighlightPlace::Text {
                                chapter_index,
                                start_paragraph,
                                end_paragraph,
                                ..
                            } if chapter_index == chapter_idx
                                && start_paragraph == para_idx
                                && end_paragraph == para_idx
                        )
                        && h.start_char.is_none()
                        && h.end_char.is_none()
                }) {
                    self.state.active_highlight_index = Some(existing_idx);
                    self.state.annotation_sheet_open = true;
                } else {
                    // The whole paragraph, also when the page shows only part of it.
                    let selected_text = book
                        .document
                        .chapters
                        .get(chapter_idx)
                        .and_then(|c| c.paragraphs.get(para_idx))
                        .cloned()
                        .unwrap_or_default();
                    if !selected_text.is_empty() {
                        self.state.add_highlight(
                            book.id,
                            (chapter_idx, para_idx),
                            selected_text,
                            String::new(),
                            self.state.active_pen,
                            vec![],
                        );
                    }
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseAnnotationSheet => {
                self.state.annotation_sheet_open = false;
                self.state.transient_highlight_id = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::DefineActiveWord => {
                let Some(hl_idx) = self.state.active_highlight_index else {
                    return;
                };
                let Some(hl) = self.state.highlights.get(hl_idx).cloned() else {
                    return;
                };
                let raw_word = hl.selected_text.trim().to_string();
                if !ruelle_core::dictionary::is_lookup_word(&raw_word) {
                    return;
                }
                let target = ruelle_core::DefinitionTarget {
                    book_id: hl.book_id.clone(),
                    chapter_index: hl.chapter_index,
                    paragraph_index: hl.paragraph_index,
                    start_char: hl.start_char,
                    end_char: hl.end_char,
                    raw_word: raw_word.clone(),
                    selected_text: hl.selected_text.clone(),
                };
                let transient =
                    self.state.transient_highlight_id.as_deref() == Some(hl.id.as_str());
                if transient {
                    // Looking up a freshly long-pressed word must not leave an
                    // unwanted highlight behind. The target still lets the
                    // Definition sheet save it again with Highlight.
                    self.state.delete_active_highlight();
                } else {
                    self.state.annotation_sheet_open = false;
                }
                self.state.transient_highlight_id = None;
                self.word_select_mode = false;
                self.word_select_editing_active = false;
                self.active_selection = None;
                self.state.definition_sheet_open = true;
                self.state.definition_page = 0;
                self.state.definition_word = raw_word.clone();
                self.state.definition_lookup = Some(self.state.dictionary.lookup(&raw_word));
                self.state.definition_target = Some(target);
                self.render(display, RefreshMode::Partial);
            }
            Action::HighlightDefinitionWord => {
                let Some(target) = self.state.definition_target.clone() else {
                    return;
                };
                if self.word_target_is_highlighted(&target) {
                    return;
                }
                let span = match (target.start_char, target.end_char) {
                    (Some(start), Some(end)) if start < end => Some((start, end)),
                    _ => None,
                };
                let selected_text = if target.selected_text.trim().is_empty() {
                    target.raw_word.clone()
                } else {
                    target.selected_text.clone()
                };
                self.state.add_highlight_span(
                    target.book_id.clone(),
                    (target.chapter_index, target.paragraph_index),
                    span,
                    selected_text,
                    String::new(),
                    self.state.active_pen,
                    Vec::new(),
                );
                self.state.annotation_sheet_open = false;
                self.state.definition_sheet_open = true;
                self.state.transient_highlight_id = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseDefinition => {
                self.state.clear_definition();
                self.render(display, RefreshMode::Partial);
            }
            Action::DefinitionPrevPage => {
                if self.state.definition_page > 0 {
                    self.state.definition_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::DefinitionNextPage => {
                if !self.state.definition_sheet_open {
                    return;
                }
                let spec = display.spec();
                let m = Metrics::for_dpi(spec.dpi);
                let layout = self.definition_layout(m, spec.width as f32, spec.height as f32);
                if self.state.definition_page + 1 < layout.pages.len() {
                    self.state.definition_page += 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::SelectPen(pen) => {
                self.state.transient_highlight_id = None;
                self.state.set_active_highlight_colour(pen);
                self.render(display, RefreshMode::Partial);
            }
            Action::DeleteActiveHighlight => {
                self.note_draft_target = None;
                self.state.transient_highlight_id = None;
                self.state.delete_active_highlight();
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopicPicker => {
                self.clear_word_selection_state();
                self.state.topic_search_query.clear();
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.state.screen = Screen::TopicPicker;
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleTopicOnActive(tid) => {
                self.state.transient_highlight_id = None;
                self.state.toggle_topic_on_active_highlight(&tid);
                self.render(display, RefreshMode::Partial);
            }
            Action::CreateSearchedTopic(kind_id) => {
                let name = self.state.topic_search_query.trim().to_string();
                if !name.is_empty() {
                    self.state.transient_highlight_id = None;
                    let tid = self.state.ensure_topic(&name, kind_id);
                    if let Some(idx) = self.state.active_highlight_index {
                        if let Some(hl) = self.state.highlights.get(idx) {
                            if !hl.topic_ids.contains(&tid) {
                                self.state.toggle_topic_on_active_highlight(&tid);
                            }
                        }
                    }
                    self.state.topic_search_query.clear();
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseTopicPicker => {
                self.state.screen = Screen::Reader;
                self.state.annotation_sheet_open = true;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenNoteComposer => {
                self.clear_word_selection_state();
                let active = self
                    .state
                    .active_highlight_index
                    .and_then(|i| self.state.highlights.get(i));
                let target = active.map(|h| h.id.clone());
                let existing = active.map(|h| h.note.clone()).unwrap_or_default();
                if target.is_none() || self.note_draft_target != target {
                    self.state.note_draft = existing;
                    self.note_draft_target = target;
                }
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.state.screen = Screen::NoteComposer;
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleShift => {
                self.state.kbd_shift = !self.state.kbd_shift;
                self.render_typing(display);
            }
            Action::ToggleSymbols => {
                self.state.kbd_symbols = !self.state.kbd_symbols;
                self.state.kbd_shift = false;
                self.render_typing(display);
            }
            Action::KeyChar(ch) => {
                let typed = if self.state.kbd_shift && ch.is_alphabetic() {
                    self.state.kbd_shift = false;
                    ch.to_uppercase().next().unwrap_or(ch)
                } else {
                    ch
                };
                if self.state.screen == Screen::Reader && self.state.goto_page_open {
                    if typed.is_ascii_digit() && self.state.goto_page_draft.len() < 6 {
                        if self.state.goto_page_draft == "0" {
                            self.state.goto_page_draft.clear();
                        }
                        self.state.goto_page_draft.push(typed);
                        self.render_typing(display);
                    }
                } else if self
                    .state
                    .edit_text(TextEdit::Insert(typed.encode_utf8(&mut [0; 4])))
                {
                    self.render_typing(display);
                }
            }
            Action::KeyBackspace => {
                let changed = if self.state.screen == Screen::Reader && self.state.goto_page_open {
                    self.state.goto_page_draft.pop().is_some()
                } else {
                    self.state.edit_text(TextEdit::Backspace)
                };
                if changed {
                    self.render_typing(display);
                }
            }
            Action::KeyDeleteWord => {
                if self.state.edit_text(TextEdit::DeleteWord) {
                    self.render_typing(display);
                }
            }
            Action::CaretLeft => self.move_caret(CaretMove::Left, display),
            Action::CaretRight => self.move_caret(CaretMove::Right, display),
            Action::CaretWordLeft => self.move_caret(CaretMove::WordLeft, display),
            Action::CaretWordRight => self.move_caret(CaretMove::WordRight, display),
            Action::KeyWikilinkPrefix => {
                if self.state.screen == Screen::NoteComposer {
                    self.state.edit_text(TextEdit::Insert("[["));
                    self.render_typing(display);
                }
            }
            Action::InsertWikilink(name) => {
                self.state.insert_wikilink_completion(&name);
                self.render(display, RefreshMode::Partial);
            }
            Action::CommitNote => {
                self.state.transient_highlight_id = None;
                self.state.commit_note_draft();
                self.note_draft_target = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::CancelNote => {
                self.state.transient_highlight_id = None;
                let existing = self
                    .state
                    .active_highlight_index
                    .and_then(|i| self.state.highlights.get(i))
                    .map(|h| h.note.clone())
                    .unwrap_or_default();
                self.state.note_draft = existing;
                self.note_draft_target = None;
                self.state.screen = Screen::Reader;
                self.state.annotation_sheet_open = true;
                self.render(display, RefreshMode::Partial);
            }
            Action::JumpToRemoteProgress => {
                if self.state.accept_remote_progress_for_active_book() {
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::DismissRemoteProgress => {
                self.state.dismiss_remote_progress_for_active_book();
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleAutoSyncProgress => {
                self.state.toggle_auto_sync_progress();
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleSleepScreenMode => {
                self.state.toggle_sleep_screen_mode();
                self.render_typing(display);
            }
            Action::FrontlightDelta(delta) => {
                let next =
                    (self.state.frontlight_percent as i16 + delta as i16).clamp(0, 100) as u8;
                self.state.set_frontlight_percent(next);
                self.push_frontlight_signal();
                self.render_typing(display);
            }
            Action::WarmthDelta(delta) => {
                let next = (self.state.warmth_percent as i16 + delta as i16).clamp(0, 100) as u8;
                self.state.set_warmth_percent(next);
                self.push_frontlight_signal();
                self.render_typing(display);
            }
            Action::ExportMarkdown => {
                self.state.set_status("Exporting highlights to Markdown…");
                self.pending_signals
                    .push(ShellSignal::RequestExportMarkdown);
                self.render(display, RefreshMode::Partial);
            }
            Action::ConnectUsb => {
                self.state.set_status("USB storage active");
                self.pending_signals.push(ShellSignal::RequestUsbConnect);
                self.render(display, RefreshMode::Partial);
            }
            Action::CheckForUpdate => {
                self.state.update_state = ruelle_core::UpdateState::Checking;
                self.state.clear_status();
                self.pending_signals.push(ShellSignal::RequestCheckUpdate);
                self.render(display, RefreshMode::Partial);
            }
            Action::InstallUpdate => {
                if let ruelle_core::UpdateState::Available { version, .. } =
                    self.state.update_state.clone()
                {
                    self.state.update_state = ruelle_core::UpdateState::Installing {
                        version: version.clone(),
                    };
                    self.state.clear_status();
                    self.pending_signals
                        .push(ShellSignal::RequestInstallUpdate { version });
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::ReindexBooks => {
                self.state
                    .set_status("Scanning Books/ for EPUB & PDF files…");
                self.pending_signals.push(ShellSignal::RequestReindexBooks);
                self.render(display, RefreshMode::Partial);
            }
            Action::TogglePairUrlEdit => {
                self.state.pair_editing_url = !self.state.pair_editing_url;
                if !self.state.pair_editing_url {
                    let url = self.state.nostos_server_url.trim().to_string();
                    self.state.set_nostos_server_url(url);
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::StartPair => {
                self.state.pair_editing_url = false;
                let url = self.state.nostos_server_url.trim().to_string();
                self.state.set_nostos_server_url(url.clone());
                self.state.pair_status = Some("Requesting pairing code…".into());
                self.pending_signals.push(ShellSignal::RequestStartPair {
                    server_url: url,
                    device_name: self.state.device_name.clone(),
                });
                self.render(display, RefreshMode::Partial);
            }
            Action::PollPair => {
                if let Some(pair_id) = self.state.pair_id.clone() {
                    self.state.pair_status = Some("Checking Nostos pairing approval…".into());
                    self.pending_signals.push(ShellSignal::RequestPollPair {
                        server_url: self.state.nostos_server_url.clone(),
                        pair_id,
                    });
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::UnpairNostos => {
                self.state.nostos_connected = false;
                self.state.pair_code = None;
                self.state.pair_id = None;
                self.state.pair_status = None;
                self.state.set_status("Unpairing from Nostos…");
                self.pending_signals.push(ShellSignal::RequestUnpair);
                self.render(display, RefreshMode::Partial);
            }
            Action::DismissStatusBanner => {
                self.state.clear_status();
                self.render(display, RefreshMode::Partial);
            }
            Action::ArmRevertToNickel => {
                self.state.revert_confirmation_armed = true;
                self.render(display, RefreshMode::Partial);
            }
            Action::ConfirmRevertToNickel => {
                self.pending_signals
                    .push(ShellSignal::RequestRevertToNickel);
                self.render(display, RefreshMode::Full);
            }
            Action::CancelRevertToNickel => {
                self.state.revert_confirmation_armed = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::RunSyncNow => {
                self.state.clear_status();
                self.state.screen = Screen::Sync;
                if !self.state.sync_in_progress {
                    self.state.begin_sync();
                    self.pending_signals.push(ShellSignal::RequestSync {
                        reason: SyncReason::Manual,
                    });
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CancelSync => {
                if self.state.sync_in_progress {
                    self.pending_signals.push(ShellSignal::RequestCancelSync);
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenStorage => {
                self.clear_word_selection_state();
                self.state.storage_page = 0;
                self.state.storage_selected_book_ids.clear();
                self.state.pending_removal = None;
                self.state.screen = Screen::Storage;
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleDownloadPolicy => {
                self.state.toggle_download_policy();
                self.render_typing(display);
            }
            Action::ToggleStorageSelect(book_id) => {
                self.state.toggle_storage_select(&book_id);
                self.render_typing(display);
            }
            Action::RemoveSelectedDownloads => {
                let ids = self.state.storage_selected_book_ids.clone();
                let bytes = self
                    .state
                    .removal_bytes(&self.state.removal_candidates(&ids));
                if let Some(removed) = self.state.request_remove_downloads(&ids) {
                    self.report_removed_downloads(removed, bytes);
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::RemoveFinishedDownloads => {
                let ids = self.state.finished_download_ids();
                let bytes = self.state.removal_bytes(&ids);
                if let Some(removed) = self.state.request_remove_downloads(&ids) {
                    if removed > 0 {
                        self.report_removed_downloads(removed, bytes);
                    } else {
                        self.state.set_status("No finished books");
                    }
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::ConfirmRemoveDownloads => {
                let bytes = self
                    .state
                    .pending_removal
                    .as_ref()
                    .map_or(0, |p| p.bytes_freed);
                let removed = self.state.confirm_pending_removal();
                if removed > 0 {
                    self.report_removed_downloads(removed, bytes);
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CancelRemoveDownloads => {
                self.state.cancel_pending_removal();
                self.render(display, RefreshMode::Partial);
            }
            Action::StoragePrevPage => {
                if self.state.storage_page > 0 {
                    self.state.storage_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::StorageNextPage => {
                self.state.storage_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenBookSearch => {
                self.clear_word_selection_state();
                self.state.open_book_search();
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseBookSearch => {
                self.state.cancel_book_search_job_now();
                self.state.screen = Screen::Reader;
                self.render(display, RefreshMode::Full);
            }
            Action::ClearBookSearch => {
                self.state.clear_book_search();
                self.render_typing(display);
            }
            Action::ToggleBookSearchKeyboard => {
                self.state.book_search_keyboard_open = !self.state.book_search_keyboard_open;
                self.render(display, RefreshMode::Partial);
            }
            Action::BookSearchPrevPage => {
                if self.state.book_search_page > 0 {
                    self.state.book_search_page -= 1;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::BookSearchNextPage => {
                self.state.book_search_page += 1;
                self.render(display, RefreshMode::Partial);
            }
            Action::SelectBookSearchHit(idx) => {
                if self.state.select_book_search_hit(idx) {
                    self.clear_word_selection_state();
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::HighlightSpan {
                chapter_index,
                paragraph_index,
                start_char,
                end_char,
            } => {
                if self.state.active_book().is_some_and(|b| b.open_failed) {
                    return;
                }
                let Some(book) = self.state.active_book().cloned() else {
                    return;
                };
                self.word_select_mode = false;
                self.active_selection = None;
                self.state.transient_highlight_id = None;
                let para_len = book
                    .document
                    .chapters
                    .get(chapter_index)
                    .and_then(|c| c.paragraphs.get(paragraph_index))
                    .map(|p| p.chars().count())
                    .unwrap_or(0);
                let lo = start_char.min(end_char).min(para_len);
                let hi = start_char.max(end_char).min(para_len);
                if lo >= hi {
                    return;
                }
                let span = if lo == 0 && hi == para_len {
                    None
                } else {
                    Some((lo, hi))
                };
                if self.word_select_editing_active {
                    self.word_select_editing_active = false;
                    self.state
                        .update_active_highlight_span((chapter_index, paragraph_index), span);
                    self.state.annotation_sheet_open = true;
                } else {
                    self.state.add_highlight_span(
                        book.id,
                        (chapter_index, paragraph_index),
                        span,
                        String::new(),
                        String::new(),
                        self.state.active_pen,
                        vec![],
                    );
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::StartWordSelection => {
                self.state.annotation_sheet_open = false;
                self.state.transient_highlight_id = None;
                self.state.clear_definition();
                self.word_select_mode = true;
                self.word_select_editing_active = self.state.active_highlight_index.is_some();
                self.active_selection = None;
                self.render(display, RefreshMode::Partial);
            }
            Action::CancelWordSelection => {
                let reopen = self.word_select_editing_active;
                self.word_select_mode = false;
                self.word_select_editing_active = false;
                self.active_selection = None;
                if reopen && self.state.active_highlight_index.is_some() {
                    self.state.annotation_sheet_open = true;
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CommitWordSelection => {
                if let Some(sel) = self.active_selection.take() {
                    let (start_char, end_char) = sel.char_range();
                    self.apply_action(
                        Action::HighlightSpan {
                            chapter_index: sel.chapter_index,
                            paragraph_index: sel.paragraph_index,
                            start_char,
                            end_char,
                        },
                        display,
                    );
                }
            }
            Action::SelectWholeParagraph => {
                if self.word_select_editing_active {
                    if let Some(idx) = self.state.active_highlight_index {
                        if let Some((ch, para)) =
                            self.state.highlights.get(idx).map(|h| match h.place {
                                ruelle_core::HighlightPlace::Text {
                                    chapter_index,
                                    start_paragraph,
                                    ..
                                } => (chapter_index, start_paragraph),
                                _ => (h.chapter_index, h.paragraph_index),
                            })
                        {
                            self.state.update_active_highlight_span((ch, para), None);
                        }
                    }
                    self.word_select_mode = false;
                    self.word_select_editing_active = false;
                    self.active_selection = None;
                    self.state.annotation_sheet_open = true;
                    self.render(display, RefreshMode::Partial);
                } else if let Some(sel) = self.active_selection.take() {
                    self.word_select_mode = false;
                    self.apply_action(Action::HighlightParagraph(sel.paragraph_index), display);
                }
            }
            Action::Noop => {}
        }
    }

    fn report_removed_downloads(&mut self, removed: usize, bytes_freed: u64) {
        if removed == 0 {
            return;
        }
        let noun = if removed == 1 { "book" } else { "books" };
        self.state.set_status(format!(
            "Removed {removed} {noun} · {} freed",
            ruelle_core::format_bytes(bytes_freed)
        ));
    }

    pub(crate) fn register_hit(&mut self, x: f32, y: f32, w: f32, h: f32, action: Action) {
        if w > 0.0 && h > 0.0 {
            let mut rect = Rect {
                x: x.max(0.0) as u32,
                y: y.max(0.0) as u32,
                width: w as u32,
                height: h as u32,
            };
            let drawn = rect;
            // Every pointer target is at least 9 mm (TAP_H) in both directions
            // and stays on the display. Documented exceptions are the compact
            // on-screen keyboard/keypad keys, tab labels that share a row, and
            // highlighted text lines inside a page.
            let dpi = self.state.viewport_dpi.clamp(160, 400) as f32;
            let min_tap = (crate::ui::TAP_H * dpi / 300.0).round() as u32;
            let (expand_w, expand_h) = match &action {
                Action::Noop => (false, false),
                // In-page highlighted lines follow the text line box; passage
                // cards on Notes/Topic Detail are normal touch targets.
                Action::OpenHighlight(_) => (
                    self.state.screen != Screen::Reader,
                    self.state.screen != Screen::Reader,
                ),
                // In-page note and index links follow the text line box.
                Action::FollowLink { .. } => (false, false),
                Action::KeyChar(_)
                | Action::KeyBackspace
                | Action::ToggleShift
                | Action::ToggleSymbols
                | Action::KeyWikilinkPrefix
                | Action::CaretLeft
                | Action::CaretRight
                | Action::ShowAccents(_)
                | Action::DismissAccents
                | Action::GoToPageDigit(_)
                | Action::GoToPageBackspace
                | Action::CloseGoToPage => (false, false),
                Action::SetSettingsTab(_)
                | Action::SetLibraryFilter(_)
                | Action::SetNotesFilter(_)
                | Action::FilterKind(_) => (false, true),
                _ => (true, true),
            };
            if expand_w && rect.width < min_tap {
                let grow = min_tap - rect.width;
                rect.x = rect.x.saturating_sub(grow / 2);
                rect.width = min_tap;
            }
            if expand_h && rect.height < min_tap {
                let grow = min_tap - rect.height;
                rect.y = rect.y.saturating_sub(grow / 2);
                rect.height = min_tap;
            }
            let vw = self.state.viewport_w;
            let vh = self.state.viewport_h;
            if vw > 0 && vh > 0 {
                rect.width = rect.width.min(vw);
                rect.height = rect.height.min(vh);
                rect.x = rect.x.min(vw - rect.width);
                rect.y = rect.y.min(vh - rect.height);
            }
            self.hit_zones.push(HitZone {
                rect,
                drawn,
                action,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::TAP_H;
    use ruelle_platform::{DeviceProfile, DisplaySpec};
    use std::time::Duration;

    struct TestDisplay {
        spec: DisplaySpec,
        pixels: Vec<u8>,
        flushes: usize,
        log: Vec<(Rect, RefreshMode)>,
    }

    impl TestDisplay {
        fn new(profile: DeviceProfile) -> Self {
            let spec = profile.spec();
            Self {
                spec,
                pixels: vec![255; (spec.width * spec.height * 4) as usize],
                flushes: 0,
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
            self.flushes += 1;
            self.log.push((rect, mode));
        }
    }

    #[test]
    fn empty_library_and_sleep_screen_render_without_panic() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::empty_offline(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);

        shell.render(&mut display, RefreshMode::Full);
        assert_eq!(shell.state.screen, Screen::FirstRun);

        // Tap Connect to Nostos -> Pair screen
        let (x, y) = shell.hit_center(&Action::OpenPair).expect("pair CTA");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::Pair);

        // Tap Continue Offline -> empty Library
        let (x, y) = shell.hit_center(&Action::OpenLibrary).expect("offline CTA");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::Library);

        // Render Sleep Screen safely even with 0 books
        shell.render_sleep_screen(&mut display);
        assert!(display.flushes >= 4);
    }

    #[test]
    fn notes_screen_opens_from_nav_and_filters() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);

        let (x, y) = shell.hit_center(&Action::OpenNotes).expect("Notes tab");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::Notes);

        // Newest passage first, and each row opens its highlight.
        let newest = shell.state.highlights.len() - 1;
        assert!(shell.hit_center(&Action::OpenHighlight(newest)).is_some());

        let (x, y) = shell
            .hit_center(&Action::SetNotesFilter(NotesFilter::Unsynced))
            .expect("Not synced tab");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.notes_filter, NotesFilter::Unsynced);
        for idx in 0..shell.state.highlights.len() {
            let shown = shell.hit_center(&Action::OpenHighlight(idx)).is_some();
            assert_eq!(shown, !shell.state.highlights[idx].synced);
        }

        // Page buttons step through Notes pages.
        shell.apply_action(Action::NotesNextPage, &mut display);
        assert_eq!(shell.state.notes_page, 0, "one page clamps back to 0");
    }

    #[test]
    fn wiki_links_show_as_names_in_read_only_views_and_stay_in_the_editor() {
        let raw =
            "Direct echo of Montaigne's back shop — compare with [[Solitude]] and [[Stoicism]].";
        let plain = "Direct echo of Montaigne's back shop — compare with Solitude and Stoicism.";
        let state = |note: &str| {
            let mut state = AppState::sample();
            state.highlights[0].note = note.into();
            state
        };
        type Setup = fn(&mut Shell, &mut TestDisplay);
        let views: [(&str, Setup); 4] = [
            ("notes", |s, d| s.apply_action(Action::OpenNotes, d)),
            ("topic detail", |s, d| {
                s.apply_action(Action::OpenTopicDetail("t-solitude".into()), d)
            }),
            ("highlights panel", |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::ToggleReaderOverlay, d);
                s.apply_action(Action::ToggleHighlightsPanel, d);
            }),
            ("annotation sheet", |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::OpenHighlight(0), d);
            }),
        ];
        for (name, setup) in views {
            let mut raw_shell = Shell::new(
                state(raw),
                FontPack::load_default().expect("fonts embedded"),
            );
            let mut raw_display = TestDisplay::new(DeviceProfile::ClaraBw);
            setup(&mut raw_shell, &mut raw_display);
            let mut plain_shell = Shell::new(
                state(plain),
                FontPack::load_default().expect("fonts embedded"),
            );
            let mut plain_display = TestDisplay::new(DeviceProfile::ClaraBw);
            setup(&mut plain_shell, &mut plain_display);
            assert_eq!(
                raw_display.pixels, plain_display.pixels,
                "{name}: raw wiki brackets must display like the plain name"
            );
            assert_eq!(
                raw_shell.state.highlights[0].note, raw,
                "{name}: stored note must stay unchanged"
            );
        }

        // The note editor keeps the raw markup for editing.
        let mut shell = Shell::new(
            state(raw),
            FontPack::load_default().expect("fonts embedded"),
        );
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::OpenHighlight(0), &mut display);
        shell.apply_action(Action::OpenNoteComposer, &mut display);
        assert_eq!(shell.state.note_draft, raw);
        assert_eq!(shell.state.highlights[0].note, raw);
    }

    #[test]
    fn a_highlight_is_drawn_only_in_its_own_paragraph() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let para = shell.word_boxes[0].paragraph_index;
        assert!(shell.word_boxes.iter().any(|w| w.paragraph_index != para));
        shell.apply_action(Action::HighlightParagraph(para), &mut display);
        let idx = shell.state.active_highlight_index.expect("highlighted");
        shell.state.highlights[idx].start_char = Some(0);
        shell.state.highlights[idx].end_char = Some(12);
        let hl_ch = shell.state.highlights[idx].chapter_index;
        let hl_p = shell.state.highlights[idx].paragraph_index;
        shell.state.highlights[idx].place = ruelle_core::HighlightPlace::Text {
            chapter_index: hl_ch,
            start_paragraph: hl_p,
            start_char: 0,
            end_paragraph: hl_p,
            end_char: 12,
        };
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        let own = shell
            .paragraph_zones
            .iter()
            .find(|(_, p)| *p == para)
            .expect("paragraph on the page")
            .0;
        let marks: Vec<_> = shell
            .hit_zones
            .iter()
            .filter(|z| z.action == Action::OpenHighlight(idx))
            .collect();
        assert!(!marks.is_empty());
        for mark in marks {
            let middle = mark.rect.y + mark.rect.height / 2;
            assert!(
                middle >= own.y && middle < own.y + own.height,
                "{:?} is outside {own:?}",
                mark.rect
            );
        }
    }

    #[test]
    fn page_edge_taps_turn_the_page_on_highlighted_words() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let para = shell.word_boxes[0].paragraph_index;
        shell.apply_action(Action::HighlightParagraph(para), &mut display);
        let idx = shell.state.active_highlight_index.expect("highlighted");
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        let zone = shell
            .hit_zones
            .iter()
            .filter(|z| matches!(z.action, Action::OpenHighlight(_)))
            .find(|z| z.rect.x < 100 && z.rect.width > 400)
            .expect("a highlighted line from the left margin")
            .rect;
        let edge = (zone.x + 4) as i32;
        let middle = (zone.x + zone.width / 2) as i32;
        let y = (zone.y + zone.height / 2) as i32;
        let press = |shell: &mut Shell, display: &mut TestDisplay, x, ms| {
            shell.handle_input_at(InputEvent::TouchDown { x, y }, 0, display);
            shell.handle_input_at(InputEvent::TouchUp { x, y }, ms, display);
        };
        let highlights = shell.state.highlights.len();

        press(&mut shell, &mut display, edge, 80);
        assert!(
            !shell.state.annotation_sheet_open,
            "an edge tap turns the page"
        );
        shell.apply_action(Action::OpenHighlight(idx), &mut display);
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        press(&mut shell, &mut display, edge, Shell::LONG_PRESS_MS);
        assert!(shell.state.annotation_sheet_open, "a long press opens it");
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        press(&mut shell, &mut display, middle, 80);
        assert!(shell.state.annotation_sheet_open, "a tap inside opens it");
        assert_eq!(shell.state.highlights.len(), highlights, "no new highlight");
    }

    #[test]
    fn a_quick_tap_handled_late_is_not_a_long_press() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.screen, Screen::Reader);
        let before = shell.state.highlights.len();
        let word = shell.word_boxes[0].rect;
        let x = (word.x + word.width / 2) as i32;
        let y = (word.y + word.height / 2) as i32;

        shell.handle_input_at(InputEvent::TouchDown { x, y }, 1000, &mut display);
        std::thread::sleep(Duration::from_millis(Shell::LONG_PRESS_MS as u64 + 30));
        shell.handle_input_at(InputEvent::TouchUp { x, y }, 1080, &mut display);
        assert_eq!(shell.state.highlights.len(), before);
        assert!(!shell.state.annotation_sheet_open);
    }

    #[test]
    fn long_press_on_a_library_book_sets_its_reading_status() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);

        let idx = (0..shell.state.books.len())
            .find(|&i| shell.hit_center(&Action::OpenBook(i)).is_some())
            .expect("a book on the shelf");
        let (x, y) = shell.hit_center(&Action::OpenBook(idx)).unwrap();
        shell.handle_input(InputEvent::TouchDown { x, y }, &mut display);
        std::thread::sleep(Duration::from_millis(Shell::LONG_PRESS_MS as u64 + 30));
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.status_menu_book, Some(idx));
        assert_eq!(shell.state.screen, Screen::Library, "the book stays closed");

        let (x, y) = shell
            .hit_center(&Action::SetReadingStatus(idx, "finished"))
            .expect("Finished row");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.status_menu_book, None);
        assert_eq!(shell.state.books[idx].status_key(), "finished");
        let id = shell.state.books[idx].id.clone();
        let progress = shell.state.store.get_progress(&id).unwrap().unwrap();
        assert!(
            progress.dirty,
            "the status goes to Nostos with the next sync"
        );

        // Not started also moves the place back to the first page.
        shell.apply_action(Action::OpenStatusMenu(idx), &mut display);
        shell.apply_action(Action::SetReadingStatus(idx, "unread"), &mut display);
        assert_eq!(shell.state.books[idx].status_key(), "unread");
        assert_eq!(shell.state.books[idx].percent, 0);

        // A tap above the sheet closes it without opening a book.
        shell.apply_action(Action::OpenStatusMenu(idx), &mut display);
        assert!(shell.handle_input(InputEvent::TouchUp { x: 10, y: 10 }, &mut display));
        assert_eq!(shell.state.status_menu_book, None);
        assert_eq!(shell.state.screen, Screen::Library);
    }

    #[test]
    fn reading_is_full_screen_and_centre_tap_opens_menu_without_reflowing() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        {
            let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
            for i in 0..30 {
                doc.chapters[0].paragraphs.push(format!(
                    "Paragraph {i}: Tranquillity is nothing else than the good ordering of the mind, kept steady on every page."
                ));
            }
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        state.highlights.clear();
        state.active_highlight_index = None;
        state.annotation_sheet_open = false;
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let w = 1072i32;
        let h = 1448i32;

        // Pure page: no running head or footer, the text frame uses the
        // whole screen with balanced top and bottom margins and no footer
        // toggle exists.
        let frame = shell.state.page_frame.expect("frame set by render");
        assert!((frame.first_baseline - (36.0 + 48.0)).abs() < 0.01);
        assert!((frame.last_baseline + 48.0 * 0.32 - (h as f32 - 36.0)).abs() < 0.01);
        assert!(frame.last_baseline + 48.0 * 0.32 > h as f32 - 108.0);
        assert!(shell.hit_center(&Action::ToggleTypography).is_none());

        let before_total = shell.state.active_book().unwrap().total_pages;
        let before_locators: Vec<_> = shell
            .state
            .active_book()
            .unwrap()
            .pages
            .iter()
            .map(|p| p.locator.clone())
            .collect();
        let before_first = shell.state.active_book().unwrap().pages[0]
            .paragraphs
            .first()
            .map(|p| p.text.clone())
            .unwrap();
        assert!(before_total >= 3);

        // Centre third opens the reader menu.
        assert!(shell.handle_input(InputEvent::TouchUp { x: w / 2, y: h / 2 }, &mut display));
        assert!(shell.state.reader_overlay_open);
        assert!(shell.hit_center(&Action::OpenBookSearch).is_some());
        assert!(shell.hit_center(&Action::ToggleToc).is_some());
        assert!(shell.hit_center(&Action::ToggleHighlightsPanel).is_some());
        assert!(shell.hit_center(&Action::ToggleTypography).is_some());
        assert!(shell.hit_center(&Action::OpenGoToPage).is_some());
        // Opening the menu does not change pagination or the visible text.
        let book = shell.state.active_book().unwrap();
        assert_eq!(book.total_pages, before_total);
        assert_eq!(book.current_page, 0);
        assert_eq!(
            book.pages
                .iter()
                .map(|p| p.locator.clone())
                .collect::<Vec<_>>(),
            before_locators
        );
        assert_eq!(
            book.pages[0]
                .paragraphs
                .first()
                .map(|p| p.text.clone())
                .unwrap(),
            before_first
        );

        // A second centre tap on the free page hides the menu.
        assert!(shell.handle_input(InputEvent::TouchUp { x: w / 2, y: h / 2 }, &mut display));
        assert!(!shell.state.reader_overlay_open);

        // Side taps turn pages; the centre is not a page-turn zone.
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: w * 5 / 6,
                y: h / 2
            },
            &mut display
        ));
        assert_eq!(shell.state.active_book().unwrap().current_page, 1);
        assert!(shell.handle_input(InputEvent::TouchUp { x: w / 6, y: h / 2 }, &mut display));
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);
        assert!(shell.handle_input(InputEvent::TouchUp { x: w / 2, y: h / 2 }, &mut display));
        assert!(shell.state.reader_overlay_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);
    }

    fn long_reader_state(remote_percent: Option<u8>) -> AppState {
        let mut state = AppState::sample();
        let mut paragraphs = state.books[0].document.chapters[0].paragraphs.clone();
        for i in 29..149 {
            paragraphs.push(format!(
                "Paragraph {i}: Men seek retreats for themselves, houses in the country, sea-shores, and mountains; and thou too art wont to desire such things very much."
            ));
        }
        state.books[0].document =
            std::sync::Arc::new(ruelle_core::reader::BookDocument::from_paragraphs(
                "Meditations",
                "Marcus Aurelius",
                "Book IV",
                paragraphs,
            ));
        state.books[0].percent = 0;
        state.books[0].remote_percent = remote_percent;
        state
    }

    fn active_page_text(book: &ruelle_core::Book) -> String {
        book.active_page()
            .map(|page| {
                page.paragraphs
                    .iter()
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    }

    fn first_words(book: &ruelle_core::Book, n: usize) -> String {
        active_page_text(book)
            .split_whitespace()
            .take(n)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Rows above the notice strip that changed must be wholly paper: the
    /// notice overlay clears the full line box, never leaving half-cut glyphs.
    fn changed_rows_above_are_paper(
        with_notice: &[u8],
        without_notice: &[u8],
        width: u32,
        strip_top: f32,
    ) -> usize {
        let row_bytes = width as usize * 4;
        let rows = strip_top.floor().max(0.0) as usize;
        let mut changed = 0;
        for y in 0..rows {
            let start = y * row_bytes;
            let end = start + row_bytes;
            if with_notice[start..end] != without_notice[start..end] {
                changed += 1;
                let paper = &with_notice[start..start + 4];
                assert!(
                    with_notice[start..end]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|px| px.as_slice() == paper),
                    "row {y} above the notice strip kept a half-cut glyph"
                );
            }
        }
        changed
    }

    #[test]
    fn reader_strips_overlay_without_changing_pagination_or_cutting_lines() {
        let mut cleared_a_line = false;
        for profile in [DeviceProfile::ClaraBw, DeviceProfile::Elipsa2e] {
            let spec = profile.spec();
            for (font, margin, dark) in [
                (36.0, 48, false),
                (48.0, 64, true),
                (84.0, 96, false),
                (84.0, 48, true),
            ] {
                let mut state = long_reader_state(Some(44));
                state.typography.font_size_px = font;
                state.typography.margin_px = margin;
                state.typography.night_mode = dark;
                let mut shell =
                    Shell::new(state, FontPack::load_default().expect("fonts embedded"));
                let mut display = TestDisplay::new(profile);
                shell.apply_action(Action::OpenBook(0), &mut display);

                let m = Metrics::for_dpi(spec.dpi);
                let (strip_top, strip_h) = screens::reader_banner_strip(m, spec.height as f32);
                let scaled_font = shell.state.typography.scaled_for_dpi(spec.dpi).font_size_px;
                let frame = shell.state.page_frame.expect("frame");
                assert!(
                    (frame.first_baseline - (m.px(36.0) + scaled_font)).abs() < 0.01,
                    "{profile:?} font={font}: unbalanced top margin {frame:?}"
                );
                assert!(
                    (frame.last_baseline - (spec.height as f32 - m.px(36.0) - scaled_font * 0.32))
                        .abs()
                        < 0.01,
                    "{profile:?} font={font}: unbalanced bottom margin {frame:?}"
                );
                assert!(
                    frame.last_baseline + scaled_font * 0.32 > strip_top + 0.01,
                    "{profile:?} font={font} margin={margin}: bottom strip still reserved {frame:?} vs {strip_top}"
                );

                let locators = |shell: &Shell| -> Vec<String> {
                    shell
                        .state
                        .active_book()
                        .unwrap()
                        .pages
                        .iter()
                        .map(|p| p.locator.clone())
                        .collect()
                };
                let before_pages = locators(&shell);
                let before_page = shell.state.active_book().unwrap().current_page;
                let min_tap = m.px(TAP_H) - 1.0;
                let strip_top_i = strip_top.floor() as u32;
                let mid_y = (strip_top + strip_h / 2.0) as i32;
                let with_notice = display.pixels.clone();
                for action in [Action::JumpToRemoteProgress, Action::DismissRemoteProgress] {
                    let rect = shell
                        .hit_areas()
                        .into_iter()
                        .find(|(_, a)| *a == action)
                        .map(|(r, _)| r)
                        .unwrap_or_else(|| panic!("{action:?} missing"));
                    assert!(rect.width as f32 >= min_tap, "{action:?} {rect:?}");
                    assert!(rect.height as f32 >= min_tap, "{action:?} {rect:?}");
                    assert!(rect.y >= strip_top_i, "{action:?} above strip {rect:?}");
                    assert!(
                        rect.y + rect.height <= spec.height,
                        "{action:?} below screen {rect:?}"
                    );
                    assert!(rect.height as f32 <= strip_h + 1.0);
                }
                // The strip has a full-width backdrop so taps on its empty
                // parts never fall through to the page-turn zones beneath.
                let backdrop = shell
                    .hit_areas()
                    .into_iter()
                    .find(|(_, a)| *a == Action::Noop)
                    .map(|(r, _)| r)
                    .expect("strip backdrop");
                assert_eq!(backdrop.x, 0);
                assert_eq!(backdrop.width, spec.width);
                assert!(backdrop.y <= strip_top_i);
                assert!(backdrop.y + backdrop.height >= spec.height - 1);
                shell.handle_input(InputEvent::TouchUp { x: 2, y: mid_y }, &mut display);
                assert_eq!(
                    shell.state.active_book().unwrap().current_page,
                    before_page,
                    "{profile:?} font={font}: tap on strip margin turned the page"
                );

                // Dismissing the notice keeps pagination and clears the
                // overlapping line cleanly.
                shell.apply_action(Action::DismissRemoteProgress, &mut display);
                assert!(shell.hit_center(&Action::DismissRemoteProgress).is_none());
                let without_notice = display.pixels.clone();
                cleared_a_line |= changed_rows_above_are_paper(
                    &with_notice,
                    &without_notice,
                    spec.width,
                    strip_top,
                ) > 0;
                assert_eq!(locators(&shell), before_pages);
                assert_eq!(shell.state.active_book().unwrap().current_page, before_page);

                // Jump-back chip sits in the same transient overlay.
                let target = (shell.state.active_book().unwrap().total_pages - 1).min(4);
                assert!(target >= 3, "fixture spans enough pages");
                assert!(shell.state.jump_to_page(target));
                shell.render(&mut display, RefreshMode::Full);
                assert_eq!(shell.state.active_book().unwrap().current_page, target);
                let with_chip = display.pixels.clone();
                for action in [Action::JumpBack, Action::DismissJumpBack] {
                    let rect = shell
                        .hit_areas()
                        .into_iter()
                        .find(|(_, a)| *a == action)
                        .map(|(r, _)| r)
                        .unwrap_or_else(|| panic!("{action:?} missing"));
                    assert!(rect.width as f32 >= min_tap, "{action:?} {rect:?}");
                    assert!(rect.height as f32 >= min_tap, "{action:?} {rect:?}");
                    assert!(rect.y >= strip_top_i, "{action:?} above strip {rect:?}");
                    assert!(rect.y + rect.height <= spec.height);
                }
                shell.handle_input(InputEvent::TouchUp { x: 2, y: mid_y }, &mut display);
                assert_eq!(
                    shell.state.active_book().unwrap().current_page,
                    target,
                    "{profile:?} font={font}: tap on chip strip margin turned the page"
                );
                let pages_with_chip = locators(&shell);
                shell.apply_action(Action::DismissJumpBack, &mut display);
                assert!(shell.hit_center(&Action::JumpBack).is_none());
                let without_chip = display.pixels.clone();
                cleared_a_line |=
                    changed_rows_above_are_paper(&with_chip, &without_chip, spec.width, strip_top)
                        > 0;
                assert_eq!(locators(&shell), pages_with_chip);
                assert_eq!(locators(&shell), before_pages);
            }
        }
        assert!(
            cleared_a_line,
            "an overlapping text line must be cleared to paper by a notice"
        );
    }

    #[test]
    fn book_chapter_switch_never_reflows_and_off_switch_keeps_first_words() {
        let state = long_reader_state(None);
        assert_eq!(
            state.typography.footer_progress,
            FooterProgress::Off,
            "pure page is the default"
        );
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts embedded"));
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::NextPage, &mut display);
        shell.apply_action(Action::NextPage, &mut display);

        let off_frame = shell.state.page_frame.expect("frame");
        let off_first_words = first_words(shell.state.active_book().unwrap(), 3);
        assert!(!off_first_words.is_empty());

        // Moving off the pure page starts the footer strip and preserves the
        // first visible words through re-anchored pagination.
        display.log.clear();
        shell.apply_action(
            Action::SetFooterProgress(FooterProgress::Book),
            &mut display,
        );
        assert_eq!(shell.state.typography.footer_progress, FooterProgress::Book);
        assert_eq!(
            display.log.last().map(|(_, mode)| *mode),
            Some(RefreshMode::Partial)
        );
        let book_frame = shell.state.page_frame.expect("frame");
        assert_ne!(book_frame, off_frame);
        let on_first_words = first_words(shell.state.active_book().unwrap(), 3);
        assert!(
            active_page_text(shell.state.active_book().unwrap()).contains(&off_first_words),
            "off -> Book kept the page containing {off_first_words:?}, now {on_first_words:?}"
        );

        // Book <-> Chapter share the exact frame and pagination: zero reflow.
        let locators = |shell: &Shell| -> Vec<String> {
            shell
                .state
                .active_book()
                .unwrap()
                .pages
                .iter()
                .map(|p| p.locator.clone())
                .collect()
        };
        let book_pages = locators(&shell);
        let book_page = shell.state.active_book().unwrap().current_page;
        let book_total = shell.state.active_book().unwrap().total_pages;
        let book_first_words = first_words(shell.state.active_book().unwrap(), 3);
        display.log.clear();
        shell.apply_action(
            Action::SetFooterProgress(FooterProgress::Chapter),
            &mut display,
        );
        assert_eq!(
            shell.state.typography.footer_progress,
            FooterProgress::Chapter
        );
        assert_eq!(shell.state.page_frame.expect("frame"), book_frame);
        assert_eq!(locators(&shell), book_pages);
        assert_eq!(shell.state.active_book().unwrap().current_page, book_page);
        assert_eq!(shell.state.active_book().unwrap().total_pages, book_total);
        assert_eq!(
            first_words(shell.state.active_book().unwrap(), 3),
            book_first_words
        );
        assert_eq!(
            display.log.last().map(|(_, mode)| *mode),
            Some(RefreshMode::Partial)
        );

        // Back to Off restores the full-height frame and keeps the visible words.
        shell.apply_action(Action::SetFooterProgress(FooterProgress::Off), &mut display);
        assert_eq!(shell.state.typography.footer_progress, FooterProgress::Off);
        assert_eq!(shell.state.page_frame.expect("frame"), off_frame);
        assert!(
            active_page_text(shell.state.active_book().unwrap()).contains(&book_first_words),
            "Chapter -> Off kept the page containing {book_first_words:?}"
        );
    }

    #[test]
    fn progress_footer_draws_in_its_compact_strip_only_when_enabled() {
        let mut state = AppState::sample();
        state.books[0].document =
            std::sync::Arc::new(ruelle_core::reader::BookDocument::from_paragraphs(
                "T",
                "A",
                "One",
                vec!["Short page.".into()],
            ));
        state.books[0].loaded = true;
        state.books[0].needs_download = false;
        state.books[0].remote_percent = None;
        state.books[0].repaginate(1072, 1448, &state.typography);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts embedded"));
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let spec = display.spec();
        let m = Metrics::for_dpi(spec.dpi);
        let (strip_top, _) = screens::reader_progress_strip(m, spec.height as f32);
        let strip_top = strip_top.floor() as usize;
        let has_ink_in_strip = |pixels: &[u8]| -> bool {
            let row_bytes = spec.width as usize * 4;
            pixels[strip_top * row_bytes..]
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
        };

        assert!(!has_ink_in_strip(&display.pixels), "Off has no footer");
        shell.apply_action(
            Action::SetFooterProgress(FooterProgress::Book),
            &mut display,
        );
        assert!(
            has_ink_in_strip(&display.pixels),
            "Book draws the progress rule and readout"
        );
        shell.apply_action(
            Action::SetFooterProgress(FooterProgress::Chapter),
            &mut display,
        );
        assert!(
            has_ink_in_strip(&display.pixels),
            "Chapter draws the chapter progress rule and readout"
        );
        shell.apply_action(Action::SetFooterProgress(FooterProgress::Off), &mut display);
        assert!(!has_ink_in_strip(&display.pixels), "Off leaves no footer");
    }

    #[test]
    fn transient_notices_override_the_progress_strip_without_reflow() {
        let mut state = long_reader_state(Some(44));
        state.typography.footer_progress = FooterProgress::Book;
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts embedded"));
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert!(shell.hit_center(&Action::DismissRemoteProgress).is_some());
        let spec = display.spec();
        let m = Metrics::for_dpi(spec.dpi);
        let (strip_top, _) = screens::reader_progress_strip(m, spec.height as f32);
        let strip_top = strip_top.floor() as usize;
        let locators = |shell: &Shell| -> Vec<String> {
            shell
                .state
                .active_book()
                .unwrap()
                .pages
                .iter()
                .map(|p| p.locator.clone())
                .collect()
        };
        let pages = locators(&shell);
        let page = shell.state.active_book().unwrap().current_page;
        let row_bytes = spec.width as usize * 4;
        let strip_changed = |a: &[u8], b: &[u8]| -> bool {
            a[strip_top * row_bytes..] != b[strip_top * row_bytes..]
        };

        let with_remote = display.pixels.clone();
        shell.apply_action(Action::DismissRemoteProgress, &mut display);
        assert!(shell.hit_center(&Action::DismissRemoteProgress).is_none());
        let with_footer = display.pixels.clone();
        assert!(
            strip_changed(&with_remote, &with_footer),
            "clearing the notice brings the progress footer back"
        );
        assert_eq!(locators(&shell), pages, "remote notice did not repaginate");
        assert_eq!(shell.state.active_book().unwrap().current_page, page);

        // Jump-back chip takes the same strip over, then yields to the footer.
        let target = (shell.state.active_book().unwrap().total_pages - 1).min(4);
        assert!(shell.state.jump_to_page(target));
        shell.render(&mut display, RefreshMode::Full);
        assert!(shell.hit_center(&Action::JumpBack).is_some());
        let with_chip = display.pixels.clone();
        shell.apply_action(Action::DismissJumpBack, &mut display);
        let with_footer = display.pixels.clone();
        assert!(
            strip_changed(&with_chip, &with_footer),
            "clearing the chip brings the progress footer back"
        );
        assert_eq!(locators(&shell), pages, "jump-back chip did not repaginate");
        assert_eq!(shell.state.active_book().unwrap().current_page, target);
    }

    #[test]
    fn footer_progress_choice_persists_across_restarts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let mut state = AppState::open(&db, 1072, 1448).expect("open");
        state.books.push(AppState::sample().books.remove(0));
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts embedded"));
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(
            Action::SetFooterProgress(FooterProgress::Book),
            &mut display,
        );
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.typography.footer_progress, FooterProgress::Book);
        let mut shell = Shell::new(reopened, FontPack::load_default().expect("fonts embedded"));
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(
            Action::SetFooterProgress(FooterProgress::Chapter),
            &mut display,
        );
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.typography.footer_progress, FooterProgress::Chapter);
    }

    #[test]
    fn reader_overlay_shows_chapter_progress_with_footer_off() {
        let state = long_reader_state(None);
        assert_eq!(state.typography.footer_progress, FooterProgress::Off);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts embedded"));
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        assert!(shell.state.reader_overlay_open);
        #[cfg(debug_assertions)]
        {
            let texts: Vec<&str> = shell
                .recorded_text_boxes()
                .iter()
                .map(|tb| tb.text.as_str())
                .collect();
            assert!(
                texts.iter().any(|t| t.starts_with("p. 1 of ")
                    && (t.contains("pp. left in ch.") || t.contains("p. left in ch."))),
                "reader overlay must show chapter progress with footer Off: {texts:?}"
            );
        }
    }

    #[test]
    fn reader_strips_clear_themselves_after_a_few_page_turns() {
        let mut shell = Shell::new(
            long_reader_state(Some(44)),
            FontPack::load_default().expect("fonts embedded"),
        );
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.should_show_remote_progress_banner(), Some(44));
        for _ in 0..ruelle_core::REMOTE_PROGRESS_AUTO_HIDE_TURNS - 1 {
            shell.apply_action(Action::NextPage, &mut display);
            assert!(shell.state.should_show_remote_progress_banner().is_some());
            assert!(shell.hit_center(&Action::DismissRemoteProgress).is_some());
        }
        shell.apply_action(Action::NextPage, &mut display);
        assert_eq!(shell.state.should_show_remote_progress_banner(), None);
        assert!(shell.hit_center(&Action::DismissRemoteProgress).is_none());

        // Jump-back chip clears after three turns and pagination is unchanged.
        let mut shell = Shell::new(
            long_reader_state(None),
            FontPack::load_default().expect("fonts embedded"),
        );
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert!(shell.state.jump_to_page(4));
        shell.render(&mut display, RefreshMode::Full);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, Some(0));
        for _ in 0..ruelle_core::JUMP_BACK_AUTO_HIDE_TURNS - 1 {
            shell.apply_action(Action::NextPage, &mut display);
            assert!(shell.hit_center(&Action::JumpBack).is_some());
        }
        shell.apply_action(Action::NextPage, &mut display);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, None);
        assert!(shell.hit_center(&Action::JumpBack).is_none());
    }

    #[test]
    fn old_typography_json_with_page_chrome_loads() {
        let old = r#"{
            "font_size_px": 52.0,
            "line_height": 1.6,
            "margin_px": 88,
            "typeface": "sans",
            "full_refresh_interval": 12,
            "night_mode": false,
            "footer_progress": "chapter",
            "page_chrome": true
        }"#;
        let typo: ruelle_core::reader::TypographySettings =
            serde_json::from_str(old).expect("old settings load");
        assert_eq!(typo.font_size_px, 52.0);
        assert_eq!(typo.line_height, 1.6);
        assert_eq!(typo.margin_px, 88);
        assert_eq!(typo.typeface, ruelle_core::reader::Typeface::Sans);
        assert_eq!(typo.full_refresh_interval, 12);
        assert!(!typo.night_mode);
    }

    #[test]
    fn libron_is_the_default_reading_face_and_old_serif_settings_migrate() {
        let typo = ruelle_core::reader::TypographySettings::default();
        assert_eq!(typo.typeface, Typeface::Libron);
        let legacy: ruelle_core::reader::TypographySettings =
            serde_json::from_str(r#"{"typeface":"serif"}"#).expect("legacy serif loads");
        assert_eq!(legacy.typeface, Typeface::Libron);
        let newsreader: ruelle_core::reader::TypographySettings =
            serde_json::from_str(r#"{"typeface":"newsreader"}"#).expect("newsreader loads");
        assert_eq!(newsreader.typeface, Typeface::Serif);
        let libron: ruelle_core::reader::TypographySettings =
            serde_json::from_str(r#"{"typeface":"libron"}"#).expect("libron loads");
        assert_eq!(libron.typeface, Typeface::Libron);
        let saved = serde_json::to_string(&ruelle_core::reader::TypographySettings {
            typeface: Typeface::Serif,
            ..ruelle_core::reader::TypographySettings::default()
        })
        .expect("serialize");
        assert!(saved.contains(r#""typeface":"newsreader""#), "{saved}");
    }

    #[test]
    fn display_sheet_offers_three_typefaces_with_libron_selected_by_default() {
        let fonts = fonts_for();
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        assert_eq!(shell.state.typography.typeface, Typeface::Libron);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        shell.apply_action(Action::SetDisplayTab(DisplayTab::Text), &mut display);
        for face in [Typeface::Libron, Typeface::Serif, Typeface::Sans] {
            let (x, y) = shell
                .hit_center(&Action::SetTypeface(face))
                .unwrap_or_else(|| panic!("missing {face:?} option"));
            if face == Typeface::Serif {
                assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
                assert_eq!(shell.state.typography.typeface, Typeface::Serif);
            }
        }
        let (x, y) = shell
            .hit_center(&Action::SetTypeface(Typeface::Libron))
            .expect("Libron option");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.typography.typeface, Typeface::Libron);
    }

    #[test]
    fn long_press_on_a_letter_types_accented_letters() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::HighlightParagraph(0), &mut display);
        shell.apply_action(Action::OpenNoteComposer, &mut display);
        shell.state.note_draft.clear();
        shell.render(&mut display, RefreshMode::Partial);

        // Hold "a", then pick "å" from the row above the key.
        let (x, y) = shell.hit_center(&Action::KeyChar('a')).expect("a key");
        shell.handle_input(InputEvent::TouchDown { x, y }, &mut display);
        std::thread::sleep(Duration::from_millis(Shell::LONG_PRESS_MS as u64 + 30));
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.accent_key, Some('a'));
        let (x, y) = shell
            .hit_center(&Action::KeyChar('å'))
            .expect("å in accent row");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.note_draft, "å");
        assert_eq!(shell.accent_key, None);

        // With Shift, the row offers capitals and Shift turns off after one.
        shell.apply_action(Action::ToggleShift, &mut display);
        shell.apply_action(Action::ShowAccents('l'), &mut display);
        let (x, y) = shell
            .hit_center(&Action::KeyChar('Ł'))
            .expect("Ł in accent row");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.note_draft, "åŁ");
        assert!(!shell.state.kbd_shift);

        // A tap outside the row closes it without typing.
        shell.apply_action(Action::ShowAccents('o'), &mut display);
        assert!(shell.hit_center(&Action::DismissAccents).is_some());
        shell.apply_action(Action::DismissAccents, &mut display);
        assert_eq!(shell.accent_key, None);
        assert_eq!(shell.state.note_draft, "åŁ");
    }

    fn open_note(text: &str) -> (Shell, TestDisplay) {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::HighlightParagraph(0), &mut display);
        shell.apply_action(Action::OpenNoteComposer, &mut display);
        shell.state.note_draft = text.into();
        shell.render(&mut display, RefreshMode::Partial);
        (shell, display)
    }

    /// Screen position of the caret stop at `index`.
    fn stop(shell: &Shell, index: usize) -> (i32, i32) {
        let zone = shell.text_zone.as_ref().expect("text zone");
        zone.lines
            .iter()
            .find_map(|(bottom, stops)| {
                let (_, x) = stops.iter().find(|(i, _)| *i == index)?;
                let y = if bottom.is_finite() {
                    *bottom as i32 - 20
                } else {
                    (zone.touch.y + zone.touch.height / 2) as i32
                };
                Some((*x as i32, y))
            })
            .expect("visible caret stop")
    }

    fn touch(shell: &mut Shell, display: &mut TestDisplay, (x, y): (i32, i32), hold_ms: i64) {
        shell.handle_input_at(InputEvent::TouchDown { x, y }, 0, display);
        shell.handle_input_at(InputEvent::TouchUp { x, y }, hold_ms, display);
    }

    #[test]
    fn tap_drag_and_arrows_move_the_caret_in_a_note() {
        let text = "The quick  brown fox jumps over the lazy dog, then rests in the \
                    shade of a tree.\nSecond line";
        let (mut shell, mut d) = open_note(text);
        let at = text.find("brown").unwrap();
        let p = stop(&shell, at);
        touch(&mut shell, &mut d, p, 50);
        shell.apply_action(Action::KeyChar('X'), &mut d);
        assert_eq!(shell.state.note_draft, text.replace("brown", "Xbrown"));
        shell.apply_action(Action::KeyBackspace, &mut d);
        assert_eq!(shell.state.note_draft, text);

        // Drag to the second paragraph, then step back over the line break.
        let line2 = text.find("Second").unwrap();
        let (a, b) = (stop(&shell, 0), stop(&shell, line2));
        shell.handle_input(InputEvent::TouchDown { x: a.0, y: a.1 }, &mut d);
        shell.handle_input(InputEvent::TouchMove { x: b.0, y: b.1 }, &mut d);
        shell.handle_input(InputEvent::TouchUp { x: b.0, y: b.1 }, &mut d);
        assert_eq!(shell.state.caret.index(text), line2);
        let left = shell.hit_center(&Action::CaretLeft).unwrap();
        touch(&mut shell, &mut d, left, 50);
        assert_eq!(shell.state.caret.index(text), line2 - 1);

        // Holding moves or deletes by one word.
        touch(&mut shell, &mut d, left, 900);
        assert_eq!(shell.state.caret.index(text), text.find("tree").unwrap());
        let delete = shell.hit_center(&Action::KeyBackspace).unwrap();
        touch(&mut shell, &mut d, delete, 900);
        assert_eq!(shell.state.note_draft, text.replace("a tree", "tree"));
    }

    #[test]
    fn a_long_note_scrolls_with_the_caret() {
        let text = "Quiet reading asks for patience. ".repeat(60);
        let (mut shell, mut d) = open_note(&text);
        let bottom = shell.text_scroll;
        assert!(bottom > 0, "the end of the note is visible");
        // Holding the finger above the text scrolls one line for each move.
        let zone = shell.text_zone.as_ref().unwrap().touch;
        let y = zone.y as i32 + 2;
        shell.handle_input(InputEvent::TouchDown { x: 300, y }, &mut d);
        for i in 0..100 {
            shell.handle_input(InputEvent::TouchMove { x: 301 + i % 2, y }, &mut d);
        }
        shell.handle_input(InputEvent::TouchUp { x: 300, y }, &mut d);
        assert_eq!(shell.text_scroll, 0);
        shell.apply_action(Action::KeyChar('Z'), &mut d);
        assert!(shell.state.note_draft[..60].contains('Z'));
        assert_eq!(shell.text_scroll, 0, "typing does not jump to the end");
    }

    #[test]
    fn caret_works_in_long_one_line_fields() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut d = TestDisplay::new(DeviceProfile::ClaraBw);
        let url = format!("https://nostos.example.org/{}/end", "path/".repeat(30));
        shell.apply_action(Action::OpenPair, &mut d);
        shell.state.pair_editing_url = true;
        shell.state.nostos_server_url = url.clone();
        shell.render(&mut d, RefreshMode::Partial);
        assert!(shell.text_scroll > 0 && url.ends_with("path//end"));
        let p = stop(&shell, url.len() - 3);
        touch(&mut shell, &mut d, p, 50);
        let scroll = shell.text_scroll;
        shell.apply_action(Action::KeyBackspace, &mut d);
        assert!(shell.state.nostos_server_url.ends_with("path/end"));
        assert!(shell.text_scroll <= scroll);
        for _ in 0..url.len() {
            shell.apply_action(Action::CaretLeft, &mut d);
        }
        assert_eq!(shell.text_scroll, 0);
        shell.apply_action(Action::KeyChar('x'), &mut d);
        assert!(shell.state.nostos_server_url.starts_with("xhttps"));

        // Another field starts with the caret at its end.
        shell.apply_action(Action::OpenWifi, &mut d);
        shell.state.wifi_ssid_draft = "Studio".into();
        shell.apply_action(Action::EditWifiField(WifiEditField::Ssid), &mut d);
        shell.apply_action(Action::KeyChar('5'), &mut d);
        assert_eq!(shell.state.wifi_ssid_draft, "Studio5");
    }

    #[test]
    fn keyboard_types_all_ascii_and_has_no_dead_space_between_keys() {
        let (mut shell, mut d) = open_note("");
        let mut typed = std::collections::HashSet::new();
        for (symbols, shift) in [(false, false), (false, true), (true, false), (true, true)] {
            shell.state.kbd_symbols = symbols;
            shell.state.kbd_shift = shift;
            shell.render(&mut d, RefreshMode::Partial);
            let spec = d.spec();
            let top = spec.height as i32 - Metrics::for_dpi(spec.dpi).keyboard_h() as i32 + 1;
            let keys = shell.hit_areas();
            for y in (top..spec.height as i32).step_by(3) {
                for x in (0..spec.width as i32).step_by(3) {
                    let hits = keys.iter().filter(|(r, _)| r.contains(x, y)).count();
                    assert_eq!(hits, 1, "one key at {x},{y}");
                }
            }
            for (_, action) in keys {
                if let Action::KeyChar(c) = action {
                    typed.insert(c);
                }
            }
        }
        for c in ' '..='~' {
            assert!(typed.contains(&c), "{c:?} is on the keyboard");
        }
    }

    #[test]
    fn swipe_and_shift_symbols_keyboard_work() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        // Give book 0 extra paragraphs so it spans multiple pages
        for i in 0..12 {
            std::sync::Arc::make_mut(&mut state.books[0].document).chapters[0].paragraphs.push(format!(
                "Paragraph {i}: Retire continually into the quiet back shop of the mind and examine what endures."
            ));
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        assert!(state.books[0].total_pages >= 2);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::LibraColour);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);

        // Swipe left -> next page
        shell.handle_input(InputEvent::TouchDown { x: 800, y: 700 }, &mut display);
        assert!(shell.handle_input(InputEvent::TouchUp { x: 400, y: 710 }, &mut display));
        assert_eq!(shell.state.active_book().unwrap().current_page, 1);

        // Swipe right -> prev page
        shell.handle_input(InputEvent::TouchDown { x: 300, y: 700 }, &mut display);
        assert!(shell.handle_input(InputEvent::TouchUp { x: 760, y: 705 }, &mut display));
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);

        // Highlight paragraph 0 directly
        shell.apply_action(Action::HighlightParagraph(0), &mut display);
        assert!(shell.state.annotation_sheet_open);
        assert!(shell
            .state
            .highlights
            .iter()
            .any(|h| h.book_id == "b-meditations" && h.paragraph_index == 0));

        // Open Note Composer and test Shift + Symbols
        shell.apply_action(Action::OpenNoteComposer, &mut display);
        shell.apply_action(Action::ToggleShift, &mut display);
        shell.apply_action(Action::KeyChar('h'), &mut display);
        shell.apply_action(Action::KeyChar('i'), &mut display);
        shell.apply_action(Action::ToggleSymbols, &mut display);
        shell.apply_action(Action::KeyChar('!'), &mut display);
        assert_eq!(shell.state.note_draft, "Hi!");
    }

    #[test]
    fn dpi_scaling_preserves_physical_typography_across_kobo_panels() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);

        // 300 PPI Clara BW vs 227 PPI Elipsa 2E vs 212 PPI Nia
        let m300 = Metrics::for_dpi(300);
        let m227 = Metrics::for_dpi(227);
        let m212 = Metrics::for_dpi(212);
        assert!((m300.sp(48.0) - 48.0).abs() < 0.01);
        assert!((m227.sp(48.0) - 48.0 * (227.0 / 300.0)).abs() < 0.1);
        assert!((m212.sp(48.0) - 48.0 * (212.0 / 300.0)).abs() < 0.1);

        // Scaled typography maintains identical physical point size across DPIs
        let t300 = shell.state.typography.scaled_for_dpi(300);
        let t212 = shell.state.typography.scaled_for_dpi(212);
        assert!((t300.font_size_px - 48.0).abs() < 0.01);
        assert!((t212.font_size_px / 212.0 - t300.font_size_px / 300.0).abs() < 0.001);

        // Render key screens cleanly across Clara BW, Libra Colour, Elipsa 2E, and Nia
        for profile in [
            DeviceProfile::ClaraBw,
            DeviceProfile::Libra2,
            DeviceProfile::LibraColour,
            DeviceProfile::Elipsa2e,
        ] {
            let mut display = TestDisplay::new(profile);
            shell.apply_action(Action::OpenLibrary, &mut display);
            shell.apply_action(Action::OpenTopics, &mut display);
            shell.apply_action(Action::OpenBook(0), &mut display);
            shell.apply_action(Action::HighlightParagraph(0), &mut display);
            shell.apply_action(Action::OpenSettings, &mut display);
            shell.apply_action(Action::OpenWifi, &mut display);
            assert_eq!(shell.state.viewport_dpi, display.spec().dpi);
        }
    }

    #[test]
    fn typing_refreshes_every_key_on_a_small_clean_region_without_flashing() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::OpenWifi, &mut display);
        shell.apply_action(Action::EditWifiField(WifiEditField::Password), &mut display);
        let spec = display.spec();
        let screen_area = spec.width as u64 * spec.height as u64;

        // Far more keystrokes than the full-refresh interval.
        let keys = "correct-horse-battery-staple-1234567890";
        for ch in keys.chars() {
            let before = display.log.len();
            shell.apply_action(Action::KeyChar(ch), &mut display);
            assert_eq!(display.log.len(), before + 1, "key {ch:?} must refresh");
            let (rect, mode) = display.log[before];
            assert_eq!(
                mode,
                RefreshMode::Partial,
                "typing must not flash or use A2/DU"
            );
            assert!(
                (rect.width as u64 * rect.height as u64) * 4 < screen_area,
                "typing must refresh only the changed area, got {rect:?}"
            );
        }
        for _ in 0..5 {
            let before = display.log.len();
            shell.apply_action(Action::KeyBackspace, &mut display);
            assert_eq!(display.log.len(), before + 1, "backspace must refresh");
            assert_eq!(display.log[before].1, RefreshMode::Partial);
        }
    }

    #[test]
    fn overlong_words_are_broken_to_fit_the_line() {
        let fonts = FontPack::load_default().expect("fonts installed in dev container");
        let url = "https://github.com/Christian-Gennari/ruelle/blob/main/core/src/reader.rs?plain=1#L400-L460";
        let text = format!("See {url} for details.");
        let max_w = 300.0;
        let lines = draw::wrap_text(&fonts.serif, &text, 32.0, max_w);
        assert!(lines.len() > 2);
        for line in &lines {
            assert!(
                draw::measure_text(&fonts.serif, line, 32.0) <= max_w,
                "line too wide: {line}"
            );
        }
        // Nothing is lost or reordered.
        assert_eq!(lines.concat().replace(' ', ""), text.replace(' ', ""));
        // URLs break after a separator when one is close enough.
        assert!(lines.iter().any(|l| l.ends_with('/')));
    }

    #[test]
    fn changed_rect_bounds_only_differing_pixels() {
        let (w, h) = (64u32, 32u32);
        let old = vec![255u8; (w * h * 4) as usize];
        assert_eq!(changed_rect(&old, &old, w, h), None);
        let mut new = old.clone();
        let i = ((10 * w + 20) * 4) as usize;
        new[i] = 0;
        let r = changed_rect(&old, &new, w, h).unwrap();
        assert!(r.contains(20, 10));
        assert_eq!((r.x, r.y, r.width, r.height), (12, 2, 17, 17));
    }

    #[test]
    fn wifi_screen_scan_select_and_connect_flow() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);

        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::OpenWifi, &mut display);
        assert_eq!(shell.state.screen, Screen::Wifi);
        assert_eq!(
            shell.take_signals(),
            vec![ShellSignal::RequestWifiListSaved]
        );

        shell.apply_action(Action::ScanWifi, &mut display);
        assert_eq!(shell.take_signals(), vec![ShellSignal::RequestWifiScan]);

        shell.state.wifi_networks = vec![ruelle_protocol::WifiNetworkDto {
            ssid: "Studio-5G".into(),
            signal: -52,
            secured: true,
            saved: false,
        }];
        shell.render(&mut display, RefreshMode::Partial);

        // Selecting an unsaved secured network opens the password keyboard
        shell.apply_action(Action::SelectWifiNetwork(0), &mut display);
        assert_eq!(shell.state.wifi_ssid_draft, "Studio-5G");
        assert_eq!(shell.state.wifi_editing, WifiEditField::Password);

        for ch in "secret42".chars() {
            shell.apply_action(Action::KeyChar(ch), &mut display);
        }
        assert_eq!(shell.state.wifi_password_draft, "secret42");

        shell.apply_action(Action::ConnectWifi, &mut display);
        assert_eq!(
            shell.take_signals(),
            vec![ShellSignal::RequestWifiConnect {
                ssid: "Studio-5G".into(),
                password: "secret42".into(),
            }]
        );
    }

    #[test]
    fn reader_overlay_and_panels_close_without_turning_pages() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        for i in 0..14 {
            std::sync::Arc::make_mut(&mut state.books[0].document).chapters[0]
                .paragraphs
                .push(format!(
                    "Paragraph {i}: Tranquillity is nothing else than the good ordering of the mind."
                ));
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        assert!(state.books[0].total_pages >= 2);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let start_page = shell.state.active_book().unwrap().current_page;

        // Open overlay + Type & light, then tap exposed page body: closes without turning page.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        assert!(shell.state.typography_sheet_open);
        assert!(shell.handle_input(InputEvent::TouchUp { x: 800, y: 400 }, &mut display));
        assert!(!shell.state.reader_overlay_open);
        assert!(!shell.state.typography_sheet_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, start_page);

        // Open Type & light and tap Done.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        let done_hit = shell
            .hit_zones
            .iter()
            .rev()
            .find(|z| z.action == Action::CloseReaderOverlay && z.rect.y > 400)
            .expect("Done control on Type & light")
            .rect;
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: (done_hit.x + done_hit.width / 2) as i32,
                y: (done_hit.y + done_hit.height / 2) as i32,
            },
            &mut display
        ));
        assert!(!shell.state.reader_overlay_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, start_page);

        // Open Contents and press PageNext hardware button: closes without turning page.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleToc, &mut display);
        assert!(shell.state.toc_open);
        assert!(shell.handle_input(
            InputEvent::ButtonPress(HardwareButton::PageNext),
            &mut display
        ));
        assert!(!shell.state.reader_overlay_open);
        assert!(!shell.state.toc_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, start_page);

        // Open Highlights and swipe left: closes without turning page.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleHighlightsPanel, &mut display);
        assert!(shell.state.highlights_panel_open);
        shell.handle_input(InputEvent::TouchDown { x: 800, y: 700 }, &mut display);
        assert!(shell.handle_input(InputEvent::TouchUp { x: 400, y: 705 }, &mut display));
        assert!(!shell.state.reader_overlay_open);
        assert!(!shell.state.highlights_panel_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, start_page);
    }

    #[test]
    fn reading_position_keeps_the_same_text_across_typography_changes() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        {
            let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
            for i in 0..20 {
                doc.chapters[0].paragraphs.push(format!(
                    "Paragraph {i}: The first visible words should stay on the screen when the type changes size or measure."
                ));
            }
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::NextPage, &mut display);
        shell.apply_action(Action::NextPage, &mut display);
        let start_words: Vec<String> = {
            let book = shell.state.active_book().unwrap();
            let text = book
                .active_page()
                .unwrap()
                .paragraphs
                .iter()
                .map(|p| p.text.clone())
                .collect::<Vec<_>>()
                .join(" ");
            text.split_whitespace()
                .take(5)
                .map(str::to_string)
                .collect()
        };
        assert_eq!(start_words.len(), 5);
        for action in [
            Action::FontLarger,
            Action::CycleMargin,
            Action::CycleLineHeight,
            Action::ToggleTypeface,
        ] {
            shell.apply_action(action, &mut display);
            let book = shell.state.active_book().unwrap();
            let page_text = book
                .active_page()
                .unwrap()
                .paragraphs
                .iter()
                .map(|p| p.text.clone())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                page_text.contains(&start_words.join(" ")),
                "first words {:?} moved off the page after typography change: {:?}",
                start_words,
                page_text
            );
        }
    }

    #[test]
    fn menu_bars_show_book_title_chapter_and_percent() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        assert!(shell.state.reader_overlay_open);
        // The top bar still has all five actions.
        for action in [
            Action::OpenLibrary,
            Action::OpenBookSearch,
            Action::ToggleToc,
            Action::ToggleHighlightsPanel,
            Action::ToggleTypography,
        ] {
            assert!(shell.hit_center(&action).is_some(), "missing {action:?}");
        }
        // The bottom bar carries the page scrubber and Go to page.
        assert!(shell.scrubber_track.is_some());
        assert!(shell.hit_center(&Action::OpenGoToPage).is_some());
    }

    #[test]
    fn full_refresh_interval_supports_chapter_only_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::open(&db, 1072, 1448).expect("open");
        let mut doc = ruelle_core::reader::BookDocument::from_paragraphs(
            "Refresh Test",
            "Author",
            "Chapter One",
            (0..20)
                .map(|i| {
                    format!(
                        "Paragraph {i}: Reading on e-ink should remain calm and steady across every turn of the page without unnecessary flashes."
                    )
                })
                .collect(),
        );
        doc.chapters.push(ruelle_core::reader::Chapter {
            index: 1,
            spine_index: 1,
            title: "Chapter Two".into(),
            href: "ch2.xhtml".into(),
            paragraphs: vec!["Chapter two starts with a crisp full refresh.".into()],
        });
        doc.toc.push(ruelle_core::reader::TocEntry {
            title: "Chapter Two".into(),
            chapter_index: 1,
        });
        let mut book = ruelle_core::Book {
            id: "b-refresh".into(),
            work_id: None,
            has_file: true,
            title: doc.title.clone(),
            author: doc.author.clone(),
            format: ruelle_core::reader::BookFormat::Epub,
            file_path: None,
            file_size: 1024,
            reading_status: "unread".into(),
            shelf_tags: Vec::new(),
            percent: 0,
            current_page: 0,
            total_pages: 1,
            chapter_title: "Chapter One".into(),
            remote_percent: None,
            remote_locator: None,
            last_opened_at: "2026-12-06T12:00:00Z".into(),
            document: std::sync::Arc::new(doc),
            pages: std::sync::Arc::new(Vec::new()),
            chapter_page_ranges: std::sync::Arc::new(Vec::new()),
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
        book.repaginate(1072, 1448, &state.typography);
        state.books.push(book);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);

        // Select "Chapters" (0 = only on chapter start).
        shell.apply_action(Action::SetFullRefreshInterval(0), &mut display);
        assert_eq!(shell.state.typography.full_refresh_interval, 0);

        let (_, ch1_last) = shell.state.active_book().unwrap().current_chapter_bounds();
        assert!(ch1_last >= 2, "need multiple pages in chapter 1");

        // Turning pages inside chapter 1 must all be Partial (never periodic Full).
        display.log.clear();
        for _ in 0..ch1_last {
            shell.apply_action(Action::NextPage, &mut display);
        }
        assert!(
            display.log.iter().all(|(_, m)| *m == RefreshMode::Partial),
            "intra-chapter turns should all be Partial when interval == 0: {:?}",
            display.log
        );

        // Crossing into chapter 2 triggers a Full refresh.
        display.log.clear();
        shell.apply_action(Action::NextPage, &mut display);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Full),
            "crossing into chapter 2 must trigger Full refresh"
        );

        // Persists across restart.
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.typography.full_refresh_interval, 0);
    }

    #[test]
    fn progress_scrubber_goto_page_and_jump_back_work_together() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        // Give book 0 plenty of pages (>= 10) across two chapters.
        {
            let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
            for i in 0..60 {
                doc.chapters[0].paragraphs.push(format!(
                    "Chapter one passage {i}: The universe is transformation; life is opinion. Keep walking steadily forward through every page."
                ));
            }
            doc.chapters.push(ruelle_core::reader::Chapter {
                index: 1,
                spine_index: 1,
                title: "Book II".into(),
                href: "ch2.xhtml".into(),
                paragraphs: (0..25)
                    .map(|i| {
                        format!(
                            "Chapter two passage {i}: Begin each day by telling yourself today I shall meet interference and remain steady."
                        )
                    })
                    .collect(),
            });
            doc.toc.push(ruelle_core::reader::TocEntry {
                title: "Book II".into(),
                chapter_index: 1,
            });
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        let total = state.books[0].total_pages;
        assert!(total >= 10, "expected >= 10 pages, got {total}");

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, None);

        // Open overlay -> scrubber track is active.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        let track = shell.scrubber_track.expect("scrubber track registered");
        let target_x = (track.x + track.width * 3 / 4) as i32;
        let track_y = (track.y + track.height / 2) as i32;

        // Dragging / tapping the scrubber updates preview without committing yet.
        shell.handle_input(
            InputEvent::TouchDown {
                x: (track.x + 10) as i32,
                y: track_y,
            },
            &mut display,
        );
        display.log.clear();
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: target_x,
                y: track_y,
            },
            &mut display
        ));
        let preview = shell
            .state
            .scrubber_preview_page
            .expect("scrubber preview set");
        assert!(
            preview >= 4,
            "preview page should be well past p.1: {preview}"
        );
        assert_eq!(
            shell.state.active_book().unwrap().current_page,
            0,
            "preview must not navigate until Go is tapped"
        );
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial),
            "scrubber preview must use partial refresh"
        );

        // Tap Go -> commits jump with Full refresh and offers Back to p. 1 chip.
        let (gx, gy) = shell
            .hit_center(&Action::ConfirmScrubberJump)
            .expect("Go button on scrubber");
        display.log.clear();
        assert!(shell.handle_input(InputEvent::TouchUp { x: gx, y: gy }, &mut display));
        assert_eq!(shell.state.active_book().unwrap().current_page, preview);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, Some(0));
        assert!(!shell.state.reader_overlay_open);
        assert_eq!(display.log.last().map(|(_, m)| *m), Some(RefreshMode::Full));
        assert!(
            shell.hit_center(&Action::JumpBack).is_some(),
            "Back to p. 1 chip must appear on the reader page"
        );

        // Tap Back chip -> returns to page 0 and clears chip.
        let (bx, by) = shell.hit_center(&Action::JumpBack).expect("Back chip");
        assert!(shell.handle_input(InputEvent::TouchUp { x: bx, y: by }, &mut display));
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, None);

        // Open overlay -> Go to page keypad -> enter out-of-range page (rejected), backspace, enter valid page.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        let (opx, opy) = shell
            .hit_center(&Action::OpenGoToPage)
            .expect("Go to page button");
        assert!(shell.handle_input(InputEvent::TouchUp { x: opx, y: opy }, &mut display));
        assert!(shell.state.goto_page_open);
        // Enter 9999 -> out of range, ConfirmGoToPage is a no-op.
        for d in ['9', '9', '9', '9'] {
            shell.apply_action(Action::GoToPageDigit(d), &mut display);
        }
        shell.apply_action(Action::ConfirmGoToPage, &mut display);
        assert!(shell.state.goto_page_open, "out-of-range must not jump");
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);

        // Clear via backspace and type "8".
        for _ in 0..4 {
            shell.apply_action(Action::GoToPageBackspace, &mut display);
        }
        shell.apply_action(Action::GoToPageDigit('8'), &mut display);
        shell.apply_action(Action::ConfirmGoToPage, &mut display);
        assert!(!shell.state.goto_page_open);
        assert!(!shell.state.reader_overlay_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, 7);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, Some(0));

        // Dismiss the Back chip with ×.
        let (dx, dy) = shell
            .hit_center(&Action::DismissJumpBack)
            .expect("Dismiss Back chip button");
        assert!(shell.handle_input(InputEvent::TouchUp { x: dx, y: dy }, &mut display));
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, None);
        assert!(shell.hit_center(&Action::JumpBack).is_none());

        // Small jump (< 3 pages) does NOT show Back chip.
        shell.state.jump_to_page(8);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, None);

        // TOC jump to Book II (>= 3 pages away from p.1) DOES show Back chip.
        shell.state.jump_to_page(0);
        shell.state.dismiss_jump_back();
        shell.apply_action(Action::JumpToChapter(1), &mut display);
        assert!(shell.state.active_book().unwrap().current_page >= 3);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, Some(0));
    }

    #[test]
    fn book_search_finds_accented_matches_and_jumps_with_back_chip() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        {
            let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
            for i in 0..40 {
                doc.chapters[0].paragraphs.push(format!(
                    "Filler paragraph {i}: Observe always that everything is the result of change, and keep reading onward."
                ));
            }
            doc.chapters.push(ruelle_core::reader::Chapter {
                index: 1,
                spine_index: 1,
                title: "Later Letters".into(),
                href: "ch2.xhtml".into(),
                paragraphs: vec![
                    "In the quiet garden we spoke of Friedrich Hölderlin and the clarity of rivers."
                        .into(),
                ],
            });
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        assert!(state.books[0].total_pages >= 5);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.active_book().unwrap().current_page, 0);

        // Open reader overlay -> tap Search.
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        let (sx, sy) = shell
            .hit_center(&Action::OpenBookSearch)
            .expect("Search button in reader menu");
        assert!(shell.handle_input(InputEvent::TouchUp { x: sx, y: sy }, &mut display));
        assert_eq!(shell.state.screen, Screen::BookSearch);

        // Type "holderlin" -> finds "Hölderlin" in Later Letters.
        for ch in "holderlin".chars() {
            shell.apply_action(Action::KeyChar(ch), &mut display);
        }
        assert_eq!(shell.state.book_search_results.total_hits, 1);
        assert_eq!(
            shell.state.book_search_results.hits[0].excerpt_match,
            "Hölderlin"
        );
        let hit_page = shell.state.book_search_results.hits[0].page_index;
        assert!(hit_page >= 3);

        // Tap the first search result -> jumps with Full refresh and shows Back to p. 1 chip.
        let (hx, hy) = shell
            .hit_center(&Action::SelectBookSearchHit(0))
            .expect("first search hit row");
        display.log.clear();
        assert!(shell.handle_input(InputEvent::TouchUp { x: hx, y: hy }, &mut display));
        assert_eq!(shell.state.screen, Screen::Reader);
        assert_eq!(shell.state.active_book().unwrap().current_page, hit_page);
        assert_eq!(shell.state.active_book().unwrap().jump_back_page, Some(0));
        assert_eq!(display.log.last().map(|(_, m)| *m), Some(RefreshMode::Full));
    }

    #[test]
    fn word_span_highlight_drag_and_tap_selection_anchor_exact_cfi() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);

        // Find words in paragraph 0 ("You have power over your mind — not outside events...")
        let p0_words: Vec<WordBox> = shell
            .word_boxes
            .iter()
            .copied()
            .filter(|w| w.chapter_index == 0 && w.paragraph_index == 0)
            .collect();
        assert!(p0_words.len() >= 6, "expected >= 6 words in paragraph 0");

        let w1 = p0_words[1]; // "have"
        let w4 = p0_words[4]; // "mind"
        let (x1, y1) = (
            (w1.rect.x + w1.rect.width / 2) as i32,
            (w1.rect.y + w1.rect.height / 2) as i32,
        );
        let (x4, y4) = (
            (w4.rect.x + w4.rect.width / 2) as i32,
            (w4.rect.y + w4.rect.height / 2) as i32,
        );

        // Long-press word 1, drag to word 4, lift -> highlights exact word span + opens sheet.
        shell.handle_input(InputEvent::TouchDown { x: x1, y: y1 }, &mut display);
        std::thread::sleep(Duration::from_millis(Shell::LONG_PRESS_MS as u64 + 30));
        assert!(shell.handle_input(InputEvent::TouchMove { x: x4, y: y4 }, &mut display));
        assert!(shell.active_selection.is_some());
        assert!(shell.handle_input(InputEvent::TouchUp { x: x4, y: y4 }, &mut display));
        assert!(shell.state.annotation_sheet_open);
        let hl_idx = shell
            .state
            .active_highlight_index
            .expect("active highlight");
        let hl = &shell.state.highlights[hl_idx];
        assert_eq!(hl.start_char, Some(w1.start_char));
        assert_eq!(hl.end_char, Some(w4.end_char));
        assert_eq!(hl.selected_text, "seek retreats for themselves,");
        assert!(
            hl.cfi_range
                .as_deref()
                .is_some_and(|c| c.contains(&format!(",/1:{},/1:{}", w1.start_char, w4.end_char))),
            "expected exact sub-paragraph CFI, got {:?}",
            hl.cfi_range
        );

        // Tap "Select words" in the Annotation Sheet -> tap word 2 then word 3 to refine the span.
        let (swx, swy) = shell
            .hit_center(&Action::StartWordSelection)
            .expect("Select words link");
        assert!(shell.handle_input(InputEvent::TouchUp { x: swx, y: swy }, &mut display));
        assert!(shell.word_select_mode);
        let w2 = p0_words[2]; // "retreats"
        let w3 = p0_words[3]; // "for"
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: (w2.rect.x + w2.rect.width / 2) as i32,
                y: (w2.rect.y + w2.rect.height / 2) as i32,
            },
            &mut display
        ));
        assert!(shell.word_select_mode, "waiting for end word");
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: (w3.rect.x + w3.rect.width / 2) as i32,
                y: (w3.rect.y + w3.rect.height / 2) as i32,
            },
            &mut display
        ));
        assert!(!shell.word_select_mode);
        assert!(shell.state.annotation_sheet_open);
        let hl = &shell.state.highlights[hl_idx];
        assert_eq!(hl.selected_text, "retreats for");
        assert_eq!(hl.start_char, Some(w2.start_char));
        assert_eq!(hl.end_char, Some(w3.end_char));

        // Close sheet and verify a plain long-press without drag or TouchMove
        // selects only the single word under the finger, while "Whole paragraph"
        // in Select words still expands to the full paragraph.
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        let p1_word = shell
            .word_boxes
            .iter()
            .copied()
            .find(|w| w.chapter_index == 0 && w.paragraph_index == 1)
            .expect("word in paragraph 1");
        let (px, py) = (
            (p1_word.rect.x + p1_word.rect.width / 2) as i32,
            (p1_word.rect.y + p1_word.rect.height / 2) as i32,
        );
        shell.handle_input_at(InputEvent::TouchDown { x: px, y: py }, 1_000, &mut display);
        assert!(shell.handle_input_at(
            InputEvent::TouchUp { x: px, y: py },
            1_000 + Shell::LONG_PRESS_MS + 30,
            &mut display
        ));
        assert!(shell.state.annotation_sheet_open);
        let p1_idx = shell.state.active_highlight_index.unwrap();
        let p1_hl = &shell.state.highlights[p1_idx];
        assert_eq!(p1_hl.paragraph_index, 1);
        assert_eq!(
            p1_hl.start_char,
            Some(p1_word.start_char),
            "long-press without drag selects only the held word"
        );
        assert_eq!(p1_hl.end_char, Some(p1_word.end_char));
        assert_eq!(
            shell.state.transient_highlight_id.as_deref(),
            Some(p1_hl.id.as_str())
        );

        // Whole-paragraph selection remains available via Select words -> Whole paragraph.
        let (swx, swy) = shell
            .hit_center(&Action::StartWordSelection)
            .expect("Select words link");
        assert!(shell.handle_input(InputEvent::TouchUp { x: swx, y: swy }, &mut display));
        let (wpx, wpy) = shell
            .hit_center(&Action::SelectWholeParagraph)
            .expect("Whole paragraph link");
        assert!(shell.handle_input(InputEvent::TouchUp { x: wpx, y: wpy }, &mut display));
        assert!(shell.state.annotation_sheet_open);
        let p1_hl = &shell.state.highlights[p1_idx];
        assert_eq!(p1_hl.start_char, None);
        assert_eq!(p1_hl.end_char, None);
    }

    #[test]
    fn stationary_long_press_selects_only_the_held_word_with_or_without_jitter() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);

        let p0_words: Vec<WordBox> = shell
            .word_boxes
            .iter()
            .copied()
            .filter(|w| w.chapter_index == 0 && w.paragraph_index == 0)
            .collect();
        assert!(p0_words.len() >= 6);

        // 1. Hold still on a word with no TouchMove at all (just TouchDown -> TouchUp).
        let target = p0_words[2];
        let (tx, ty) = (
            (target.rect.x + target.rect.width / 2) as i32,
            (target.rect.y + target.rect.height / 2) as i32,
        );
        shell.handle_input_at(InputEvent::TouchDown { x: tx, y: ty }, 100, &mut display);
        assert!(shell.handle_input_at(
            InputEvent::TouchUp { x: tx, y: ty },
            100 + Shell::LONG_PRESS_MS + 20,
            &mut display
        ));
        let hl = &shell.state.highlights[shell.state.active_highlight_index.unwrap()];
        assert_eq!(hl.start_char, Some(target.start_char));
        assert_eq!(hl.end_char, Some(target.end_char));
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);

        // 2. Hold on a word on the first line of paragraph 0, receive a 1px TouchMove
        // after LONG_PRESS_MS, then roll slightly above the first line on lift:
        // must still select only that word rather than snapping to the start of the paragraph.
        let first_line_y = p0_words.iter().map(|w| w.rect.y).min().unwrap();
        let w_first_line = p0_words
            .iter()
            .copied()
            .filter(|w| w.rect.y == first_line_y)
            .nth(3)
            .expect("fourth word on first line");
        let (fx, fy) = (
            (w_first_line.rect.x + w_first_line.rect.width / 2) as i32,
            (w_first_line.rect.y + 4) as i32,
        );
        shell.handle_input_at(InputEvent::TouchDown { x: fx, y: fy }, 2_000, &mut display);
        let _ = shell.handle_input_at(
            InputEvent::TouchMove {
                x: fx + 1,
                y: fy - 1,
            },
            2_000 + Shell::LONG_PRESS_MS + 10,
            &mut display,
        );
        assert!(shell.handle_input_at(
            InputEvent::TouchUp {
                x: fx + 2,
                y: first_line_y as i32 - 6,
            },
            2_000 + Shell::LONG_PRESS_MS + 40,
            &mut display
        ));
        let hl = &shell.state.highlights[shell.state.active_highlight_index.unwrap()];
        assert_eq!(hl.start_char, Some(w_first_line.start_char));
        assert_eq!(hl.end_char, Some(w_first_line.end_char));
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);

        // 3. Long-pressing an already-highlighted word at the page edge with 1px
        // jitter TouchMove opens the existing highlight instead of duplicating it.
        let para = shell.word_boxes[0].paragraph_index;
        shell.apply_action(Action::HighlightParagraph(para), &mut display);
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        let count_before = shell.state.highlights.len();
        let edge_word = shell
            .word_boxes
            .iter()
            .copied()
            .find(|w| w.paragraph_index == para && w.rect.x < 100)
            .expect("left-edge word");
        let (ex, ey) = (
            (edge_word.rect.x + 4) as i32,
            (edge_word.rect.y + edge_word.rect.height / 2) as i32,
        );
        shell.handle_input_at(InputEvent::TouchDown { x: ex, y: ey }, 4_000, &mut display);
        let _ = shell.handle_input_at(
            InputEvent::TouchMove { x: ex + 1, y: ey },
            4_000 + Shell::LONG_PRESS_MS + 10,
            &mut display,
        );
        assert!(shell.handle_input_at(
            InputEvent::TouchUp { x: ex + 1, y: ey },
            4_000 + Shell::LONG_PRESS_MS + 30,
            &mut display
        ));
        assert!(shell.state.annotation_sheet_open);
        assert_eq!(
            shell.state.highlights.len(),
            count_before,
            "jittery long-press on an existing edge highlight should open it, not duplicate"
        );
    }

    #[test]
    fn book_menu_lists_editions_and_selecting_a_remote_one_starts_download() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        state.books[0].work_id = Some("w-shared".into());
        state.books[0].has_file = true;
        state.books[0].format = ruelle_core::reader::BookFormat::Pdf;
        state.books[0].title = "Postmodern Ethics".into();
        state.books[0].file_path = Some("/non/local.pdf".into());
        state.books[0].needs_download = false;
        let mut remote = state.books[0].clone();
        remote.id = "b-remote-epub".into();
        remote.format = ruelle_core::reader::BookFormat::Epub;
        remote.file_path = None;
        remote.needs_download = true;
        remote.loaded = false;
        state.books.push(remote);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);

        shell.apply_action(Action::OpenStatusMenu(0), &mut display);
        assert!(
            shell
                .hit_center(&Action::SelectEdition("b-remote-epub".into()))
                .is_some(),
            "edition row shown for a two-edition work"
        );
        assert!(shell
            .hit_center(&Action::SelectEdition("b-meditations".into()))
            .is_some());

        let (x, y) = shell
            .hit_center(&Action::SelectEdition("b-remote-epub".into()))
            .unwrap();
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.status_menu_book, None);
        assert_eq!(
            shell.state.books[shell
                .state
                .preferred_edition_of_book("b-meditations")
                .unwrap()]
            .id,
            "b-remote-epub"
        );
        assert!(shell
            .take_signals()
            .iter()
            .any(|s| matches!(s, ShellSignal::RequestDownloadBook { book_id } if book_id == "b-remote-epub")));
        assert!(shell
            .state
            .status_banner
            .as_deref()
            .is_some_and(|b| b.starts_with("Downloading")));
        assert!(shell
            .state
            .store
            .get_kv("edition_choices")
            .unwrap()
            .unwrap_or_default()
            .contains("b-remote-epub"));

        // Choosing the local edition switches the shown entry without downloading.
        shell.apply_action(Action::OpenStatusMenu(0), &mut display);
        let (x, y) = shell
            .hit_center(&Action::SelectEdition("b-meditations".into()))
            .unwrap();
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(
            shell.state.books[shell
                .state
                .preferred_edition_of_book("b-meditations")
                .unwrap()]
            .id,
            "b-meditations"
        );
        assert!(!shell
            .take_signals()
            .iter()
            .any(|s| matches!(s, ShellSignal::RequestDownloadBook { .. })));

        // A single-edition work shows no edition row.
        shell.apply_action(Action::OpenStatusMenu(1), &mut display);
        assert!(shell
            .hit_center(&Action::SelectEdition("b-meditations".into()))
            .is_none());
    }

    #[test]
    fn library_sort_persists_and_recent_follows_opened_books() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::open(&db, 1072, 1448).expect("open");

        let seed = [
            (
                "b-1",
                "Zeno's Conscience",
                "Italo Svevo",
                "2026-12-01T10:00:00Z",
            ),
            (
                "b-2",
                "Hyperion",
                "Friedrich Hölderlin",
                "2026-12-03T10:00:00Z",
            ),
            ("b-3", "Austerlitz", "W. G. Sebald", "2026-12-02T10:00:00Z"),
        ];
        for (id, title, author, ts) in seed {
            state
                .store
                .upsert_book(&ruelle_core::store::StoredBook {
                    id: id.into(),
                    title: title.into(),
                    author: author.into(),
                    format: "epub".into(),
                    file_path: None,
                    file_sha256: format!("sha-{id}"),
                    file_size: 4096,
                    cover_sha256: None,
                    shelf_tags: vec![],
                    reading_status: "unread".into(),
                    updated_at: ts.into(),
                    deleted: false,
                    work_id: None,
                    has_file: true,
                })
                .expect("upsert");
        }
        state.reload_from_store().expect("reload");
        // Mark local so OpenBook opens directly without asking daemon to download.
        for b in &mut state.books {
            b.needs_download = false;
        }

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);

        // Default sort: Recent (newest timestamp first: b-2, b-3, b-1)
        assert_eq!(shell.state.library_sort, LibrarySort::Recent);
        let titles: Vec<&str> = shell
            .state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.title.as_str())
            .collect();
        assert_eq!(titles, vec!["Hyperion", "Austerlitz", "Zeno's Conscience"]);

        // Tap sort control -> Title (Austerlitz, Hyperion, Zeno's Conscience)
        let (sx, sy) = shell
            .hit_center(&Action::CycleLibrarySort)
            .expect("sort control hit target");
        assert!(shell.handle_input(InputEvent::TouchUp { x: sx, y: sy }, &mut display));
        assert_eq!(shell.state.library_sort, LibrarySort::Title);
        let by_title: Vec<&str> = shell
            .state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.title.as_str())
            .collect();
        assert_eq!(
            by_title,
            vec!["Austerlitz", "Hyperion", "Zeno's Conscience"]
        );

        // Tap sort control -> Author (Friedrich Hölderlin, Italo Svevo, W. G. Sebald)
        shell.apply_action(Action::CycleLibrarySort, &mut display);
        assert_eq!(shell.state.library_sort, LibrarySort::Author);
        let by_author: Vec<&str> = shell
            .state
            .filtered_books()
            .into_iter()
            .map(|(_, b)| b.author.as_str())
            .collect();
        assert_eq!(
            by_author,
            vec!["Friedrich Hölderlin", "Italo Svevo", "W. G. Sebald"]
        );

        // Choice persists across restart.
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.library_sort, LibrarySort::Author);

        // Switch back to Recent, open Zeno's Conscience -> moves to the front of Recent.
        shell.apply_action(Action::CycleLibrarySort, &mut display);
        assert_eq!(shell.state.library_sort, LibrarySort::Recent);
        let zeno_idx = shell
            .state
            .books
            .iter()
            .position(|b| b.id == "b-1")
            .unwrap();
        shell.apply_action(Action::OpenBook(zeno_idx), &mut display);
        shell.apply_action(Action::OpenLibrary, &mut display);
        assert_eq!(shell.state.filtered_books()[0].1.id, "b-1");
    }

    #[test]
    fn library_search_matches_accents_respects_tabs_and_clears() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        // Add an accented author book (in Nostos only) so we test both #83 accents and cloud badge.
        let mut holderlin = state.books[0].clone();
        holderlin.id = "b-holderlin".into();
        holderlin.title = "Hyperion".into();
        holderlin.author = "Friedrich Hölderlin".into();
        holderlin.percent = 0;
        holderlin.needs_download = true;
        state.books.push(holderlin);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);

        // Tap search icon in the Library running head.
        let (sx, sy) = shell
            .hit_center(&Action::ToggleLibrarySearch)
            .expect("search icon hit target");
        assert!(shell.handle_input(InputEvent::TouchUp { x: sx, y: sy }, &mut display));
        assert!(shell.state.library_search_open);
        assert!(shell.state.library_search_keyboard_open);

        // Type "Holderlin" (unaccented) -> finds "Friedrich Hölderlin" as you type.
        for ch in "Holderlin".chars() {
            shell.apply_action(Action::KeyChar(ch), &mut display);
        }
        let found = shell.state.filtered_books();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.id, "b-holderlin");
        assert!(found[0].1.needs_download);

        // Library filter tabs still apply during search: Reading hides the unread book.
        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Reading),
            &mut display,
        );
        assert!(shell.state.filtered_books().is_empty());
        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Unread),
            &mut display,
        );
        assert_eq!(shell.state.filtered_books().len(), 1);

        // One-tap Clear resets the query immediately.
        let (cx, cy) = shell
            .hit_center(&Action::ClearLibrarySearch)
            .expect("Clear link");
        assert!(shell.handle_input(InputEvent::TouchUp { x: cx, y: cy }, &mut display));
        assert!(shell.state.library_search_query.is_empty());

        // Done closes search bar and returns to normal library chrome.
        let (dx, dy) = shell
            .hit_center(&Action::CloseLibrarySearch)
            .expect("Done link");
        assert!(shell.handle_input(InputEvent::TouchUp { x: dx, y: dy }, &mut display));
        assert!(!shell.state.library_search_open);
    }

    #[test]
    fn dark_mode_uses_full_refresh_persists_and_keeps_covers_and_sleep_same() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let fonts = FontPack::load_default().expect("fonts embedded");
        let state = AppState::open(&db, 1072, 1448).expect("open");
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        assert!(!shell.state.typography.night_mode);
        display.log.clear();
        shell.apply_action(Action::SetNightMode(true), &mut display);
        assert!(shell.state.typography.night_mode);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Full),
            "switching the page palette must use a Full refresh"
        );
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert!(reopened.typography.night_mode, "dark mode persists");

        // The sleep screen and typographic covers are drawn with the light
        // palette in both themes, so their pixels are identical.
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        state.typography.night_mode = false;
        let mut light_shell = Shell::new(state, fonts);
        let mut light_display = TestDisplay::new(DeviceProfile::ClaraBw);
        light_shell.render_sleep_screen(&mut light_display);
        let light_pixels = light_display.pixels.clone();
        light_shell.state.typography.night_mode = true;
        light_shell.render_sleep_screen(&mut light_display);
        assert_eq!(light_display.pixels, light_pixels, "sleep screen unchanged");

        let m = Metrics::for_dpi(300);
        let blank = || {
            let mut pm = Pixmap::new(300, 400).unwrap();
            pm.fill(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
            pm
        };
        for style in [
            crate::ui::CoverStyle::Cloth,
            crate::ui::CoverStyle::Framed,
            crate::ui::CoverStyle::Linen,
            crate::ui::CoverStyle::Banded,
            crate::ui::CoverStyle::Wash,
        ] {
            let mut light_cover = blank();
            draw::set_dark_mode(false);
            light_shell.cover(
                &mut light_cover,
                m,
                20.0,
                20.0,
                200.0,
                300.0,
                "Meditations",
                "Marcus Aurelius",
                style,
            );
            let mut dark_cover = blank();
            draw::set_dark_mode(true);
            light_shell.cover(
                &mut dark_cover,
                m,
                20.0,
                20.0,
                200.0,
                300.0,
                "Meditations",
                "Marcus Aurelius",
                style,
            );
            draw::set_dark_mode(false);
            assert_eq!(
                light_cover.data(),
                dark_cover.data(),
                "cover {style:?} changed"
            );
        }
    }

    #[test]
    fn sleep_screen_shows_book_cover_by_default_toggles_and_full_refreshes() {
        use ruelle_core::SleepScreenMode;
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");

        // Verify PNG decode helper produces a valid pixmap.
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 2, 2);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[200, 40, 40, 40, 200, 40, 40, 40, 200, 220, 220, 40])
                .unwrap();
        }
        let decoded = draw::decode_image_to_pixmap(&png_bytes).expect("decode PNG cover");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));

        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::open(&db, 1072, 1448).expect("open");
        assert_eq!(state.sleep_screen_mode, SleepScreenMode::BookCover);

        // Seed a book in progress.
        let mut sample_book = AppState::sample().books.remove(0);
        sample_book.file_path = None;
        sample_book.percent = 42;
        state.books.push(sample_book);
        state.active_book_index = 0;

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);

        // Render sleep screen in BookCover mode -> RefreshMode::Full.
        display.log.clear();
        shell.render_sleep_screen(&mut display);
        assert_eq!(display.log.len(), 1);
        assert_eq!(display.log[0].1, RefreshMode::Full);

        // Also render cleanly on a colour panel.
        let mut colour = TestDisplay::new(DeviceProfile::LibraColour);
        shell.render_sleep_screen(&mut colour);
        assert_eq!(colour.log.len(), 1);
        assert_eq!(colour.log[0].1, RefreshMode::Full);

        // Toggle via Settings -> RuelleDesign and verify persistence.
        shell.apply_action(Action::OpenSettings, &mut display);
        let (tx, ty) = shell
            .hit_center(&Action::ToggleSleepScreenMode)
            .expect("Sleep screen toggle in Settings");
        assert!(shell.handle_input(InputEvent::TouchUp { x: tx, y: ty }, &mut display));
        assert_eq!(shell.state.sleep_screen_mode, SleepScreenMode::RuelleDesign);

        display.log.clear();
        shell.render_sleep_screen(&mut display);
        assert_eq!(display.log.len(), 1);
        assert_eq!(display.log[0].1, RefreshMode::Full);

        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.sleep_screen_mode, SleepScreenMode::RuelleDesign);
    }

    #[test]
    fn storage_manager_removes_downloads_protects_reading_and_kobo_and_persists_policy() {
        use ruelle_core::store::{NewAnnotation, RuelleStore, StoredBook, StoredProgress};
        use ruelle_core::DownloadPolicy;
        use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};

        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let books_dir = dir.path().join("books");
        std::fs::create_dir_all(&books_dir).expect("books dir");

        let make_file = |name: &str, len: usize| -> String {
            let p = books_dir.join(name);
            std::fs::write(&p, vec![b'X'; len]).expect("write book");
            p.to_string_lossy().into_owned()
        };

        let f_finished = make_file("b-finished.epub", 4096);
        let f_finished_kobo = make_file("b-kobo.epub", 8192);
        let f_reading = make_file("b-reading.epub", 12288);
        let f_unread = make_file("b-unread.epub", 16384);

        let store = RuelleStore::open(&db).expect("open store");
        let seed_book =
            |id: &str, title: &str, path: &str, size: u64, status: &str, tags: Vec<&str>| {
                store
                    .upsert_book(&StoredBook {
                        id: id.into(),
                        title: title.into(),
                        author: "Author".into(),
                        format: "epub".into(),
                        file_path: Some(path.into()),
                        file_sha256: format!("sha-{id}"),
                        file_size: size,
                        cover_sha256: None,
                        shelf_tags: tags.into_iter().map(str::to_string).collect(),
                        reading_status: status.into(),
                        updated_at: "2026-12-06T12:00:00Z".into(),
                        deleted: false,
                        work_id: None,
                        has_file: true,
                    })
                    .expect("upsert book");
            };
        seed_book(
            "b-finished",
            "Finished Novel",
            &f_finished,
            4096,
            "finished",
            vec![],
        );
        seed_book(
            "b-kobo",
            "Pinned Finished",
            &f_finished_kobo,
            8192,
            "finished",
            vec!["kobo"],
        );
        seed_book(
            "b-reading",
            "Active Reading",
            &f_reading,
            12288,
            "reading",
            vec![],
        );
        seed_book(
            "b-unread",
            "Unread Book",
            &f_unread,
            16384,
            "unread",
            vec![],
        );

        store
            .save_progress(&StoredProgress {
                book_id: "b-finished".into(),
                locator: "epubcfi(/6/8!/4/2)".into(),
                chapter_index: 3,
                page_index: 12,
                total_pages: 12,
                percent: 100,
                updated_at: "2026-12-06T12:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: false,

                reopen_pending: false,
            })
            .expect("save finished progress");
        store
            .create_annotation(NewAnnotation {
                book_id: "b-finished".into(),
                kind: NoteKind::Note,
                selected_text: Some("A line worth keeping.".into()),
                content: String::new(),
                highlight_colour: HighlightColour::Sage,
                cfi_range: None,
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: None,
                context_before: None,
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: vec![],
            })
            .expect("create highlight");

        let fonts = FontPack::load_default().expect("fonts");
        let state = AppState::open(&db, 1072, 1448).expect("open app state");
        assert_eq!(state.download_policy, DownloadPolicy::All);

        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);

        // Sync screen exposes Cancel sync while syncing and Storage link from low-space notice.
        shell.state.nostos_connected = true;
        shell.state.nostos_server_url = "https://nostos.example".into();
        shell.state.sync_in_progress = true;
        shell.state.sync_progress_label = Some("books 2 of 10".into());
        shell.apply_action(Action::OpenSync, &mut display);
        let (cx, cy) = shell
            .hit_center(&Action::CancelSync)
            .expect("Cancel sync hit zone");
        assert!(shell.handle_input(InputEvent::TouchUp { x: cx, y: cy }, &mut display));
        assert!(shell
            .take_signals()
            .contains(&ShellSignal::RequestCancelSync));

        shell.state.sync_in_progress = false;
        shell.state.sync_low_space_message =
            Some("3 books not downloaded: not enough space".into());
        shell.render(&mut display, RefreshMode::Full);
        let (sx, sy) = shell
            .hit_center(&Action::OpenStorage)
            .expect("Manage storage hit zone");
        assert!(shell.handle_input(InputEvent::TouchUp { x: sx, y: sy }, &mut display));
        assert_eq!(shell.state.screen, Screen::Storage);

        // Toggle Download policy to ReadingOnly and verify persistence across restart.
        let (px, py) = shell
            .hit_center(&Action::ToggleDownloadPolicy)
            .expect("Download policy toggle");
        assert!(shell.handle_input(InputEvent::TouchUp { x: px, y: py }, &mut display));
        assert_eq!(shell.state.download_policy, DownloadPolicy::ReadingOnly);
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.download_policy, DownloadPolicy::ReadingOnly);

        // "Remove finished books" removes ONLY non-protected finished books:
        // b-finished is removed; b-kobo ("kobo" tag) and b-reading are protected.
        assert_eq!(shell.state.removable_finished_count(), 1);
        let (rfx, rfy) = shell
            .hit_center(&Action::RemoveFinishedDownloads)
            .expect("Remove finished books button");
        assert!(shell.handle_input(InputEvent::TouchUp { x: rfx, y: rfy }, &mut display));
        assert!(!std::path::Path::new(&f_finished).exists());
        assert!(std::path::Path::new(&f_finished_kobo).exists());
        assert!(std::path::Path::new(&f_reading).exists());
        assert!(std::path::Path::new(&f_unread).exists());

        // Book row, progress, and highlights remain intact after download removal.
        let fin = shell
            .state
            .books
            .iter()
            .find(|b| b.id == "b-finished")
            .expect("book row preserved");
        assert!(fin.needs_download);
        assert!(fin.file_path.is_none());
        assert_eq!(fin.percent, 100);
        let store_check = RuelleStore::open(&db).expect("reopen store");
        assert_eq!(
            store_check
                .list_annotations_for_book("b-finished")
                .unwrap()
                .len(),
            1,
            "highlights must remain intact after removing download"
        );
        assert_eq!(
            store_check
                .get_progress("b-finished")
                .unwrap()
                .unwrap()
                .percent,
            100
        );

        // Manual tick + "Remove selected" can remove any book (e.g. unread).
        let (ux, uy) = shell
            .hit_center(&Action::ToggleStorageSelect("b-unread".into()))
            .expect("select unread book");
        assert!(shell.handle_input(InputEvent::TouchUp { x: ux, y: uy }, &mut display));
        let (rx, ry) = shell
            .hit_center(&Action::RemoveSelectedDownloads)
            .expect("Remove selected button");
        assert!(shell.handle_input(InputEvent::TouchUp { x: rx, y: ry }, &mut display));
        assert!(!std::path::Path::new(&f_unread).exists());
        let unread = shell
            .state
            .books
            .iter()
            .find(|b| b.id == "b-unread")
            .expect("unread row preserved");
        assert!(unread.needs_download);
    }

    #[test]
    fn display_sheet_fits_below_forty_percent_with_large_touch_targets() {
        for profile in [DeviceProfile::ClaraBw, DeviceProfile::LibraColour] {
            let mut shell = Shell::new(AppState::sample(), fonts_for());
            let mut display = TestDisplay::new(profile);
            shell.apply_action(Action::OpenBook(0), &mut display);
            shell.apply_action(Action::ToggleReaderOverlay, &mut display);
            shell.apply_action(Action::ToggleTypography, &mut display);
            assert!(shell.state.typography_sheet_open);
            let h = display.spec().height as f32;
            let m = Metrics::for_dpi(display.spec().dpi);
            for tab in [DisplayTab::Text, DisplayTab::Page, DisplayTab::Light] {
                shell.apply_action(Action::SetDisplayTab(tab), &mut display);
                let sheet = shell
                    .hit_zones
                    .iter()
                    .rev()
                    .find(|z| z.action == Action::Noop && z.rect.y as f32 > h * 0.5)
                    .expect("sheet hit zone")
                    .rect;
                assert_eq!(sheet.y + sheet.height, display.spec().height);
                assert!(
                    (sheet.height as f32) <= (h * 0.40).floor() + 1.0,
                    "{profile:?} {tab:?} sheet height {} > 40% of {h}",
                    sheet.height
                );
                // Every interactive target drawn on the sheet is at least
                // TAP_H (~9 mm) in both directions.
                for zone in &shell.hit_zones {
                    if zone.rect.y >= sheet.y && !matches!(zone.action, Action::Noop) {
                        assert!(
                            zone.rect.height as f32 >= m.px(TAP_H) - 1.0,
                            "{profile:?} {tab:?} {:?} height {} < TAP_H",
                            zone.action,
                            zone.rect.height
                        );
                        assert!(
                            zone.rect.width as f32 >= m.px(TAP_H) - 1.0,
                            "{profile:?} {tab:?} {:?} width {} < TAP_H",
                            zone.action,
                            zone.rect.width
                        );
                    }
                }
                for zone in &shell.slider_zones {
                    assert!(zone.touch.height as f32 >= m.px(TAP_H) - 1.0);
                    assert!(zone.touch.width as f32 >= m.px(TAP_H) - 1.0);
                }
            }
        }
    }

    #[test]
    fn display_sheet_groups_text_page_and_light_accurately_at_both_dpis() {
        for profile in [DeviceProfile::ClaraBw, DeviceProfile::Elipsa2e] {
            for warmth in [true, false] {
                let mut state = AppState::sample();
                state.display_tab = DisplayTab::Page;
                let mut shell = Shell::new(state, fonts_for());
                let mut display = TestDisplay::new(profile);
                display.spec.has_warmth = warmth;
                shell.apply_action(Action::OpenBook(0), &mut display);
                shell.apply_action(Action::ToggleReaderOverlay, &mut display);
                shell.apply_action(Action::ToggleTypography, &mut display);
                assert_eq!(shell.state.display_tab, DisplayTab::Page);
                let h = display.spec().height as f32;
                let sheet = shell
                    .hit_zones
                    .iter()
                    .rev()
                    .find(|z| z.action == Action::Noop && z.rect.y as f32 > h * 0.5)
                    .expect("sheet hit zone")
                    .rect;
                assert_eq!(sheet.y + sheet.height, display.spec().height);
                assert!(
                    (sheet.height as f32) <= (h * 0.40).floor() + 1.0,
                    "{profile:?} Page sheet height {} > 40% of {h}",
                    sheet.height
                );
                // Page tab holds Margins, Theme (Light/Dark), and Progress.
                assert!(shell.hit_center(&Action::SetMarginStop(0)).is_some());
                assert!(shell.hit_center(&Action::SetNightMode(false)).is_some());
                assert!(shell.hit_center(&Action::SetNightMode(true)).is_some());
                for mode in [
                    FooterProgress::Off,
                    FooterProgress::Book,
                    FooterProgress::Chapter,
                ] {
                    let (_, y) = shell
                        .hit_center(&Action::SetFooterProgress(mode))
                        .unwrap_or_else(|| panic!("missing {mode:?} choice on Page tab"));
                    assert!((y as f32) >= sheet.y as f32);
                    assert!((y as f32) < (sheet.y + sheet.height) as f32);
                }
                assert!(shell.slider_zones.is_empty());

                // Light tab holds only frontlight controls (Brightness and optional Warmth).
                shell.apply_action(Action::SetDisplayTab(DisplayTab::Light), &mut display);
                let light_sheet = shell
                    .hit_zones
                    .iter()
                    .rev()
                    .find(|z| z.action == Action::Noop && z.rect.y as f32 > h * 0.5)
                    .expect("light sheet hit zone")
                    .rect;
                assert!((light_sheet.height as f32) <= (h * 0.40).floor() + 1.0);
                assert!(shell
                    .slider_zones
                    .iter()
                    .any(|z| z.kind == SliderKind::Brightness));
                let has_warmth_row = shell
                    .slider_zones
                    .iter()
                    .any(|z| z.kind == SliderKind::Warmth);
                assert_eq!(has_warmth_row, warmth);
                assert!(shell.hit_center(&Action::SetNightMode(true)).is_none());
                assert!(shell
                    .hit_center(&Action::SetFooterProgress(FooterProgress::Book))
                    .is_none());
            }
        }
    }

    #[test]
    fn settings_display_progress_row_updates_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let mut state = AppState::open(&db, 1072, 1448).expect("open");
        state.books.push(AppState::sample().books.remove(0));
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        assert_eq!(shell.state.typography.footer_progress, FooterProgress::Off);
        for mode in [
            FooterProgress::Off,
            FooterProgress::Book,
            FooterProgress::Chapter,
        ] {
            assert!(
                shell.hit_center(&Action::SetFooterProgress(mode)).is_some(),
                "Settings Display offers {mode:?}"
            );
        }
        let (x, y) = shell
            .hit_center(&Action::SetFooterProgress(FooterProgress::Chapter))
            .expect("Chapter choice");
        display.log.clear();
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(
            shell.state.typography.footer_progress,
            FooterProgress::Chapter
        );
        assert_eq!(
            display.log.last().map(|(_, mode)| *mode),
            Some(RefreshMode::Partial)
        );
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.typography.footer_progress, FooterProgress::Chapter);

        let mut shell = Shell::new(reopened, fonts_for());
        shell.apply_action(Action::OpenSettings, &mut display);
        let (x, y) = shell
            .hit_center(&Action::SetFooterProgress(FooterProgress::Book))
            .expect("Book choice");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.typography.footer_progress, FooterProgress::Book);
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.typography.footer_progress, FooterProgress::Book);
    }

    fn fonts_for() -> FontPack {
        FontPack::load_default().expect("fonts embedded")
    }

    #[test]
    fn display_sheet_tabs_remember_last_used_and_slider_no_warmth_hidden() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let mut state = AppState::open(&db, 1072, 1448).expect("open");
        state.books.push(AppState::sample().books.remove(0));
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        assert_eq!(shell.state.display_tab, DisplayTab::Text);
        shell.apply_action(Action::SetDisplayTab(DisplayTab::Light), &mut display);
        assert_eq!(shell.state.display_tab, DisplayTab::Light);
        shell.apply_action(Action::CloseReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        assert_eq!(
            shell.state.display_tab,
            DisplayTab::Light,
            "sheet opens on the tab used last"
        );
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.display_tab, DisplayTab::Light);

        // A panel without a warm light leaves the Warmth row out.
        display.spec.has_warmth = false;
        shell.render(&mut display, RefreshMode::Full);
        let m = Metrics::for_dpi(display.spec().dpi);
        assert!(shell
            .slider_zones
            .iter()
            .any(|z| z.kind == SliderKind::Brightness));
        assert!(!shell
            .slider_zones
            .iter()
            .any(|z| z.kind == SliderKind::Warmth));
        let sheet = shell
            .hit_zones
            .iter()
            .rev()
            .find(|z| z.action == Action::Noop && z.rect.y as f32 > 700.0)
            .unwrap()
            .rect;
        assert!((sheet.height as f32) <= (1448.0_f32 * 0.40).floor() + 1.0);
        let _ = m;
    }

    #[test]
    fn display_sliders_tap_and_drag_map_to_stops_with_fast_mono_area() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        {
            let doc = std::sync::Arc::make_mut(&mut state.books[0].document);
            for i in 0..30 {
                doc.chapters[0].paragraphs.push(format!(
                    "Paragraph {i}: Slider checks keep the reading place on the same words while the size moves."
                ));
            }
        }
        state.books[0].repaginate(1072, 1448, &state.typography);
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::NextPage, &mut display);
        let start_words: String = {
            let b = shell.state.active_book().unwrap();
            b.active_page()
                .unwrap()
                .paragraphs
                .iter()
                .map(|p| p.text.clone())
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .take(5)
                .collect::<Vec<_>>()
                .join(" ")
        };
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        let zone = shell
            .slider_zones
            .iter()
            .copied()
            .find(|z| z.kind == SliderKind::FontSize)
            .expect("font slider");
        let cy = (zone.touch.y + zone.touch.height / 2) as i32;

        // Tap both ends of the track: min and max fixed stops.
        display.log.clear();
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: zone.track_x as i32,
                y: cy,
            },
            &mut display
        ));
        assert_eq!(
            shell.state.typography.font_size_px,
            *ruelle_core::reader::FONT_SIZE_STOPS.first().unwrap()
        );
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: (zone.track_x + zone.track_w) as i32,
                y: cy,
            },
            &mut display
        ));
        assert_eq!(
            shell.state.typography.font_size_px,
            *ruelle_core::reader::FONT_SIZE_STOPS.last().unwrap()
        );

        // Drag: FastMono refreshes only the slider row, then one Partial page.
        display.log.clear();
        shell.handle_input(
            InputEvent::TouchDown {
                x: zone.track_x as i32,
                y: cy,
            },
            &mut display,
        );
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::FastMono)
        );
        let fast_rect = display.log.last().unwrap().0;
        assert!(
            (fast_rect.width as u64 * fast_rect.height as u64)
                < (display.spec().width as u64 * display.spec().height as u64) / 4,
            "FastMono must cover only the slider area: {fast_rect:?}"
        );
        assert_eq!(
            (fast_rect.x, fast_rect.y, fast_rect.height),
            (zone.row.x, zone.row.y, zone.row.height)
        );
        let quarter = (zone.track_x + zone.track_w * 0.25) as i32;
        shell.handle_input(InputEvent::TouchMove { x: quarter, y: cy }, &mut display);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::FastMono)
        );
        display.log.clear();
        shell.handle_input(InputEvent::TouchUp { x: quarter, y: cy }, &mut display);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );
        let idx = ruelle_core::reader::nearest_stop_index(
            0.25 * 12.0,
            &(0..13).map(|i| i as f32).collect::<Vec<_>>(),
        );
        assert_eq!(
            shell.state.typography.font_size_px,
            ruelle_core::reader::FONT_SIZE_STOPS[idx]
        );
        // Reading stays on the same text.
        let page_text = shell
            .state
            .active_book()
            .unwrap()
            .active_page()
            .unwrap()
            .paragraphs
            .iter()
            .map(|p| p.text.clone())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(page_text.contains(&start_words));

        // Brightness drag changes the light live and releases with Partial.
        shell.apply_action(Action::SetDisplayTab(DisplayTab::Light), &mut display);
        let light = shell
            .slider_zones
            .iter()
            .copied()
            .find(|z| z.kind == SliderKind::Brightness)
            .expect("brightness slider");
        let ly = (light.touch.y + light.touch.height / 2) as i32;
        shell.take_signals();
        display.log.clear();
        shell.handle_input(
            InputEvent::TouchDown {
                x: light.track_x as i32,
                y: ly,
            },
            &mut display,
        );
        assert_eq!(shell.state.frontlight_percent, 0);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::FastMono)
        );
        let x70 = (light.track_x + light.track_w * 0.70) as i32;
        shell.handle_input(InputEvent::TouchMove { x: x70, y: ly }, &mut display);
        assert!((shell.state.frontlight_percent as i16 - 70).abs() <= 1);
        assert!(shell.take_signals().iter().any(|s| matches!(
            s,
            ShellSignal::FrontlightChanged {
                brightness: 0..=75,
                ..
            }
        )));
        display.log.clear();
        shell.handle_input(InputEvent::TouchUp { x: x70, y: ly }, &mut display);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );
        shell.handle_input(
            InputEvent::TouchUp {
                x: (light.track_x + light.track_w) as i32,
                y: ly,
            },
            &mut display,
        );
        assert_eq!(shell.state.frontlight_percent, 100);
    }

    #[test]
    fn old_values_between_stops_load_unchanged_and_snap_only_when_changed() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut state = AppState::sample();
        state.typography.font_size_px = 47.0;
        state.typography.line_height = 1.56;
        state.typography.margin_px = 88;
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.typography.font_size_px, 47.0);
        assert_eq!(shell.state.typography.line_height, 1.56);
        assert_eq!(shell.state.typography.margin_px, 88);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        assert_eq!(shell.state.typography.font_size_px, 47.0);
        assert_eq!(shell.state.typography.line_height, 1.56);
        assert_eq!(shell.state.typography.margin_px, 88);

        // Tapping a letter moves one stop from the saved value.
        let (x, y) = shell
            .hit_center(&Action::FontLarger)
            .expect("large A control");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.typography.font_size_px, 48.0);
        let (x, y) = shell
            .hit_center(&Action::SetLineHeightStop(0))
            .expect("spacing icon");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.typography.line_height, 1.30);
        shell.apply_action(Action::SetDisplayTab(DisplayTab::Page), &mut display);
        let (x, y) = shell
            .hit_center(&Action::SetMarginStop(2))
            .expect("margin icon");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.typography.margin_px, 80);
    }

    #[test]
    fn settings_display_rows_share_names_and_cycle_full_refresh() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        assert!(shell.hit_center(&Action::ToggleNightMode).is_some());
        assert!(shell
            .hit_center(&Action::CycleFullRefreshInterval)
            .is_some());
        assert!(shell.hit_center(&Action::ReindexBooks).is_none());
        shell.apply_action(Action::OpenStorage, &mut display);
        assert!(shell.hit_center(&Action::ReindexBooks).is_some());
        assert_eq!(shell.state.typography.full_refresh_interval, 6);
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::CycleFullRefreshInterval, &mut display);
        assert_eq!(shell.state.typography.full_refresh_interval, 12);
        shell.apply_action(Action::CycleFullRefreshInterval, &mut display);
        assert_eq!(shell.state.typography.full_refresh_interval, 0);
        shell.apply_action(Action::CycleFullRefreshInterval, &mut display);
        assert_eq!(shell.state.typography.full_refresh_interval, 1);
    }

    #[test]
    fn removing_several_books_confirms_with_byte_count_and_double_tap_does_not_confirm() {
        use ruelle_core::store::{NewAnnotation, RuelleStore, StoredBook, StoredProgress};
        use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};

        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let books_dir = dir.path().join("books");
        std::fs::create_dir_all(&books_dir).unwrap();
        let store = RuelleStore::open(&db).unwrap();
        let mut paths = Vec::new();
        let mut total_bytes = 0u64;
        for i in 0..3u32 {
            let id = format!("b-finished-{i}");
            let path = books_dir.join(format!("{id}.epub"));
            let size = 4096 * (i + 1) as u64;
            std::fs::write(&path, vec![b'X'; size as usize]).unwrap();
            total_bytes += size;
            let stored_path = path.to_string_lossy().into_owned();
            paths.push((id.clone(), path));
            store
                .upsert_book(&StoredBook {
                    id: id.clone(),
                    title: format!("Finished {i}"),
                    author: "Author".into(),
                    format: "epub".into(),
                    file_path: Some(stored_path),
                    file_sha256: format!("sha-{id}"),
                    file_size: size,
                    cover_sha256: None,
                    shelf_tags: vec![],
                    reading_status: "finished".into(),
                    updated_at: "2026-12-06T12:00:00Z".into(),
                    deleted: false,
                    work_id: None,
                    has_file: true,
                })
                .unwrap();
        }
        let first_id = "b-finished-0";
        store
            .save_progress(&StoredProgress {
                book_id: first_id.into(),
                locator: "epubcfi(/6/8!/4/2)".into(),
                chapter_index: 3,
                page_index: 12,
                total_pages: 12,
                percent: 100,
                updated_at: "2026-12-06T12:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: true,

                reopen_pending: false,
            })
            .unwrap();
        store
            .create_annotation(NewAnnotation {
                book_id: first_id.into(),
                kind: NoteKind::Note,
                selected_text: Some("unsynced line".into()),
                content: "unsynced note".into(),
                highlight_colour: HighlightColour::Sage,
                cfi_range: None,
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: None,
                context_before: None,
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: vec![],
            })
            .unwrap();

        let fonts = FontPack::load_default().unwrap();
        let state = AppState::open(&db, 1072, 1448).unwrap();
        let mut shell = Shell::new(state, fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenStorage, &mut display);
        assert_eq!(shell.state.removable_finished_count(), 3);
        let opener_center = shell
            .hit_center(&Action::RemoveFinishedDownloads)
            .expect("remove finished button");
        let opener_rect = shell
            .hit_zones
            .iter()
            .find(|z| z.action == Action::RemoveFinishedDownloads)
            .unwrap()
            .rect;
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: opener_center.0,
                y: opener_center.1,
            },
            &mut display
        ));
        // Nothing is removed until the reader confirms.
        assert!(paths.iter().all(|(_, p)| p.exists()));
        let pending = shell.state.pending_removal.clone().expect("confirmation");
        assert_eq!(pending.count(), 3);
        assert_eq!(pending.bytes_freed, total_bytes);

        let confirm_rect = shell
            .hit_zones
            .iter()
            .find(|z| z.action == Action::ConfirmRemoveDownloads)
            .expect("confirm button")
            .rect;
        let cancel_rect = shell
            .hit_zones
            .iter()
            .find(|z| z.action == Action::CancelRemoveDownloads)
            .expect("cancel button")
            .rect;
        assert_ne!(confirm_rect, cancel_rect, "buttons are clearly separate");
        let inside = |r: Rect, (x, y): (i32, i32)| {
            x >= r.x as i32
                && x < (r.x + r.width) as i32
                && y >= r.y as i32
                && y < (r.y + r.height) as i32
        };
        assert!(!inside(confirm_rect, opener_center));
        assert!(!inside(cancel_rect, opener_center));
        assert_ne!(confirm_rect.y, opener_rect.y);

        // A second tap at the opener's position does nothing.
        let second = shell.handle_input(
            InputEvent::TouchUp {
                x: opener_center.0,
                y: opener_center.1,
            },
            &mut display,
        );
        assert!(!second, "opener point has no control on the confirmation");
        assert!(shell.state.pending_removal.is_some());
        assert!(paths.iter().all(|(_, p)| p.exists()));

        // Cancel keeps everything.
        let cc = shell.hit_center(&Action::CancelRemoveDownloads).unwrap();
        assert!(shell.handle_input(InputEvent::TouchUp { x: cc.0, y: cc.1 }, &mut display));
        assert!(shell.state.pending_removal.is_none());
        assert!(paths.iter().all(|(_, p)| p.exists()));

        // Confirm removes all three and keeps unsynced progress and notes.
        let (ox, oy) = shell.hit_center(&Action::RemoveFinishedDownloads).unwrap();
        assert!(shell.handle_input(InputEvent::TouchUp { x: ox, y: oy }, &mut display));
        let cc = shell.hit_center(&Action::ConfirmRemoveDownloads).unwrap();
        assert!(shell.handle_input(InputEvent::TouchUp { x: cc.0, y: cc.1 }, &mut display));
        assert!(shell.state.pending_removal.is_none());
        assert!(paths.iter().all(|(_, p)| !p.exists()));
        let reopened = RuelleStore::open(&db).unwrap();
        for (id, _) in &paths {
            assert!(reopened.is_book_removed_from_device(id).unwrap());
        }
        let progress = reopened.get_progress(first_id).unwrap().unwrap();
        assert_eq!(progress.percent, 100);
        assert!(progress.dirty, "unsynced progress is kept");
        let annotations = reopened.list_annotations_for_book(first_id).unwrap();
        assert_eq!(annotations.len(), 1);
        assert!(annotations[0].dirty && annotations[0].content == "unsynced note");
    }

    #[test]
    fn sync_screen_keeps_button_positions_in_every_state_and_fills_each_step() {
        use ruelle_core::SyncState;
        use ruelle_protocol::SyncSummaryDto;

        let mut shell = Shell::new(AppState::sample(), fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSync, &mut display);
        let rect_of = |shell: &Shell, action: &Action| {
            shell
                .hit_zones
                .iter()
                .find(|z| &z.action == action)
                .unwrap_or_else(|| panic!("missing {action:?}"))
                .rect
        };
        let link_rects = |shell: &Shell| {
            [
                rect_of(shell, &Action::OpenWifi),
                rect_of(shell, &Action::OpenStorage),
                rect_of(shell, &Action::OpenLibrary),
            ]
        };
        let idle_main = rect_of(&shell, &Action::RunSyncNow);
        let idle_links = link_rects(&shell);
        assert_eq!(shell.state.sync_state(), SyncState::Idle);
        assert!(shell.state.status_banner.is_none());

        shell.apply_action(Action::RunSyncNow, &mut display);
        assert_eq!(shell.state.sync_state(), SyncState::Running);
        assert!(
            shell.state.status_banner.is_none(),
            "no duplicate black bar"
        );
        assert_eq!(shell.state.sync_progress_step(), Some(0));
        assert!(shell.take_signals().contains(&ShellSignal::RequestSync {
            reason: SyncReason::Manual
        }));
        assert_eq!(rect_of(&shell, &Action::CancelSync), idle_main);
        assert_eq!(link_rects(&shell), idle_links);

        // Every fixed step key advances the filled step, in order.
        for (i, key) in ruelle_protocol::SYNC_STEP_KEYS.iter().enumerate() {
            shell.state.set_sync_progress(Some(*key));
            assert_eq!(shell.state.sync_progress_step(), Some(i));
            shell.render(&mut display, RefreshMode::Partial);
            assert_eq!(rect_of(&shell, &Action::CancelSync), idle_main);
            assert_eq!(link_rects(&shell), idle_links);
        }
        shell.state.set_sync_progress(Some("books 2 of 10"));
        assert_eq!(shell.state.sync_progress_step(), Some(5));
        assert_eq!(shell.state.sync_progress_count(), Some("2 of 10"));

        let summary = SyncSummaryDto {
            topics_pushed: 0,
            topics_pulled: 0,
            topics_remapped: 0,
            annotations_pushed: 3,
            annotations_pulled: 12,
            progress_pushed: 1,
            progress_pulled: 0,
            books_updated: 0,
            books_downloaded: 0,
            books_skipped_space: 0,
            books_failed: 0,
            cancelled: false,
            low_space_notice: None,
            steps: Vec::new(),
        };
        shell.state.finish_sync(&summary);
        shell.render(&mut display, RefreshMode::Partial);
        assert_eq!(shell.state.sync_state(), SyncState::Done);
        assert!(shell.state.status_banner.is_none());
        assert_eq!(shell.state.sync_steps.len(), 7);
        assert_eq!(shell.state.sync_steps[3], "3 notes sent, 12 received");
        assert_eq!(rect_of(&shell, &Action::RunSyncNow), idle_main);
        assert_eq!(link_rects(&shell), idle_links);

        shell.state.fail_sync("Nostos answered with error 503");
        shell.render(&mut display, RefreshMode::Partial);
        assert_eq!(
            shell.state.sync_state(),
            SyncState::Failed("Nostos answered with error 503".into())
        );
        assert!(shell.state.status_banner.is_none());
        assert_eq!(rect_of(&shell, &Action::RunSyncNow), idle_main);
        assert_eq!(link_rects(&shell), idle_links);
    }

    #[test]
    fn message_bar_overlays_content_without_moving_books_or_page_count() {
        let mut state = AppState::sample();
        let template = state.books[0].clone();
        state.books = (0..30)
            .map(|i| {
                let mut b = template.clone();
                b.id = format!("book-{i}");
                b.title = format!("Book {i}");
                b.work_id = None;
                b.percent = if i == 0 { 44 } else { 0 };
                b.needs_download = false;
                b
            })
            .collect();
        state.active_book_index = 0;
        state.screen = Screen::Library;
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);
        let page_count = shell.last_library_total_pages;
        assert!(page_count > 1, "fixture spans several pages");
        let zones_clean: Vec<(Rect, Action)> = shell
            .hit_zones
            .iter()
            .map(|z| (z.rect, z.action.clone()))
            .collect();
        let next_center = shell
            .hit_center(&Action::LibraryNextPage)
            .expect("next page control");
        let open_count = zones_clean
            .iter()
            .filter(|(_, a)| matches!(a, Action::OpenBook(_)))
            .count();

        shell.state.set_status("Opening Book 0…");
        shell.render(&mut display, RefreshMode::Partial);
        assert_eq!(shell.last_library_total_pages, page_count);
        let zones_with_banner: Vec<(Rect, Action)> = shell
            .hit_zones
            .iter()
            .filter(|z| !matches!(z.action, Action::DismissStatusBanner))
            .map(|z| (z.rect, z.action.clone()))
            .collect();
        assert_eq!(zones_with_banner, zones_clean);
        assert_eq!(
            zones_with_banner
                .iter()
                .filter(|(_, a)| matches!(a, Action::OpenBook(_)))
                .count(),
            open_count
        );
        let banner = shell
            .hit_zones
            .iter()
            .find(|z| matches!(z.action, Action::DismissStatusBanner))
            .expect("banner hit area")
            .rect;
        assert!(
            next_center.0 >= banner.x as i32
                && next_center.0 < (banner.x + banner.width) as i32
                && next_center.1 >= banner.y as i32
                && next_center.1 < (banner.y + banner.height) as i32,
            "pager sits under the message bar"
        );
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: next_center.0,
                y: next_center.1,
            },
            &mut display
        ));
        assert!(shell.state.status_banner.is_none());
        assert_eq!(shell.state.screen, Screen::Library);
        assert_eq!(shell.state.library_page, 0, "covered pager must not react");
    }

    #[test]
    fn display_sheet_rows_share_one_control_column_and_row_height() {
        let mut shell = Shell::new(AppState::sample(), fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
        shell.apply_action(Action::ToggleTypography, &mut display);
        shell.apply_action(Action::SetDisplayTab(DisplayTab::Text), &mut display);
        let rect_of = |shell: &Shell, action: &Action| {
            shell
                .hit_zones
                .iter()
                .find(|z| &z.action == action)
                .unwrap_or_else(|| panic!("missing {action:?}"))
                .rect
        };
        let left = rect_of(&shell, &Action::FontSmaller).x;
        let right = {
            let r = rect_of(&shell, &Action::FontLarger);
            r.x + r.width
        };
        let row_h = rect_of(&shell, &Action::FontSmaller).height;
        for action in [
            Action::SetTypeface(Typeface::Libron),
            Action::SetLineHeightStop(0),
        ] {
            let r = rect_of(&shell, &action);
            assert_eq!(r.x, left, "{action:?} left edge");
            assert_eq!(r.height, row_h, "{action:?} height");
        }
        let libron_r = rect_of(&shell, &Action::SetTypeface(Typeface::Libron));
        let serif_r = rect_of(&shell, &Action::SetTypeface(Typeface::Serif));
        let sans_r = rect_of(&shell, &Action::SetTypeface(Typeface::Sans));
        assert!((serif_r.x as i32 - (libron_r.x + libron_r.width) as i32).abs() <= 1);
        assert!((sans_r.x as i32 - (serif_r.x + serif_r.width) as i32).abs() <= 1);
        assert!((sans_r.x + sans_r.width).abs_diff(right) <= 1);
        assert_eq!(sans_r.height, row_h);
        let spacing_last = rect_of(&shell, &Action::SetLineHeightStop(3));
        assert_eq!(spacing_last.x + spacing_last.width, right);
        assert_eq!(spacing_last.height, row_h);

        shell.apply_action(Action::SetDisplayTab(DisplayTab::Page), &mut display);
        for action in [
            Action::SetMarginStop(0),
            Action::SetNightMode(false),
            Action::SetFooterProgress(FooterProgress::Off),
        ] {
            let r = rect_of(&shell, &action);
            assert_eq!(r.x, left, "{action:?} left edge");
            assert_eq!(r.height, row_h, "{action:?} height");
        }
        for action in [
            Action::SetMarginStop(3),
            Action::SetNightMode(true),
            Action::SetFooterProgress(FooterProgress::Chapter),
        ] {
            let r = rect_of(&shell, &action);
            assert!(
                (r.x + r.width).abs_diff(right) <= 1,
                "{action:?} right edge"
            );
            assert_eq!(r.height, row_h, "{action:?} height");
        }

        shell.apply_action(Action::SetDisplayTab(DisplayTab::Light), &mut display);
        let left = rect_of(&shell, &Action::FrontlightDelta(-10)).x;
        let right = {
            let r = rect_of(&shell, &Action::FrontlightDelta(10));
            r.x + r.width
        };
        let row_h = rect_of(&shell, &Action::FrontlightDelta(-10)).height;
        let r = rect_of(&shell, &Action::WarmthDelta(-10));
        assert_eq!(r.x, left, "WarmthDelta(-10) left edge");
        assert_eq!(r.height, row_h, "WarmthDelta(-10) height");
        let r = rect_of(&shell, &Action::WarmthDelta(10));
        assert_eq!(r.x + r.width, right, "WarmthDelta(10) right edge");
        assert_eq!(r.height, row_h, "WarmthDelta(10) height");
    }

    #[test]
    fn library_count_follows_the_active_filter() {
        let mut shell = Shell::new(AppState::sample(), fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenLibrary, &mut display);
        let total = shell.state.library_entries().len();
        assert_eq!(shell.last_library_filtered_count, total);
        assert_eq!(shell.last_library_count_label, format!("{total} books"));

        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Reading),
            &mut display,
        );
        let reading = shell.state.filtered_books().len();
        assert!(reading < total, "filter actually narrows the shelf");
        assert_eq!(shell.last_library_filtered_count, reading);
        assert_eq!(
            shell.last_library_count_label,
            format!("{reading} book{}", if reading == 1 { "" } else { "s" })
        );

        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Unread),
            &mut display,
        );
        let unread = shell.state.filtered_books().len();
        assert_eq!(shell.last_library_filtered_count, unread);
        assert_eq!(
            shell.last_library_count_label,
            format!("{unread} book{}", if unread == 1 { "" } else { "s" })
        );

        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Highlights),
            &mut display,
        );
        let highlights = shell.state.filtered_books().len();
        assert_eq!(shell.last_library_filtered_count, highlights);
        assert_eq!(
            shell.last_library_count_label,
            format!(
                "{highlights} book{}",
                if highlights == 1 { "" } else { "s" }
            )
        );

        // Search matches use the same filtered count.
        shell.apply_action(Action::SetLibraryFilter(LibraryFilter::All), &mut display);
        shell.apply_action(Action::ToggleLibrarySearch, &mut display);
        for ch in "med".chars() {
            shell.apply_action(Action::KeyChar(ch), &mut display);
        }
        assert_eq!(
            shell.last_library_filtered_count,
            shell.state.filtered_books().len()
        );
        assert_eq!(shell.last_library_count_label, "1 match");
    }

    #[test]
    fn error_page_has_no_highlight_marks_or_remote_progress_banner() {
        let mut state = AppState::sample();
        state.books[0].loaded = false;
        state.books[0].file_path = Some("/nonexistent/missing.epub".into());
        state.books[0].needs_download = false;
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert!(shell.state.books[0].open_failed);
        assert!(shell.hit_center(&Action::DismissRemoteProgress).is_none());
        assert!(shell
            .hit_zones
            .iter()
            .all(|z| !matches!(z.action, Action::OpenHighlight(_))));
    }

    #[test]
    fn software_update_is_tappable_on_the_clara_and_installs_the_offered_version() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Device), &mut display);
        let tap = |shell: &Shell, action: Action| {
            let r = shell
                .hit_zones
                .iter()
                .find(|z| z.action == action)
                .unwrap_or_else(|| panic!("{action:?} on Settings"))
                .rect;
            assert!(r.y + r.height <= 1448, "control fits the Clara screen");
            InputEvent::TouchUp {
                x: (r.x + r.width / 2) as i32,
                y: (r.y + r.height / 2) as i32,
            }
        };
        let check = tap(&shell, Action::CheckForUpdate);
        assert!(shell.handle_input(check, &mut display));
        assert_eq!(shell.take_signals(), vec![ShellSignal::RequestCheckUpdate]);
        assert_eq!(shell.state.update_state, ruelle_core::UpdateState::Checking);

        shell.state.update_state = ruelle_core::UpdateState::Available {
            version: "0.3.3".into(),
            size_bytes: 9_400_000,
        };
        shell.apply_action(Action::OpenSettings, &mut display);
        let install = tap(&shell, Action::InstallUpdate);
        assert!(shell.handle_input(install, &mut display));
        assert_eq!(
            shell.take_signals(),
            vec![ShellSignal::RequestInstallUpdate {
                version: "0.3.3".into()
            }]
        );
    }

    #[test]
    fn settings_tabs_remember_last_used_and_persist() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let state = AppState::open(&db, 1072, 1448).expect("open");
        assert_eq!(state.settings_tab, SettingsTab::Display);
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        assert_eq!(shell.state.settings_tab, SettingsTab::Display);

        shell.apply_action(Action::SetSettingsTab(SettingsTab::Books), &mut display);
        assert_eq!(shell.state.settings_tab, SettingsTab::Books);
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Sync), &mut display);
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert_eq!(reopened.settings_tab, SettingsTab::Sync);
        let mut reopened_shell = Shell::new(reopened, fonts_for());
        reopened_shell.apply_action(Action::OpenSettings, &mut display);
        assert_eq!(reopened_shell.state.settings_tab, SettingsTab::Sync);
        assert!(reopened_shell
            .hit_center(&Action::ToggleAutoSyncProgress)
            .is_some());
    }

    #[test]
    fn settings_every_old_control_is_reachable_across_tabs() {
        let mut shell = Shell::new(AppState::sample(), fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        let has_hit =
            |shell: &Shell, action: Action| shell.hit_zones.iter().any(|z| z.action == action);
        let has_slider =
            |shell: &Shell, kind: SliderKind| shell.slider_zones.iter().any(|z| z.kind == kind);

        // Display tab.
        for action in [
            Action::FrontlightDelta(-10),
            Action::FrontlightDelta(10),
            Action::WarmthDelta(-10),
            Action::WarmthDelta(10),
            Action::SetNightMode(false),
            Action::SetNightMode(true),
            Action::ToggleNightMode,
            Action::SetFullRefreshInterval(1),
            Action::SetFullRefreshInterval(6),
            Action::SetFullRefreshInterval(12),
            Action::SetFullRefreshInterval(0),
            Action::CycleFullRefreshInterval,
            Action::ToggleSleepScreenMode,
        ] {
            assert!(has_hit(&shell, action.clone()), "missing {action:?}");
        }
        assert!(has_slider(&shell, SliderKind::Brightness));
        assert!(has_slider(&shell, SliderKind::Warmth));

        // Sync tab.
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Sync), &mut display);
        for action in [
            Action::OpenPair,
            Action::ToggleAutoSyncProgress,
            Action::OpenWifi,
            Action::RunSyncNow,
        ] {
            assert!(has_hit(&shell, action.clone()), "missing {action:?}");
        }

        // Books tab.
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Books), &mut display);
        for action in [
            Action::OpenStorage,
            Action::ToggleDownloadPolicy,
            Action::ConnectUsb,
            Action::ExportMarkdown,
        ] {
            assert!(has_hit(&shell, action.clone()), "missing {action:?}");
        }

        // Device tab.
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Device), &mut display);
        assert!(has_hit(&shell, Action::CheckForUpdate));
        assert!(has_hit(&shell, Action::ArmRevertToNickel));
        shell.state.update_state = ruelle_core::UpdateState::Available {
            version: "0.3.3".into(),
            size_bytes: 9_400_000,
        };
        shell.render(&mut display, RefreshMode::Full);
        assert!(has_hit(&shell, Action::InstallUpdate));
        shell.state.update_state = ruelle_core::UpdateState::Installing {
            version: "0.3.3".into(),
        };
        shell.render(&mut display, RefreshMode::Full);
        assert!(!has_hit(&shell, Action::CheckForUpdate));
        shell.state.update_state = ruelle_core::UpdateState::Idle;
        shell.apply_action(Action::ArmRevertToNickel, &mut display);
        assert!(has_hit(&shell, Action::ConfirmRevertToNickel));
    }

    #[test]
    fn settings_sliders_change_and_save_the_light() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let state = AppState::open(&db, 1072, 1448).expect("open");
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);

        let brightness = shell
            .slider_zones
            .iter()
            .copied()
            .find(|z| z.kind == SliderKind::Brightness)
            .expect("brightness slider in Settings");
        let y = (brightness.row.y + brightness.row.height / 2) as i32;
        let target = brightness.track_x + brightness.track_w * 0.70;
        shell.take_signals();
        shell.handle_input(
            InputEvent::TouchDown {
                x: brightness.track_x as i32,
                y,
            },
            &mut display,
        );
        shell.handle_input(
            InputEvent::TouchMove {
                x: target as i32,
                y,
            },
            &mut display,
        );
        shell.handle_input(
            InputEvent::TouchUp {
                x: target as i32,
                y,
            },
            &mut display,
        );
        assert!((shell.state.frontlight_percent as i32 - 70).abs() <= 1);
        assert!(shell.take_signals().iter().any(|s| matches!(
            s,
            ShellSignal::FrontlightChanged {
                brightness: 0..=75,
                ..
            }
        )));
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert!((reopened.frontlight_percent as i32 - 70).abs() <= 1);

        let warmth = shell
            .slider_zones
            .iter()
            .copied()
            .find(|z| z.kind == SliderKind::Warmth)
            .expect("warmth slider in Settings");
        let y = (warmth.row.y + warmth.row.height / 2) as i32;
        let target = warmth.track_x + warmth.track_w * 0.20;
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: target as i32,
                y,
            },
            &mut display
        ));
        assert!((shell.state.warmth_percent as i32 - 20).abs() <= 1);
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert!((reopened.warmth_percent as i32 - 20).abs() <= 1);

        // The minus and plus ends still step the light.
        let before = shell.state.frontlight_percent;
        let (px, py) = shell
            .hit_center(&Action::FrontlightDelta(10))
            .expect("brightness plus");
        assert!(shell.handle_input(InputEvent::TouchUp { x: px, y: py }, &mut display));
        assert!(shell.state.frontlight_percent > before);

        // A panel without a warmth channel leaves the warmth row out.
        display.spec.has_warmth = false;
        shell.render(&mut display, RefreshMode::Full);
        assert!(shell
            .slider_zones
            .iter()
            .any(|z| z.kind == SliderKind::Brightness));
        assert!(!shell
            .slider_zones
            .iter()
            .any(|z| z.kind == SliderKind::Warmth));
        assert!(!shell
            .hit_zones
            .iter()
            .any(|z| matches!(z.action, Action::WarmthDelta(_))));
    }

    #[test]
    fn settings_switch_toggles_and_persists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("ruelle.db");
        let state = AppState::open(&db, 1072, 1448).expect("open");
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Sync), &mut display);
        assert!(shell.state.auto_sync_progress);
        let (x, y) = shell
            .hit_center(&Action::ToggleAutoSyncProgress)
            .expect("switch target");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert!(!shell.state.auto_sync_progress);
        let reopened = AppState::open(&db, 1072, 1448).expect("reopen");
        assert!(!reopened.auto_sync_progress);

        let (x, y) = shell
            .hit_center(&Action::ToggleAutoSyncProgress)
            .expect("switch target after toggle");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert!(shell.state.auto_sync_progress);
    }

    #[test]
    fn settings_nickel_confirmation_cannot_be_double_tapped() {
        let mut shell = Shell::new(AppState::sample(), fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Device), &mut display);
        let (ox, oy) = shell
            .hit_center(&Action::ArmRevertToNickel)
            .expect("return to Nickel button");
        let arm_rect = shell
            .hit_zones
            .iter()
            .find(|z| z.action == Action::ArmRevertToNickel)
            .expect("arm target")
            .rect;
        shell.take_signals();
        assert!(shell.handle_input(InputEvent::TouchUp { x: ox, y: oy }, &mut display));
        assert!(shell.state.revert_confirmation_armed);
        assert!(!shell
            .take_signals()
            .contains(&ShellSignal::RequestRevertToNickel));

        let (cx, cy) = shell
            .hit_center(&Action::ConfirmRevertToNickel)
            .expect("confirm button on second step");
        let confirm_rect = shell
            .hit_zones
            .iter()
            .find(|z| z.action == Action::ConfirmRevertToNickel)
            .expect("confirm target")
            .rect;
        assert_ne!(confirm_rect.y, arm_rect.y);
        assert!(
            !(cx >= arm_rect.x as i32
                && cx < (arm_rect.x + arm_rect.width) as i32
                && cy >= arm_rect.y as i32
                && cy < (arm_rect.y + arm_rect.height) as i32)
        );
        assert!(!shell.handle_input(InputEvent::TouchUp { x: ox, y: oy }, &mut display));
        assert!(shell.state.revert_confirmation_armed);
        assert!(!shell
            .take_signals()
            .contains(&ShellSignal::RequestRevertToNickel));

        let (cx, cy) = shell.hit_center(&Action::ConfirmRevertToNickel).unwrap();
        assert!(shell.handle_input(InputEvent::TouchUp { x: cx, y: cy }, &mut display));
        assert!(shell
            .take_signals()
            .contains(&ShellSignal::RequestRevertToNickel));
    }

    #[test]
    fn an_enlarged_tap_area_never_covers_a_neighbour() {
        let mut shell = Shell::new(AppState::sample(), fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.render(&mut display, RefreshMode::Full);
        shell.hit_zones.clear();
        shell.register_hit(0.0, 400.0, 1072.0, 400.0, Action::Noop);
        shell.register_hit(100.0, 500.0, 300.0, 120.0, Action::OpenSync);
        shell.register_hit(100.0, 620.0, 300.0, 20.0, Action::OpenNotes);
        // Inside the first control, also in the margin of the second.
        assert_eq!(shell.zone_at(200, 610, |_| false), Some(Action::OpenSync));
        assert_eq!(shell.zone_at(200, 630, |_| false), Some(Action::OpenNotes));
        // Below the second control there is only the panel: its margin counts.
        assert_eq!(shell.zone_at(200, 660, |_| false), Some(Action::OpenNotes));
        assert_eq!(shell.zone_at(200, 780, |_| false), Some(Action::Noop));
    }

    #[test]
    fn settings_tabs_have_separate_targets_at_least_tap_high() {
        let overlap = |a: Rect, b: Rect| {
            a.x < b.x + b.width
                && b.x < a.x + a.width
                && a.y < b.y + b.height
                && b.y < a.y + a.height
        };
        for profile in [DeviceProfile::ClaraBw, DeviceProfile::LibraColour] {
            for warmth in [true, false] {
                let mut shell = Shell::new(AppState::sample(), fonts_for());
                let mut display = TestDisplay::new(profile);
                display.spec.has_warmth = warmth;
                shell.apply_action(Action::OpenSettings, &mut display);
                let m = Metrics::for_dpi(display.spec.dpi);
                for tab in [
                    SettingsTab::Display,
                    SettingsTab::Sync,
                    SettingsTab::Books,
                    SettingsTab::Device,
                ] {
                    shell.apply_action(Action::SetSettingsTab(tab), &mut display);
                    let zones = &shell.hit_zones;
                    for (i, zone) in zones.iter().enumerate() {
                        assert!(
                            zone.rect.height as f32 >= m.px(TAP_H) - 1.0,
                            "{profile:?} {tab:?} {:?} height {} < TAP_H",
                            zone.action,
                            zone.rect.height
                        );
                        if !matches!(zone.action, Action::SetSettingsTab(_)) {
                            assert!(
                                zone.rect.width as f32 >= m.px(TAP_H) - 1.0,
                                "{profile:?} {tab:?} {:?} width {} < TAP_H",
                                zone.action,
                                zone.rect.width
                            );
                        }
                        for other in &zones[i + 1..] {
                            assert!(
                                !overlap(zone.rect, other.rect),
                                "{profile:?} {tab:?} {:?} overlaps {:?}: {:?} vs {:?}",
                                zone.action,
                                other.action,
                                zone.rect,
                                other.rect
                            );
                        }
                        for slider in &shell.slider_zones {
                            assert!(
                                !overlap(slider.touch, zone.rect),
                                "{profile:?} {tab:?} slider {:?} overlaps {:?}",
                                slider.kind,
                                zone.action
                            );
                        }
                    }
                    for (i, slider) in shell.slider_zones.iter().enumerate() {
                        assert!(slider.touch.height as f32 >= m.px(TAP_H) - 1.0);
                        assert!(slider.touch.width as f32 >= m.px(TAP_H) - 1.0);
                        for other in &shell.slider_zones[i + 1..] {
                            assert!(!overlap(slider.touch, other.touch));
                        }
                    }
                }
                // The armed Nickel step adds buttons above the first one.
                shell.apply_action(Action::SetSettingsTab(SettingsTab::Device), &mut display);
                shell.apply_action(Action::ArmRevertToNickel, &mut display);
                for (i, zone) in shell.hit_zones.iter().enumerate() {
                    for other in &shell.hit_zones[i + 1..] {
                        assert!(
                            !overlap(zone.rect, other.rect),
                            "{profile:?} armed {:?} overlaps {:?}",
                            zone.action,
                            other.action
                        );
                    }
                }
            }
        }
    }

    fn make_dictionary_shell(
        entries: Vec<ruelle_core::dictionary::NewDictionaryEntry>,
    ) -> (tempfile::TempDir, Shell, TestDisplay) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("en.dict.sqlite");
        ruelle_core::dictionary::create_dictionary_db(
            &path,
            ruelle_core::dictionary::DictionaryMeta::english("Test English", "CC0"),
            entries,
        )
        .expect("create test dictionary");
        let mut state = AppState::sample();
        state.dictionary =
            ruelle_core::dictionary::DictionaryStore::from_search_paths([dir.path()]);
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        (dir, shell, display)
    }

    fn sample_retreat_entries() -> Vec<ruelle_core::dictionary::NewDictionaryEntry> {
        vec![
            ruelle_core::dictionary::NewDictionaryEntry::new(
                "retreat",
                "noun",
                0,
                "An act of moving back or withdrawing to a quiet place.",
            ),
            ruelle_core::dictionary::NewDictionaryEntry::new(
                "retreat",
                "verb",
                1,
                "Withdraw from a difficult or dangerous situation.",
            ),
        ]
    }

    fn word_center(shell: &Shell, paragraph: usize, needle: &str) -> (i32, i32) {
        let book = shell.state.active_book().expect("book open");
        let text = book.document.chapters[0].paragraphs[paragraph].clone();
        let byte_start = text.find(needle).expect("needle in paragraph");
        let start = text[..byte_start].chars().count();
        let end = start + needle.chars().count();
        let word = shell
            .word_boxes
            .iter()
            .find(|w| {
                w.chapter_index == 0
                    && w.paragraph_index == paragraph
                    && w.start_char == start
                    && w.end_char == end
            })
            .unwrap_or_else(|| panic!("word box for {needle}"));
        (
            (word.rect.x + word.rect.width / 2) as i32,
            (word.rect.y + word.rect.height / 2) as i32,
        )
    }

    fn long_press_word(shell: &mut Shell, display: &mut TestDisplay, x: i32, y: i32) {
        shell.handle_input_at(InputEvent::TouchDown { x, y }, 1_000, display);
        assert!(shell.handle_input_at(
            InputEvent::TouchUp { x, y },
            1_000 + Shell::LONG_PRESS_MS + 40,
            display
        ));
    }

    fn tap_hit(shell: &mut Shell, display: &mut TestDisplay, action: &Action) {
        let (x, y) = shell
            .hit_center(action)
            .unwrap_or_else(|| panic!("missing hit target {action:?}"));
        assert!(
            shell.handle_input(InputEvent::TouchUp { x, y }, display),
            "tap {action:?} should be handled"
        );
    }

    #[test]
    fn define_transient_long_press_word_removes_highlight_and_can_save_it_back() {
        let (_dir, mut shell, mut display) = make_dictionary_shell(sample_retreat_entries());
        let (x, y) = word_center(&shell, 0, "retreats");
        long_press_word(&mut shell, &mut display, x, y);
        assert!(shell.state.annotation_sheet_open);
        let hl_idx = shell
            .state
            .active_highlight_index
            .expect("fresh highlight active");
        let original = shell.state.highlights[hl_idx].clone();
        assert_eq!(original.selected_text, "retreats");
        assert_eq!(original.start_char, Some(9));
        assert_eq!(original.end_char, Some(17));
        assert_eq!(
            shell.state.transient_highlight_id.as_deref(),
            Some(original.id.as_str())
        );
        assert!(shell.hit_center(&Action::DefineActiveWord).is_some());
        let before = shell.state.highlights.len();

        display.log.clear();
        tap_hit(&mut shell, &mut display, &Action::DefineActiveWord);
        assert!(shell.state.definition_sheet_open);
        assert!(!shell.state.annotation_sheet_open);
        assert_eq!(shell.state.transient_highlight_id, None);
        assert_eq!(shell.state.highlights.len(), before - 1);
        assert!(!shell.state.highlights.iter().any(|h| h.id == original.id));
        let target = shell.state.definition_target.clone().expect("target kept");
        assert_eq!(target.raw_word, "retreats");
        assert_eq!(target.start_char, original.start_char);
        assert_eq!(target.end_char, original.end_char);
        match shell.state.definition_lookup.clone().expect("lookup done") {
            ruelle_core::dictionary::DictionaryLookup::Found(entry) => {
                assert_eq!(entry.headword, "retreat");
                assert_eq!(entry.inflected_from.as_deref(), Some("retreats"));
                assert_eq!(entry.senses.len(), 2);
                assert_eq!(entry.senses[0].pos, "noun");
                assert_eq!(entry.senses[1].pos, "verb");
            }
            other => panic!("expected Found definition, got {other:?}"),
        }
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );
        let highlight_btn = shell
            .hit_center(&Action::HighlightDefinitionWord)
            .expect("word is not highlighted now, Highlight offered");

        display.log.clear();
        assert!(shell.handle_input(
            InputEvent::TouchUp {
                x: highlight_btn.0,
                y: highlight_btn.1,
            },
            &mut display
        ));
        assert!(shell.state.definition_sheet_open);
        assert!(!shell.state.annotation_sheet_open);
        assert_eq!(shell.state.highlights.len(), before);
        let saved = shell
            .state
            .highlights
            .iter()
            .find(|h| h.selected_text == "retreats")
            .expect("saved highlight");
        assert_eq!(saved.book_id, original.book_id);
        assert_eq!(saved.start_char, original.start_char);
        assert_eq!(saved.end_char, original.end_char);
        assert!(shell.hit_center(&Action::HighlightDefinitionWord).is_none());
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );

        // Tapping outside the Definition sheet closes it without turning the page.
        let width = display.spec.width;
        let backdrop = shell
            .hit_zones
            .iter()
            .find(|z| {
                z.action == Action::CloseDefinition && z.rect.width == width && z.rect.height > 100
            })
            .map(|z| z.rect)
            .expect("outside backdrop");
        assert!(backdrop.contains(20, 20));
        let page_before = shell.state.active_book().unwrap().current_page;
        display.log.clear();
        assert!(shell.handle_input(InputEvent::TouchUp { x: 20, y: 20 }, &mut display));
        assert!(!shell.state.definition_sheet_open);
        assert!(!shell.state.annotation_sheet_open);
        assert!(shell.state.definition_lookup.is_none());
        assert_eq!(shell.state.active_book().unwrap().current_page, page_before);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );
    }

    #[test]
    fn modified_long_press_highlight_is_preserved_when_defining() {
        fn assert_preserved(mutate: impl FnOnce(&mut Shell, &mut TestDisplay)) {
            let (_dir, mut shell, mut display) = make_dictionary_shell(sample_retreat_entries());
            let (x, y) = word_center(&shell, 0, "retreats");
            long_press_word(&mut shell, &mut display, x, y);
            let hl_idx = shell.state.active_highlight_index.expect("active");
            let id = shell.state.highlights[hl_idx].id.clone();
            assert_eq!(
                shell.state.transient_highlight_id.as_deref(),
                Some(id.as_str())
            );
            mutate(&mut shell, &mut display);
            assert_eq!(shell.state.transient_highlight_id, None);
            assert!(shell.state.annotation_sheet_open);
            assert!(shell.hit_center(&Action::DefineActiveWord).is_some());
            let before = shell.state.highlights.len();
            tap_hit(&mut shell, &mut display, &Action::DefineActiveWord);
            assert!(shell.state.definition_sheet_open);
            assert_eq!(
                shell.state.highlights.len(),
                before,
                "modified highlight kept"
            );
            assert!(shell.state.highlights.iter().any(|h| h.id == id));
            assert!(
                shell.hit_center(&Action::HighlightDefinitionWord).is_none(),
                "already-highlighted word does not offer Highlight again"
            );
        }

        // Changing the pen protects the highlight.
        assert_preserved(|shell, display| {
            shell.apply_action(Action::SelectPen(HighlightColour::Amber), display);
        });
        // Attaching a topic protects the highlight.
        assert_preserved(|shell, display| {
            shell.apply_action(Action::ToggleTopicOnActive("t-stoicism".into()), display);
        });
        // Typing/committing a margin note protects the highlight.
        assert_preserved(|shell, display| {
            shell.apply_action(Action::OpenNoteComposer, display);
            shell.apply_action(Action::KeyChar('n'), display);
            shell.apply_action(Action::CommitNote, display);
        });
        // Expanding word selection protects the highlight.
        assert_preserved(|shell, display| {
            shell.apply_action(Action::StartWordSelection, display);
            shell.apply_action(Action::CancelWordSelection, display);
        });

        // Closing the sheet normally also clears the transient marker.
        let (_dir, mut shell, mut display) = make_dictionary_shell(sample_retreat_entries());
        let (x, y) = word_center(&shell, 0, "retreats");
        long_press_word(&mut shell, &mut display, x, y);
        assert!(shell.state.transient_highlight_id.is_some());
        let count = shell.state.highlights.len();
        shell.apply_action(Action::CloseAnnotationSheet, &mut display);
        assert_eq!(shell.state.transient_highlight_id, None);
        assert_eq!(shell.state.highlights.len(), count);
    }

    #[test]
    fn define_is_hidden_for_multiword_highlights() {
        let (_dir, mut shell, mut display) = make_dictionary_shell(sample_retreat_entries());
        shell.apply_action(Action::HighlightParagraph(0), &mut display);
        assert!(shell.state.annotation_sheet_open);
        assert!(shell.hit_center(&Action::DefineActiveWord).is_none());
    }

    #[test]
    fn missing_dictionary_definition_sheet_is_quiet_and_closes_with_page_button() {
        let mut state = AppState::sample();
        state.dictionary = ruelle_core::dictionary::DictionaryStore::from_search_paths(Vec::<
            std::path::PathBuf,
        >::new(
        ));
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        let (x, y) = word_center(&shell, 0, "retreats");
        long_press_word(&mut shell, &mut display, x, y);
        assert!(shell.hit_center(&Action::DefineActiveWord).is_some());
        tap_hit(&mut shell, &mut display, &Action::DefineActiveWord);
        assert!(shell.state.definition_sheet_open);
        assert_eq!(
            shell.state.definition_lookup,
            Some(ruelle_core::dictionary::DictionaryLookup::NoDictionary)
        );
        assert!(shell.state.status_banner.is_none());
        assert!(!shell.state.wifi_active);
        #[cfg(debug_assertions)]
        {
            let joined: String = shell
                .recorded_text_boxes()
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                joined.contains("No offline English dictionary is installed."),
                "missing dictionary message: {joined}"
            );
            assert!(
                joined.contains("/mnt/onboard/dictionaries/en.dict.sqlite"),
                "USB sideload path: {joined}"
            );
        }

        let page_before = shell.state.active_book().unwrap().current_page;
        display.log.clear();
        assert!(shell.handle_input(
            InputEvent::ButtonPress(HardwareButton::PageNext),
            &mut display
        ));
        assert!(!shell.state.definition_sheet_open);
        assert!(!shell.state.annotation_sheet_open);
        assert!(shell.state.definition_lookup.is_none());
        assert_eq!(shell.state.active_book().unwrap().current_page, page_before);
        assert_eq!(
            display.log.last().map(|(_, m)| *m),
            Some(RefreshMode::Partial)
        );

        // Reopen and close with the physical Prev button too.
        let (x, y) = word_center(&shell, 0, "retreats");
        long_press_word(&mut shell, &mut display, x, y);
        tap_hit(&mut shell, &mut display, &Action::DefineActiveWord);
        assert!(shell.state.definition_sheet_open);
        assert!(shell.handle_input(
            InputEvent::ButtonPress(HardwareButton::PagePrev),
            &mut display
        ));
        assert!(!shell.state.definition_sheet_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, page_before);
    }

    #[test]
    fn definition_sheet_pages_many_senses_and_stays_within_46_percent() {
        let entries: Vec<_> = (0..36)
            .map(|i| {
                ruelle_core::dictionary::NewDictionaryEntry::new(
                    "retreat",
                    if i % 2 == 0 { "noun" } else { "verb" },
                    i,
                    format!(
                        "Sense {i}: a deliberately long offline definition that wraps across several lines of the calm e-ink page and keeps enough text to test multi-page navigation cleanly."
                    ),
                )
            })
            .collect();
        let (_dir, mut shell, mut display) = make_dictionary_shell(entries);
        let (x, y) = word_center(&shell, 0, "retreats");
        long_press_word(&mut shell, &mut display, x, y);
        tap_hit(&mut shell, &mut display, &Action::DefineActiveWord);
        assert!(shell.state.definition_sheet_open);
        assert_eq!(shell.state.definition_page, 0);
        assert!(shell.hit_center(&Action::DefinitionNextPage).is_some());
        assert!(shell.hit_center(&Action::DefinitionPrevPage).is_none());

        let width = display.spec.width;
        let height = display.spec.height;
        let backdrop = shell
            .hit_zones
            .iter()
            .find(|z| {
                z.action == Action::CloseDefinition && z.rect.width == width && z.rect.height > 100
            })
            .map(|z| z.rect)
            .expect("outside backdrop");
        let sheet_h = height.saturating_sub(backdrop.height);
        assert!(
            sheet_h as f32 <= height as f32 * 0.46 + 1.0,
            "definition sheet {sheet_h}px exceeds 46% of {height}px"
        );

        display.log.clear();
        let mut pages = 1usize;
        while shell.hit_center(&Action::DefinitionNextPage).is_some() {
            tap_hit(&mut shell, &mut display, &Action::DefinitionNextPage);
            pages += 1;
            assert!(pages < 64, "pagination should terminate");
            assert_eq!(
                display.log.last().map(|(_, m)| *m),
                Some(RefreshMode::Partial)
            );
        }
        assert!(pages > 1, "many senses should span multiple pages");
        assert_eq!(shell.state.definition_page, pages - 1);
        assert!(shell.hit_center(&Action::DefinitionNextPage).is_none());
        assert!(shell.hit_center(&Action::DefinitionPrevPage).is_some());
        tap_hit(&mut shell, &mut display, &Action::DefinitionPrevPage);
        assert_eq!(shell.state.definition_page, pages - 2);

        let page_before = shell.state.active_book().unwrap().current_page;
        assert!(shell.handle_input(
            InputEvent::ButtonPress(HardwareButton::PageNext),
            &mut display
        ));
        assert!(!shell.state.definition_sheet_open);
        assert_eq!(shell.state.active_book().unwrap().current_page, page_before);
    }

    #[test]
    fn settings_books_shows_read_only_dictionary_status() {
        let (_dir, mut shell, mut display) = make_dictionary_shell(sample_retreat_entries());
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Books), &mut display);
        assert!(!shell.state.wifi_active);
        #[cfg(debug_assertions)]
        {
            let texts: Vec<&str> = shell
                .recorded_text_boxes()
                .iter()
                .map(|b| b.text.as_str())
                .collect();
            assert!(texts.iter().any(|t| t.eq_ignore_ascii_case("DICTIONARY")));
            assert!(texts.contains(&"English"));
        }

        let mut state = AppState::sample();
        state.dictionary = ruelle_core::dictionary::DictionaryStore::from_search_paths(Vec::<
            std::path::PathBuf,
        >::new(
        ));
        let mut shell = Shell::new(state, fonts_for());
        let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenSettings, &mut display);
        shell.apply_action(Action::SetSettingsTab(SettingsTab::Books), &mut display);
        assert!(!shell.state.wifi_active);
        #[cfg(debug_assertions)]
        {
            let texts: Vec<&str> = shell
                .recorded_text_boxes()
                .iter()
                .map(|b| b.text.as_str())
                .collect();
            assert!(texts.iter().any(|t| t.eq_ignore_ascii_case("DICTIONARY")));
            assert!(texts.contains(&"None"));
        }
    }
}
