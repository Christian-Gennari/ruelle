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
    const SWIPE_THRESHOLD_PX: i32 = 60;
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
        self.state.set_viewport(spec.width, spec.height);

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
            Screen::FirstRun => self.draw_first_run(&mut pixmap, spec.is_color),
            Screen::Pair => self.draw_pair(&mut pixmap, spec.is_color),
            Screen::Library => self.draw_library(&mut pixmap, spec.is_color),
            Screen::Topics => self.draw_topics(&mut pixmap, spec.is_color),
            Screen::TopicDetail => self.draw_topic_detail(&mut pixmap, spec.is_color),
            Screen::Reader => self.draw_reader(&mut pixmap, spec.is_color),
            Screen::TopicPicker => self.draw_topic_picker(&mut pixmap, spec.is_color),
            Screen::NoteComposer => self.draw_note_composer(&mut pixmap, spec.is_color),
            Screen::Sync => self.draw_sync(&mut pixmap, spec.is_color),
            Screen::Settings => self.draw_settings(&mut pixmap, spec.is_color),
        }

        // Render dismissible status / error toast banner on top-level & pair screens
        if !matches!(
            self.state.screen,
            Screen::FirstRun | Screen::TopicPicker | Screen::NoteComposer
        ) {
            self.draw_status_banner(&mut pixmap, spec.is_color);
        }

        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), mode);
    }

    /// Render a calm full-refresh sleep screen right before suspending Kobo
    /// hardware to RAM (or for visual preview in `ruelle-sim`).
    pub fn render_sleep_screen<D: Display>(&mut self, display: &mut D) {
        let spec = display.spec();
        let mut pixmap = Pixmap::new(spec.width, spec.height).expect("valid display dimensions");
        pixmap.fill(Color::WHITE);
        let w = spec.width as f32;
        let h = spec.height as f32;
        let pal = Palette::for_display(false);

        let mark_size = (w * 0.22).round();
        let mark_x = (w - mark_size) / 2.0;
        let mark_y = h * 0.24;
        draw_ruelle_mark(&mut pixmap, mark_x, mark_y, mark_size, false);

        if let Some(book) = self.state.active_book() {
            let title_y = mark_y + mark_size + 88.0;
            let title = truncate_to_width(&self.fonts.serif, &book.title, 48.0, w * 0.78);
            draw_text_centered(
                &mut pixmap,
                &self.fonts.serif,
                &title,
                48.0,
                w / 2.0,
                title_y,
                pal.ink,
            );
            let author = truncate_to_width(&self.fonts.sans, &book.author, 26.0, w * 0.72);
            draw_text_centered(
                &mut pixmap,
                &self.fonts.sans,
                &author,
                26.0,
                w / 2.0,
                title_y + 46.0,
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
                22.0,
                w / 2.0,
                title_y + 92.0,
                pal.muted,
            );
        } else {
            draw_text_centered(
                &mut pixmap,
                &self.fonts.serif,
                "Ruelle",
                56.0,
                w / 2.0,
                mark_y + mark_size + 84.0,
                pal.ink,
            );
        }

        draw_hline(
            &mut pixmap,
            w * 0.28,
            h - 118.0,
            w * 0.72,
            pal.hairline,
            1.5,
        );
        draw_text_centered(
            &mut pixmap,
            &self.fonts.sans,
            "Sleeping  ·  Press power or open cover to resume",
            22.0,
            w / 2.0,
            h - 72.0,
            pal.muted,
        );

        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), RefreshMode::Full);
    }

    pub fn handle_input<D: Display>(&mut self, event: InputEvent, display: &mut D) -> bool {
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
                    if dx.abs() >= Self::SWIPE_THRESHOLD_PX && dx.abs() > dy.abs() * 2 {
                        let swipe_left = dx < 0;
                        if let Some(act) = self.swipe_action(swipe_left) {
                            self.apply_action(act, display);
                            return true;
                        }
                    }
                    // Long-press on a reader paragraph creates/opens a highlight
                    if self.state.screen == Screen::Reader
                        && !self.reader_has_modal()
                        && dx.abs() < 32
                        && dy.abs() < 32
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
    fn draw_first_run(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let pal = Palette::for_display(is_color);

        let mark_size = (w * 0.24).round();
        let mark_x = (w - mark_size) / 2.0;
        let mark_y = h * 0.19;
        draw_ruelle_mark(pixmap, mark_x, mark_y, mark_size, is_color);

        let title_y = mark_y + mark_size + 78.0;
        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            "Ruelle",
            68.0,
            w / 2.0,
            title_y,
            pal.ink,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Your Kobo, just for reading — built for Nostos.",
            27.0,
            w / 2.0,
            title_y + 52.0,
            pal.muted,
        );

        let btn_w = (w * 0.68).round();
        let btn_h = 84.0;
        let btn_x = (w - btn_w) / 2.0;
        let primary_y = h * 0.62;

        fill_rounded_rect(pixmap, btn_x, primary_y, btn_w, btn_h, 12.0, pal.accent);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Connect to Nostos",
            30.0,
            w / 2.0,
            primary_y + 53.0,
            Color::WHITE,
        );
        self.register_hit(btn_x, primary_y, btn_w, btn_h, Action::OpenPair);

        let secondary_y = primary_y + btn_h + 24.0;
        stroke_rounded_rect(pixmap, btn_x, secondary_y, btn_w, btn_h, 12.0, pal.ink, 2.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Use Offline over USB",
            28.0,
            w / 2.0,
            secondary_y + 52.0,
            pal.ink,
        );
        self.register_hit(btn_x, secondary_y, btn_w, btn_h, Action::OpenLibrary);

        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Highlights, margin notes, progress & Topics sync directly to Nostos.",
            22.0,
            w / 2.0,
            h - 72.0,
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 1b: Connect / Pair with Nostos
    // =========================================================================
    fn draw_pair(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);
        let box_w = w - margin * 2.0;

        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "< Library",
            24.0,
            margin,
            66.0,
            pal.accent,
        );
        self.register_hit(margin - 8.0, 28.0, 152.0, 56.0, Action::OpenLibrary);
        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            "Connect to Nostos",
            40.0,
            w / 2.0,
            68.0,
            pal.ink,
        );
        draw_hline(pixmap, margin, 102.0, w - margin, pal.hairline, 1.5);

        let mut y = 142.0;
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Nostos server",
            22.0,
            margin,
            y,
            pal.ink,
        );
        y += 18.0;

        let url_h = 66.0;
        fill_rounded_rect(pixmap, margin, y, box_w, url_h, 10.0, pal.surface);
        stroke_rounded_rect(
            pixmap,
            margin,
            y,
            box_w,
            url_h,
            10.0,
            if self.state.pair_editing_url {
                pal.accent
            } else {
                pal.hairline
            },
            if self.state.pair_editing_url {
                2.5
            } else {
                1.5
            },
        );
        let url_display = if self.state.pair_editing_url {
            format!("{}|", self.state.nostos_server_url)
        } else {
            truncate_to_width(
                &self.fonts.sans,
                &self.state.nostos_server_url,
                25.0,
                box_w - 140.0,
            )
        };
        draw_text(
            pixmap,
            &self.fonts.sans,
            &url_display,
            25.0,
            margin + 20.0,
            y + 42.0,
            pal.ink,
        );
        let edit_lbl = if self.state.pair_editing_url {
            "Done"
        } else {
            "Edit"
        };
        let ew = measure_text(&self.fonts.sans_bold, edit_lbl, 21.0) + 28.0;
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            edit_lbl,
            21.0,
            margin + box_w - ew / 2.0 - 8.0,
            y + 41.0,
            pal.accent,
        );
        self.register_hit(margin, y, box_w, url_h, Action::TogglePairUrlEdit);
        y += url_h + 36.0;

        if self.state.pair_editing_url {
            draw_text(
                pixmap,
                &self.fonts.sans,
                "Tap 123 on the keyboard for : / . - characters, then tap Done.",
                21.0,
                margin,
                y + 12.0,
                pal.muted,
            );
            let kbd_top = h - 392.0;
            self.draw_eink_keyboard(pixmap, kbd_top, is_color, false);
            return;
        }

        if let Some(code) = self.state.pair_code.clone() {
            let card_h = 330.0;
            fill_rounded_rect(pixmap, margin, y, box_w, card_h, 14.0, pal.surface);
            stroke_rounded_rect(pixmap, margin, y, box_w, card_h, 14.0, pal.accent, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Pairing code",
                22.0,
                w / 2.0,
                y + 52.0,
                pal.muted,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                &code,
                72.0,
                w / 2.0,
                y + 148.0,
                pal.accent,
            );
            let instr = format!(
                "Open {}/pair in your browser and enter this code.",
                self.state.nostos_server_url.trim_end_matches('/')
            );
            for (i, line) in wrap_text(&self.fonts.sans, &instr, 23.0, box_w - 64.0)
                .iter()
                .take(2)
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    23.0,
                    w / 2.0,
                    y + 214.0 + i as f32 * 34.0,
                    pal.ink,
                );
            }
            if let Some(ref st) = self.state.pair_status {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    st,
                    21.0,
                    w / 2.0,
                    y + 296.0,
                    pal.accent,
                );
            }
            y += card_h + 32.0;

            let half_w = (box_w - 18.0) / 2.0;
            fill_rounded_rect(pixmap, margin, y, half_w, 72.0, 12.0, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Check Approval",
                25.0,
                margin + half_w / 2.0,
                y + 45.0,
                Color::WHITE,
            );
            self.register_hit(margin, y, half_w, 72.0, Action::PollPair);

            let right_x = margin + half_w + 18.0;
            stroke_rounded_rect(pixmap, right_x, y, half_w, 72.0, 12.0, pal.ink, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "New Code",
                25.0,
                right_x + half_w / 2.0,
                y + 45.0,
                pal.ink,
            );
            self.register_hit(right_x, y, half_w, 72.0, Action::StartPair);
        } else {
            let intro = "Pair this Kobo once with your Nostos account to sync books, reading progress, highlights, margin notes, and Topics. Wi-Fi turns off automatically after every sync.";
            for line in wrap_text(&self.fonts.sans, intro, 24.0, box_w) {
                draw_text(pixmap, &self.fonts.sans, &line, 24.0, margin, y, pal.muted);
                y += 36.0;
            }
            y += 28.0;

            fill_rounded_rect(pixmap, margin, y, box_w, 76.0, 12.0, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Generate Pairing Code",
                27.0,
                w / 2.0,
                y + 48.0,
                Color::WHITE,
            );
            self.register_hit(margin, y, box_w, 76.0, Action::StartPair);
            y += 98.0;

            stroke_rounded_rect(pixmap, margin, y, box_w, 68.0, 12.0, pal.hairline, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Continue Offline over USB",
                24.0,
                w / 2.0,
                y + 43.0,
                pal.ink,
            );
            self.register_hit(margin, y, box_w, 68.0, Action::OpenLibrary);
        }

        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!("Device name: {}", self.state.device_name),
            21.0,
            margin,
            h - 38.0,
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 2: Library
    // =========================================================================
    fn draw_library(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);

        self.draw_top_bar(pixmap, "Library", Screen::Library, is_color);

        // Filter pills: All · Reading · Unread · Highlights
        let filters = [
            (LibraryFilter::All, "All"),
            (LibraryFilter::Reading, "Reading"),
            (LibraryFilter::Unread, "Unread"),
            (LibraryFilter::Highlights, "Highlights"),
        ];
        let mut px = margin;
        let pill_y = 128.0;
        let pill_h = 46.0;
        for (flt, label) in filters {
            let active = self.state.library_filter == flt;
            let pw = measure_text(&self.fonts.sans, label, 22.0) + 34.0;
            if active {
                fill_rounded_rect(pixmap, px, pill_y, pw, pill_h, 23.0, pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    label,
                    22.0,
                    px + pw / 2.0,
                    pill_y + 30.0,
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(pixmap, px, pill_y, pw, pill_h, 23.0, pal.hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    label,
                    22.0,
                    px + pw / 2.0,
                    pill_y + 30.0,
                    pal.ink,
                );
            }
            self.register_hit(px, pill_y, pw, pill_h, Action::SetLibraryFilter(flt));
            px += pw + 12.0;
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
            self.draw_library_empty_state(pixmap, is_color);
        } else {
            let start_y = 204.0;
            let row_h = 186.0;
            let reserved_bottom = if self.state.status_banner.is_some() {
                190.0
            } else {
                130.0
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

                let cover_w = 100.0;
                let cover_h = 142.0;
                let cover_y = y + 14.0;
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
                fill_rounded_rect(pixmap, margin, cover_y, cover_w, cover_h, 6.0, cover_fill);
                stroke_rounded_rect(pixmap, margin, cover_y, cover_w, cover_h, 6.0, pal.ink, 1.5);

                let monogram: String = title.chars().take(1).collect();
                let mono_color = if is_color { Color::WHITE } else { pal.ink };
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif,
                    &monogram,
                    46.0,
                    margin + cover_w / 2.0,
                    cover_y + 84.0,
                    mono_color,
                );

                let text_x = margin + cover_w + 30.0;
                let text_max_w = content_w - cover_w - 30.0;
                let trunc_title = truncate_to_width(&self.fonts.serif, title, 36.0, text_max_w);
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &trunc_title,
                    36.0,
                    text_x,
                    y + 52.0,
                    pal.ink,
                );
                let trunc_author = truncate_to_width(&self.fonts.sans, author, 24.0, text_max_w);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &trunc_author,
                    24.0,
                    text_x,
                    y + 88.0,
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
                let trunc_meta = truncate_to_width(&self.fonts.sans, &meta, 21.0, text_max_w);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &trunc_meta,
                    21.0,
                    text_x,
                    y + 124.0,
                    pal.muted,
                );

                let bar_y = y + 144.0;
                fill_rounded_rect(pixmap, text_x, bar_y, text_max_w, 8.0, 4.0, pal.hairline);
                if percent > 0 {
                    let fill_w = (text_max_w * (percent as f32 / 100.0)).max(8.0);
                    fill_rounded_rect(pixmap, text_x, bar_y, fill_w, 8.0, 4.0, pal.accent);
                }

                draw_hline(
                    pixmap,
                    margin,
                    y + row_h - 6.0,
                    w - margin,
                    pal.hairline,
                    1.5,
                );
                self.register_hit(margin, y, content_w, row_h - 8.0, Action::OpenBook(idx));
                y += row_h;
            }

            if total_pages > 1 {
                self.draw_pagination_bar(
                    pixmap,
                    h - 118.0,
                    page_idx,
                    total_pages,
                    Action::LibraryPrevPage,
                    Action::LibraryNextPage,
                    is_color,
                );
            }
        }

        let footer = format!(
            "Nostos: {}  ·  {} pending sync  ·  Auto-progress {}  ·  {}% battery",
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
        let trunc_footer = truncate_to_width(&self.fonts.sans, &footer, 21.0, content_w);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_footer,
            21.0,
            margin,
            h - 38.0,
            pal.muted,
        );
    }

    fn draw_library_empty_state(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let pal = Palette::for_display(is_color);

        if self.state.books.is_empty() {
            let cy = h * 0.36;
            draw_ruelle_mark(pixmap, (w - 112.0) / 2.0, cy - 136.0, 112.0, false);
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "Your library is empty",
                42.0,
                w / 2.0,
                cy + 36.0,
                pal.ink,
            );
            let sub = "Sync your books from Nostos or connect USB to copy EPUB and PDF files into Books/.";
            for (i, line) in wrap_text(&self.fonts.sans, sub, 24.0, w * 0.72)
                .iter()
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    24.0,
                    w / 2.0,
                    cy + 88.0 + i as f32 * 34.0,
                    pal.muted,
                );
            }

            let btn_w = (w * 0.56).round();
            let btn_x = (w - btn_w) / 2.0;
            let primary_y = cy + 190.0;
            let (primary_lbl, primary_act) = if self.state.nostos_connected {
                ("Sync with Nostos", Action::OpenSync)
            } else {
                ("Connect to Nostos", Action::OpenPair)
            };
            fill_rounded_rect(pixmap, btn_x, primary_y, btn_w, 72.0, 12.0, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                primary_lbl,
                25.0,
                w / 2.0,
                primary_y + 45.0,
                Color::WHITE,
            );
            self.register_hit(btn_x, primary_y, btn_w, 72.0, primary_act);

            let sec_y = primary_y + 92.0;
            stroke_rounded_rect(pixmap, btn_x, sec_y, btn_w, 68.0, 12.0, pal.ink, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Connect USB to Computer",
                24.0,
                w / 2.0,
                sec_y + 43.0,
                pal.ink,
            );
            self.register_hit(btn_x, sec_y, btn_w, 68.0, Action::ConnectUsb);
        } else {
            let cy = h * 0.42;
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "No books match this filter",
                38.0,
                w / 2.0,
                cy,
                pal.ink,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Try switching back to All to see your full shelf.",
                23.0,
                w / 2.0,
                cy + 48.0,
                pal.muted,
            );
            let btn_w = 240.0;
            let btn_x = (w - btn_w) / 2.0;
            stroke_rounded_rect(pixmap, btn_x, cy + 88.0, btn_w, 62.0, 12.0, pal.accent, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Show All Books",
                23.0,
                w / 2.0,
                cy + 127.0,
                pal.accent,
            );
            self.register_hit(
                btn_x,
                cy + 88.0,
                btn_w,
                62.0,
                Action::SetLibraryFilter(LibraryFilter::All),
            );
        }
    }

    // =========================================================================
    // Screen 3: Topics Index
    // =========================================================================
    fn draw_topics(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);

        self.draw_top_bar(pixmap, "Topics", Screen::Topics, is_color);

        let mut pill_x = margin;
        let pill_y = 128.0;
        let pill_h = 46.0;
        let all_active = self.state.active_kind_filter.is_none();
        let all_w = 88.0;
        if all_active {
            fill_rounded_rect(pixmap, pill_x, pill_y, all_w, pill_h, 23.0, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "All",
                22.0,
                pill_x + all_w / 2.0,
                pill_y + 30.0,
                Color::WHITE,
            );
        } else {
            stroke_rounded_rect(
                pixmap,
                pill_x,
                pill_y,
                all_w,
                pill_h,
                23.0,
                pal.hairline,
                2.0,
            );
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "All",
                22.0,
                pill_x + all_w / 2.0,
                pill_y + 30.0,
                pal.ink,
            );
        }
        self.register_hit(pill_x, pill_y, all_w, pill_h, Action::FilterKind(None));
        pill_x += all_w + 12.0;

        let kinds: Vec<(usize, String, String)> = self
            .state
            .topic_kinds
            .iter()
            .enumerate()
            .map(|(i, k)| (i, k.kind_id.clone(), k.name.clone()))
            .collect();
        for (idx, kind_id, name) in kinds {
            let active = self.state.active_kind_filter.as_deref() == Some(kind_id.as_str());
            let pw = measure_text(&self.fonts.sans, &name, 22.0) + 34.0;
            if pill_x + pw > w - margin {
                break;
            }
            if active {
                fill_rounded_rect(pixmap, pill_x, pill_y, pw, pill_h, 23.0, pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &name,
                    22.0,
                    pill_x + pw / 2.0,
                    pill_y + 30.0,
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(pixmap, pill_x, pill_y, pw, pill_h, 23.0, pal.hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    &name,
                    22.0,
                    pill_x + pw / 2.0,
                    pill_y + 30.0,
                    pal.ink,
                );
            }
            self.register_hit(pill_x, pill_y, pw, pill_h, Action::FilterKind(Some(idx)));
            pill_x += pw + 12.0;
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
                38.0,
                w / 2.0,
                cy,
                pal.ink,
            );
            let sub = "Your Nostos Topics appear here after sync, or create one directly while highlighting a passage.";
            for (i, line) in wrap_text(&self.fonts.sans, sub, 23.0, w * 0.72)
                .iter()
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    23.0,
                    w / 2.0,
                    cy + 52.0 + i as f32 * 34.0,
                    pal.muted,
                );
            }
        } else {
            let start_y = 204.0;
            let row_h = 128.0;
            let reserved_bottom = if self.state.status_banner.is_some() {
                190.0
            } else {
                130.0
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
                let cw = measure_text(&self.fonts.sans, &count_txt, 22.0);
                let badge_reserve = kind_label
                    .as_ref()
                    .map(|k| measure_text(&self.fonts.sans, k, 20.0) + 44.0)
                    .unwrap_or(0.0);
                let name_budget = (card_w - cw - badge_reserve - 24.0).max(180.0);
                let trunc_name = truncate_to_width(&self.fonts.serif, name, 34.0, name_budget);

                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &trunc_name,
                    34.0,
                    margin,
                    y + 42.0,
                    pal.ink,
                );

                if let Some(ref klabel) = kind_label {
                    let badge_x =
                        margin + measure_text(&self.fonts.serif, &trunc_name, 34.0) + 18.0;
                    let badge_w = measure_text(&self.fonts.sans, klabel, 20.0) + 26.0;
                    fill_rounded_rect(
                        pixmap,
                        badge_x,
                        y + 14.0,
                        badge_w,
                        34.0,
                        8.0,
                        pal.surface_tint,
                    );
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans,
                        klabel,
                        20.0,
                        badge_x + badge_w / 2.0,
                        y + 37.0,
                        pal.accent,
                    );
                }

                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &count_txt,
                    22.0,
                    w - margin - cw,
                    y + 40.0,
                    pal.muted,
                );

                if let Some(ref d) = desc {
                    let line = truncate_to_width(&self.fonts.sans, d, 22.0, card_w);
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        22.0,
                        margin,
                        y + 84.0,
                        pal.muted,
                    );
                }

                draw_hline(
                    pixmap,
                    margin,
                    y + row_h - 10.0,
                    w - margin,
                    pal.hairline,
                    1.5,
                );
                self.register_hit(
                    margin,
                    y,
                    card_w,
                    row_h - 10.0,
                    Action::OpenTopicDetail(tid.clone()),
                );
                y += row_h;
            }

            if total_pages > 1 {
                self.draw_pagination_bar(
                    pixmap,
                    h - 118.0,
                    page_idx,
                    total_pages,
                    Action::TopicsPrevPage,
                    Action::TopicsNextPage,
                    is_color,
                );
            }
        }

        let foot = truncate_to_width(
            &self.fonts.sans,
            "Synced with Nostos Topics  ·  Tap any topic to view highlights & margin notes",
            21.0,
            card_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &foot,
            21.0,
            margin,
            h - 38.0,
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 4: Topic Detail (all highlights & margin notes across books)
    // =========================================================================
    fn draw_topic_detail(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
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
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "< Topics",
            24.0,
            margin,
            66.0,
            pal.accent,
        );
        self.register_hit(margin - 8.0, 28.0, 140.0, 56.0, Action::OpenTopics);
        let trunc_title =
            truncate_to_width(&self.fonts.serif, &title, 40.0, w - margin * 2.0 - 260.0);
        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            &trunc_title,
            40.0,
            w / 2.0,
            68.0,
            pal.ink,
        );
        draw_hline(pixmap, margin, 102.0, w - margin, pal.hairline, 1.5);

        let mut y = 136.0;
        let card_w = w - margin * 2.0;
        if let Some(ref topic) = topic_opt {
            if let Some(kname) = self.state.kind_name(topic.kind_id.as_deref()) {
                let bw = measure_text(&self.fonts.sans_bold, kname, 20.0) + 28.0;
                fill_rounded_rect(pixmap, margin, y, bw, 36.0, 8.0, pal.surface_tint);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    kname,
                    20.0,
                    margin + bw / 2.0,
                    y + 24.0,
                    pal.accent,
                );
                y += 50.0;
            }
            if let Some(ref desc) = topic.description {
                for line in wrap_text(&self.fonts.sans, desc, 23.0, card_w) {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        23.0,
                        margin,
                        y + 20.0,
                        pal.muted,
                    );
                    y += 32.0;
                }
                y += 16.0;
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
            let cy = (y + h) / 2.0 - 40.0;
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "No highlights linked yet",
                36.0,
                w / 2.0,
                cy,
                pal.ink,
            );
            let hint = format!(
                "Attach \"{title}\" to any highlight or write [[{title}]] in a margin note."
            );
            for (i, line) in wrap_text(&self.fonts.sans, &hint, 23.0, w * 0.72)
                .iter()
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    23.0,
                    w / 2.0,
                    cy + 48.0 + i as f32 * 34.0,
                    pal.muted,
                );
            }
            return;
        }

        let per_page = 3usize;
        let total_pages = matching.len().div_ceil(per_page).max(1);
        if self.state.topic_detail_page >= total_pages {
            self.state.topic_detail_page = total_pages - 1;
        }
        let page_idx = self.state.topic_detail_page;
        let start = page_idx * per_page;
        let end = (start + per_page).min(matching.len());

        for (hl_idx, book_title, quote, note, pen) in &matching[start..end] {
            if y > h - 220.0 {
                break;
            }
            let quote_lines = wrap_text(
                &self.fonts.serif,
                &format!("\"{quote}\""),
                27.0,
                card_w - 48.0,
            );
            let note_lines = if note.is_empty() {
                vec![]
            } else {
                wrap_text(&self.fonts.sans, note, 22.0, card_w - 48.0)
            };
            let card_h = 66.0
                + quote_lines.len().min(4) as f32 * 36.0
                + note_lines.len().min(3) as f32 * 30.0
                + 22.0;

            fill_rounded_rect(pixmap, margin, y, card_w, card_h, 12.0, pal.surface);
            stroke_rounded_rect(pixmap, margin, y, card_w, card_h, 12.0, pal.hairline, 1.5);

            // Clean pen dot + book title + "Open in book ->" cue (no decorative side bar)
            fill_circle(
                pixmap,
                margin + 28.0,
                y + 30.0,
                7.0,
                pen_dot_color(*pen, is_color),
            );
            let open_cue = "Open in book →";
            let cue_w = measure_text(&self.fonts.sans, open_cue, 19.0);
            let title_budget = (card_w - cue_w - 76.0).max(120.0);
            let btitle = truncate_to_width(&self.fonts.sans_bold, book_title, 21.0, title_budget);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &btitle,
                21.0,
                margin + 46.0,
                y + 37.0,
                pal.ink,
            );
            draw_text(
                pixmap,
                &self.fonts.sans,
                open_cue,
                19.0,
                margin + card_w - cue_w - 22.0,
                y + 36.0,
                pal.accent,
            );

            let mut cy = y + 76.0;
            for line in quote_lines.iter().take(4) {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    27.0,
                    margin + 24.0,
                    cy,
                    pal.ink,
                );
                cy += 36.0;
            }
            if !note_lines.is_empty() {
                cy += 6.0;
                for line in note_lines.iter().take(3) {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        22.0,
                        margin + 24.0,
                        cy,
                        pal.muted,
                    );
                    cy += 30.0;
                }
            }

            self.register_hit(margin, y, card_w, card_h, Action::OpenHighlight(*hl_idx));
            y += card_h + 20.0;
        }

        if total_pages > 1 {
            self.draw_pagination_bar(
                pixmap,
                h - 110.0,
                page_idx,
                total_pages,
                Action::TopicDetailPrevPage,
                Action::TopicDetailNextPage,
                is_color,
            );
        }

        draw_text(
            pixmap,
            &self.fonts.sans,
            "Tap any passage to jump straight to that page in the reader",
            21.0,
            margin,
            h - 38.0,
            pal.muted,
        );
    }

    // =========================================================================
    // Screen 5: Reader + Annotation Sheet + Overlays
    // =========================================================================
    fn draw_reader(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let Some(book) = self.state.active_book().cloned() else {
            self.state.screen = Screen::Library;
            self.draw_library(pixmap, is_color);
            return;
        };

        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = self.state.typography.margin_px as f32;
        let pal = Palette::for_display(is_color);

        let active_hl = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .cloned();

        // Top quiet running header (truncated cleanly so title & chapter never collide)
        let header_budget = (w - margin * 2.0 - 24.0) * 0.48;
        let trunc_title = truncate_to_width(&self.fonts.sans, &book.title, 20.0, header_budget);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_title,
            20.0,
            margin,
            50.0,
            pal.muted,
        );
        let trunc_chap =
            truncate_to_width(&self.fonts.sans, &book.chapter_title, 20.0, header_budget);
        let ch_w = measure_text(&self.fonts.sans, &trunc_chap, 20.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &trunc_chap,
            20.0,
            w - margin - ch_w,
            50.0,
            pal.muted,
        );
        draw_hline(pixmap, margin, 68.0, w - margin, pal.hairline, 1.0);

        // Register base reader tap zones (top 10% overlay, left 22% prev, right 78% next)
        self.register_hit(0.0, 0.0, w, h * 0.10, Action::ToggleReaderOverlay);
        if self.state.annotation_sheet_open {
            self.register_hit(
                0.0,
                h * 0.10,
                w,
                h - 420.0 - h * 0.10,
                Action::CloseAnnotationSheet,
            );
        } else {
            self.register_hit(0.0, h * 0.10, w * 0.22, h * 0.72, Action::PrevPage);
            self.register_hit(w * 0.22, h * 0.10, w * 0.78, h * 0.72, Action::NextPage);
        }

        // Body typography using true PageParagraph indices
        let body_font = match self.state.typography.typeface {
            Typeface::Serif => self.fonts.serif.clone(),
            Typeface::Sans => self.fonts.sans.clone(),
        };
        let font_size = self.state.typography.font_size_px;
        let line_h = font_size * self.state.typography.line_height;
        let max_w = w - margin * 2.0;
        let remote_banner_pct = if !self.state.annotation_sheet_open {
            self.state.should_show_remote_progress_banner()
        } else {
            None
        };
        let bottom_limit = if self.state.annotation_sheet_open {
            h - 460.0
        } else if remote_banner_pct.is_some() {
            h - 172.0
        } else {
            h - 110.0
        };

        let mut y = 124.0;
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

            for (l_idx, line) in lines.iter().enumerate() {
                if y > bottom_limit {
                    break;
                }
                if let Some((_, pen)) = hl_match {
                    if l_idx <= 3 {
                        let lw = measure_text(&body_font, line, font_size);
                        draw_highlight_line(
                            pixmap,
                            margin,
                            y - font_size * 0.82,
                            lw,
                            font_size * 1.06,
                            pen,
                            is_color,
                        );
                    }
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
            let banner_y = h - 134.0;
            let banner_w = w - margin * 2.0;
            let dismiss_w = 112.0;
            fill_rounded_rect(
                pixmap,
                margin,
                banner_y,
                banner_w,
                56.0,
                10.0,
                pal.surface_tint,
            );
            stroke_rounded_rect(
                pixmap, margin, banner_y, banner_w, 56.0, 10.0, pal.accent, 1.5,
            );
            let msg = format!("Synced at {remote_pct}% on Nostos  —  Tap to jump");
            let trunc_msg = truncate_to_width(
                &self.fonts.sans_bold,
                &msg,
                21.0,
                banner_w - dismiss_w - 36.0,
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &trunc_msg,
                21.0,
                margin + 20.0,
                banner_y + 35.0,
                pal.accent,
            );
            self.register_hit(
                margin,
                banner_y,
                banner_w - dismiss_w,
                56.0,
                Action::JumpToRemoteProgress,
            );

            let dx = margin + banner_w - dismiss_w;
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "Dismiss",
                19.0,
                dx + dismiss_w / 2.0,
                banner_y + 35.0,
                pal.muted,
            );
            self.register_hit(dx, banner_y, dismiss_w, 56.0, Action::DismissRemoteProgress);
        }

        // Quiet page footer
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
            20.0,
            margin,
            h - 38.0,
            pal.muted,
        );
        let hint = "Hold a paragraph to highlight";
        let hint_w = measure_text(&self.fonts.sans, hint, 19.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            hint,
            19.0,
            w - margin - hint_w,
            h - 38.0,
            pal.muted,
        );

        // Optional Reader Top Overlay
        if self.state.reader_overlay_open {
            fill_rect(pixmap, 0.0, 0.0, w, 104.0, Color::WHITE);
            draw_hline(pixmap, 0.0, 104.0, w, pal.ink, 2.0);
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
            for (label, act, active) in items {
                let bw = measure_text(&self.fonts.sans_bold, label, 22.0) + 34.0;
                if active {
                    fill_rounded_rect(pixmap, bx, 26.0, bw, 50.0, 10.0, pal.accent);
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans_bold,
                        label,
                        22.0,
                        bx + bw / 2.0,
                        58.0,
                        Color::WHITE,
                    );
                } else {
                    stroke_rounded_rect(pixmap, bx, 26.0, bw, 50.0, 10.0, pal.accent, 2.0);
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans_bold,
                        label,
                        22.0,
                        bx + bw / 2.0,
                        58.0,
                        pal.accent,
                    );
                }
                self.register_hit(bx, 26.0, bw, 50.0, act);
                bx += bw + 14.0;
            }
        }

        // Optional In-Book Highlights Drawer
        if self.state.highlights_panel_open {
            let py = 114.0;
            let ph = (h * 0.62).round();
            let pw = w - margin * 2.0;
            fill_rounded_rect(pixmap, margin, py, pw, ph, 12.0, Color::WHITE);
            stroke_rounded_rect(pixmap, margin, py, pw, ph, 12.0, pal.ink, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Book Highlights & Notes",
                26.0,
                margin + 24.0,
                py + 46.0,
                pal.ink,
            );
            draw_hline(
                pixmap,
                margin + 20.0,
                py + 66.0,
                margin + pw - 20.0,
                pal.hairline,
                1.5,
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
                    30.0,
                    w / 2.0,
                    py + ph * 0.45,
                    pal.ink,
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    "Press and hold any paragraph while reading to highlight it.",
                    21.0,
                    w / 2.0,
                    py + ph * 0.45 + 42.0,
                    pal.muted,
                );
            } else {
                let mut cy = py + 84.0;
                for (hl_idx, pen, quote, note, topic_count) in book_hls {
                    if cy + 124.0 > py + ph - 16.0 {
                        break;
                    }
                    fill_rounded_rect(
                        pixmap,
                        margin + 20.0,
                        cy,
                        pw - 40.0,
                        112.0,
                        10.0,
                        pal.surface,
                    );
                    stroke_rounded_rect(
                        pixmap,
                        margin + 20.0,
                        cy,
                        pw - 40.0,
                        112.0,
                        10.0,
                        pal.hairline,
                        1.5,
                    );
                    fill_circle(
                        pixmap,
                        margin + 42.0,
                        cy + 30.0,
                        6.5,
                        pen_dot_color(pen, is_color),
                    );
                    let q_trunc = truncate_to_width(
                        &self.fonts.serif,
                        &format!("\"{quote}\""),
                        24.0,
                        pw - 96.0,
                    );
                    draw_text(
                        pixmap,
                        &self.fonts.serif,
                        &q_trunc,
                        24.0,
                        margin + 60.0,
                        cy + 37.0,
                        pal.ink,
                    );
                    let meta = if !note.is_empty() {
                        truncate_to_width(&self.fonts.sans, &note, 20.0, pw - 96.0)
                    } else if topic_count > 0 {
                        format!("{topic_count} topic(s) attached")
                    } else {
                        "Tap to add a margin note or topic".into()
                    };
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &meta,
                        20.0,
                        margin + 60.0,
                        cy + 78.0,
                        pal.muted,
                    );
                    self.register_hit(
                        margin + 20.0,
                        cy,
                        pw - 40.0,
                        112.0,
                        Action::OpenHighlight(hl_idx),
                    );
                    cy += 126.0;
                }
            }
        }

        // Optional Typography & Frontlight Sheet
        if self.state.typography_sheet_open {
            let sy = h - 340.0;
            fill_rect(pixmap, 0.0, sy, w, 340.0, Color::WHITE);
            draw_hline(pixmap, 0.0, sy, w, pal.ink, 2.5);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Typography & Frontlight",
                26.0,
                margin,
                sy + 46.0,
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
            for (lbl, act) in controls {
                let cw = measure_text(&self.fonts.sans_bold, lbl, 22.0) + 36.0;
                stroke_rounded_rect(pixmap, cx, sy + 76.0, cw, 56.0, 10.0, pal.ink, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    lbl,
                    22.0,
                    cx + cw / 2.0,
                    sy + 112.0,
                    pal.ink,
                );
                self.register_hit(cx, sy + 76.0, cw, 56.0, act);
                cx += cw + 12.0;
            }
            let fl = format!(
                "Frontlight: {}%   ·   Warmth: {}%",
                self.state.frontlight_percent, self.state.warmth_percent
            );
            draw_text(
                pixmap,
                &self.fonts.sans,
                &fl,
                23.0,
                margin,
                sy + 190.0,
                pal.muted,
            );
            let light_btns = [
                ("Light -", Action::FrontlightDelta(-10)),
                ("Light +", Action::FrontlightDelta(10)),
                ("Warm -", Action::WarmthDelta(-10)),
                ("Warm +", Action::WarmthDelta(10)),
            ];
            let mut lx = margin;
            for (lbl, act) in light_btns {
                let cw = 152.0;
                stroke_rounded_rect(pixmap, lx, sy + 218.0, cw, 54.0, 10.0, pal.hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    lbl,
                    21.0,
                    lx + cw / 2.0,
                    sy + 252.0,
                    pal.ink,
                );
                self.register_hit(lx, sy + 218.0, cw, 54.0, act);
                lx += cw + 14.0;
            }
        }

        // Optional Table of Contents Drawer
        if self.state.toc_open {
            let ty = 114.0;
            let th = (h * 0.55).round();
            fill_rounded_rect(pixmap, margin, ty, w - margin * 2.0, th, 12.0, Color::WHITE);
            stroke_rounded_rect(pixmap, margin, ty, w - margin * 2.0, th, 12.0, pal.ink, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Table of Contents",
                26.0,
                margin + 24.0,
                ty + 46.0,
                pal.ink,
            );
            let mut cy = ty + 90.0;
            for entry in &book.document.toc {
                if cy > ty + th - 40.0 {
                    break;
                }
                let et = truncate_to_width(
                    &self.fonts.serif,
                    &entry.title,
                    28.0,
                    w - margin * 2.0 - 48.0,
                );
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &et,
                    28.0,
                    margin + 24.0,
                    cy,
                    pal.ink,
                );
                self.register_hit(
                    margin + 12.0,
                    cy - 30.0,
                    w - margin * 2.0 - 24.0,
                    48.0,
                    Action::JumpToChapter(entry.chapter_index),
                );
                cy += 58.0;
            }
        }

        // Bottom Annotation Sheet (Nostos Pens + Topics + Margin Note)
        if self.state.annotation_sheet_open {
            if let Some(hl) = active_hl {
                let sheet_h = 414.0;
                let sheet_y = h - sheet_h;
                fill_rect(pixmap, 0.0, sheet_y, w, sheet_h, Color::WHITE);
                draw_hline(pixmap, 0.0, sheet_y, w, pal.ink, 2.5);

                // Row 1: Nostos Pen selector + Delete + Done
                let mut pen_x = margin;
                let pen_y = sheet_y + 26.0;
                let pen_h = 54.0;
                for pen in HighlightColour::ALL {
                    let label = pen.label();
                    let pw = measure_text(&self.fonts.sans_bold, label, 22.0) + 46.0;
                    let selected = hl.colour == pen;
                    let bg = pen_swatch_color(pen, is_color);
                    fill_rounded_rect(pixmap, pen_x, pen_y, pw, pen_h, 27.0, bg);
                    stroke_rounded_rect(
                        pixmap,
                        pen_x,
                        pen_y,
                        pw,
                        pen_h,
                        27.0,
                        if selected { pal.ink } else { pal.hairline },
                        if selected { 3.0 } else { 1.5 },
                    );
                    draw_text_centered(
                        pixmap,
                        if selected {
                            &self.fonts.sans_bold
                        } else {
                            &self.fonts.sans
                        },
                        label,
                        22.0,
                        pen_x + pw / 2.0,
                        pen_y + 34.0,
                        pal.ink,
                    );
                    self.register_hit(pen_x, pen_y, pw, pen_h, Action::SelectPen(pen));
                    pen_x += pw + 10.0;
                }

                let done_w = 94.0;
                let done_x = w - margin - done_w;
                fill_rounded_rect(pixmap, done_x, pen_y, done_w, pen_h, 27.0, pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Done",
                    20.0,
                    done_x + done_w / 2.0,
                    pen_y + 34.0,
                    Color::WHITE,
                );
                self.register_hit(done_x, pen_y, done_w, pen_h, Action::CloseAnnotationSheet);

                let del_w = 98.0;
                let del_x = done_x - del_w - 10.0;
                stroke_rounded_rect(pixmap, del_x, pen_y, del_w, pen_h, 27.0, pal.hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    "Delete",
                    20.0,
                    del_x + del_w / 2.0,
                    pen_y + 34.0,
                    pal.muted,
                );
                self.register_hit(del_x, pen_y, del_w, pen_h, Action::DeleteActiveHighlight);

                // Row 2: Topics attached + "+ Topic" button
                let chip_y = pen_y + 78.0;
                let chip_h = 46.0;
                let mut chip_x = margin;
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Topics:",
                    21.0,
                    chip_x,
                    chip_y + 30.0,
                    pal.muted,
                );
                chip_x += 92.0;

                for tid in &hl.topic_ids {
                    if let Some(tname) = self.state.topic_name(tid) {
                        let cw = measure_text(&self.fonts.sans, tname, 21.0) + 30.0;
                        if chip_x + cw > w - margin - 140.0 {
                            break;
                        }
                        fill_rounded_rect(
                            pixmap,
                            chip_x,
                            chip_y,
                            cw,
                            chip_h,
                            10.0,
                            pal.surface_tint,
                        );
                        stroke_rounded_rect(
                            pixmap, chip_x, chip_y, cw, chip_h, 10.0, pal.accent, 1.5,
                        );
                        draw_text_centered(
                            pixmap,
                            &self.fonts.sans,
                            tname,
                            21.0,
                            chip_x + cw / 2.0,
                            chip_y + 30.0,
                            pal.accent,
                        );
                        self.register_hit(
                            chip_x,
                            chip_y,
                            cw,
                            chip_h,
                            Action::ToggleTopicOnActive(tid.clone()),
                        );
                        chip_x += cw + 10.0;
                    }
                }

                let add_w = 128.0;
                stroke_rounded_rect(pixmap, chip_x, chip_y, add_w, chip_h, 10.0, pal.ink, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    "+ Topic",
                    21.0,
                    chip_x + add_w / 2.0,
                    chip_y + 30.0,
                    pal.ink,
                );
                self.register_hit(chip_x, chip_y, add_w, chip_h, Action::OpenTopicPicker);

                // Row 3: Margin note preview (pure neutral paper surface — zero Kaleido pink!)
                let note_y = chip_y + 70.0;
                let note_h = 148.0;
                let note_w = w - margin * 2.0;
                fill_rounded_rect(pixmap, margin, note_y, note_w, note_h, 12.0, pal.surface);
                stroke_rounded_rect(
                    pixmap,
                    margin,
                    note_y,
                    note_w,
                    note_h,
                    12.0,
                    pal.hairline,
                    2.0,
                );
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Margin note  ·  Tap to edit (supports [[Topic]] links)",
                    19.0,
                    margin + 20.0,
                    note_y + 32.0,
                    pal.muted,
                );
                let note_display = if hl.note.trim().is_empty() {
                    "Add note…".to_string()
                } else {
                    hl.note.clone()
                };
                let note_lines = wrap_text(&self.fonts.sans, &note_display, 23.0, note_w - 40.0);
                for (i, line) in note_lines.iter().take(3).enumerate() {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        23.0,
                        margin + 20.0,
                        note_y + 68.0 + i as f32 * 30.0,
                        if hl.note.trim().is_empty() {
                            pal.muted
                        } else {
                            pal.ink
                        },
                    );
                }
                self.register_hit(margin, note_y, note_w, note_h, Action::OpenNoteComposer);

                let sync_status = if hl.synced {
                    "Synced to Nostos"
                } else {
                    "Saved durably offline — queues on next Sync"
                };
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    sync_status,
                    19.0,
                    margin,
                    h - 24.0,
                    pal.muted,
                );
            }
        }
    }

    // =========================================================================
    // Screen 6: Topic Picker (live FTS5 prefix search + inline Create Topic)
    // =========================================================================
    fn draw_topic_picker(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);

        draw_text(
            pixmap,
            &self.fonts.serif,
            "Attach Topics",
            42.0,
            margin,
            72.0,
            pal.ink,
        );
        let done_w = 112.0;
        fill_rounded_rect(
            pixmap,
            w - margin - done_w,
            30.0,
            done_w,
            52.0,
            10.0,
            pal.accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Done",
            22.0,
            w - margin - done_w / 2.0,
            63.0,
            Color::WHITE,
        );
        self.register_hit(
            w - margin - done_w,
            30.0,
            done_w,
            52.0,
            Action::CloseTopicPicker,
        );
        draw_hline(pixmap, margin, 102.0, w - margin, pal.hairline, 1.5);

        // Search input box (channel-aligned neutral paper gray)
        let box_w = w - margin * 2.0;
        let box_y = 124.0;
        fill_rounded_rect(pixmap, margin, box_y, box_w, 64.0, 10.0, pal.surface);
        stroke_rounded_rect(pixmap, margin, box_y, box_w, 64.0, 10.0, pal.accent, 2.0);
        let search_txt = if self.state.topic_search_query.is_empty() {
            "Search or create a Nostos topic…".to_string()
        } else {
            format!("{}|", self.state.topic_search_query)
        };
        draw_text(
            pixmap,
            &self.fonts.sans,
            &search_txt,
            26.0,
            margin + 20.0,
            box_y + 42.0,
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

        let mut y = 214.0;
        let kbd_top = h - 380.0;

        // Inline Create "<query>" row when query doesn't match an existing normalized topic
        let exact_exists = !query.trim().is_empty()
            && self
                .state
                .topics
                .iter()
                .any(|t| t.normalized_name == normalize_topic_name(&query));
        if !query.trim().is_empty() && !exact_exists {
            fill_rounded_rect(pixmap, margin, y, box_w, 122.0, 12.0, pal.surface_tint);
            stroke_rounded_rect(pixmap, margin, y, box_w, 122.0, 12.0, pal.accent, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &format!("+ Create topic \"{}\"", query.trim()),
                25.0,
                margin + 20.0,
                y + 40.0,
                pal.accent,
            );
            let mut kx = margin + 20.0;
            let ky = y + 62.0;
            let kinds: Vec<(String, String)> = self
                .state
                .topic_kinds
                .iter()
                .map(|k| (k.kind_id.clone(), k.name.clone()))
                .collect();
            for (kid, kname) in kinds {
                let kw = measure_text(&self.fonts.sans, &kname, 20.0) + 26.0;
                if kx + kw > w - margin - 20.0 {
                    break;
                }
                fill_rounded_rect(pixmap, kx, ky, kw, 40.0, 8.0, Color::WHITE);
                stroke_rounded_rect(pixmap, kx, ky, kw, 40.0, 8.0, pal.accent, 1.5);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    &kname,
                    20.0,
                    kx + kw / 2.0,
                    ky + 26.0,
                    pal.accent,
                );
                self.register_hit(kx, ky, kw, 40.0, Action::CreateSearchedTopic(Some(kid)));
                kx += kw + 10.0;
            }
            self.register_hit(margin, y, box_w, 56.0, Action::CreateSearchedTopic(None));
            y += 140.0;
        }

        for (tid, name, kind_label) in matches {
            if y + 72.0 > kbd_top - 16.0 {
                break;
            }
            let checked = attached.iter().any(|id| id == &tid);
            let check_str = if checked { "[x]" } else { "[ ]" };
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                check_str,
                24.0,
                margin,
                y + 42.0,
                if checked { pal.accent } else { pal.muted },
            );
            draw_text(
                pixmap,
                &self.fonts.serif,
                &name,
                30.0,
                margin + 54.0,
                y + 44.0,
                pal.ink,
            );
            if let Some(ref klabel) = kind_label {
                let bw = measure_text(&self.fonts.sans, klabel, 19.0) + 24.0;
                let bx = w - margin - bw;
                fill_rounded_rect(pixmap, bx, y + 14.0, bw, 34.0, 8.0, pal.surface);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    klabel,
                    19.0,
                    bx + bw / 2.0,
                    y + 36.0,
                    pal.muted,
                );
            }
            draw_hline(pixmap, margin, y + 66.0, w - margin, pal.hairline, 1.2);
            self.register_hit(margin, y, box_w, 66.0, Action::ToggleTopicOnActive(tid));
            y += 72.0;
        }

        self.draw_eink_keyboard(pixmap, kbd_top, is_color, false);
    }

    // =========================================================================
    // Screen 7: Margin Note Composer (with [[Topic]] wikilink autocomplete)
    // =========================================================================
    fn draw_note_composer(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);

        draw_text(
            pixmap,
            &self.fonts.sans,
            "Cancel",
            24.0,
            margin,
            66.0,
            pal.muted,
        );
        self.register_hit(margin - 8.0, 28.0, 120.0, 56.0, Action::CancelNote);

        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            "Margin Note",
            38.0,
            w / 2.0,
            68.0,
            pal.ink,
        );

        let save_w = 112.0;
        fill_rounded_rect(
            pixmap,
            w - margin - save_w,
            30.0,
            save_w,
            52.0,
            10.0,
            pal.accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Save",
            22.0,
            w - margin - save_w / 2.0,
            63.0,
            Color::WHITE,
        );
        self.register_hit(w - margin - save_w, 30.0, save_w, 52.0, Action::CommitNote);
        draw_hline(pixmap, margin, 102.0, w - margin, pal.hairline, 1.5);

        // Quoted highlight context card (neutral surface + pen dot, no side bar)
        let box_w = w - margin * 2.0;
        let mut y = 122.0;
        if let Some(hl) = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
        {
            fill_rounded_rect(pixmap, margin, y, box_w, 122.0, 12.0, pal.surface);
            stroke_rounded_rect(pixmap, margin, y, box_w, 122.0, 12.0, pal.hairline, 1.5);
            fill_circle(
                pixmap,
                margin + 26.0,
                y + 30.0,
                6.5,
                pen_dot_color(hl.colour, is_color),
            );
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &format!("{} highlight", hl.colour.label()),
                19.0,
                margin + 42.0,
                y + 36.0,
                pal.muted,
            );
            let q_lines = wrap_text(
                &self.fonts.serif,
                &format!("\"{}\"", hl.selected_text),
                24.0,
                box_w - 44.0,
            );
            for (i, line) in q_lines.iter().take(2).enumerate() {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    24.0,
                    margin + 22.0,
                    y + 72.0 + i as f32 * 32.0,
                    pal.ink,
                );
            }
            y += 142.0;
        }

        // Distraction-free note text area
        let kbd_top = h - 392.0;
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

        let strip_h = if autocomplete.is_some() { 72.0 } else { 0.0 };
        let editor_h = (kbd_top - strip_h - y - 20.0).max(160.0);
        stroke_rounded_rect(pixmap, margin, y, box_w, editor_h, 12.0, pal.accent, 2.0);
        let text_with_cursor = format!("{}|", self.state.note_draft);
        let lines = wrap_text(&self.fonts.sans, &text_with_cursor, 28.0, box_w - 40.0);
        for (i, line) in lines.iter().enumerate() {
            let ly = y + 48.0 + i as f32 * 40.0;
            if ly > y + editor_h - 18.0 {
                break;
            }
            draw_text(
                pixmap,
                &self.fonts.sans,
                line,
                28.0,
                margin + 20.0,
                ly,
                pal.ink,
            );
        }

        // Inline [[Topic]] autocomplete strip right above the keyboard
        if let Some((prefix, suggestions)) = autocomplete {
            let sy = kbd_top - 72.0;
            fill_rect(pixmap, 0.0, sy, w, 72.0, pal.surface_tint);
            draw_hline(pixmap, 0.0, sy, w, pal.accent, 1.5);
            let mut sx = margin;
            let hdr = format!("[[{prefix}");
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &hdr,
                20.0,
                sx,
                sy + 44.0,
                pal.accent,
            );
            sx += measure_text(&self.fonts.sans_bold, &hdr, 20.0) + 18.0;

            for (name, kind_opt) in suggestions {
                let chip_label = match kind_opt {
                    Some(k) => format!("{name} · {k}"),
                    None => name.clone(),
                };
                let cw = measure_text(&self.fonts.sans_bold, &chip_label, 20.0) + 28.0;
                if sx + cw > w - margin {
                    break;
                }
                fill_rounded_rect(pixmap, sx, sy + 14.0, cw, 44.0, 22.0, Color::WHITE);
                stroke_rounded_rect(pixmap, sx, sy + 14.0, cw, 44.0, 22.0, pal.accent, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &chip_label,
                    20.0,
                    sx + cw / 2.0,
                    sy + 42.0,
                    pal.accent,
                );
                self.register_hit(sx, sy + 14.0, cw, 44.0, Action::InsertWikilink(name));
                sx += cw + 10.0;
            }
        }

        self.draw_eink_keyboard(pixmap, kbd_top, is_color, true);
    }

    // =========================================================================
    // Screen 8: Sync Screen
    // =========================================================================
    fn draw_sync(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);
        let box_w = w - margin * 2.0;

        self.draw_top_bar(pixmap, "Sync", Screen::Sync, is_color);

        if !self.state.nostos_connected {
            let cy = h * 0.38;
            draw_text_centered(
                pixmap,
                &self.fonts.serif,
                "Not connected to Nostos",
                40.0,
                w / 2.0,
                cy,
                pal.ink,
            );
            let sub = "Pair your Kobo with Nostos to sync books, reading progress, highlights, margin notes, and Topics.";
            for (i, line) in wrap_text(&self.fonts.sans, sub, 24.0, w * 0.72)
                .iter()
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    line,
                    24.0,
                    w / 2.0,
                    cy + 54.0 + i as f32 * 34.0,
                    pal.muted,
                );
            }
            let btn_w = 340.0;
            let btn_x = (w - btn_w) / 2.0;
            fill_rounded_rect(pixmap, btn_x, cy + 162.0, btn_w, 72.0, 12.0, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Connect to Nostos",
                25.0,
                w / 2.0,
                cy + 207.0,
                Color::WHITE,
            );
            self.register_hit(btn_x, cy + 162.0, btn_w, 72.0, Action::OpenPair);
            return;
        }

        let server_lbl = truncate_to_width(
            &self.fonts.sans_bold,
            &format!("Nostos Server: {}", self.state.nostos_server_url),
            24.0,
            box_w,
        );
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &server_lbl,
            24.0,
            margin,
            162.0,
            pal.ink,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Last sync: {}  ·  {} pending  ·  Radio: {}",
                self.state.last_sync_label,
                self.state.pending_sync_count(),
                if self.state.wifi_active {
                    "Wi-Fi ON"
                } else {
                    "Wi-Fi OFF (battery saver)"
                }
            ),
            22.0,
            margin,
            202.0,
            pal.muted,
        );

        let mut y = 264.0;
        if self.state.sync_steps.is_empty() {
            draw_text(
                pixmap,
                &self.fonts.sans,
                "Tap Sync Now to pull new books & Topics and push your highlights and progress.",
                23.0,
                margin,
                y,
                pal.muted,
            );
        } else {
            for step in &self.state.sync_steps {
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &format!("•  {step}"),
                    24.0,
                    margin,
                    y,
                    pal.ink,
                );
                y += 46.0;
            }
        }

        let btn_w = 240.0;
        let btn_y = h - 200.0;
        fill_rounded_rect(pixmap, margin, btn_y, btn_w, 72.0, 12.0, pal.accent);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Sync Now",
            26.0,
            margin + btn_w / 2.0,
            btn_y + 45.0,
            Color::WHITE,
        );
        self.register_hit(margin, btn_y, btn_w, 72.0, Action::RunSyncNow);

        stroke_rounded_rect(
            pixmap,
            margin + btn_w + 20.0,
            btn_y,
            180.0,
            72.0,
            12.0,
            pal.hairline,
            2.0,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Done",
            26.0,
            margin + btn_w + 110.0,
            btn_y + 45.0,
            pal.ink,
        );
        self.register_hit(
            margin + btn_w + 20.0,
            btn_y,
            180.0,
            72.0,
            Action::OpenLibrary,
        );
    }

    // =========================================================================
    // Screen 9: Settings Screen
    // =========================================================================
    fn draw_settings(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);
        let box_w = w - margin * 2.0;

        self.draw_top_bar(pixmap, "Settings", Screen::Settings, is_color);

        let mut y = 148.0;

        // Section 1: Nostos
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Nostos",
            24.0,
            margin,
            y,
            pal.ink,
        );
        y += 38.0;
        let status_line = if self.state.nostos_connected {
            format!("Paired with {}", self.state.nostos_server_url)
        } else {
            "Not paired — running offline".into()
        };
        let trunc_status = truncate_to_width(&self.fonts.serif, &status_line, 28.0, box_w - 190.0);
        draw_text(
            pixmap,
            &self.fonts.serif,
            &trunc_status,
            28.0,
            margin,
            y,
            pal.ink,
        );

        let pair_btn_w = 176.0;
        let pair_btn_x = margin + box_w - pair_btn_w;
        let (pair_btn_lbl, pair_btn_act) = if self.state.nostos_connected {
            ("Re-pair", Action::OpenPair)
        } else {
            ("Pair Now", Action::OpenPair)
        };
        stroke_rounded_rect(
            pixmap,
            pair_btn_x,
            y - 32.0,
            pair_btn_w,
            48.0,
            10.0,
            pal.accent,
            2.0,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            pair_btn_lbl,
            21.0,
            pair_btn_x + pair_btn_w / 2.0,
            y - 1.0,
            pal.accent,
        );
        self.register_hit(pair_btn_x, y - 32.0, pair_btn_w, 48.0, pair_btn_act);

        y += 38.0;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Device: {}  ·  Last sync: {}",
                self.state.device_name, self.state.last_sync_label
            ),
            22.0,
            margin,
            y,
            pal.muted,
        );
        y += 38.0;

        // Auto progress sync toggle row
        let auto_lbl = if self.state.auto_sync_progress {
            "Auto-sync reading progress & highlights on close:  ON"
        } else {
            "Auto-sync reading progress & highlights on close:  OFF"
        };
        fill_rounded_rect(pixmap, margin, y, box_w, 60.0, 10.0, pal.surface_tint);
        stroke_rounded_rect(pixmap, margin, y, box_w, 60.0, 10.0, pal.accent, 2.0);
        let trunc_auto = truncate_to_width(&self.fonts.sans_bold, auto_lbl, 21.0, box_w - 36.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &trunc_auto,
            21.0,
            margin + 20.0,
            y + 38.0,
            pal.accent,
        );
        self.register_hit(margin, y, box_w, 60.0, Action::ToggleAutoSyncProgress);
        y += 88.0;
        draw_hline(pixmap, margin, y, w - margin, pal.hairline, 1.5);
        y += 40.0;

        // Section 2: Display & Frontlight
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Display & Frontlight",
            24.0,
            margin,
            y,
            pal.ink,
        );
        y += 36.0;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Frontlight {}%   ·   Warmth {}%   ·   Full refresh every {} pages",
                self.state.frontlight_percent,
                self.state.warmth_percent,
                self.state.typography.full_refresh_interval
            ),
            22.0,
            margin,
            y,
            pal.muted,
        );
        y += 28.0;
        let light_btns = [
            ("Light -", Action::FrontlightDelta(-10)),
            ("Light +", Action::FrontlightDelta(10)),
            ("Warm -", Action::WarmthDelta(-10)),
            ("Warm +", Action::WarmthDelta(10)),
        ];
        let btn_gap = 14.0;
        let light_w = (box_w - btn_gap * 3.0) / 4.0;
        let mut lx = margin;
        for (lbl, act) in light_btns {
            stroke_rounded_rect(pixmap, lx, y, light_w, 54.0, 10.0, pal.hairline, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                lbl,
                21.0,
                lx + light_w / 2.0,
                y + 34.0,
                pal.ink,
            );
            self.register_hit(lx, y, light_w, 54.0, act);
            lx += light_w + btn_gap;
        }
        y += 84.0;
        draw_hline(pixmap, margin, y, w - margin, pal.hairline, 1.5);
        y += 40.0;

        // Section 3: Storage & USB
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Storage & USB",
            24.0,
            margin,
            y,
            pal.ink,
        );
        y += 26.0;

        let half_w = (box_w - 16.0) / 2.0;
        stroke_rounded_rect(pixmap, margin, y, half_w, 60.0, 10.0, pal.ink, 2.0);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Connect USB to Computer",
            21.0,
            margin + half_w / 2.0,
            y + 38.0,
            pal.ink,
        );
        self.register_hit(margin, y, half_w, 60.0, Action::ConnectUsb);

        let rx = margin + half_w + 16.0;
        stroke_rounded_rect(pixmap, rx, y, half_w, 60.0, 10.0, pal.hairline, 2.0);
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Re-index Books/",
            21.0,
            rx + half_w / 2.0,
            y + 38.0,
            pal.ink,
        );
        self.register_hit(rx, y, half_w, 60.0, Action::ReindexBooks);
        y += 74.0;

        stroke_rounded_rect(pixmap, margin, y, box_w, 60.0, 10.0, pal.hairline, 2.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            "Export all highlights, notes & Topics to Markdown on USB",
            21.0,
            margin + 20.0,
            y + 38.0,
            pal.ink,
        );
        self.register_hit(margin, y, box_w, 60.0, Action::ExportMarkdown);
        y += 88.0;
        draw_hline(pixmap, margin, y, w - margin, pal.hairline, 1.5);
        y += 40.0;

        // Section 4: System & Safe Revert
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "System",
            24.0,
            margin,
            y,
            pal.ink,
        );
        y += 34.0;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Ruelle OS v{}  ·  Universal Kobo Kiosk (Reversible)",
                env!("CARGO_PKG_VERSION")
            ),
            21.0,
            margin,
            y,
            pal.muted,
        );
        y += 28.0;

        if self.state.revert_confirmation_armed {
            fill_rounded_rect(pixmap, margin, y, box_w, 68.0, 10.0, pal.danger);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Tap again to confirm: Return to stock Kobo Nickel",
                22.0,
                w / 2.0,
                y + 42.0,
                Color::WHITE,
            );
            self.register_hit(margin, y, box_w, 68.0, Action::ConfirmRevertToNickel);
        } else {
            stroke_rounded_rect(pixmap, margin, y, box_w, 68.0, 10.0, pal.ink, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Return to Kobo Nickel (safe, reversible)",
                22.0,
                w / 2.0,
                y + 42.0,
                pal.ink,
            );
            self.register_hit(margin, y, box_w, 68.0, Action::ArmRevertToNickel);
        }

        draw_text(
            pixmap,
            &self.fonts.sans,
            "Wi-Fi stays powered off outside Sync, Pairing & Wi-Fi settings.",
            20.0,
            margin,
            h - 38.0,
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
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);

        draw_text(
            pixmap,
            &self.fonts.serif,
            title,
            44.0,
            margin,
            72.0,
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
            let bw = measure_text(&self.fonts.sans_bold, lbl, 21.0) + 28.0;
            rx -= bw;
            if active {
                fill_rounded_rect(pixmap, rx, 32.0, bw, 46.0, 10.0, pal.accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    lbl,
                    21.0,
                    rx + bw / 2.0,
                    62.0,
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(pixmap, rx, 32.0, bw, 46.0, 10.0, pal.hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    lbl,
                    21.0,
                    rx + bw / 2.0,
                    62.0,
                    pal.ink,
                );
            }
            self.register_hit(rx, 32.0, bw, 46.0, act);
            rx -= 10.0;
        }

        draw_hline(pixmap, margin, 102.0, w - margin, pal.hairline, 1.5);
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
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);
        let btn_w = 132.0;
        let btn_h = 46.0;

        if page_idx > 0 {
            stroke_rounded_rect(pixmap, margin, y, btn_w, btn_h, 10.0, pal.ink, 1.5);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "< Prev",
                21.0,
                margin + btn_w / 2.0,
                y + 30.0,
                pal.ink,
            );
            self.register_hit(margin, y, btn_w, btn_h, prev_act);
        }

        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            &format!("Page {} of {}", page_idx + 1, total_pages),
            21.0,
            w / 2.0,
            y + 30.0,
            pal.muted,
        );

        if page_idx + 1 < total_pages {
            let nx = w - margin - btn_w;
            stroke_rounded_rect(pixmap, nx, y, btn_w, btn_h, 10.0, pal.ink, 1.5);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Next >",
                21.0,
                nx + btn_w / 2.0,
                y + 30.0,
                pal.ink,
            );
            self.register_hit(nx, y, btn_w, btn_h, next_act);
        }
    }

    fn draw_status_banner(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let Some(msg) = self.state.status_banner.clone() else {
            return;
        };
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let pal = Palette::for_display(is_color);
        let bw = w - margin * 2.0;
        let by = h - 122.0;

        fill_rounded_rect(pixmap, margin, by, bw, 54.0, 10.0, pal.surface_tint);
        stroke_rounded_rect(pixmap, margin, by, bw, 54.0, 10.0, pal.accent, 2.0);
        let trunc = truncate_to_width(&self.fonts.sans_bold, &msg, 20.0, bw - 84.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &trunc,
            20.0,
            margin + 18.0,
            by + 34.0,
            pal.accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "×",
            26.0,
            margin + bw - 32.0,
            by + 36.0,
            pal.accent,
        );
        self.register_hit(margin, by, bw, 54.0, Action::DismissStatusBanner);
    }

    fn draw_eink_keyboard(
        &mut self,
        pixmap: &mut Pixmap,
        top_y: f32,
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
        draw_hline(pixmap, 0.0, top_y, w, pal.ink, 2.0);

        let rows: [&str; 3] = if self.state.kbd_symbols {
            ["1234567890", "-/:;()\"'@", ".,?![]_+="]
        } else if self.state.kbd_shift {
            ["QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"]
        } else {
            ["qwertyuiop", "asdfghjkl", "zxcvbnm"]
        };

        let pad = 16.0;
        let gap = 8.0;
        let key_h = 74.0;

        for (r_idx, row) in rows.iter().enumerate() {
            let count = row.chars().count() as f32;
            let row_inset = pad
                + if self.state.kbd_symbols {
                    0.0
                } else {
                    (r_idx as f32) * 24.0
                };
            let avail = w - row_inset * 2.0;
            let key_w = (avail - gap * (count - 1.0)) / count;
            let y = top_y + 18.0 + (r_idx as f32) * (key_h + 12.0);

            for (c_idx, ch) in row.chars().enumerate() {
                let x = row_inset + (c_idx as f32) * (key_w + gap);
                fill_rounded_rect(pixmap, x, y, key_w, key_h, 8.0, Color::WHITE);
                stroke_rounded_rect(pixmap, x, y, key_w, key_h, 8.0, pal.hairline, 1.5);
                let label = ch.to_string();
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &label,
                    26.0,
                    x + key_w / 2.0,
                    y + 47.0,
                    pal.ink,
                );
                self.register_hit(x, y, key_w, key_h, Action::KeyChar(ch));
            }
        }

        // Bottom utility row: Shift | 123/ABC | [optional [[Topic] | Space | Bksp
        let y = top_y + 18.0 + 3.0 * (key_h + 12.0);
        let mut x = pad;

        if !self.state.kbd_symbols {
            let sh_w = 104.0;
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
            fill_rounded_rect(pixmap, x, y, sh_w, key_h, 8.0, sh_bg);
            stroke_rounded_rect(pixmap, x, y, sh_w, key_h, 8.0, pal.hairline, 1.5);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Shift",
                20.0,
                x + sh_w / 2.0,
                y + 45.0,
                sh_fg,
            );
            self.register_hit(x, y, sh_w, key_h, Action::ToggleShift);
            x += sh_w + gap;
        }

        let sym_w = 96.0;
        let sym_lbl = if self.state.kbd_symbols { "ABC" } else { "123" };
        fill_rounded_rect(pixmap, x, y, sym_w, key_h, 8.0, Color::WHITE);
        stroke_rounded_rect(pixmap, x, y, sym_w, key_h, 8.0, pal.hairline, 1.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            sym_lbl,
            21.0,
            x + sym_w / 2.0,
            y + 45.0,
            pal.ink,
        );
        self.register_hit(x, y, sym_w, key_h, Action::ToggleSymbols);
        x += sym_w + gap;

        if show_wikilink_key {
            let wk_w = 128.0;
            fill_rounded_rect(pixmap, x, y, wk_w, key_h, 8.0, pal.accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "[[Topic",
                21.0,
                x + wk_w / 2.0,
                y + 45.0,
                Color::WHITE,
            );
            self.register_hit(x, y, wk_w, key_h, Action::KeyWikilinkPrefix);
            x += wk_w + gap;
        }

        let bk_w = 124.0;
        let space_w = (w - pad - bk_w - gap - x).max(120.0);
        fill_rounded_rect(pixmap, x, y, space_w, key_h, 8.0, Color::WHITE);
        stroke_rounded_rect(pixmap, x, y, space_w, key_h, 8.0, pal.hairline, 1.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "space",
            22.0,
            x + space_w / 2.0,
            y + 45.0,
            pal.ink,
        );
        self.register_hit(x, y, space_w, key_h, Action::KeyChar(' '));

        let bk_x = w - pad - bk_w;
        fill_rounded_rect(pixmap, bk_x, y, bk_w, key_h, 8.0, Color::WHITE);
        stroke_rounded_rect(pixmap, bk_x, y, bk_w, key_h, 8.0, pal.ink, 1.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Bksp",
            22.0,
            bk_x + bk_w / 2.0,
            y + 45.0,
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
}
