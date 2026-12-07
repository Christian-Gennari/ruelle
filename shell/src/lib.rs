//! Ruelle OS e-ink UI shell.
//!
//! Pure-Rust vector + typography renderer (`tiny-skia` + `ab_glyph`) that runs
//! identically against `ruelle-sim` on Linux and against real Kobo framebuffers.
//! Zero network I/O lives in this crate (all sync happens via `ruelled`).

pub mod draw;

pub use draw::{draw_ruelle_mark, FontPack};

use draw::{
    draw_highlight_line, draw_hline, draw_text, draw_text_centered, fill_circle, fill_rect,
    fill_rounded_rect, measure_text, pen_dot_color, pen_swatch_color, stroke_rounded_rect,
    truncate_to_width, wrap_text, Palette,
};
use ruelle_core::reader::Typeface;
use ruelle_core::{AppState, LibraryFilter, Screen};
use ruelle_platform::{Display, HardwareButton, InputEvent, Rect, RefreshMode};
use ruelle_protocol::{normalize_topic_name, HighlightColour};
use std::time::{Duration, Instant};
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenLibrary,
    OpenPair,
    OpenTopics,
    OpenTopicDetail(String),
    OpenSync,
    OpenSettings,
    OpenBook(usize),
    SetLibraryFilter(LibraryFilter),
    LibraryPrevPage,
    LibraryNextPage,
    FilterKind(Option<usize>),
    TopicsPrevPage,
    TopicsNextPage,
    TopicDetailPrevPage,
    TopicDetailNextPage,
    NextPage,
    PrevPage,
    ToggleReaderOverlay,
    ToggleToc,
    JumpToChapter(usize),
    ToggleTypography,
    FontLarger,
    FontSmaller,
    CycleMargin,
    CycleLineHeight,
    ToggleTypeface,
    ToggleHighlightsPanel,
    OpenHighlight(usize),
    HighlightParagraph(usize),
    CloseAnnotationSheet,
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
    InsertWikilink(String),
    CommitNote,
    CancelNote,
    JumpToRemoteProgress,
    DismissRemoteProgress,
    ToggleAutoSyncProgress,
    FrontlightDelta(i8),
    WarmthDelta(i8),
    ExportMarkdown,
    ConnectUsb,
    ReindexBooks,
    TogglePairUrlEdit,
    StartPair,
    PollPair,
    UnpairNostos,
    DismissStatusBanner,
    ArmRevertToNickel,
    ConfirmRevertToNickel,
    RunSyncNow,
}

#[derive(Debug, Clone)]
struct HitZone {
    rect: Rect,
    action: Action,
}

/// Side-effect signals emitted by `Shell` for the outer platform/daemon loop
/// (e.g., asking `ruelled` over local IPC to run sync, pair, mount USB, export
/// Markdown, or revert safely to stock Kobo Nickel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellSignal {
    RequestSync,
    RequestStartPair {
        server_url: String,
        device_name: String,
    },
    RequestPollPair {
        server_url: String,
        pair_id: String,
    },
    RequestUnpair,
    RequestUsbConnect,
    RequestReindexBooks,
    RequestExportMarkdown,
    RequestRevertToNickel,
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
struct Metrics {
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
    fn px(self, ref_300: f32) -> f32 {
        (ref_300 * self.scale).round()
    }

    /// Physical font size converted from a 300-PPI reference pixel size.
    #[inline]
    fn sp(self, ref_300: f32) -> f32 {
        ref_300 * self.scale
    }

    /// Screen horizontal margin: ~5.2% of display width, at least 44 reference px.
    #[inline]
    fn margin(self, width: f32) -> f32 {
        (width * 0.052).round().max(self.px(44.0))
    }

    /// Standard top bar height including bottom divider.
    #[inline]
    fn top_bar_h(self) -> f32 {
        self.px(122.0)
    }

    /// Standard e-ink QWERTY keyboard height.
    #[inline]
    fn keyboard_h(self) -> f32 {
        self.px(424.0)
    }

    /// Vertically centered text baseline inside a box `[box_y, box_y + box_h]`.
    #[inline]
    fn baseline_in(self, box_y: f32, box_h: f32, font_px: f32) -> f32 {
        box_y + box_h * 0.5 + font_px * 0.34
    }
}

pub struct Shell {
    pub state: AppState,
    fonts: FontPack,
    hit_zones: Vec<HitZone>,
    paragraph_zones: Vec<(Rect, usize)>,
    pending_signals: Vec<ShellSignal>,
    partial_count: u32,
    touch_start: Option<(i32, i32, Instant)>,
}

impl Shell {
    const SWIPE_THRESHOLD_REF_PX: f32 = 72.0; // ~6.1 mm at 300 PPI
    const LONG_PRESS_JITTER_REF_PX: f32 = 36.0; // ~3.0 mm at 300 PPI
    const LONG_PRESS_MS: u64 = 450;

    pub fn new(state: AppState, fonts: FontPack) -> Self {
        Self {
            state,
            fonts,
            hit_zones: Vec::new(),
            paragraph_zones: Vec::new(),
            pending_signals: Vec::new(),
            partial_count: 0,
            touch_start: None,
        }
    }

    pub fn take_signals(&mut self) -> Vec<ShellSignal> {
        std::mem::take(&mut self.pending_signals)
    }

    pub fn render<D: Display>(&mut self, display: &mut D, requested_mode: RefreshMode) {
        let spec = display.spec();
        self.state
            .set_viewport_with_dpi(spec.width, spec.height, spec.dpi);
        let m = Metrics::for_dpi(spec.dpi);

        let mode = match requested_mode {
            RefreshMode::Partial => {
                self.partial_count += 1;
                if self.partial_count >= self.state.typography.full_refresh_interval.max(1) {
                    self.partial_count = 0;
                    RefreshMode::Full
                } else {
                    RefreshMode::Partial
                }
            }
            RefreshMode::Full => {
                self.partial_count = 0;
                RefreshMode::Full
            }
            RefreshMode::FastMono => RefreshMode::FastMono,
        };

        let mut pixmap = Pixmap::new(spec.width, spec.height).expect("valid display dimensions");
        pixmap.fill(Color::WHITE);
        self.hit_zones.clear();
        self.paragraph_zones.clear();

        match self.state.screen {
            Screen::FirstRun => self.draw_first_run(&mut pixmap, m, spec.is_color),
            Screen::Pair => self.draw_pair(&mut pixmap, m, spec.is_color),
            Screen::Library => self.draw_library(&mut pixmap, m, spec.is_color),
            Screen::Topics => self.draw_topics(&mut pixmap, m, spec.is_color),
            Screen::TopicDetail => self.draw_topic_detail(&mut pixmap, m, spec.is_color),
            Screen::Reader => self.draw_reader(&mut pixmap, m, spec.dpi, spec.is_color),
            Screen::TopicPicker => self.draw_topic_picker(&mut pixmap, m, spec.is_color),
            Screen::NoteComposer => self.draw_note_composer(&mut pixmap, m, spec.is_color),
            Screen::Sync => self.draw_sync(&mut pixmap, m, spec.is_color),
            Screen::Settings => self.draw_settings(&mut pixmap, m, spec.is_color),
        }

        // Render dismissible status / error toast banner on top-level & pair screens
        if !matches!(
            self.state.screen,
            Screen::FirstRun | Screen::TopicPicker | Screen::NoteComposer
        ) {
            self.draw_status_banner(&mut pixmap, m, spec.is_color);
        }

        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), mode);
    }

    /// Render a calm full-refresh sleep screen right before suspending Kobo
    /// hardware to RAM (or for visual preview in `ruelle-sim`).
    pub fn render_sleep_screen<D: Display>(&mut self, display: &mut D) {
        let spec = display.spec();
        let m = Metrics::for_dpi(spec.dpi);
        let mut pixmap = Pixmap::new(spec.width, spec.height).expect("valid display dimensions");
        pixmap.fill(Color::WHITE);
        let w = spec.width as f32;
        let h = spec.height as f32;
        let pal = Palette::for_display(false);

        let mark_size = (w * 0.22).round();
        let mark_x = (w - mark_size) / 2.0;
        let mark_y = h * 0.22;
        draw_ruelle_mark(&mut pixmap, mark_x, mark_y, mark_size, false);

        if let Some(book) = self.state.active_book() {
            let mut ty = mark_y + mark_size + m.px(92.0);
            let title_lines = wrap_text(&self.fonts.serif, &book.title, m.sp(60.0), w * 0.80);
            for line in title_lines.iter().take(2) {
                draw_text_centered(
                    &mut pixmap,
                    &self.fonts.serif,
                    line,
                    m.sp(60.0),
                    w / 2.0,
                    ty,
                    pal.ink,
                );
                ty += m.px(74.0);
            }
            let author = truncate_to_width(&self.fonts.sans, &book.author, m.sp(36.0), w * 0.78);
            draw_text_centered(
                &mut pixmap,
                &self.fonts.sans,
                &author,
                m.sp(36.0),
                w / 2.0,
                ty + m.px(6.0),
                pal.muted,
            );
            let progress = format!(
                "{}% read  ·  Page {} of {}",
                book.percent,
                book.current_page + 1,
                book.total_pages
            );
            draw_text_centered(
                &mut pixmap,
                &self.fonts.sans,
                &progress,
                m.sp(31.0),
                w / 2.0,
                ty + m.px(62.0),
                pal.muted,
            );
        } else {
            draw_text_centered(
                &mut pixmap,
                &self.fonts.serif,
                "Ruelle",
                m.sp(76.0),
                w / 2.0,
                mark_y + mark_size + m.px(96.0),
                pal.ink,
            );
        }

        draw_hline(
            &mut pixmap,
            w * 0.24,
            h - m.px(124.0),
            w * 0.76,
            pal.hairline,
            m.px(2.0).max(1.5),
        );
        let sleep_msg = truncate_to_width(
            &self.fonts.sans,
            "Sleeping  ·  Press power or open cover to resume",
            m.sp(30.0),
            w * 0.86,
        );
        draw_text_centered(
            &mut pixmap,
            &self.fonts.sans,
            &sleep_msg,
            m.sp(30.0),
            w / 2.0,
            h - m.px(68.0),
            pal.muted,
        );

        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), RefreshMode::Full);
    }

    pub fn handle_input<D: Display>(&mut self, event: InputEvent, display: &mut D) -> bool {
        let m = Metrics::for_dpi(display.spec().dpi);
        let swipe_threshold = m.px(Self::SWIPE_THRESHOLD_REF_PX) as i32;
        let long_press_jitter = m.px(Self::LONG_PRESS_JITTER_REF_PX) as i32;
        match event {
            InputEvent::TouchDown { x, y } => {
                self.touch_start = Some((x, y, Instant::now()));
                false
            }
            InputEvent::TouchMove { .. } => false,
            InputEvent::TouchUp { x, y } => {
                let start = self.touch_start.take();
                if let Some((sx, sy, started)) = start {
                    let dx = x - sx;
                    let dy = y - sy;
                    // Horizontal swipe navigation
                    if dx.abs() >= swipe_threshold && dx.abs() > dy.abs() * 2 {
                        let swipe_left = dx < 0;
                        if let Some(act) = self.swipe_action(swipe_left) {
                            self.apply_action(act, display);
                            return true;
                        }
                    }
                    // Long-press on a reader paragraph creates/opens a highlight
                    if self.state.screen == Screen::Reader
                        && !self.reader_has_modal()
                        && dx.abs() < long_press_jitter
                        && dy.abs() < long_press_jitter
                        && started.elapsed() >= Duration::from_millis(Self::LONG_PRESS_MS)
                    {
                        if let Some(para_idx) = self.paragraph_at(x, y) {
                            self.apply_action(Action::HighlightParagraph(para_idx), display);
                            return true;
                        }
                    }
                }

                let hit = self
                    .hit_zones
                    .iter()
                    .rev()
                    .find(|z| z.rect.contains(x, y))
                    .map(|z| z.action.clone());
                if let Some(action) = hit {
                    self.apply_action(action, display);
                    return true;
                }
                false
            }
            InputEvent::ButtonPress(HardwareButton::PageNext) => match self.state.screen {
                Screen::Reader if !self.reader_has_modal() => {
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
                _ => false,
            },
            InputEvent::ButtonPress(HardwareButton::PagePrev) => match self.state.screen {
                Screen::Reader if !self.reader_has_modal() => {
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
                _ => false,
            },
            InputEvent::KeyChar(ch) => {
                self.apply_action(Action::KeyChar(ch), display);
                true
            }
            _ => false,
        }
    }

    fn reader_has_modal(&self) -> bool {
        self.state.reader_overlay_open
            || self.state.toc_open
            || self.state.typography_sheet_open
            || self.state.highlights_panel_open
            || self.state.annotation_sheet_open
    }

    fn swipe_action(&self, swipe_left: bool) -> Option<Action> {
        match self.state.screen {
            Screen::Reader if !self.reader_has_modal() => Some(if swipe_left {
                Action::NextPage
            } else {
                Action::PrevPage
            }),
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
            _ => None,
        }
    }

    fn paragraph_at(&self, x: i32, y: i32) -> Option<usize> {
        self.paragraph_zones
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, idx)| *idx)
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

    pub fn apply_action<D: Display>(&mut self, action: Action, display: &mut D) {
        match action {
            Action::OpenLibrary => {
                let was_reader = self.state.screen == Screen::Reader;
                self.state.screen = Screen::Library;
                self.state.reader_overlay_open = false;
                self.state.toc_open = false;
                self.state.typography_sheet_open = false;
                self.state.highlights_panel_open = false;
                self.state.annotation_sheet_open = false;
                self.state.pair_editing_url = false;
                if was_reader && self.state.auto_sync_progress && self.state.nostos_connected {
                    self.pending_signals.push(ShellSignal::RequestSync);
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenPair => {
                self.state.screen = Screen::Pair;
                self.state.pair_editing_url = false;
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopics => {
                self.state.screen = Screen::Topics;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopicDetail(tid) => {
                self.state.selected_topic_id = Some(tid);
                self.state.topic_detail_page = 0;
                self.state.screen = Screen::TopicDetail;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenSync => {
                self.state.screen = Screen::Sync;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenSettings => {
                self.state.revert_confirmation_armed = false;
                self.state.screen = Screen::Settings;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenBook(idx) => {
                self.state.open_book(idx);
                self.render(display, RefreshMode::Full);
            }
            Action::SetLibraryFilter(f) => {
                self.state.library_filter = f;
                self.state.library_page = 0;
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
            Action::NextPage => {
                if self.state.next_page() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::PrevPage => {
                if self.state.prev_page() {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::ToggleReaderOverlay => {
                self.state.reader_overlay_open = !self.state.reader_overlay_open;
                if !self.state.reader_overlay_open {
                    self.state.toc_open = false;
                    self.state.typography_sheet_open = false;
                    self.state.highlights_panel_open = false;
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleToc => {
                self.state.toc_open = !self.state.toc_open;
                self.state.typography_sheet_open = false;
                self.state.highlights_panel_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::JumpToChapter(ch) => {
                self.state.jump_to_chapter(ch);
                self.render(display, RefreshMode::Full);
            }
            Action::ToggleTypography => {
                self.state.typography_sheet_open = !self.state.typography_sheet_open;
                self.state.toc_open = false;
                self.state.highlights_panel_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::FontLarger => {
                self.state.adjust_typography(|t| t.increase_font());
                self.render(display, RefreshMode::Partial);
            }
            Action::FontSmaller => {
                self.state.adjust_typography(|t| t.decrease_font());
                self.render(display, RefreshMode::Partial);
            }
            Action::CycleMargin => {
                self.state.adjust_typography(|t| t.cycle_margin());
                self.render(display, RefreshMode::Partial);
            }
            Action::CycleLineHeight => {
                self.state.adjust_typography(|t| t.cycle_line_height());
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleTypeface => {
                self.state.adjust_typography(|t| {
                    t.typeface = match t.typeface {
                        Typeface::Serif => Typeface::Sans,
                        Typeface::Sans => Typeface::Serif,
                    };
                });
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleHighlightsPanel => {
                self.state.highlights_panel_open = !self.state.highlights_panel_open;
                self.state.toc_open = false;
                self.state.typography_sheet_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenHighlight(idx) => {
                if self.state.open_highlight(idx) {
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::HighlightParagraph(para_idx) => {
                let Some(book) = self.state.active_book().cloned() else {
                    return;
                };
                if let Some(existing_idx) = self
                    .state
                    .highlights
                    .iter()
                    .position(|h| h.book_id == book.id && h.paragraph_index == para_idx)
                {
                    self.state.active_highlight_index = Some(existing_idx);
                    self.state.annotation_sheet_open = true;
                } else {
                    let selected_text = book
                        .active_page()
                        .and_then(|p| {
                            p.paragraphs
                                .iter()
                                .find(|pp| pp.paragraph_index == para_idx)
                        })
                        .map(|pp| pp.text.clone())
                        .unwrap_or_default();
                    if !selected_text.is_empty() {
                        self.state.add_highlight(
                            book.id,
                            para_idx,
                            selected_text,
                            String::new(),
                            HighlightColour::Amber,
                            vec![],
                        );
                    }
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::CloseAnnotationSheet => {
                self.state.annotation_sheet_open = false;
                self.render(display, RefreshMode::Partial);
            }
            Action::SelectPen(pen) => {
                self.state.set_active_highlight_colour(pen);
                self.render(display, RefreshMode::Partial);
            }
            Action::DeleteActiveHighlight => {
                self.state.delete_active_highlight();
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopicPicker => {
                self.state.topic_search_query.clear();
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.state.screen = Screen::TopicPicker;
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleTopicOnActive(tid) => {
                self.state.toggle_topic_on_active_highlight(&tid);
                self.render(display, RefreshMode::Partial);
            }
            Action::CreateSearchedTopic(kind_id) => {
                let name = self.state.topic_search_query.trim().to_string();
                if !name.is_empty() {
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
                let existing = self
                    .state
                    .active_highlight_index
                    .and_then(|i| self.state.highlights.get(i))
                    .map(|h| h.note.clone())
                    .unwrap_or_default();
                self.state.note_draft = existing;
                self.state.kbd_shift = false;
                self.state.kbd_symbols = false;
                self.state.screen = Screen::NoteComposer;
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleShift => {
                self.state.kbd_shift = !self.state.kbd_shift;
                self.render(display, RefreshMode::FastMono);
            }
            Action::ToggleSymbols => {
                self.state.kbd_symbols = !self.state.kbd_symbols;
                self.state.kbd_shift = false;
                self.render(display, RefreshMode::FastMono);
            }
            Action::KeyChar(ch) => {
                let typed = if self.state.kbd_shift && ch.is_ascii_alphabetic() {
                    self.state.kbd_shift = false;
                    ch.to_ascii_uppercase()
                } else {
                    ch
                };
                match self.state.screen {
                    Screen::TopicPicker => {
                        self.state.topic_search_query.push(typed);
                        self.render(display, RefreshMode::FastMono);
                    }
                    Screen::NoteComposer => {
                        self.state.note_draft.push(typed);
                        self.render(display, RefreshMode::FastMono);
                    }
                    Screen::Pair if self.state.pair_editing_url => {
                        self.state.nostos_server_url.push(typed);
                        self.render(display, RefreshMode::FastMono);
                    }
                    _ => {}
                }
            }
            Action::KeyBackspace => match self.state.screen {
                Screen::TopicPicker => {
                    self.state.topic_search_query.pop();
                    self.render(display, RefreshMode::FastMono);
                }
                Screen::NoteComposer => {
                    self.state.note_draft.pop();
                    self.render(display, RefreshMode::FastMono);
                }
                Screen::Pair if self.state.pair_editing_url => {
                    self.state.nostos_server_url.pop();
                    self.render(display, RefreshMode::FastMono);
                }
                _ => {}
            },
            Action::KeyWikilinkPrefix => {
                if self.state.screen == Screen::NoteComposer {
                    self.state.note_draft.push_str("[[");
                    self.render(display, RefreshMode::FastMono);
                }
            }
            Action::InsertWikilink(name) => {
                self.state.insert_wikilink_completion(&name);
                self.render(display, RefreshMode::Partial);
            }
            Action::CommitNote => {
                self.state.commit_note_draft();
                self.render(display, RefreshMode::Partial);
            }
            Action::CancelNote => {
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
            Action::FrontlightDelta(delta) => {
                let next =
                    (self.state.frontlight_percent as i16 + delta as i16).clamp(0, 100) as u8;
                self.state.frontlight_percent = next;
                self.pending_signals.push(ShellSignal::FrontlightChanged {
                    brightness: self.state.frontlight_percent,
                    warmth: self.state.warmth_percent,
                });
                self.render(display, RefreshMode::FastMono);
            }
            Action::WarmthDelta(delta) => {
                let next = (self.state.warmth_percent as i16 + delta as i16).clamp(0, 100) as u8;
                self.state.warmth_percent = next;
                self.pending_signals.push(ShellSignal::FrontlightChanged {
                    brightness: self.state.frontlight_percent,
                    warmth: self.state.warmth_percent,
                });
                self.render(display, RefreshMode::FastMono);
            }
            Action::ExportMarkdown => {
                self.state.set_status("Exporting highlights to Markdown…");
                self.pending_signals
                    .push(ShellSignal::RequestExportMarkdown);
                self.render(display, RefreshMode::Partial);
            }
            Action::ConnectUsb => {
                self.state
                    .set_status("Handing storage over to USB — eject safely on your computer…");
                self.pending_signals.push(ShellSignal::RequestUsbConnect);
                self.render(display, RefreshMode::Partial);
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
            Action::RunSyncNow => {
                self.state.set_status("Syncing with Nostos…");
                self.pending_signals.push(ShellSignal::RequestSync);
                self.render(display, RefreshMode::Partial);
            }
        }
    }

    // =========================================================================
    // Screen 1: First Run
    // =========================================================================
    fn draw_first_run(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let pal = Palette::for_display(is_color);

        let mark_size = (w * 0.24).round();
        let mark_x = (w - mark_size) / 2.0;
        let mark_y = h * 0.16;
        draw_ruelle_mark(pixmap, mark_x, mark_y, mark_size, is_color);

        let title_y = mark_y + mark_size + m.px(96.0);
        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            "Ruelle",
            m.sp(88.0),
            w / 2.0,
            title_y,
            pal.ink,
        );
        let tagline = "Your Kobo, just for reading — built for Nostos.";
        let tag_lines = wrap_text(&self.fonts.sans, tagline, m.sp(35.0), w * 0.82);
        for (i, line) in tag_lines.iter().take(2).enumerate() {
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                line,
                m.sp(35.0),
                w / 2.0,
                title_y + m.px(64.0) + i as f32 * m.px(46.0),
                pal.muted,
            );
        }

        let btn_w = (w * 0.74).round();
        let btn_h = m.px(92.0);
        let btn_x = (w - btn_w) / 2.0;
        let primary_y = h * 0.61;
        let rad = m.px(14.0);

        fill_rounded_rect(pixmap, btn_x, primary_y, btn_w, btn_h, rad, pal.accent);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Connect to Nostos",
            m.sp(38.0),
            w / 2.0,
            m.baseline_in(primary_y, btn_h, m.sp(38.0)),
            Color::WHITE,
        );
        self.register_hit(btn_x, primary_y, btn_w, btn_h, Action::OpenPair);

        let secondary_y = primary_y + btn_h + m.px(26.0);
        let sec_h = m.px(88.0);
        stroke_rounded_rect(
            pixmap,
            btn_x,
            secondary_y,
            btn_w,
            sec_h,
            rad,
            pal.ink,
            m.px(2.5).max(2.0),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Use Offline over USB",
            m.sp(36.0),
            w / 2.0,
            m.baseline_in(secondary_y, sec_h, m.sp(36.0)),
            pal.ink,
        );
        self.register_hit(btn_x, secondary_y, btn_w, sec_h, Action::OpenLibrary);

        let foot = "Highlights, margin notes, progress & Topics sync directly to Nostos.";
        let foot_lines = wrap_text(&self.fonts.sans, foot, m.sp(29.0), w * 0.84);
        let base_foot_y = h - m.px(48.0) - (foot_lines.len().saturating_sub(1) as f32) * m.px(38.0);
        for (i, line) in foot_lines.iter().take(2).enumerate() {
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                line,
                m.sp(29.0),
                w / 2.0,
                base_foot_y + i as f32 * m.px(38.0),
                pal.muted,
            );
        }
    }

    // =========================================================================
    // Screen 1b: Connect / Pair with Nostos
    // =========================================================================
    fn draw_pair(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);
        let box_w = w - margin * 2.0;

        let back_y = m.px(30.0);
        let back_h = m.px(64.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "< Back",
            m.sp(32.0),
            margin,
            m.baseline_in(back_y, back_h, m.sp(32.0)),
            pal.accent,
        );
        self.register_hit(
            margin - m.px(8.0),
            back_y,
            m.px(164.0),
            back_h,
            Action::OpenLibrary,
        );

        let title_str = truncate_to_width(
            &self.fonts.serif,
            "Connect to Nostos",
            m.sp(48.0),
            w - margin * 2.0 - m.px(320.0),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            &title_str,
            m.sp(48.0),
            w / 2.0,
            m.baseline_in(back_y, back_h, m.sp(48.0)),
            pal.ink,
        );
        draw_hline(
            pixmap,
            margin,
            m.top_bar_h(),
            w - margin,
            pal.hairline,
            m.px(2.0).max(1.5),
        );

        let mut y = m.top_bar_h() + m.px(52.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Nostos server URL",
            m.sp(32.0),
            margin,
            y,
            pal.ink,
        );
        y += m.px(22.0);

        let url_h = m.px(82.0);
        let rad = m.px(12.0);
        fill_rounded_rect(pixmap, margin, y, box_w, url_h, rad, pal.surface);
        stroke_rounded_rect(
            pixmap,
            margin,
            y,
            box_w,
            url_h,
            rad,
            if self.state.pair_editing_url {
                pal.accent
            } else {
                pal.hairline
            },
            if self.state.pair_editing_url {
                m.px(3.0).max(2.0)
            } else {
                m.px(2.0).max(1.5)
            },
        );
        let edit_lbl = if self.state.pair_editing_url {
            "Done"
        } else {
            "Edit"
        };
        let ew = measure_text(&self.fonts.sans_bold, edit_lbl, m.sp(31.0)) + m.px(36.0);
        let url_display = if self.state.pair_editing_url {
            format!("{}|", self.state.nostos_server_url)
        } else {
            truncate_to_width(
                &self.fonts.sans,
                &self.state.nostos_server_url,
                m.sp(34.0),
                box_w - ew - m.px(44.0),
            )
        };
        draw_text(
            pixmap,
            &self.fonts.sans,
            &url_display,
            m.sp(34.0),
            margin + m.px(22.0),
            m.baseline_in(y, url_h, m.sp(34.0)),
            pal.ink,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            edit_lbl,
            m.sp(31.0),
            margin + box_w - ew / 2.0 - m.px(8.0),
            m.baseline_in(y, url_h, m.sp(31.0)),
            pal.accent,
        );
        self.register_hit(margin, y, box_w, url_h, Action::TogglePairUrlEdit);
        y += url_h + m.px(36.0);

        if self.state.pair_editing_url {
            let hint = "Tap 123 on the keyboard for : / . - characters, then tap Done.";
            for (i, line) in wrap_text(&self.fonts.sans, hint, m.sp(30.0), box_w)
                .iter()
                .take(2)
                .enumerate()
            {
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    m.sp(30.0),
                    margin,
                    y + m.px(12.0) + i as f32 * m.px(40.0),
                    pal.muted,
                );
            }
            let kbd_top = h - m.keyboard_h();
            self.draw_eink_keyboard(pixmap, kbd_top, m, is_color, false);
            return;
        }

        if let Some(code) = self.state.pair_code.clone() {
            let card_h = m.px(424.0);
            fill_rounded_rect(pixmap, margin, y, box_w, card_h, m.px(16.0), pal.surface);
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                card_h,
                m.px(16.0),
                pal.accent,
                m.px(2.5).max(2.0),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Pairing code",
                m.sp(31.0),
                w / 2.0,
                y + m.px(60.0),
                pal.muted,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                &code,
                m.sp(96.0),
                w / 2.0,
                y + m.px(184.0),
                pal.accent,
            );
            let instr = format!(
                "Open {}/pair in your browser and enter this code.",
                self.state.nostos_server_url.trim_end_matches('/')
            );
            for (i, line) in wrap_text(&self.fonts.sans, &instr, m.sp(32.0), box_w - m.px(64.0))
                .iter()
                .take(2)
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    m.sp(32.0),
                    w / 2.0,
                    y + m.px(266.0) + i as f32 * m.px(44.0),
                    pal.ink,
                );
            }
            if let Some(ref st) = self.state.pair_status {
                let trunc_st =
                    truncate_to_width(&self.fonts.sans_bold, st, m.sp(30.0), box_w - m.px(56.0));
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &trunc_st,
                    m.sp(30.0),
                    w / 2.0,
                    y + card_h - m.px(36.0),
                    pal.accent,
                );
            }
            y += card_h + m.px(34.0);

            let btn_h = m.px(86.0);
            let gap = m.px(20.0);
            let half_w = (box_w - gap) / 2.0;
            fill_rounded_rect(pixmap, margin, y, half_w, btn_h, m.px(14.0), pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Check Approval",
                m.sp(34.0),
                margin + half_w / 2.0,
                m.baseline_in(y, btn_h, m.sp(34.0)),
                Color::WHITE,
            );
            self.register_hit(margin, y, half_w, btn_h, Action::PollPair);

            let right_x = margin + half_w + gap;
            stroke_rounded_rect(
                pixmap,
                right_x,
                y,
                half_w,
                btn_h,
                m.px(14.0),
                pal.ink,
                m.px(2.5).max(2.0),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "New Code",
                m.sp(34.0),
                right_x + half_w / 2.0,
                m.baseline_in(y, btn_h, m.sp(34.0)),
                pal.ink,
            );
            self.register_hit(right_x, y, half_w, btn_h, Action::StartPair);
        } else {
            let intro = "Pair this Kobo once with your Nostos account to sync books, reading progress, highlights, margin notes, and Topics. Wi-Fi turns off automatically after every sync.";
            for line in wrap_text(&self.fonts.sans, intro, m.sp(33.0), box_w) {
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &line,
                    m.sp(33.0),
                    margin,
                    y,
                    pal.muted,
                );
                y += m.px(48.0);
            }
            y += m.px(34.0);

            let pri_h = m.px(90.0);
            fill_rounded_rect(pixmap, margin, y, box_w, pri_h, m.px(14.0), pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Generate Pairing Code",
                m.sp(36.0),
                w / 2.0,
                m.baseline_in(y, pri_h, m.sp(36.0)),
                Color::WHITE,
            );
            self.register_hit(margin, y, box_w, pri_h, Action::StartPair);
            y += pri_h + m.px(24.0);

            let sec_h = m.px(82.0);
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                sec_h,
                m.px(14.0),
                pal.hairline,
                m.px(2.0).max(1.5),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Continue Offline over USB",
                m.sp(33.0),
                w / 2.0,
                m.baseline_in(y, sec_h, m.sp(33.0)),
                pal.ink,
            );
            self.register_hit(margin, y, box_w, sec_h, Action::OpenLibrary);
        }

        let dev_lbl = truncate_to_width(
            &self.fonts.sans,
            &format!("Device name: {}", self.state.device_name),
            m.sp(29.0),
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &dev_lbl,
            m.sp(29.0),
            margin,
            h - m.px(36.0),
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 2: Library
    // =========================================================================
    fn draw_library(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);

        self.draw_top_bar(pixmap, "Library", Screen::Library, m, is_color);

        // Filter pills: All · Reading · Unread · Highlights
        let filters = [
            (LibraryFilter::All, "All"),
            (LibraryFilter::Reading, "Reading"),
            (LibraryFilter::Unread, "Unread"),
            (LibraryFilter::Highlights, "Highlights"),
        ];
        let mut px = margin;
        let pill_y = m.top_bar_h() + m.px(24.0);
        let pill_h = m.px(62.0);
        let pill_rad = pill_h / 2.0;
        let pill_font = m.sp(31.0);
        for (flt, label) in filters {
            let active = self.state.library_filter == flt;
            let pw = measure_text(&self.fonts.sans_bold, label, pill_font) + m.px(40.0);
            if active {
                fill_rounded_rect(pixmap, px, pill_y, pw, pill_h, pill_rad, pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    label,
                    pill_font,
                    px + pw / 2.0,
                    m.baseline_in(pill_y, pill_h, pill_font),
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(
                    pixmap,
                    px,
                    pill_y,
                    pw,
                    pill_h,
                    pill_rad,
                    pal.hairline,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    label,
                    pill_font,
                    px + pw / 2.0,
                    m.baseline_in(pill_y, pill_h, pill_font),
                    pal.ink,
                );
            }
            self.register_hit(px, pill_y, pw, pill_h, Action::SetLibraryFilter(flt));
            px += pw + m.px(14.0);
        }

        let content_w = w - margin * 2.0;
        let filtered: Vec<_> = self
            .state
            .filtered_books()
            .into_iter()
            .map(|(i, b)| {
                (
                    i,
                    b.title.clone(),
                    b.author.clone(),
                    b.percent,
                    self.state.highlights_for_book(&b.id),
                    b.remote_percent,
                )
            })
            .collect();

        if filtered.is_empty() {
            self.draw_library_empty_state(pixmap, m, is_color);
        } else {
            let start_y = pill_y + pill_h + m.px(26.0);
            let row_h = m.px(226.0);
            let reserved_bottom = if self.state.status_banner.is_some() {
                m.px(220.0)
            } else {
                m.px(152.0)
            };
            let per_page = (((h - start_y - reserved_bottom) / row_h).floor() as usize).max(1);
            let total_pages = filtered.len().div_ceil(per_page).max(1);
            if self.state.library_page >= total_pages {
                self.state.library_page = total_pages - 1;
            }
            let page_idx = self.state.library_page;
            let start = page_idx * per_page;
            let end = (start + per_page).min(filtered.len());

            let mut y = start_y;
            for (idx, title, author, percent, hl_count, remote_pct) in &filtered[start..end] {
                let idx = *idx;
                let percent = *percent;
                let hl_count = *hl_count;
                let remote_pct = *remote_pct;

                let cover_w = m.px(118.0);
                let cover_h = m.px(168.0);
                let cover_y = y + m.px(18.0);
                let cover_fill = if is_color {
                    match idx % 4 {
                        0 => Color::from_rgba8(36, 57, 78, 255),
                        1 => Color::from_rgba8(41, 62, 50, 255),
                        2 => Color::from_rgba8(125, 59, 37, 255),
                        _ => Color::from_rgba8(68, 68, 68, 255),
                    }
                } else {
                    pal.surface
                };
                fill_rounded_rect(
                    pixmap,
                    margin,
                    cover_y,
                    cover_w,
                    cover_h,
                    m.px(8.0),
                    cover_fill,
                );
                stroke_rounded_rect(
                    pixmap,
                    margin,
                    cover_y,
                    cover_w,
                    cover_h,
                    m.px(8.0),
                    pal.ink,
                    m.px(2.0).max(1.5),
                );

                let monogram: String = title.chars().take(1).collect();
                let mono_color = if is_color { Color::WHITE } else { pal.ink };
                let mono_sp = m.sp(56.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif,
                    &monogram,
                    mono_sp,
                    margin + cover_w / 2.0,
                    m.baseline_in(cover_y, cover_h, mono_sp),
                    mono_color,
                );

                let text_x = margin + cover_w + m.px(32.0);
                let text_max_w = content_w - cover_w - m.px(32.0);
                let trunc_title =
                    truncate_to_width(&self.fonts.serif, title, m.sp(44.0), text_max_w);
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &trunc_title,
                    m.sp(44.0),
                    text_x,
                    y + m.px(58.0),
                    pal.ink,
                );
                let trunc_author =
                    truncate_to_width(&self.fonts.sans, author, m.sp(32.0), text_max_w);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &trunc_author,
                    m.sp(32.0),
                    text_x,
                    y + m.px(106.0),
                    pal.muted,
                );

                let mut meta = if hl_count == 1 {
                    format!("{percent}% read  ·  1 highlight")
                } else {
                    format!("{percent}% read  ·  {hl_count} highlights")
                };
                if let Some(rp) = remote_pct {
                    if rp > percent {
                        meta.push_str(&format!("  ·  Nostos {rp}%"));
                    }
                }
                let trunc_meta = truncate_to_width(&self.fonts.sans, &meta, m.sp(29.0), text_max_w);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &trunc_meta,
                    m.sp(29.0),
                    text_x,
                    y + m.px(150.0),
                    pal.muted,
                );

                let bar_y = y + m.px(174.0);
                let bar_h = m.px(10.0).max(6.0);
                fill_rounded_rect(
                    pixmap,
                    text_x,
                    bar_y,
                    text_max_w,
                    bar_h,
                    bar_h / 2.0,
                    pal.hairline,
                );
                if percent > 0 {
                    let fill_w = (text_max_w * (percent as f32 / 100.0)).max(bar_h);
                    fill_rounded_rect(
                        pixmap,
                        text_x,
                        bar_y,
                        fill_w,
                        bar_h,
                        bar_h / 2.0,
                        pal.accent,
                    );
                }

                draw_hline(
                    pixmap,
                    margin,
                    y + row_h - m.px(8.0),
                    w - margin,
                    pal.hairline,
                    m.px(1.5).max(1.2),
                );
                self.register_hit(
                    margin,
                    y,
                    content_w,
                    row_h - m.px(8.0),
                    Action::OpenBook(idx),
                );
                y += row_h;
            }

            if total_pages > 1 {
                self.draw_pagination_bar(
                    pixmap,
                    h - m.px(136.0),
                    page_idx,
                    total_pages,
                    Action::LibraryPrevPage,
                    Action::LibraryNextPage,
                    m,
                    is_color,
                );
            }
        }

        let footer = format!(
            "Nostos: {}  ·  {} pending  ·  Auto-progress {}  ·  {}% battery",
            if self.state.nostos_connected {
                "Paired"
            } else {
                "Offline"
            },
            self.state.pending_sync_count(),
            if self.state.auto_sync_progress {
                "ON"
            } else {
                "OFF"
            },
            self.state.battery_percent
        );
        let trunc_footer = truncate_to_width(&self.fonts.sans, &footer, m.sp(29.0), content_w);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_footer,
            m.sp(29.0),
            margin,
            h - m.px(36.0),
            pal.muted,
        );
    }

    fn draw_library_empty_state(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let pal = Palette::for_display(is_color);

        if self.state.books.is_empty() {
            let cy = h * 0.35;
            let mark_sz = m.px(136.0);
            draw_ruelle_mark(
                pixmap,
                (w - mark_sz) / 2.0,
                cy - mark_sz - m.px(28.0),
                mark_sz,
                false,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "Your library is empty",
                m.sp(52.0),
                w / 2.0,
                cy + m.px(44.0),
                pal.ink,
            );
            let sub = "Sync your books from Nostos or connect USB to copy EPUB and PDF files into Books/.";
            let sub_lines = wrap_text(&self.fonts.sans, sub, m.sp(33.0), w * 0.78);
            for (i, line) in sub_lines.iter().enumerate() {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    m.sp(33.0),
                    w / 2.0,
                    cy + m.px(108.0) + i as f32 * m.px(46.0),
                    pal.muted,
                );
            }

            let btn_w = (w * 0.66).round();
            let btn_x = (w - btn_w) / 2.0;
            let primary_y = cy + m.px(140.0) + (sub_lines.len() as f32) * m.px(46.0);
            let pri_h = m.px(88.0);
            let (primary_lbl, primary_act) = if self.state.nostos_connected {
                ("Sync with Nostos", Action::OpenSync)
            } else {
                ("Connect to Nostos", Action::OpenPair)
            };
            fill_rounded_rect(
                pixmap,
                btn_x,
                primary_y,
                btn_w,
                pri_h,
                m.px(14.0),
                pal.accent,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                primary_lbl,
                m.sp(35.0),
                w / 2.0,
                m.baseline_in(primary_y, pri_h, m.sp(35.0)),
                Color::WHITE,
            );
            self.register_hit(btn_x, primary_y, btn_w, pri_h, primary_act);

            let sec_y = primary_y + pri_h + m.px(24.0);
            let sec_h = m.px(84.0);
            stroke_rounded_rect(
                pixmap,
                btn_x,
                sec_y,
                btn_w,
                sec_h,
                m.px(14.0),
                pal.ink,
                m.px(2.5).max(2.0),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Connect USB to Computer",
                m.sp(34.0),
                w / 2.0,
                m.baseline_in(sec_y, sec_h, m.sp(34.0)),
                pal.ink,
            );
            self.register_hit(btn_x, sec_y, btn_w, sec_h, Action::ConnectUsb);
        } else {
            let cy = h * 0.42;
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "No books match this filter",
                m.sp(48.0),
                w / 2.0,
                cy,
                pal.ink,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Try switching back to All to see your full shelf.",
                m.sp(32.0),
                w / 2.0,
                cy + m.px(60.0),
                pal.muted,
            );
            let btn_w = m.px(320.0);
            let btn_h = m.px(78.0);
            let btn_x = (w - btn_w) / 2.0;
            let btn_y = cy + m.px(110.0);
            stroke_rounded_rect(
                pixmap,
                btn_x,
                btn_y,
                btn_w,
                btn_h,
                m.px(14.0),
                pal.accent,
                m.px(2.5).max(2.0),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Show All Books",
                m.sp(33.0),
                w / 2.0,
                m.baseline_in(btn_y, btn_h, m.sp(33.0)),
                pal.accent,
            );
            self.register_hit(
                btn_x,
                btn_y,
                btn_w,
                btn_h,
                Action::SetLibraryFilter(LibraryFilter::All),
            );
        }
    }

    // =========================================================================
    // Screen 3: Topics Index
    // =========================================================================
    fn draw_topics(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);

        self.draw_top_bar(pixmap, "Topics", Screen::Topics, m, is_color);

        // Kind filter pills (Nostos topic_kinds: All · Concept · Idea · Person · Quote · Theme)
        let mut pill_x = margin;
        let pill_y = m.top_bar_h() + m.px(24.0);
        let pill_h = m.px(60.0);
        let pill_rad = pill_h / 2.0;
        let pill_font = m.sp(29.0);
        let all_active = self.state.active_kind_filter.is_none();
        let all_w = measure_text(&self.fonts.sans_bold, "All", pill_font) + m.px(32.0);
        if all_active {
            fill_rounded_rect(pixmap, pill_x, pill_y, all_w, pill_h, pill_rad, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "All",
                pill_font,
                pill_x + all_w / 2.0,
                m.baseline_in(pill_y, pill_h, pill_font),
                Color::WHITE,
            );
        } else {
            stroke_rounded_rect(
                pixmap,
                pill_x,
                pill_y,
                all_w,
                pill_h,
                pill_rad,
                pal.hairline,
                m.px(2.0).max(1.5),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "All",
                pill_font,
                pill_x + all_w / 2.0,
                m.baseline_in(pill_y, pill_h, pill_font),
                pal.ink,
            );
        }
        self.register_hit(pill_x, pill_y, all_w, pill_h, Action::FilterKind(None));
        pill_x += all_w + m.px(10.0);

        let kinds: Vec<(usize, String, String)> = self
            .state
            .topic_kinds
            .iter()
            .enumerate()
            .map(|(i, k)| (i, k.kind_id.clone(), k.name.clone()))
            .collect();
        for (idx, kind_id, name) in kinds {
            let active = self.state.active_kind_filter.as_deref() == Some(kind_id.as_str());
            let pw = measure_text(&self.fonts.sans_bold, &name, pill_font) + m.px(30.0);
            if pill_x + pw > w - margin {
                break;
            }
            if active {
                fill_rounded_rect(pixmap, pill_x, pill_y, pw, pill_h, pill_rad, pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &name,
                    pill_font,
                    pill_x + pw / 2.0,
                    m.baseline_in(pill_y, pill_h, pill_font),
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(
                    pixmap,
                    pill_x,
                    pill_y,
                    pw,
                    pill_h,
                    pill_rad,
                    pal.hairline,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    &name,
                    pill_font,
                    pill_x + pw / 2.0,
                    m.baseline_in(pill_y, pill_h, pill_font),
                    pal.ink,
                );
            }
            self.register_hit(pill_x, pill_y, pw, pill_h, Action::FilterKind(Some(idx)));
            pill_x += pw + m.px(10.0);
        }

        let topics: Vec<_> = self
            .state
            .filtered_topics("")
            .into_iter()
            .map(|t| {
                (
                    t.id.clone(),
                    t.name.clone(),
                    self.state
                        .kind_name(t.kind_id.as_deref())
                        .map(str::to_string),
                    t.description.clone(),
                    self.state.highlights_for_topic(&t.id),
                )
            })
            .collect();

        let card_w = w - margin * 2.0;
        if topics.is_empty() {
            let cy = h * 0.42;
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "No Topics yet",
                m.sp(48.0),
                w / 2.0,
                cy,
                pal.ink,
            );
            let sub = "Your Nostos Topics appear here after sync, or create one directly while highlighting a passage.";
            for (i, line) in wrap_text(&self.fonts.sans, sub, m.sp(32.0), w * 0.78)
                .iter()
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    m.sp(32.0),
                    w / 2.0,
                    cy + m.px(66.0) + i as f32 * m.px(44.0),
                    pal.muted,
                );
            }
        } else {
            let start_y = pill_y + pill_h + m.px(26.0);
            let row_h = m.px(158.0);
            let reserved_bottom = if self.state.status_banner.is_some() {
                m.px(220.0)
            } else {
                m.px(152.0)
            };
            let per_page = (((h - start_y - reserved_bottom) / row_h).floor() as usize).max(1);
            let total_pages = topics.len().div_ceil(per_page).max(1);
            if self.state.topics_page >= total_pages {
                self.state.topics_page = total_pages - 1;
            }
            let page_idx = self.state.topics_page;
            let start = page_idx * per_page;
            let end = (start + per_page).min(topics.len());

            let mut y = start_y;
            for (tid, name, kind_label, desc, note_count) in &topics[start..end] {
                let count_txt = if *note_count == 1 {
                    "1 note".to_string()
                } else {
                    format!("{note_count} notes")
                };
                let cw = measure_text(&self.fonts.sans, &count_txt, m.sp(30.0));
                let badge_font = m.sp(28.0);
                let badge_reserve = kind_label
                    .as_ref()
                    .map(|k| measure_text(&self.fonts.sans, k, badge_font) + m.px(52.0))
                    .unwrap_or(0.0);
                let name_budget = (card_w - cw - badge_reserve - m.px(24.0)).max(m.px(220.0));
                let name_font = m.sp(42.0);
                let trunc_name = truncate_to_width(&self.fonts.serif, name, name_font, name_budget);

                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &trunc_name,
                    name_font,
                    margin,
                    y + m.px(52.0),
                    pal.ink,
                );

                if let Some(ref klabel) = kind_label {
                    let badge_x = margin
                        + measure_text(&self.fonts.serif, &trunc_name, name_font)
                        + m.px(18.0);
                    let badge_w = measure_text(&self.fonts.sans, klabel, badge_font) + m.px(28.0);
                    let badge_h = m.px(44.0);
                    let badge_y = y + m.px(18.0);
                    fill_rounded_rect(
                        pixmap,
                        badge_x,
                        badge_y,
                        badge_w,
                        badge_h,
                        m.px(10.0),
                        pal.surface_tint,
                    );
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans,
                        klabel,
                        badge_font,
                        badge_x + badge_w / 2.0,
                        m.baseline_in(badge_y, badge_h, badge_font),
                        pal.accent,
                    );
                }

                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &count_txt,
                    m.sp(30.0),
                    w - margin - cw,
                    y + m.px(50.0),
                    pal.muted,
                );

                if let Some(ref d) = desc {
                    let line = truncate_to_width(&self.fonts.sans, d, m.sp(30.0), card_w);
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        m.sp(30.0),
                        margin,
                        y + m.px(108.0),
                        pal.muted,
                    );
                }

                draw_hline(
                    pixmap,
                    margin,
                    y + row_h - m.px(10.0),
                    w - margin,
                    pal.hairline,
                    m.px(1.5).max(1.2),
                );
                self.register_hit(
                    margin,
                    y,
                    card_w,
                    row_h - m.px(10.0),
                    Action::OpenTopicDetail(tid.clone()),
                );
                y += row_h;
            }

            if total_pages > 1 {
                self.draw_pagination_bar(
                    pixmap,
                    h - m.px(136.0),
                    page_idx,
                    total_pages,
                    Action::TopicsPrevPage,
                    Action::TopicsNextPage,
                    m,
                    is_color,
                );
            }
        }

        let foot = truncate_to_width(
            &self.fonts.sans,
            "Synced with Nostos Topics  ·  Tap any topic to view highlights & notes",
            m.sp(29.0),
            card_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &foot,
            m.sp(29.0),
            margin,
            h - m.px(36.0),
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 4: Topic Detail (all highlights & margin notes across books)
    // =========================================================================
    fn draw_topic_detail(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);

        let topic_id = self
            .state
            .selected_topic_id
            .clone()
            .unwrap_or_else(|| "t-solitude".into());
        let topic_opt = self.state.topics.iter().find(|t| t.id == topic_id).cloned();
        let title = topic_opt
            .as_ref()
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Topic".into());

        // Top bar with Back -> Topics
        let back_y = m.px(30.0);
        let back_h = m.px(64.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "< Topics",
            m.sp(32.0),
            margin,
            m.baseline_in(back_y, back_h, m.sp(32.0)),
            pal.accent,
        );
        self.register_hit(
            margin - m.px(8.0),
            back_y,
            m.px(196.0),
            back_h,
            Action::OpenTopics,
        );
        let trunc_title = truncate_to_width(
            &self.fonts.serif,
            &title,
            m.sp(48.0),
            w - margin * 2.0 - m.px(360.0),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            &trunc_title,
            m.sp(48.0),
            w / 2.0,
            m.baseline_in(back_y, back_h, m.sp(48.0)),
            pal.ink,
        );
        draw_hline(
            pixmap,
            margin,
            m.top_bar_h(),
            w - margin,
            pal.hairline,
            m.px(2.0).max(1.5),
        );

        let mut y = m.top_bar_h() + m.px(34.0);
        let card_w = w - margin * 2.0;
        if let Some(ref topic) = topic_opt {
            if let Some(kname) = self.state.kind_name(topic.kind_id.as_deref()) {
                let bf = m.sp(29.0);
                let bw = measure_text(&self.fonts.sans_bold, kname, bf) + m.px(34.0);
                let bh = m.px(46.0);
                fill_rounded_rect(pixmap, margin, y, bw, bh, m.px(10.0), pal.surface_tint);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    kname,
                    bf,
                    margin + bw / 2.0,
                    m.baseline_in(y, bh, bf),
                    pal.accent,
                );
                y += bh + m.px(22.0);
            }
            if let Some(ref desc) = topic.description {
                for line in wrap_text(&self.fonts.sans, desc, m.sp(32.0), card_w) {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        m.sp(32.0),
                        margin,
                        y + m.px(26.0),
                        pal.muted,
                    );
                    y += m.px(44.0);
                }
                y += m.px(18.0);
            }
        }

        let matching: Vec<(usize, String, String, String, HighlightColour)> = self
            .state
            .highlights
            .iter()
            .enumerate()
            .filter(|(_, hl)| hl.topic_ids.iter().any(|id| id == &topic_id))
            .map(|(i, hl)| {
                (
                    i,
                    self.state.book_title(&hl.book_id).to_string(),
                    hl.selected_text.clone(),
                    hl.note.clone(),
                    hl.colour,
                )
            })
            .collect();

        if matching.is_empty() {
            let cy = (y + h) / 2.0 - m.px(40.0);
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "No highlights linked yet",
                m.sp(46.0),
                w / 2.0,
                cy,
                pal.ink,
            );
            let hint = format!(
                "Attach \"{title}\" to any highlight or write [[{title}]] in a margin note."
            );
            for (i, line) in wrap_text(&self.fonts.sans, &hint, m.sp(32.0), w * 0.78)
                .iter()
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    m.sp(32.0),
                    w / 2.0,
                    cy + m.px(62.0) + i as f32 * m.px(44.0),
                    pal.muted,
                );
            }
            return;
        }

        let per_page = if h < m.px(1560.0) { 2usize } else { 3usize };
        let total_pages = matching.len().div_ceil(per_page).max(1);
        if self.state.topic_detail_page >= total_pages {
            self.state.topic_detail_page = total_pages - 1;
        }
        let page_idx = self.state.topic_detail_page;
        let start = page_idx * per_page;
        let end = (start + per_page).min(matching.len());

        let bottom_guard = h - m.px(156.0);
        for (hl_idx, book_title, quote, note, pen) in &matching[start..end] {
            let quote_lines = wrap_text(
                &self.fonts.serif,
                &format!("\"{quote}\""),
                m.sp(36.0),
                card_w - m.px(56.0),
            );
            let note_lines = if note.is_empty() {
                vec![]
            } else {
                wrap_text(&self.fonts.sans, note, m.sp(31.0), card_w - m.px(56.0))
            };
            let q_count = quote_lines.len().min(4) as f32;
            let n_count = note_lines.len().min(3) as f32;
            let card_h = m.px(82.0)
                + q_count * m.px(48.0)
                + if n_count > 0.0 {
                    m.px(10.0) + n_count * m.px(42.0)
                } else {
                    0.0
                }
                + m.px(26.0);

            if y + card_h > bottom_guard && y > m.top_bar_h() + m.px(200.0) {
                break;
            }

            fill_rounded_rect(pixmap, margin, y, card_w, card_h, m.px(14.0), pal.surface);
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                card_w,
                card_h,
                m.px(14.0),
                pal.hairline,
                m.px(1.5).max(1.2),
            );

            // Clean pen dot + book title + "Open in book ->" cue
            fill_circle(
                pixmap,
                margin + m.px(32.0),
                y + m.px(40.0),
                m.px(9.0),
                pen_dot_color(*pen, is_color),
            );
            let open_cue = "Open in book →";
            let cue_w = measure_text(&self.fonts.sans_bold, open_cue, m.sp(29.0));
            let title_budget = (card_w - cue_w - m.px(96.0)).max(m.px(160.0));
            let btitle =
                truncate_to_width(&self.fonts.sans_bold, book_title, m.sp(31.0), title_budget);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &btitle,
                m.sp(31.0),
                margin + m.px(56.0),
                y + m.px(50.0),
                pal.ink,
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                open_cue,
                m.sp(29.0),
                margin + card_w - cue_w - m.px(26.0),
                y + m.px(49.0),
                pal.accent,
            );

            let mut cy = y + m.px(100.0);
            for line in quote_lines.iter().take(4) {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    m.sp(36.0),
                    margin + m.px(28.0),
                    cy,
                    pal.ink,
                );
                cy += m.px(48.0);
            }
            if !note_lines.is_empty() {
                cy += m.px(8.0);
                for line in note_lines.iter().take(3) {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        m.sp(31.0),
                        margin + m.px(28.0),
                        cy,
                        pal.muted,
                    );
                    cy += m.px(42.0);
                }
            }

            self.register_hit(margin, y, card_w, card_h, Action::OpenHighlight(*hl_idx));
            y += card_h + m.px(22.0);
        }

        if total_pages > 1 {
            self.draw_pagination_bar(
                pixmap,
                h - m.px(136.0),
                page_idx,
                total_pages,
                Action::TopicDetailPrevPage,
                Action::TopicDetailNextPage,
                m,
                is_color,
            );
        }

        let foot = truncate_to_width(
            &self.fonts.sans,
            "Tap any passage to jump straight to that page in the reader",
            m.sp(29.0),
            card_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &foot,
            m.sp(29.0),
            margin,
            h - m.px(36.0),
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 5: Reader + Annotation Sheet + Overlays
    // =========================================================================
    fn draw_reader(&mut self, pixmap: &mut Pixmap, m: Metrics, dpi: u16, is_color: bool) {
        let Some(book) = self.state.active_book().cloned() else {
            self.draw_library(pixmap, m, is_color);
            return;
        };
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let scaled_typo = self.state.typography.scaled_for_dpi(dpi);
        let margin = scaled_typo.margin_px as f32;
        let pal = Palette::for_display(is_color);

        let active_hl = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .cloned();

        // Top quiet running header (truncated cleanly so title & chapter never collide)
        let header_font = m.sp(29.0);
        let header_budget = (w - margin * 2.0 - m.px(28.0)) * 0.48;
        let trunc_title =
            truncate_to_width(&self.fonts.sans, &book.title, header_font, header_budget);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_title,
            header_font,
            margin,
            m.px(54.0),
            pal.muted,
        );
        let trunc_chap = truncate_to_width(
            &self.fonts.sans,
            &book.chapter_title,
            header_font,
            header_budget,
        );
        let ch_w = measure_text(&self.fonts.sans, &trunc_chap, header_font);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_chap,
            header_font,
            w - margin - ch_w,
            m.px(54.0),
            pal.muted,
        );
        draw_hline(
            pixmap,
            margin,
            m.px(76.0),
            w - margin,
            pal.hairline,
            m.px(1.5).max(1.0),
        );

        let sheet_h = m.px(538.0);

        // Register base reader tap zones (top 10% overlay, left 22% prev, right 78% next)
        self.register_hit(0.0, 0.0, w, h * 0.10, Action::ToggleReaderOverlay);
        if self.state.annotation_sheet_open {
            self.register_hit(
                0.0,
                h * 0.10,
                w,
                (h - sheet_h - h * 0.10).max(m.px(80.0)),
                Action::CloseAnnotationSheet,
            );
        } else {
            self.register_hit(0.0, h * 0.10, w * 0.22, h * 0.72, Action::PrevPage);
            self.register_hit(w * 0.22, h * 0.10, w * 0.78, h * 0.72, Action::NextPage);
        }

        // Body typography using true PageParagraph indices scaled to panel DPI
        let body_font = match scaled_typo.typeface {
            Typeface::Serif => self.fonts.serif.clone(),
            Typeface::Sans => self.fonts.sans.clone(),
        };
        let font_size = scaled_typo.font_size_px;
        let line_h = font_size * scaled_typo.line_height;
        let max_w = w - margin * 2.0;
        let remote_banner_pct = if !self.state.annotation_sheet_open {
            self.state.should_show_remote_progress_banner()
        } else {
            None
        };
        let bottom_limit = if self.state.annotation_sheet_open {
            h - sheet_h - m.px(32.0)
        } else if remote_banner_pct.is_some() {
            h - m.px(196.0)
        } else {
            h - m.px(112.0)
        };

        let mut y = m.px(140.0);
        let page_paragraphs = book
            .active_page()
            .map(|p| p.paragraphs.clone())
            .unwrap_or_default();

        for pp in &page_paragraphs {
            if y > bottom_limit {
                break;
            }
            let para_start_y = y - font_size * 0.85;
            let lines = wrap_text(&body_font, &pp.text, font_size, max_w);
            let hl_match = self
                .state
                .highlights
                .iter()
                .enumerate()
                .find(|(_, hl)| hl.book_id == book.id && hl.paragraph_index == pp.paragraph_index)
                .map(|(i, hl)| (i, hl.colour));

            for line in &lines {
                if y > bottom_limit {
                    break;
                }
                if let Some((_, pen)) = hl_match {
                    let lw = measure_text(&body_font, line, font_size);
                    draw_highlight_line(
                        pixmap,
                        margin,
                        y - font_size * 0.82,
                        lw,
                        font_size * 1.08,
                        pen,
                        is_color,
                    );
                }
                draw_text(pixmap, &body_font, line, font_size, margin, y, pal.ink);
                y += line_h;
            }

            let para_h = (y - para_start_y).max(line_h);
            self.paragraph_zones.push((
                Rect {
                    x: margin.max(0.0) as u32,
                    y: para_start_y.max(0.0) as u32,
                    width: max_w.max(1.0) as u32,
                    height: para_h as u32,
                },
                pp.paragraph_index,
            ));

            // Tapping an existing highlight opens its Annotation Sheet
            if let Some((hl_idx, _)) = hl_match {
                if !self.reader_has_modal() {
                    self.register_hit(
                        margin,
                        para_start_y,
                        max_w,
                        para_h,
                        Action::OpenHighlight(hl_idx),
                    );
                }
            }
            y += font_size * 0.52;
        }

        // Non-blocking remote Nostos progress sync banner (above footer when no sheet open)
        if let Some(remote_pct) = remote_banner_pct {
            let banner_h = m.px(74.0);
            let banner_y = h - m.px(158.0);
            let banner_w = w - margin * 2.0;
            let dismiss_w = m.px(156.0);
            fill_rounded_rect(
                pixmap,
                margin,
                banner_y,
                banner_w,
                banner_h,
                m.px(12.0),
                pal.surface_tint,
            );
            stroke_rounded_rect(
                pixmap,
                margin,
                banner_y,
                banner_w,
                banner_h,
                m.px(12.0),
                pal.accent,
                m.px(2.0).max(1.5),
            );
            let msg = format!("Synced at {remote_pct}% on Nostos  —  Tap to jump");
            let trunc_msg = truncate_to_width(
                &self.fonts.sans_bold,
                &msg,
                m.sp(30.0),
                banner_w - dismiss_w - m.px(40.0),
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &trunc_msg,
                m.sp(30.0),
                margin + m.px(22.0),
                m.baseline_in(banner_y, banner_h, m.sp(30.0)),
                pal.accent,
            );
            self.register_hit(
                margin,
                banner_y,
                banner_w - dismiss_w,
                banner_h,
                Action::JumpToRemoteProgress,
            );

            let dx = margin + banner_w - dismiss_w;
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Dismiss",
                m.sp(29.0),
                dx + dismiss_w / 2.0,
                m.baseline_in(banner_y, banner_h, m.sp(29.0)),
                pal.muted,
            );
            self.register_hit(
                dx,
                banner_y,
                dismiss_w,
                banner_h,
                Action::DismissRemoteProgress,
            );
        }

        // Quiet bottom footer
        let foot_font = m.sp(29.0);
        let page_info = format!(
            "Page {} of {}  ·  {}%",
            book.current_page + 1,
            book.total_pages,
            book.percent
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &page_info,
            foot_font,
            margin,
            h - m.px(36.0),
            pal.muted,
        );
        let hint = "Hold a paragraph to highlight";
        let page_w = measure_text(&self.fonts.sans, &page_info, foot_font);
        let hint_budget = (max_w - page_w - m.px(24.0)).max(m.px(160.0));
        let trunc_hint = truncate_to_width(&self.fonts.sans, hint, foot_font, hint_budget);
        let hint_w = measure_text(&self.fonts.sans, &trunc_hint, foot_font);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_hint,
            foot_font,
            w - margin - hint_w,
            h - m.px(36.0),
            pal.muted,
        );

        // Optional Reader Top Overlay
        if self.state.reader_overlay_open {
            let bar_h = m.px(124.0);
            fill_rect(pixmap, 0.0, 0.0, w, bar_h, Color::WHITE);
            draw_hline(pixmap, 0.0, bar_h, w, pal.ink, m.px(2.5).max(2.0));
            let items = [
                ("< Library", Action::OpenLibrary, false),
                ("TOC", Action::ToggleToc, self.state.toc_open),
                (
                    "Highlights",
                    Action::ToggleHighlightsPanel,
                    self.state.highlights_panel_open,
                ),
                (
                    "Aa / Light",
                    Action::ToggleTypography,
                    self.state.typography_sheet_open,
                ),
            ];
            let mut bx = margin;
            let by = m.px(30.0);
            let bh = m.px(64.0);
            let bf = m.sp(31.0);
            for (label, act, active) in items {
                let bw = measure_text(&self.fonts.sans_bold, label, bf) + m.px(34.0);
                if active {
                    fill_rounded_rect(pixmap, bx, by, bw, bh, m.px(12.0), pal.accent);
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans_bold,
                        label,
                        bf,
                        bx + bw / 2.0,
                        m.baseline_in(by, bh, bf),
                        Color::WHITE,
                    );
                } else {
                    stroke_rounded_rect(
                        pixmap,
                        bx,
                        by,
                        bw,
                        bh,
                        m.px(12.0),
                        pal.accent,
                        m.px(2.0).max(1.5),
                    );
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans_bold,
                        label,
                        bf,
                        bx + bw / 2.0,
                        m.baseline_in(by, bh, bf),
                        pal.accent,
                    );
                }
                self.register_hit(bx, by, bw, bh, act);
                bx += bw + m.px(14.0);
            }
        }

        // Optional In-Book Highlights Drawer
        if self.state.highlights_panel_open {
            let py = m.px(136.0);
            let ph = (h * 0.64).round();
            let pw = w - margin * 2.0;
            fill_rounded_rect(pixmap, margin, py, pw, ph, m.px(14.0), Color::WHITE);
            stroke_rounded_rect(
                pixmap,
                margin,
                py,
                pw,
                ph,
                m.px(14.0),
                pal.ink,
                m.px(2.5).max(2.0),
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Book Highlights & Notes",
                m.sp(36.0),
                margin + m.px(28.0),
                py + m.px(56.0),
                pal.ink,
            );
            draw_hline(
                pixmap,
                margin + m.px(24.0),
                py + m.px(80.0),
                margin + pw - m.px(24.0),
                pal.hairline,
                m.px(1.5).max(1.2),
            );

            let book_hls: Vec<(usize, HighlightColour, String, String, usize)> = self
                .state
                .highlights
                .iter()
                .enumerate()
                .filter(|(_, hl)| hl.book_id == book.id)
                .map(|(i, hl)| {
                    (
                        i,
                        hl.colour,
                        hl.selected_text.clone(),
                        hl.note.clone(),
                        hl.topic_ids.len(),
                    )
                })
                .collect();

            if book_hls.is_empty() {
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif,
                    "No highlights in this book yet",
                    m.sp(42.0),
                    w / 2.0,
                    py + ph * 0.44,
                    pal.ink,
                );
                let hint = "Press and hold any paragraph while reading to highlight it.";
                for (i, line) in wrap_text(&self.fonts.sans, hint, m.sp(31.0), pw - m.px(72.0))
                    .iter()
                    .enumerate()
                {
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        m.sp(31.0),
                        w / 2.0,
                        py + ph * 0.44 + m.px(56.0) + i as f32 * m.px(42.0),
                        pal.muted,
                    );
                }
            } else {
                let mut cy = py + m.px(100.0);
                let card_h = m.px(142.0);
                for (hl_idx, pen, quote, note, topic_count) in book_hls {
                    if cy + card_h > py + ph - m.px(20.0) {
                        break;
                    }
                    fill_rounded_rect(
                        pixmap,
                        margin + m.px(24.0),
                        cy,
                        pw - m.px(48.0),
                        card_h,
                        m.px(12.0),
                        pal.surface,
                    );
                    stroke_rounded_rect(
                        pixmap,
                        margin + m.px(24.0),
                        cy,
                        pw - m.px(48.0),
                        card_h,
                        m.px(12.0),
                        pal.hairline,
                        m.px(1.5).max(1.2),
                    );
                    fill_circle(
                        pixmap,
                        margin + m.px(50.0),
                        cy + m.px(42.0),
                        m.px(8.5),
                        pen_dot_color(pen, is_color),
                    );
                    let q_trunc = truncate_to_width(
                        &self.fonts.serif,
                        &format!("\"{quote}\""),
                        m.sp(34.0),
                        pw - m.px(120.0),
                    );
                    draw_text(
                        pixmap,
                        &self.fonts.serif,
                        &q_trunc,
                        m.sp(34.0),
                        margin + m.px(72.0),
                        cy + m.px(52.0),
                        pal.ink,
                    );
                    let meta = if !note.is_empty() {
                        truncate_to_width(&self.fonts.sans, &note, m.sp(29.0), pw - m.px(120.0))
                    } else if topic_count > 0 {
                        format!("{topic_count} topic(s) attached")
                    } else {
                        "Tap to add a margin note or topic".into()
                    };
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &meta,
                        m.sp(29.0),
                        margin + m.px(72.0),
                        cy + m.px(102.0),
                        pal.muted,
                    );
                    self.register_hit(
                        margin + m.px(24.0),
                        cy,
                        pw - m.px(48.0),
                        card_h,
                        Action::OpenHighlight(hl_idx),
                    );
                    cy += card_h + m.px(16.0);
                }
            }
        }

        // Optional Typography & Frontlight Sheet
        if self.state.typography_sheet_open {
            let sh = m.px(424.0);
            let sy = h - sh;
            fill_rect(pixmap, 0.0, sy, w, sh, Color::WHITE);
            draw_hline(pixmap, 0.0, sy, w, pal.ink, m.px(3.0).max(2.0));
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Typography & Frontlight",
                m.sp(36.0),
                margin,
                sy + m.px(56.0),
                pal.ink,
            );
            let controls = [
                ("A-", Action::FontSmaller),
                ("A+", Action::FontLarger),
                ("Margins", Action::CycleMargin),
                ("Spacing", Action::CycleLineHeight),
                ("Font", Action::ToggleTypeface),
            ];
            let mut cx = margin;
            let ctrl_y = sy + m.px(88.0);
            let ctrl_h = m.px(74.0);
            let ctrl_f = m.sp(32.0);
            for (lbl, act) in controls {
                let cw = measure_text(&self.fonts.sans_bold, lbl, ctrl_f) + m.px(40.0);
                stroke_rounded_rect(
                    pixmap,
                    cx,
                    ctrl_y,
                    cw,
                    ctrl_h,
                    m.px(12.0),
                    pal.ink,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    lbl,
                    ctrl_f,
                    cx + cw / 2.0,
                    m.baseline_in(ctrl_y, ctrl_h, ctrl_f),
                    pal.ink,
                );
                self.register_hit(cx, ctrl_y, cw, ctrl_h, act);
                cx += cw + m.px(14.0);
            }
            let fl = format!(
                "Frontlight: {}%   ·   Warmth: {}%",
                self.state.frontlight_percent, self.state.warmth_percent
            );
            draw_text(
                pixmap,
                &self.fonts.sans,
                &fl,
                m.sp(31.0),
                margin,
                sy + m.px(230.0),
                pal.muted,
            );
            let light_btns = [
                ("Light -", Action::FrontlightDelta(-10)),
                ("Light +", Action::FrontlightDelta(10)),
                ("Warm -", Action::WarmthDelta(-10)),
                ("Warm +", Action::WarmthDelta(10)),
            ];
            let btn_gap = m.px(16.0);
            let light_w = (max_w - btn_gap * 3.0) / 4.0;
            let light_y = sy + m.px(266.0);
            let light_h = m.px(74.0);
            let mut lx = margin;
            for (lbl, act) in light_btns {
                stroke_rounded_rect(
                    pixmap,
                    lx,
                    light_y,
                    light_w,
                    light_h,
                    m.px(12.0),
                    pal.hairline,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    lbl,
                    m.sp(31.0),
                    lx + light_w / 2.0,
                    m.baseline_in(light_y, light_h, m.sp(31.0)),
                    pal.ink,
                );
                self.register_hit(lx, light_y, light_w, light_h, act);
                lx += light_w + btn_gap;
            }
        }

        // Optional Table of Contents Drawer
        if self.state.toc_open {
            let ty = m.px(136.0);
            let th = (h * 0.58).round();
            let tw = w - margin * 2.0;
            fill_rounded_rect(pixmap, margin, ty, tw, th, m.px(14.0), Color::WHITE);
            stroke_rounded_rect(
                pixmap,
                margin,
                ty,
                tw,
                th,
                m.px(14.0),
                pal.ink,
                m.px(2.5).max(2.0),
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Table of Contents",
                m.sp(36.0),
                margin + m.px(28.0),
                ty + m.px(56.0),
                pal.ink,
            );
            let mut cy = ty + m.px(116.0);
            let row_step = m.px(74.0);
            for entry in &book.document.toc {
                if cy > ty + th - m.px(40.0) {
                    break;
                }
                let et =
                    truncate_to_width(&self.fonts.serif, &entry.title, m.sp(38.0), tw - m.px(56.0));
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &et,
                    m.sp(38.0),
                    margin + m.px(28.0),
                    cy,
                    pal.ink,
                );
                self.register_hit(
                    margin + m.px(16.0),
                    cy - m.px(42.0),
                    tw - m.px(32.0),
                    m.px(64.0),
                    Action::JumpToChapter(entry.chapter_index),
                );
                cy += row_step;
            }
        }

        // Bottom Annotation Sheet (Header + 6 Nostos Pens + Topics + Margin Note)
        if self.state.annotation_sheet_open {
            if let Some(hl) = active_hl {
                let sheet_y = h - sheet_h;
                let sheet_w = w - margin * 2.0;
                fill_rect(pixmap, 0.0, sheet_y, w, sheet_h, Color::WHITE);
                draw_hline(pixmap, 0.0, sheet_y, w, pal.ink, m.px(3.0).max(2.0));

                // Header Row: Title + Delete + Done (dedicated row prevents pen collisions on 6" screens)
                let hdr_y = sheet_y + m.px(24.0);
                let hdr_h = m.px(64.0);
                let done_w = m.px(136.0);
                let del_w = m.px(142.0);
                let done_x = w - margin - done_w;
                let del_x = done_x - del_w - m.px(14.0);

                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Highlight",
                    m.sp(36.0),
                    margin,
                    m.baseline_in(hdr_y, hdr_h, m.sp(36.0)),
                    pal.ink,
                );
                let sync_short = if hl.synced { "· Synced" } else { "· Offline" };
                let title_w = measure_text(&self.fonts.sans_bold, "Highlight", m.sp(36.0));
                if margin + title_w + m.px(140.0) < del_x {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        sync_short,
                        m.sp(29.0),
                        margin + title_w + m.px(16.0),
                        m.baseline_in(hdr_y, hdr_h, m.sp(29.0)),
                        pal.muted,
                    );
                }

                stroke_rounded_rect(
                    pixmap,
                    del_x,
                    hdr_y,
                    del_w,
                    hdr_h,
                    hdr_h / 2.0,
                    pal.hairline,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    "Delete",
                    m.sp(30.0),
                    del_x + del_w / 2.0,
                    m.baseline_in(hdr_y, hdr_h, m.sp(30.0)),
                    pal.muted,
                );
                self.register_hit(del_x, hdr_y, del_w, hdr_h, Action::DeleteActiveHighlight);

                fill_rounded_rect(
                    pixmap,
                    done_x,
                    hdr_y,
                    done_w,
                    hdr_h,
                    hdr_h / 2.0,
                    pal.accent,
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Done",
                    m.sp(30.0),
                    done_x + done_w / 2.0,
                    m.baseline_in(hdr_y, hdr_h, m.sp(30.0)),
                    Color::WHITE,
                );
                self.register_hit(done_x, hdr_y, done_w, hdr_h, Action::CloseAnnotationSheet);

                // Row 1: 6 Nostos Pen swatches equally distributed across sheet_w
                let pen_y = hdr_y + hdr_h + m.px(20.0);
                let pen_h = m.px(66.0);
                let pen_gap = m.px(10.0);
                let pen_count = HighlightColour::ALL.len() as f32;
                let pen_w = (sheet_w - pen_gap * (pen_count - 1.0)) / pen_count;
                let pen_font = m.sp(30.0);
                let mut pen_x = margin;
                for pen in HighlightColour::ALL {
                    let label = pen.label();
                    let selected = hl.colour == pen;
                    let bg = pen_swatch_color(pen, is_color);
                    fill_rounded_rect(pixmap, pen_x, pen_y, pen_w, pen_h, pen_h / 2.0, bg);
                    stroke_rounded_rect(
                        pixmap,
                        pen_x,
                        pen_y,
                        pen_w,
                        pen_h,
                        pen_h / 2.0,
                        if selected { pal.ink } else { pal.hairline },
                        if selected {
                            m.px(3.5).max(2.5)
                        } else {
                            m.px(1.5).max(1.2)
                        },
                    );
                    draw_text_centered(
                        pixmap,
                        if selected {
                            &self.fonts.sans_bold
                        } else {
                            &self.fonts.sans
                        },
                        label,
                        pen_font,
                        pen_x + pen_w / 2.0,
                        m.baseline_in(pen_y, pen_h, pen_font),
                        pal.ink,
                    );
                    self.register_hit(pen_x, pen_y, pen_w, pen_h, Action::SelectPen(pen));
                    pen_x += pen_w + pen_gap;
                }

                // Row 2: Topics attached + "+ Topic" button
                let chip_y = pen_y + pen_h + m.px(22.0);
                let chip_h = m.px(60.0);
                let chip_font = m.sp(30.0);
                let add_w = m.px(164.0);
                let mut chip_x = margin;
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Topics:",
                    m.sp(31.0),
                    chip_x,
                    m.baseline_in(chip_y, chip_h, m.sp(31.0)),
                    pal.muted,
                );
                chip_x += measure_text(&self.fonts.sans_bold, "Topics:", m.sp(31.0)) + m.px(18.0);

                for tid in &hl.topic_ids {
                    if let Some(tname) = self.state.topic_name(tid) {
                        let cw = measure_text(&self.fonts.sans, tname, chip_font) + m.px(34.0);
                        if chip_x + cw + m.px(12.0) + add_w > w - margin {
                            break;
                        }
                        fill_rounded_rect(
                            pixmap,
                            chip_x,
                            chip_y,
                            cw,
                            chip_h,
                            m.px(12.0),
                            pal.surface_tint,
                        );
                        stroke_rounded_rect(
                            pixmap,
                            chip_x,
                            chip_y,
                            cw,
                            chip_h,
                            m.px(12.0),
                            pal.accent,
                            m.px(1.5).max(1.2),
                        );
                        draw_text_centered(
                            pixmap,
                            &self.fonts.sans,
                            tname,
                            chip_font,
                            chip_x + cw / 2.0,
                            m.baseline_in(chip_y, chip_h, chip_font),
                            pal.accent,
                        );
                        self.register_hit(
                            chip_x,
                            chip_y,
                            cw,
                            chip_h,
                            Action::ToggleTopicOnActive(tid.clone()),
                        );
                        chip_x += cw + m.px(12.0);
                    }
                }

                stroke_rounded_rect(
                    pixmap,
                    chip_x,
                    chip_y,
                    add_w,
                    chip_h,
                    m.px(12.0),
                    pal.ink,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    "+ Topic",
                    chip_font,
                    chip_x + add_w / 2.0,
                    m.baseline_in(chip_y, chip_h, chip_font),
                    pal.ink,
                );
                self.register_hit(chip_x, chip_y, add_w, chip_h, Action::OpenTopicPicker);

                // Row 3: Margin note preview (pure neutral paper surface — zero Kaleido pink!)
                let note_y = chip_y + chip_h + m.px(22.0);
                let note_h = (h - m.px(56.0) - note_y).max(m.px(172.0));
                fill_rounded_rect(
                    pixmap,
                    margin,
                    note_y,
                    sheet_w,
                    note_h,
                    m.px(14.0),
                    pal.surface,
                );
                stroke_rounded_rect(
                    pixmap,
                    margin,
                    note_y,
                    sheet_w,
                    note_h,
                    m.px(14.0),
                    pal.hairline,
                    m.px(2.0).max(1.5),
                );
                let note_hdr = truncate_to_width(
                    &self.fonts.sans_bold,
                    "Margin note  ·  Tap to edit ([[Topic]] links)",
                    m.sp(29.0),
                    sheet_w - m.px(44.0),
                );
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    &note_hdr,
                    m.sp(29.0),
                    margin + m.px(24.0),
                    note_y + m.px(40.0),
                    pal.muted,
                );
                let note_display = if hl.note.trim().is_empty() {
                    "Add note…".to_string()
                } else {
                    hl.note.clone()
                };
                let note_lines = wrap_text(
                    &self.fonts.sans,
                    &note_display,
                    m.sp(32.0),
                    sheet_w - m.px(48.0),
                );
                for (i, line) in note_lines.iter().take(3).enumerate() {
                    let ly = note_y + m.px(88.0) + i as f32 * m.px(42.0);
                    if ly > note_y + note_h - m.px(14.0) {
                        break;
                    }
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        m.sp(32.0),
                        margin + m.px(24.0),
                        ly,
                        if hl.note.trim().is_empty() {
                            pal.muted
                        } else {
                            pal.ink
                        },
                    );
                }
                self.register_hit(margin, note_y, sheet_w, note_h, Action::OpenNoteComposer);

                let sync_status = if hl.synced {
                    "Synced to Nostos"
                } else {
                    "Saved durably offline — queues on next Sync"
                };
                let trunc_sync =
                    truncate_to_width(&self.fonts.sans, sync_status, m.sp(29.0), sheet_w);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &trunc_sync,
                    m.sp(29.0),
                    margin,
                    h - m.px(20.0),
                    pal.muted,
                );
            }
        }
    }

    // =========================================================================
    // Screen 6: Topic Picker (live FTS5 prefix search + inline Create Topic)
    // =========================================================================
    fn draw_topic_picker(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);

        let hdr_y = m.px(30.0);
        let hdr_h = m.px(64.0);
        draw_text(
            pixmap,
            &self.fonts.serif,
            "Attach Topics",
            m.sp(50.0),
            margin,
            m.baseline_in(hdr_y, hdr_h, m.sp(50.0)),
            pal.ink,
        );
        let done_w = m.px(152.0);
        fill_rounded_rect(
            pixmap,
            w - margin - done_w,
            hdr_y,
            done_w,
            hdr_h,
            m.px(12.0),
            pal.accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Done",
            m.sp(32.0),
            w - margin - done_w / 2.0,
            m.baseline_in(hdr_y, hdr_h, m.sp(32.0)),
            Color::WHITE,
        );
        self.register_hit(
            w - margin - done_w,
            hdr_y,
            done_w,
            hdr_h,
            Action::CloseTopicPicker,
        );
        draw_hline(
            pixmap,
            margin,
            m.top_bar_h(),
            w - margin,
            pal.hairline,
            m.px(2.0).max(1.5),
        );

        // Search input box (channel-aligned neutral paper gray)
        let box_w = w - margin * 2.0;
        let box_y = m.top_bar_h() + m.px(24.0);
        let box_h = m.px(78.0);
        fill_rounded_rect(pixmap, margin, box_y, box_w, box_h, m.px(12.0), pal.surface);
        stroke_rounded_rect(
            pixmap,
            margin,
            box_y,
            box_w,
            box_h,
            m.px(12.0),
            pal.accent,
            m.px(2.5).max(2.0),
        );
        let search_txt = if self.state.topic_search_query.is_empty() {
            "Search or create a Nostos topic…".to_string()
        } else {
            format!("{}|", self.state.topic_search_query)
        };
        let trunc_search = truncate_to_width(
            &self.fonts.sans,
            &search_txt,
            m.sp(35.0),
            box_w - m.px(44.0),
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_search,
            m.sp(35.0),
            margin + m.px(22.0),
            m.baseline_in(box_y, box_h, m.sp(35.0)),
            if self.state.topic_search_query.is_empty() {
                pal.muted
            } else {
                pal.ink
            },
        );

        let attached: Vec<String> = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .map(|h| h.topic_ids.clone())
            .unwrap_or_default();

        let query = self.state.topic_search_query.clone();
        let matches: Vec<(String, String, Option<String>)> = self
            .state
            .filtered_topics(&query)
            .into_iter()
            .map(|t| {
                (
                    t.id.clone(),
                    t.name.clone(),
                    self.state
                        .kind_name(t.kind_id.as_deref())
                        .map(str::to_string),
                )
            })
            .collect();

        let mut y = box_y + box_h + m.px(26.0);
        let kbd_top = h - m.keyboard_h();

        // Inline Create "<query>" row when query doesn't match an existing normalized topic
        let exact_exists = !query.trim().is_empty()
            && self
                .state
                .topics
                .iter()
                .any(|t| t.normalized_name == normalize_topic_name(&query));
        if !query.trim().is_empty() && !exact_exists {
            let create_h = m.px(154.0);
            fill_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                create_h,
                m.px(14.0),
                pal.surface_tint,
            );
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                create_h,
                m.px(14.0),
                pal.accent,
                m.px(2.5).max(2.0),
            );
            let create_lbl = truncate_to_width(
                &self.fonts.sans_bold,
                &format!("+ Create topic \"{}\"", query.trim()),
                m.sp(34.0),
                box_w - m.px(44.0),
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &create_lbl,
                m.sp(34.0),
                margin + m.px(22.0),
                y + m.px(52.0),
                pal.accent,
            );
            let mut kx = margin + m.px(22.0);
            let ky = y + m.px(78.0);
            let kh = m.px(54.0);
            let kf = m.sp(29.0);
            let kinds: Vec<(String, String)> = self
                .state
                .topic_kinds
                .iter()
                .map(|k| (k.kind_id.clone(), k.name.clone()))
                .collect();
            for (kid, kname) in kinds {
                let kw = measure_text(&self.fonts.sans, &kname, kf) + m.px(32.0);
                if kx + kw > w - margin - m.px(20.0) {
                    break;
                }
                fill_rounded_rect(pixmap, kx, ky, kw, kh, m.px(10.0), Color::WHITE);
                stroke_rounded_rect(
                    pixmap,
                    kx,
                    ky,
                    kw,
                    kh,
                    m.px(10.0),
                    pal.accent,
                    m.px(1.5).max(1.2),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    &kname,
                    kf,
                    kx + kw / 2.0,
                    m.baseline_in(ky, kh, kf),
                    pal.accent,
                );
                self.register_hit(kx, ky, kw, kh, Action::CreateSearchedTopic(Some(kid)));
                kx += kw + m.px(12.0);
            }
            self.register_hit(
                margin,
                y,
                box_w,
                m.px(72.0),
                Action::CreateSearchedTopic(None),
            );
            y += create_h + m.px(20.0);
        }

        let row_h = m.px(88.0);
        for (tid, name, kind_label) in matches {
            if y + row_h > kbd_top - m.px(16.0) {
                break;
            }
            let checked = attached.iter().any(|id| id == &tid);
            let check_str = if checked { "[x]" } else { "[ ]" };
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                check_str,
                m.sp(33.0),
                margin,
                m.baseline_in(y, row_h, m.sp(33.0)),
                if checked { pal.accent } else { pal.muted },
            );
            let badge_w = kind_label
                .as_ref()
                .map(|k| measure_text(&self.fonts.sans, k, m.sp(29.0)) + m.px(32.0))
                .unwrap_or(0.0);
            let name_budget = (box_w - m.px(78.0) - badge_w - m.px(20.0)).max(m.px(180.0));
            let trunc_name = truncate_to_width(&self.fonts.serif, &name, m.sp(40.0), name_budget);
            draw_text(
                pixmap,
                &self.fonts.serif,
                &trunc_name,
                m.sp(40.0),
                margin + m.px(74.0),
                m.baseline_in(y, row_h, m.sp(40.0)),
                pal.ink,
            );
            if let Some(ref klabel) = kind_label {
                let bx = w - margin - badge_w;
                let bh = m.px(46.0);
                let by = y + (row_h - bh) / 2.0;
                fill_rounded_rect(pixmap, bx, by, badge_w, bh, m.px(10.0), pal.surface);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    klabel,
                    m.sp(29.0),
                    bx + badge_w / 2.0,
                    m.baseline_in(by, bh, m.sp(29.0)),
                    pal.muted,
                );
            }
            draw_hline(
                pixmap,
                margin,
                y + row_h - m.px(4.0),
                w - margin,
                pal.hairline,
                m.px(1.5).max(1.2),
            );
            self.register_hit(margin, y, box_w, row_h, Action::ToggleTopicOnActive(tid));
            y += row_h;
        }

        self.draw_eink_keyboard(pixmap, kbd_top, m, is_color, false);
    }

    // =========================================================================
    // Screen 7: Margin Note Composer (with [[Topic]] wikilink autocomplete)
    // =========================================================================
    fn draw_note_composer(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);

        let hdr_y = m.px(30.0);
        let hdr_h = m.px(64.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            "Cancel",
            m.sp(32.0),
            margin,
            m.baseline_in(hdr_y, hdr_h, m.sp(32.0)),
            pal.muted,
        );
        self.register_hit(
            margin - m.px(8.0),
            hdr_y,
            m.px(156.0),
            hdr_h,
            Action::CancelNote,
        );

        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            "Margin Note",
            m.sp(48.0),
            w / 2.0,
            m.baseline_in(hdr_y, hdr_h, m.sp(48.0)),
            pal.ink,
        );

        let save_w = m.px(152.0);
        fill_rounded_rect(
            pixmap,
            w - margin - save_w,
            hdr_y,
            save_w,
            hdr_h,
            m.px(12.0),
            pal.accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Save",
            m.sp(32.0),
            w - margin - save_w / 2.0,
            m.baseline_in(hdr_y, hdr_h, m.sp(32.0)),
            Color::WHITE,
        );
        self.register_hit(
            w - margin - save_w,
            hdr_y,
            save_w,
            hdr_h,
            Action::CommitNote,
        );
        draw_hline(
            pixmap,
            margin,
            m.top_bar_h(),
            w - margin,
            pal.hairline,
            m.px(2.0).max(1.5),
        );

        // Highlight context quote card (pure neutral paper surface + pen dot)
        let box_w = w - margin * 2.0;
        let mut y = m.top_bar_h() + m.px(24.0);
        if let Some(hl) = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
        {
            let qcard_h = m.px(164.0);
            fill_rounded_rect(pixmap, margin, y, box_w, qcard_h, m.px(14.0), pal.surface);
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                qcard_h,
                m.px(14.0),
                pal.hairline,
                m.px(1.5).max(1.2),
            );
            fill_circle(
                pixmap,
                margin + m.px(32.0),
                y + m.px(38.0),
                m.px(8.5),
                pen_dot_color(hl.colour, is_color),
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &format!("{} highlight", hl.colour.label()),
                m.sp(29.0),
                margin + m.px(54.0),
                y + m.px(48.0),
                pal.muted,
            );
            let q_lines = wrap_text(
                &self.fonts.serif,
                &format!("\"{}\"", hl.selected_text),
                m.sp(33.0),
                box_w - m.px(52.0),
            );
            for (i, line) in q_lines.iter().take(2).enumerate() {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    m.sp(33.0),
                    margin + m.px(26.0),
                    y + m.px(96.0) + i as f32 * m.px(44.0),
                    pal.ink,
                );
            }
            y += qcard_h + m.px(22.0);
        }

        // Distraction-free note text area
        let kbd_top = h - m.keyboard_h();
        let autocomplete = self.state.wikilink_autocomplete().map(|(prefix, topics)| {
            (
                prefix,
                topics
                    .into_iter()
                    .map(|t| {
                        (
                            t.name.clone(),
                            self.state
                                .kind_name(t.kind_id.as_deref())
                                .map(str::to_string),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        });

        let strip_h = if autocomplete.is_some() {
            m.px(86.0)
        } else {
            0.0
        };
        let editor_h = (kbd_top - strip_h - y - m.px(22.0)).max(m.px(180.0));
        stroke_rounded_rect(
            pixmap,
            margin,
            y,
            box_w,
            editor_h,
            m.px(14.0),
            pal.accent,
            m.px(2.5).max(2.0),
        );
        let text_with_cursor = format!("{}|", self.state.note_draft);
        let editor_font = m.sp(37.0);
        let lines = wrap_text(
            &self.fonts.sans,
            &text_with_cursor,
            editor_font,
            box_w - m.px(48.0),
        );
        for (i, line) in lines.iter().enumerate() {
            let ly = y + m.px(58.0) + i as f32 * m.px(50.0);
            if ly > y + editor_h - m.px(22.0) {
                break;
            }
            draw_text(
                pixmap,
                &self.fonts.sans,
                line,
                editor_font,
                margin + m.px(24.0),
                ly,
                pal.ink,
            );
        }

        // Inline [[Topic]] autocomplete strip right above the keyboard
        if let Some((prefix, suggestions)) = autocomplete {
            let sy = kbd_top - strip_h;
            fill_rect(pixmap, 0.0, sy, w, strip_h, pal.surface_tint);
            draw_hline(pixmap, 0.0, sy, w, pal.accent, m.px(2.0).max(1.5));
            let mut sx = margin;
            let hdr = format!("[[{prefix}");
            let af = m.sp(30.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &hdr,
                af,
                sx,
                m.baseline_in(sy, strip_h, af),
                pal.accent,
            );
            sx += measure_text(&self.fonts.sans_bold, &hdr, af) + m.px(20.0);

            let chip_h = m.px(56.0);
            let chip_y = sy + (strip_h - chip_h) / 2.0;
            for (name, kind_opt) in suggestions {
                let chip_label = match kind_opt {
                    Some(k) => format!("{name} · {k}"),
                    None => name.clone(),
                };
                let cw = measure_text(&self.fonts.sans_bold, &chip_label, af) + m.px(36.0);
                if sx + cw > w - margin {
                    break;
                }
                fill_rounded_rect(pixmap, sx, chip_y, cw, chip_h, chip_h / 2.0, Color::WHITE);
                stroke_rounded_rect(
                    pixmap,
                    sx,
                    chip_y,
                    cw,
                    chip_h,
                    chip_h / 2.0,
                    pal.accent,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &chip_label,
                    af,
                    sx + cw / 2.0,
                    m.baseline_in(chip_y, chip_h, af),
                    pal.accent,
                );
                self.register_hit(sx, chip_y, cw, chip_h, Action::InsertWikilink(name));
                sx += cw + m.px(12.0);
            }
        }

        self.draw_eink_keyboard(pixmap, kbd_top, m, is_color, true);
    }

    // =========================================================================
    // Screen 8: Sync Screen
    // =========================================================================
    fn draw_sync(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);
        let box_w = w - margin * 2.0;

        self.draw_top_bar(pixmap, "Sync", Screen::Sync, m, is_color);

        if !self.state.nostos_connected {
            let cy = h * 0.36;
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "Not connected to Nostos",
                m.sp(52.0),
                w / 2.0,
                cy,
                pal.ink,
            );
            let sub = "Pair your Kobo with Nostos to sync books, reading progress, highlights, margin notes, and Topics.";
            let sub_lines = wrap_text(&self.fonts.sans, sub, m.sp(33.0), w * 0.78);
            for (i, line) in sub_lines.iter().enumerate() {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    m.sp(33.0),
                    w / 2.0,
                    cy + m.px(66.0) + i as f32 * m.px(46.0),
                    pal.muted,
                );
            }
            let btn_w = m.px(420.0);
            let btn_h = m.px(88.0);
            let btn_x = (w - btn_w) / 2.0;
            let btn_y = cy + m.px(110.0) + (sub_lines.len() as f32) * m.px(46.0);
            fill_rounded_rect(pixmap, btn_x, btn_y, btn_w, btn_h, m.px(14.0), pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Connect to Nostos",
                m.sp(35.0),
                w / 2.0,
                m.baseline_in(btn_y, btn_h, m.sp(35.0)),
                Color::WHITE,
            );
            self.register_hit(btn_x, btn_y, btn_w, btn_h, Action::OpenPair);
            return;
        }

        let mut y = m.top_bar_h() + m.px(56.0);
        let server_lbl = truncate_to_width(
            &self.fonts.sans_bold,
            &format!("Nostos Server: {}", self.state.nostos_server_url),
            m.sp(34.0),
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &server_lbl,
            m.sp(34.0),
            margin,
            y,
            pal.ink,
        );
        y += m.px(50.0);

        let radio_line = format!(
            "Last sync: {}  ·  {} pending  ·  Radio: {}",
            self.state.last_sync_label,
            self.state.pending_sync_count(),
            if self.state.wifi_active {
                "Wi-Fi ON"
            } else {
                "Wi-Fi OFF (battery saver)"
            }
        );
        for line in wrap_text(&self.fonts.sans, &radio_line, m.sp(30.0), box_w)
            .iter()
            .take(2)
        {
            draw_text(
                pixmap,
                &self.fonts.sans,
                line,
                m.sp(30.0),
                margin,
                y,
                pal.muted,
            );
            y += m.px(42.0);
        }
        y += m.px(28.0);

        if self.state.sync_steps.is_empty() {
            let prompt =
                "Tap Sync Now to pull new books & Topics and push your highlights and progress.";
            for line in wrap_text(&self.fonts.sans, prompt, m.sp(33.0), box_w) {
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &line,
                    m.sp(33.0),
                    margin,
                    y,
                    pal.muted,
                );
                y += m.px(46.0);
            }
        } else {
            for step in &self.state.sync_steps {
                let sline = format!("•  {step}");
                for line in wrap_text(&self.fonts.sans, &sline, m.sp(33.0), box_w) {
                    if y > h - m.px(240.0) {
                        break;
                    }
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        m.sp(33.0),
                        margin,
                        y,
                        pal.ink,
                    );
                    y += m.px(46.0);
                }
                y += m.px(10.0);
            }
        }

        let btn_w = m.px(300.0);
        let done_w = m.px(220.0);
        let btn_h = m.px(86.0);
        let btn_y = h - m.px(220.0);
        fill_rounded_rect(pixmap, margin, btn_y, btn_w, btn_h, m.px(14.0), pal.accent);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Sync Now",
            m.sp(35.0),
            margin + btn_w / 2.0,
            m.baseline_in(btn_y, btn_h, m.sp(35.0)),
            Color::WHITE,
        );
        self.register_hit(margin, btn_y, btn_w, btn_h, Action::RunSyncNow);

        let done_x = margin + btn_w + m.px(22.0);
        stroke_rounded_rect(
            pixmap,
            done_x,
            btn_y,
            done_w,
            btn_h,
            m.px(14.0),
            pal.hairline,
            m.px(2.0).max(1.5),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Done",
            m.sp(35.0),
            done_x + done_w / 2.0,
            m.baseline_in(btn_y, btn_h, m.sp(35.0)),
            pal.ink,
        );
        self.register_hit(done_x, btn_y, done_w, btn_h, Action::OpenLibrary);
    }

    // =========================================================================
    // Screen 9: Settings Screen
    // =========================================================================
    fn draw_settings(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);
        let box_w = w - margin * 2.0;

        self.draw_top_bar(pixmap, "Settings", Screen::Settings, m, is_color);

        let mut y = m.top_bar_h() + m.px(44.0);
        let sec_font = m.sp(33.0);
        let btn_rad = m.px(12.0);

        // Section 1: Nostos
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Nostos",
            sec_font,
            margin,
            y,
            pal.ink,
        );
        y += m.px(50.0);

        let pair_btn_w = m.px(208.0);
        let pair_btn_h = m.px(64.0);
        let pair_btn_x = margin + box_w - pair_btn_w;
        let pair_btn_y = y - m.px(44.0);

        let status_line = if self.state.nostos_connected {
            format!("Paired with {}", self.state.nostos_server_url)
        } else {
            "Not paired — running offline".into()
        };
        let trunc_status = truncate_to_width(
            &self.fonts.serif,
            &status_line,
            m.sp(36.0),
            box_w - pair_btn_w - m.px(24.0),
        );
        draw_text(
            pixmap,
            &self.fonts.serif,
            &trunc_status,
            m.sp(36.0),
            margin,
            y,
            pal.ink,
        );

        let (pair_btn_lbl, pair_btn_act) = if self.state.nostos_connected {
            ("Re-pair", Action::OpenPair)
        } else {
            ("Pair Now", Action::OpenPair)
        };
        stroke_rounded_rect(
            pixmap,
            pair_btn_x,
            pair_btn_y,
            pair_btn_w,
            pair_btn_h,
            btn_rad,
            pal.accent,
            m.px(2.5).max(2.0),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            pair_btn_lbl,
            m.sp(31.0),
            pair_btn_x + pair_btn_w / 2.0,
            m.baseline_in(pair_btn_y, pair_btn_h, m.sp(31.0)),
            pal.accent,
        );
        self.register_hit(pair_btn_x, pair_btn_y, pair_btn_w, pair_btn_h, pair_btn_act);

        y += m.px(46.0);
        let dev_sync = truncate_to_width(
            &self.fonts.sans,
            &format!(
                "Device: {}  ·  Last sync: {}",
                self.state.device_name, self.state.last_sync_label
            ),
            m.sp(30.0),
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &dev_sync,
            m.sp(30.0),
            margin,
            y,
            pal.muted,
        );
        y += m.px(26.0);

        // Auto progress sync toggle row
        let auto_lbl = if self.state.auto_sync_progress {
            "Auto-sync reading progress & highlights:  ON"
        } else {
            "Auto-sync reading progress & highlights:  OFF"
        };
        let row_btn_h = m.px(74.0);
        fill_rounded_rect(
            pixmap,
            margin,
            y,
            box_w,
            row_btn_h,
            btn_rad,
            pal.surface_tint,
        );
        stroke_rounded_rect(
            pixmap,
            margin,
            y,
            box_w,
            row_btn_h,
            btn_rad,
            pal.accent,
            m.px(2.0).max(1.5),
        );
        let trunc_auto = truncate_to_width(
            &self.fonts.sans_bold,
            auto_lbl,
            m.sp(31.0),
            box_w - m.px(44.0),
        );
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &trunc_auto,
            m.sp(31.0),
            margin + m.px(22.0),
            m.baseline_in(y, row_btn_h, m.sp(31.0)),
            pal.accent,
        );
        self.register_hit(margin, y, box_w, row_btn_h, Action::ToggleAutoSyncProgress);
        y += row_btn_h + m.px(24.0);
        draw_hline(
            pixmap,
            margin,
            y,
            w - margin,
            pal.hairline,
            m.px(1.5).max(1.2),
        );
        y += m.px(44.0);

        // Section 2: Display & Frontlight
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Display & Frontlight",
            sec_font,
            margin,
            y,
            pal.ink,
        );
        y += m.px(44.0);
        let disp_meta = truncate_to_width(
            &self.fonts.sans,
            &format!(
                "Frontlight {}%  ·  Warmth {}%  ·  Full refresh every {} pages",
                self.state.frontlight_percent,
                self.state.warmth_percent,
                self.state.typography.full_refresh_interval
            ),
            m.sp(30.0),
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &disp_meta,
            m.sp(30.0),
            margin,
            y,
            pal.muted,
        );
        y += m.px(24.0);
        let light_btns = [
            ("Light -", Action::FrontlightDelta(-10)),
            ("Light +", Action::FrontlightDelta(10)),
            ("Warm -", Action::WarmthDelta(-10)),
            ("Warm +", Action::WarmthDelta(10)),
        ];
        let btn_gap = m.px(14.0);
        let light_w = (box_w - btn_gap * 3.0) / 4.0;
        let light_h = m.px(70.0);
        let mut lx = margin;
        for (lbl, act) in light_btns {
            stroke_rounded_rect(
                pixmap,
                lx,
                y,
                light_w,
                light_h,
                btn_rad,
                pal.hairline,
                m.px(2.0).max(1.5),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                lbl,
                m.sp(30.0),
                lx + light_w / 2.0,
                m.baseline_in(y, light_h, m.sp(30.0)),
                pal.ink,
            );
            self.register_hit(lx, y, light_w, light_h, act);
            lx += light_w + btn_gap;
        }
        y += light_h + m.px(24.0);
        draw_hline(
            pixmap,
            margin,
            y,
            w - margin,
            pal.hairline,
            m.px(1.5).max(1.2),
        );
        y += m.px(44.0);

        // Section 3: Storage & USB
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Storage & USB",
            sec_font,
            margin,
            y,
            pal.ink,
        );
        y += m.px(24.0);

        let half_gap = m.px(16.0);
        let half_w = (box_w - half_gap) / 2.0;
        stroke_rounded_rect(
            pixmap,
            margin,
            y,
            half_w,
            row_btn_h,
            btn_rad,
            pal.ink,
            m.px(2.0).max(1.5),
        );
        let usb_lbl = truncate_to_width(
            &self.fonts.sans_bold,
            "Connect USB to Computer",
            m.sp(30.0),
            half_w - m.px(24.0),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            &usb_lbl,
            m.sp(30.0),
            margin + half_w / 2.0,
            m.baseline_in(y, row_btn_h, m.sp(30.0)),
            pal.ink,
        );
        self.register_hit(margin, y, half_w, row_btn_h, Action::ConnectUsb);

        let rx = margin + half_w + half_gap;
        stroke_rounded_rect(
            pixmap,
            rx,
            y,
            half_w,
            row_btn_h,
            btn_rad,
            pal.hairline,
            m.px(2.0).max(1.5),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Re-index Books/",
            m.sp(30.0),
            rx + half_w / 2.0,
            m.baseline_in(y, row_btn_h, m.sp(30.0)),
            pal.ink,
        );
        self.register_hit(rx, y, half_w, row_btn_h, Action::ReindexBooks);
        y += row_btn_h + m.px(16.0);

        stroke_rounded_rect(
            pixmap,
            margin,
            y,
            box_w,
            row_btn_h,
            btn_rad,
            pal.hairline,
            m.px(2.0).max(1.5),
        );
        let exp_lbl = truncate_to_width(
            &self.fonts.sans,
            "Export highlights, notes & Topics to Markdown on USB",
            m.sp(30.0),
            box_w - m.px(44.0),
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &exp_lbl,
            m.sp(30.0),
            margin + m.px(22.0),
            m.baseline_in(y, row_btn_h, m.sp(30.0)),
            pal.ink,
        );
        self.register_hit(margin, y, box_w, row_btn_h, Action::ExportMarkdown);
        y += row_btn_h + m.px(24.0);
        draw_hline(
            pixmap,
            margin,
            y,
            w - margin,
            pal.hairline,
            m.px(1.5).max(1.2),
        );
        y += m.px(44.0);

        // Section 4: System & Safe Revert
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "System",
            sec_font,
            margin,
            y,
            pal.ink,
        );
        y += m.px(42.0);
        let ver_lbl = truncate_to_width(
            &self.fonts.sans,
            &format!(
                "Ruelle OS v{}  ·  Universal Kobo Kiosk (Reversible)",
                env!("CARGO_PKG_VERSION")
            ),
            m.sp(30.0),
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &ver_lbl,
            m.sp(30.0),
            margin,
            y,
            pal.muted,
        );
        y += m.px(24.0);

        let rev_h = m.px(80.0);
        if self.state.revert_confirmation_armed {
            fill_rounded_rect(pixmap, margin, y, box_w, rev_h, btn_rad, pal.danger);
            let conf_lbl = truncate_to_width(
                &self.fonts.sans_bold,
                "Tap again to confirm: Return to stock Kobo Nickel",
                m.sp(31.0),
                box_w - m.px(32.0),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                &conf_lbl,
                m.sp(31.0),
                w / 2.0,
                m.baseline_in(y, rev_h, m.sp(31.0)),
                Color::WHITE,
            );
            self.register_hit(margin, y, box_w, rev_h, Action::ConfirmRevertToNickel);
        } else {
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                rev_h,
                btn_rad,
                pal.ink,
                m.px(2.5).max(2.0),
            );
            let rev_lbl = truncate_to_width(
                &self.fonts.sans_bold,
                "Return to Kobo Nickel (safe, reversible)",
                m.sp(32.0),
                box_w - m.px(32.0),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                &rev_lbl,
                m.sp(32.0),
                w / 2.0,
                m.baseline_in(y, rev_h, m.sp(32.0)),
                pal.ink,
            );
            self.register_hit(margin, y, box_w, rev_h, Action::ArmRevertToNickel);
        }

        let foot = truncate_to_width(
            &self.fonts.sans,
            "Wi-Fi stays powered off outside Sync, Pairing & Wi-Fi settings.",
            m.sp(29.0),
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &foot,
            m.sp(29.0),
            margin,
            h - m.px(36.0),
            pal.muted,
        );
    }

    // =========================================================================
    // Shared Top Bar, Pagination, Status Toast & E-Ink QWERTY Keyboard
    // =========================================================================
    fn draw_top_bar(
        &mut self,
        pixmap: &mut Pixmap,
        title: &str,
        active_screen: Screen,
        m: Metrics,
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);

        let pill_y = m.px(30.0);
        let pill_h = m.px(62.0);
        let pill_font = m.sp(30.0);
        let title_font = m.sp(52.0);

        draw_text(
            pixmap,
            &self.fonts.serif,
            title,
            title_font,
            margin,
            m.baseline_in(pill_y, pill_h, title_font),
            pal.ink,
        );

        // Right-aligned unified navigation pills with filled active indicator
        let mut rx = w - margin;
        let nav_items = [
            ("Settings", Screen::Settings, Action::OpenSettings),
            ("Sync", Screen::Sync, Action::OpenSync),
            ("Topics", Screen::Topics, Action::OpenTopics),
            ("Library", Screen::Library, Action::OpenLibrary),
        ];
        for (lbl, scr, act) in nav_items {
            let active = active_screen == scr;
            let bw = measure_text(&self.fonts.sans_bold, lbl, pill_font) + m.px(28.0);
            rx -= bw;
            if active {
                fill_rounded_rect(pixmap, rx, pill_y, bw, pill_h, m.px(12.0), pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    lbl,
                    pill_font,
                    rx + bw / 2.0,
                    m.baseline_in(pill_y, pill_h, pill_font),
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(
                    pixmap,
                    rx,
                    pill_y,
                    bw,
                    pill_h,
                    m.px(12.0),
                    pal.hairline,
                    m.px(2.0).max(1.5),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    lbl,
                    pill_font,
                    rx + bw / 2.0,
                    m.baseline_in(pill_y, pill_h, pill_font),
                    pal.ink,
                );
            }
            self.register_hit(rx, pill_y, bw, pill_h, act);
            rx -= m.px(10.0);
        }

        draw_hline(
            pixmap,
            margin,
            m.top_bar_h(),
            w - margin,
            pal.hairline,
            m.px(2.0).max(1.5),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pagination_bar(
        &mut self,
        pixmap: &mut Pixmap,
        y: f32,
        page_idx: usize,
        total_pages: usize,
        prev_act: Action,
        next_act: Action,
        m: Metrics,
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);
        let btn_w = m.px(176.0);
        let btn_h = m.px(62.0);
        let pf = m.sp(30.0);

        if page_idx > 0 {
            stroke_rounded_rect(
                pixmap,
                margin,
                y,
                btn_w,
                btn_h,
                m.px(12.0),
                pal.ink,
                m.px(2.0).max(1.5),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "< Prev",
                pf,
                margin + btn_w / 2.0,
                m.baseline_in(y, btn_h, pf),
                pal.ink,
            );
            self.register_hit(margin, y, btn_w, btn_h, prev_act);
        }

        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            &format!("Page {} of {}", page_idx + 1, total_pages),
            pf,
            w / 2.0,
            m.baseline_in(y, btn_h, pf),
            pal.muted,
        );

        if page_idx + 1 < total_pages {
            let nx = w - margin - btn_w;
            stroke_rounded_rect(
                pixmap,
                nx,
                y,
                btn_w,
                btn_h,
                m.px(12.0),
                pal.ink,
                m.px(2.0).max(1.5),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Next >",
                pf,
                nx + btn_w / 2.0,
                m.baseline_in(y, btn_h, pf),
                pal.ink,
            );
            self.register_hit(nx, y, btn_w, btn_h, next_act);
        }
    }

    fn draw_status_banner(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let Some(msg) = self.state.status_banner.clone() else {
            return;
        };
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pal = Palette::for_display(is_color);
        let bw = w - margin * 2.0;
        let bh = m.px(72.0);
        let by = h - m.px(148.0);

        fill_rounded_rect(pixmap, margin, by, bw, bh, m.px(12.0), pal.surface_tint);
        stroke_rounded_rect(
            pixmap,
            margin,
            by,
            bw,
            bh,
            m.px(12.0),
            pal.accent,
            m.px(2.0).max(1.5),
        );
        let trunc = truncate_to_width(&self.fonts.sans_bold, &msg, m.sp(29.0), bw - m.px(96.0));
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &trunc,
            m.sp(29.0),
            margin + m.px(22.0),
            m.baseline_in(by, bh, m.sp(29.0)),
            pal.accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "×",
            m.sp(36.0),
            margin + bw - m.px(38.0),
            m.baseline_in(by, bh, m.sp(36.0)),
            pal.accent,
        );
        self.register_hit(margin, by, bw, bh, Action::DismissStatusBanner);
    }

    fn draw_eink_keyboard(
        &mut self,
        pixmap: &mut Pixmap,
        top_y: f32,
        m: Metrics,
        is_color: bool,
        show_wikilink_key: bool,
    ) {
        let w = pixmap.width() as f32;
        let pal = Palette::for_display(is_color);

        fill_rect(
            pixmap,
            0.0,
            top_y,
            w,
            pixmap.height() as f32 - top_y,
            pal.surface,
        );
        draw_hline(pixmap, 0.0, top_y, w, pal.ink, m.px(2.5).max(2.0));

        let rows: [&str; 3] = if self.state.kbd_symbols {
            ["1234567890", "-/:;()\"'@", ".,?![]_+="]
        } else if self.state.kbd_shift {
            ["QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"]
        } else {
            ["qwertyuiop", "asdfghjkl", "zxcvbnm"]
        };

        let pad = m.px(14.0);
        let gap = m.px(8.0);
        let key_h = m.px(86.0);
        let row_gap = m.px(12.0);
        let top_pad = m.px(18.0);
        let key_rad = m.px(10.0);
        let key_font = m.sp(36.0);
        let util_font = m.sp(30.0);

        for (r_idx, row) in rows.iter().enumerate() {
            let count = row.chars().count() as f32;
            let row_inset = pad
                + if self.state.kbd_symbols {
                    0.0
                } else {
                    (r_idx as f32) * m.px(24.0)
                };
            let avail = w - row_inset * 2.0;
            let key_w = (avail - gap * (count - 1.0)) / count;
            let y = top_y + top_pad + (r_idx as f32) * (key_h + row_gap);

            for (c_idx, ch) in row.chars().enumerate() {
                let x = row_inset + (c_idx as f32) * (key_w + gap);
                fill_rounded_rect(pixmap, x, y, key_w, key_h, key_rad, Color::WHITE);
                stroke_rounded_rect(
                    pixmap,
                    x,
                    y,
                    key_w,
                    key_h,
                    key_rad,
                    pal.hairline,
                    m.px(1.5).max(1.2),
                );
                let label = ch.to_string();
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &label,
                    key_font,
                    x + key_w / 2.0,
                    m.baseline_in(y, key_h, key_font),
                    pal.ink,
                );
                self.register_hit(x, y, key_w, key_h, Action::KeyChar(ch));
            }
        }

        // Bottom utility row: Shift | 123/ABC | [optional [[Topic] | Space | Bksp
        let y = top_y + top_pad + 3.0 * (key_h + row_gap);
        let mut x = pad;

        if !self.state.kbd_symbols {
            let sh_w = m.px(126.0);
            let sh_bg = if self.state.kbd_shift {
                pal.accent
            } else {
                Color::WHITE
            };
            let sh_fg = if self.state.kbd_shift {
                Color::WHITE
            } else {
                pal.ink
            };
            fill_rounded_rect(pixmap, x, y, sh_w, key_h, key_rad, sh_bg);
            stroke_rounded_rect(
                pixmap,
                x,
                y,
                sh_w,
                key_h,
                key_rad,
                pal.hairline,
                m.px(1.5).max(1.2),
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Shift",
                util_font,
                x + sh_w / 2.0,
                m.baseline_in(y, key_h, util_font),
                sh_fg,
            );
            self.register_hit(x, y, sh_w, key_h, Action::ToggleShift);
            x += sh_w + gap;
        }

        let sym_w = m.px(116.0);
        let sym_lbl = if self.state.kbd_symbols { "ABC" } else { "123" };
        fill_rounded_rect(pixmap, x, y, sym_w, key_h, key_rad, Color::WHITE);
        stroke_rounded_rect(
            pixmap,
            x,
            y,
            sym_w,
            key_h,
            key_rad,
            pal.hairline,
            m.px(1.5).max(1.2),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            sym_lbl,
            util_font,
            x + sym_w / 2.0,
            m.baseline_in(y, key_h, util_font),
            pal.ink,
        );
        self.register_hit(x, y, sym_w, key_h, Action::ToggleSymbols);
        x += sym_w + gap;

        if show_wikilink_key {
            let wk_w = m.px(166.0);
            fill_rounded_rect(pixmap, x, y, wk_w, key_h, key_rad, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "[[Topic",
                util_font,
                x + wk_w / 2.0,
                m.baseline_in(y, key_h, util_font),
                Color::WHITE,
            );
            self.register_hit(x, y, wk_w, key_h, Action::KeyWikilinkPrefix);
            x += wk_w + gap;
        }

        let bk_w = m.px(148.0);
        let space_w = (w - pad - bk_w - gap - x).max(m.px(140.0));
        fill_rounded_rect(pixmap, x, y, space_w, key_h, key_rad, Color::WHITE);
        stroke_rounded_rect(
            pixmap,
            x,
            y,
            space_w,
            key_h,
            key_rad,
            pal.hairline,
            m.px(1.5).max(1.2),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "space",
            m.sp(31.0),
            x + space_w / 2.0,
            m.baseline_in(y, key_h, m.sp(31.0)),
            pal.ink,
        );
        self.register_hit(x, y, space_w, key_h, Action::KeyChar(' '));

        let bk_x = w - pad - bk_w;
        fill_rounded_rect(pixmap, bk_x, y, bk_w, key_h, key_rad, Color::WHITE);
        stroke_rounded_rect(
            pixmap,
            bk_x,
            y,
            bk_w,
            key_h,
            key_rad,
            pal.ink,
            m.px(1.5).max(1.2),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Bksp",
            util_font,
            bk_x + bk_w / 2.0,
            m.baseline_in(y, key_h, util_font),
            pal.ink,
        );
        self.register_hit(bk_x, y, bk_w, key_h, Action::KeyBackspace);
    }

    fn register_hit(&mut self, x: f32, y: f32, w: f32, h: f32, action: Action) {
        if w > 0.0 && h > 0.0 {
            self.hit_zones.push(HitZone {
                rect: Rect {
                    x: x.max(0.0) as u32,
                    y: y.max(0.0) as u32,
                    width: w as u32,
                    height: h as u32,
                },
                action,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruelle_platform::{DeviceProfile, DisplaySpec};

    struct TestDisplay {
        spec: DisplaySpec,
        pixels: Vec<u8>,
        flushes: usize,
    }

    impl TestDisplay {
        fn new(profile: DeviceProfile) -> Self {
            let spec = profile.spec();
            Self {
                spec,
                pixels: vec![255; (spec.width * spec.height * 4) as usize],
                flushes: 0,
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

        fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {
            self.flushes += 1;
        }
    }

    #[test]
    fn empty_library_and_sleep_screen_render_without_panic() {
        let fonts = FontPack::load_default().expect("fonts installed");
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
    fn swipe_and_shift_symbols_keyboard_work() {
        let fonts = FontPack::load_default().expect("fonts installed");
        let mut state = AppState::sample();
        // Give book 0 extra paragraphs so it spans multiple pages
        for i in 0..12 {
            state.books[0].document.chapters[0].paragraphs.push(format!(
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
        let fonts = FontPack::load_default().expect("fonts installed");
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
            assert_eq!(shell.state.viewport_dpi, display.spec().dpi);
        }
    }
}
