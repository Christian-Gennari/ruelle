//! Ruelle OS e-ink UI shell.
//!
//! Pure-Rust vector + typography renderer (`tiny-skia` + `ab_glyph`) that runs
//! identically against `ruelle-sim` on Linux and against real Kobo framebuffers.
//! Zero network I/O lives in this crate (all sync happens via `ruelled`).

pub mod draw;

pub use draw::{draw_ruelle_mark, FontPack};

use draw::{
    draw_highlight_line, draw_hline, draw_text, draw_text_centered, fill_rect, fill_rounded_rect,
    measure_text, pen_swatch_color, stroke_rounded_rect, wrap_text,
};
use ruelle_core::reader::Typeface;
use ruelle_core::{AppState, LibraryFilter, Screen};
use ruelle_platform::{Display, HardwareButton, InputEvent, Rect, RefreshMode};
use ruelle_protocol::{normalize_topic_name, HighlightColour};
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenLibrary,
    OpenTopics,
    OpenTopicDetail(String),
    OpenSync,
    OpenSettings,
    OpenBook(usize),
    SetLibraryFilter(LibraryFilter),
    FilterKind(Option<usize>),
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
    SelectPen(HighlightColour),
    DeleteActiveHighlight,
    OpenTopicPicker,
    ToggleTopicOnActive(String),
    CreateSearchedTopic(Option<String>),
    CloseTopicPicker,
    OpenNoteComposer,
    KeyChar(char),
    KeyBackspace,
    KeyWikilinkPrefix,
    InsertWikilink(String),
    CommitNote,
    CancelNote,
    JumpToRemoteProgress,
    ToggleAutoSyncProgress,
    FrontlightDelta(i8),
    WarmthDelta(i8),
    ExportMarkdown,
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
/// (e.g., asking `ruelled` over local IPC to run sync, export Markdown, or
/// revert safely to stock Kobo Nickel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellSignal {
    RequestSync,
    RequestExportMarkdown,
    RequestRevertToNickel,
    FrontlightChanged { brightness: u8, warmth: u8 },
}

pub struct Shell {
    pub state: AppState,
    fonts: FontPack,
    hit_zones: Vec<HitZone>,
    pending_signals: Vec<ShellSignal>,
    partial_count: u32,
}

impl Shell {
    pub fn new(state: AppState, fonts: FontPack) -> Self {
        Self {
            state,
            fonts,
            hit_zones: Vec::new(),
            pending_signals: Vec::new(),
            partial_count: 0,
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

        match self.state.screen {
            Screen::FirstRun => self.draw_first_run(&mut pixmap, spec.is_color),
            Screen::Library => self.draw_library(&mut pixmap, spec.is_color),
            Screen::Topics => self.draw_topics(&mut pixmap, spec.is_color),
            Screen::TopicDetail => self.draw_topic_detail(&mut pixmap, spec.is_color),
            Screen::Reader => self.draw_reader(&mut pixmap, spec.is_color),
            Screen::TopicPicker => self.draw_topic_picker(&mut pixmap, spec.is_color),
            Screen::NoteComposer => self.draw_note_composer(&mut pixmap, spec.is_color),
            Screen::Sync => self.draw_sync(&mut pixmap, spec.is_color),
            Screen::Settings => self.draw_settings(&mut pixmap, spec.is_color),
        }

        display.pixels_mut().copy_from_slice(pixmap.data());
        display.flush(Rect::full(spec.width, spec.height), mode);
    }

    pub fn handle_input<D: Display>(&mut self, event: InputEvent, display: &mut D) -> bool {
        match event {
            InputEvent::TouchUp { x, y } => {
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
            InputEvent::ButtonPress(HardwareButton::PageNext) => {
                if self.state.screen == Screen::Reader {
                    self.apply_action(Action::NextPage, display);
                    return true;
                }
                false
            }
            InputEvent::ButtonPress(HardwareButton::PagePrev) => {
                if self.state.screen == Screen::Reader {
                    self.apply_action(Action::PrevPage, display);
                    return true;
                }
                false
            }
            InputEvent::KeyChar(ch) => {
                self.apply_action(Action::KeyChar(ch), display);
                true
            }
            _ => false,
        }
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
                self.state.annotation_sheet_open = false;
                if was_reader && self.state.auto_sync_progress && self.state.nostos_connected {
                    self.pending_signals.push(ShellSignal::RequestSync);
                }
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopics => {
                self.state.screen = Screen::Topics;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopicDetail(tid) => {
                self.state.selected_topic_id = Some(tid);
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
                self.render(display, RefreshMode::Partial);
            }
            Action::FilterKind(kind_idx) => {
                self.state.active_kind_filter =
                    kind_idx.and_then(|i| self.state.topic_kinds.get(i).map(|k| k.kind_id.clone()));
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
                if idx < self.state.highlights.len() {
                    self.state.active_highlight_index = Some(idx);
                    self.state.annotation_sheet_open = true;
                    self.state.highlights_panel_open = false;
                    self.state.reader_overlay_open = false;
                    self.render(display, RefreshMode::Partial);
                }
            }
            Action::SelectPen(colour) => {
                self.state.set_active_highlight_colour(colour);
                self.render(display, RefreshMode::Partial);
            }
            Action::DeleteActiveHighlight => {
                self.state.delete_active_highlight();
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopicPicker => {
                self.state.topic_search_query.clear();
                self.state.screen = Screen::TopicPicker;
                self.render(display, RefreshMode::Partial);
            }
            Action::ToggleTopicOnActive(tid) => {
                self.state.toggle_topic_on_active_highlight(&tid);
                self.render(display, RefreshMode::FastMono);
            }
            Action::CreateSearchedTopic(kind_id) => {
                let q = self.state.topic_search_query.trim().to_string();
                if !q.is_empty() {
                    let tid = self.state.ensure_topic(&q, kind_id);
                    self.state.toggle_topic_on_active_highlight(&tid);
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
                self.state.note_draft = self
                    .state
                    .active_highlight_index
                    .and_then(|i| self.state.highlights.get(i))
                    .map(|h| h.note.clone())
                    .unwrap_or_default();
                self.state.screen = Screen::NoteComposer;
                self.render(display, RefreshMode::Partial);
            }
            Action::KeyChar(ch) => {
                match self.state.screen {
                    Screen::NoteComposer => self.state.note_draft.push(ch),
                    Screen::TopicPicker => self.state.topic_search_query.push(ch),
                    _ => {}
                }
                self.render(display, RefreshMode::FastMono);
            }
            Action::KeyBackspace => {
                match self.state.screen {
                    Screen::NoteComposer => {
                        self.state.note_draft.pop();
                    }
                    Screen::TopicPicker => {
                        self.state.topic_search_query.pop();
                    }
                    _ => {}
                }
                self.render(display, RefreshMode::FastMono);
            }
            Action::KeyWikilinkPrefix => {
                if self.state.screen == Screen::NoteComposer {
                    self.state.note_draft.push_str("[[");
                    self.render(display, RefreshMode::FastMono);
                }
            }
            Action::InsertWikilink(name) => {
                self.state.insert_wikilink_completion(&name);
                self.render(display, RefreshMode::FastMono);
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
            Action::ToggleAutoSyncProgress => {
                self.state.auto_sync_progress = !self.state.auto_sync_progress;
                let _ = self.state.store.set_kv(
                    "auto_sync_progress",
                    if self.state.auto_sync_progress {
                        "1"
                    } else {
                        "0"
                    },
                );
                self.render(display, RefreshMode::FastMono);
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
                self.pending_signals
                    .push(ShellSignal::RequestExportMarkdown);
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
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(92, 88, 82, 255);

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
            ink,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Your Kobo, just for reading — built for Nostos.",
            27.0,
            w / 2.0,
            title_y + 52.0,
            muted,
        );

        let btn_w = (w * 0.68).round();
        let btn_h = 84.0;
        let btn_x = (w - btn_w) / 2.0;
        let primary_y = h * 0.62;

        let primary_fill = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };
        fill_rounded_rect(pixmap, btn_x, primary_y, btn_w, btn_h, 12.0, primary_fill);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Connect to Nostos",
            30.0,
            w / 2.0,
            primary_y + 53.0,
            Color::WHITE,
        );
        self.register_hit(btn_x, primary_y, btn_w, btn_h, Action::OpenLibrary);

        let secondary_y = primary_y + btn_h + 24.0;
        stroke_rounded_rect(pixmap, btn_x, secondary_y, btn_w, btn_h, 12.0, ink, 2.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Use Offline over USB",
            28.0,
            w / 2.0,
            secondary_y + 52.0,
            ink,
        );
        self.register_hit(btn_x, secondary_y, btn_w, btn_h, Action::OpenLibrary);

        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Highlights, margin notes, progress & Topics sync directly to Nostos.",
            22.0,
            w / 2.0,
            h - 72.0,
            muted,
        );
    }

    // =========================================================================
    // Screen 2: Library
    // =========================================================================
    fn draw_library(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        self.draw_top_bar(pixmap, "Library", is_color, false);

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
                fill_rounded_rect(pixmap, px, pill_y, pw, pill_h, 23.0, accent);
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
                stroke_rounded_rect(pixmap, px, pill_y, pw, pill_h, 23.0, hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    label,
                    22.0,
                    px + pw / 2.0,
                    pill_y + 30.0,
                    ink,
                );
            }
            self.register_hit(px, pill_y, pw, pill_h, Action::SetLibraryFilter(flt));
            px += pw + 12.0;
        }

        let mut y = 210.0;
        let row_h = 186.0;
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
                    b.total_pages,
                )
            })
            .collect();

        for (idx, title, author, percent, hl_count, remote_pct, _pages) in filtered {
            if y + row_h > h - 84.0 {
                break;
            }
            let cover_w = 100.0;
            let cover_h = 142.0;
            let cover_y = y + 14.0;
            let cover_fill = if is_color {
                match idx % 4 {
                    0 => Color::from_rgba8(36, 57, 78, 255),
                    1 => Color::from_rgba8(41, 62, 50, 255),
                    2 => Color::from_rgba8(125, 59, 37, 255),
                    _ => Color::from_rgba8(74, 70, 64, 255),
                }
            } else {
                Color::from_rgba8(236, 234, 230, 255)
            };
            fill_rounded_rect(pixmap, margin, cover_y, cover_w, cover_h, 6.0, cover_fill);
            stroke_rounded_rect(pixmap, margin, cover_y, cover_w, cover_h, 6.0, ink, 1.5);

            let monogram: String = title.chars().take(1).collect();
            let mono_color = if is_color { Color::WHITE } else { ink };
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
            draw_text(
                pixmap,
                &self.fonts.serif,
                &title,
                36.0,
                text_x,
                y + 52.0,
                ink,
            );
            draw_text(
                pixmap,
                &self.fonts.sans,
                &author,
                24.0,
                text_x,
                y + 88.0,
                muted,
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
            draw_text(
                pixmap,
                &self.fonts.sans,
                &meta,
                21.0,
                text_x,
                y + 124.0,
                muted,
            );

            let bar_w = content_w - cover_w - 30.0;
            let bar_y = y + 144.0;
            fill_rounded_rect(pixmap, text_x, bar_y, bar_w, 8.0, 4.0, hairline);
            let fill_w = (bar_w * (percent as f32 / 100.0)).max(6.0);
            fill_rounded_rect(pixmap, text_x, bar_y, fill_w, 8.0, 4.0, accent);

            draw_hline(pixmap, margin, y + row_h - 6.0, w - margin, hairline, 1.5);
            self.register_hit(margin, y, content_w, row_h - 8.0, Action::OpenBook(idx));
            y += row_h;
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
        draw_text(
            pixmap,
            &self.fonts.sans,
            &footer,
            21.0,
            margin,
            h - 38.0,
            muted,
        );
    }

    // =========================================================================
    // Screen 3: Topics Index
    // =========================================================================
    fn draw_topics(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        self.draw_top_bar(pixmap, "Topics", is_color, true);

        let mut pill_x = margin;
        let pill_y = 128.0;
        let pill_h = 46.0;
        let all_active = self.state.active_kind_filter.is_none();
        let all_w = 88.0;
        if all_active {
            fill_rounded_rect(pixmap, pill_x, pill_y, all_w, pill_h, 23.0, accent);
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
            stroke_rounded_rect(pixmap, pill_x, pill_y, all_w, pill_h, 23.0, ink, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                "All",
                22.0,
                pill_x + all_w / 2.0,
                pill_y + 30.0,
                ink,
            );
        }
        self.register_hit(pill_x, pill_y, all_w, pill_h, Action::FilterKind(None));
        pill_x += all_w + 12.0;

        let kind_pills: Vec<(usize, String, String)> = self
            .state
            .topic_kinds
            .iter()
            .enumerate()
            .map(|(i, k)| (i, k.kind_id.clone(), k.name.clone()))
            .collect();
        for (i, kid, kname) in kind_pills {
            let pw = measure_text(&self.fonts.sans, &kname, 22.0) + 34.0;
            if pill_x + pw > w - margin {
                break;
            }
            let active = self.state.active_kind_filter.as_deref() == Some(kid.as_str());
            if active {
                fill_rounded_rect(pixmap, pill_x, pill_y, pw, pill_h, 23.0, accent);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &kname,
                    22.0,
                    pill_x + pw / 2.0,
                    pill_y + 30.0,
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(pixmap, pill_x, pill_y, pw, pill_h, 23.0, hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    &kname,
                    22.0,
                    pill_x + pw / 2.0,
                    pill_y + 30.0,
                    ink,
                );
            }
            self.register_hit(pill_x, pill_y, pw, pill_h, Action::FilterKind(Some(i)));
            pill_x += pw + 12.0;
        }

        let mut y = 208.0;
        let card_w = w - margin * 2.0;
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

        for (tid, name, kind_label, desc, note_count) in topics {
            let row_h = if desc.is_some() { 146.0 } else { 104.0 };
            if y + row_h > h - 80.0 {
                break;
            }
            draw_text(
                pixmap,
                &self.fonts.serif,
                &name,
                36.0,
                margin,
                y + 42.0,
                ink,
            );
            if let Some(ref klabel) = kind_label {
                let badge_w = measure_text(&self.fonts.sans, klabel, 20.0) + 24.0;
                let badge_x = margin + measure_text(&self.fonts.serif, &name, 36.0) + 18.0;
                let badge_fill = if is_color {
                    Color::from_rgba8(233, 240, 246, 255)
                } else {
                    Color::from_rgba8(236, 234, 230, 255)
                };
                fill_rounded_rect(pixmap, badge_x, y + 14.0, badge_w, 34.0, 8.0, badge_fill);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    klabel,
                    20.0,
                    badge_x + badge_w / 2.0,
                    y + 37.0,
                    accent,
                );
            }

            let count_txt = if note_count == 1 {
                "1 note".to_string()
            } else {
                format!("{note_count} notes")
            };
            let cw = measure_text(&self.fonts.sans, &count_txt, 22.0);
            draw_text(
                pixmap,
                &self.fonts.sans,
                &count_txt,
                22.0,
                w - margin - cw,
                y + 40.0,
                muted,
            );

            if let Some(ref d) = desc {
                let wrapped = wrap_text(&self.fonts.sans, d, 22.0, card_w);
                if let Some(line) = wrapped.first() {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        22.0,
                        margin,
                        y + 84.0,
                        muted,
                    );
                }
            }

            draw_hline(pixmap, margin, y + row_h - 10.0, w - margin, hairline, 1.5);
            self.register_hit(
                margin,
                y,
                card_w,
                row_h - 10.0,
                Action::OpenTopicDetail(tid),
            );
            y += row_h;
        }

        draw_text(
            pixmap,
            &self.fonts.sans,
            "Synced with Nostos Topics  ·  Tap any topic to view its highlights & margin notes",
            21.0,
            margin,
            h - 38.0,
            muted,
        );
    }

    // =========================================================================
    // Screen 4: Topic Detail (all highlights & margin notes across books)
    // =========================================================================
    fn draw_topic_detail(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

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
            accent,
        );
        self.register_hit(margin - 8.0, 28.0, 140.0, 56.0, Action::OpenTopics);
        draw_text_centered(pixmap, &self.fonts.serif, &title, 40.0, w / 2.0, 68.0, ink);
        draw_hline(pixmap, margin, 102.0, w - margin, hairline, 1.5);

        let mut y = 136.0;
        if let Some(ref topic) = topic_opt {
            if let Some(kname) = self.state.kind_name(topic.kind_id.as_deref()) {
                let bw = measure_text(&self.fonts.sans_bold, kname, 20.0) + 28.0;
                fill_rounded_rect(
                    pixmap,
                    margin,
                    y,
                    bw,
                    36.0,
                    8.0,
                    Color::from_rgba8(233, 240, 246, 255),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    kname,
                    20.0,
                    margin + bw / 2.0,
                    y + 24.0,
                    accent,
                );
                y += 50.0;
            }
            if let Some(ref desc) = topic.description {
                for line in wrap_text(&self.fonts.sans, desc, 23.0, w - margin * 2.0) {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        23.0,
                        margin,
                        y + 20.0,
                        muted,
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

        let card_w = w - margin * 2.0;
        for (_idx, book_title, quote, note, pen) in matching {
            if y > h - 180.0 {
                break;
            }
            let quote_lines = wrap_text(
                &self.fonts.serif,
                &format!("\"{quote}\""),
                27.0,
                card_w - 44.0,
            );
            let note_lines = if note.is_empty() {
                vec![]
            } else {
                wrap_text(&self.fonts.sans, &note, 22.0, card_w - 44.0)
            };
            let card_h =
                68.0 + quote_lines.len() as f32 * 36.0 + note_lines.len() as f32 * 30.0 + 20.0;

            fill_rounded_rect(
                pixmap,
                margin,
                y,
                card_w,
                card_h,
                10.0,
                Color::from_rgba8(248, 247, 244, 255),
            );
            stroke_rounded_rect(pixmap, margin, y, card_w, card_h, 10.0, hairline, 1.5);
            // Pen stripe on left edge
            fill_rounded_rect(
                pixmap,
                margin + 4.0,
                y + 12.0,
                8.0,
                card_h - 24.0,
                4.0,
                pen_swatch_color(pen, is_color),
            );

            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &format!("{book_title}  ·  {}", pen.label()),
                20.0,
                margin + 26.0,
                y + 34.0,
                muted,
            );

            let mut cy = y + 72.0;
            for line in &quote_lines {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    27.0,
                    margin + 26.0,
                    cy,
                    ink,
                );
                cy += 36.0;
            }
            if !note_lines.is_empty() {
                cy += 6.0;
                for line in &note_lines {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        22.0,
                        margin + 26.0,
                        cy,
                        muted,
                    );
                    cy += 30.0;
                }
            }
            y += card_h + 20.0;
        }
    }

    // =========================================================================
    // Screen 5: Reader + Quiet Overlay + TOC + Typography + Annotation Sheet
    // =========================================================================
    fn draw_reader(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = self.state.typography.margin_px as f32;
        let ink = Color::from_rgba8(20, 19, 18, 255);
        let muted = Color::from_rgba8(102, 98, 92, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        let book = self.state.active_book().clone();
        let active_hl = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .filter(|hl| hl.book_id == book.id)
            .cloned();

        // Top quiet running header
        draw_text(
            pixmap,
            &self.fonts.sans,
            &book.title,
            20.0,
            margin,
            50.0,
            muted,
        );
        let ch_w = measure_text(&self.fonts.sans, &book.chapter_title, 20.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &book.chapter_title,
            20.0,
            w - margin - ch_w,
            50.0,
            muted,
        );
        draw_hline(pixmap, margin, 68.0, w - margin, hairline, 1.0);

        // Register reader tap zones (top 10% overlay, left 20% prev, right 70% next)
        self.register_hit(0.0, 0.0, w, h * 0.10, Action::ToggleReaderOverlay);
        self.register_hit(0.0, h * 0.10, w * 0.22, h * 0.55, Action::PrevPage);
        self.register_hit(w * 0.22, h * 0.10, w * 0.78, h * 0.55, Action::NextPage);

        // Body typography
        let body_font = match self.state.typography.typeface {
            Typeface::Serif => self.fonts.serif.clone(),
            Typeface::Sans => self.fonts.sans.clone(),
        };
        let font_size = self.state.typography.font_size_px;
        let line_h = font_size * self.state.typography.line_height;
        let max_w = w - margin * 2.0;
        let bottom_limit = if self.state.annotation_sheet_open {
            h - 460.0
        } else {
            h - 120.0
        };

        let mut y = 124.0;
        let paragraphs = book.paragraphs();
        for (p_idx, para) in paragraphs.iter().enumerate() {
            let lines = wrap_text(&body_font, para, font_size, max_w);
            let highlight_pen = self
                .state
                .highlights
                .iter()
                .find(|hl| hl.book_id == book.id && hl.paragraph_index == p_idx)
                .map(|hl| hl.colour);

            for (l_idx, line) in lines.iter().enumerate() {
                if y > bottom_limit {
                    break;
                }
                if let Some(pen) = highlight_pen {
                    if l_idx <= 2 {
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
                draw_text(pixmap, &body_font, line, font_size, margin, y, ink);
                y += line_h;
            }
            y += font_size * 0.52;
        }

        // Non-blocking remote Nostos progress sync banner (above footer when no sheet open)
        if !self.state.annotation_sheet_open {
            if let Some(remote_pct) = book.remote_percent {
                if remote_pct > book.percent {
                    let banner_y = h - 134.0;
                    let banner_w = w - margin * 2.0;
                    fill_rounded_rect(
                        pixmap,
                        margin,
                        banner_y,
                        banner_w,
                        54.0,
                        10.0,
                        Color::from_rgba8(242, 244, 247, 255),
                    );
                    stroke_rounded_rect(
                        pixmap, margin, banner_y, banner_w, 54.0, 10.0, accent, 1.5,
                    );
                    let msg = format!("Synced at {remote_pct}% on Nostos  —  Tap to jump");
                    draw_text(
                        pixmap,
                        &self.fonts.sans_bold,
                        &msg,
                        21.0,
                        margin + 20.0,
                        banner_y + 34.0,
                        accent,
                    );
                    self.register_hit(
                        margin,
                        banner_y,
                        banner_w,
                        54.0,
                        Action::JumpToRemoteProgress,
                    );
                }
            }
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
            muted,
        );

        // Optional Reader Top Overlay
        if self.state.reader_overlay_open {
            fill_rect(pixmap, 0.0, 0.0, w, 104.0, Color::WHITE);
            draw_hline(pixmap, 0.0, 104.0, w, ink, 2.0);
            let items = [
                ("< Library", Action::OpenLibrary),
                ("TOC", Action::ToggleToc),
                ("Highlights", Action::ToggleHighlightsPanel),
                ("Aa / Light", Action::ToggleTypography),
            ];
            let mut bx = margin;
            for (label, act) in items {
                let bw = measure_text(&self.fonts.sans_bold, label, 22.0) + 34.0;
                stroke_rounded_rect(pixmap, bx, 26.0, bw, 50.0, 10.0, accent, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    label,
                    22.0,
                    bx + bw / 2.0,
                    58.0,
                    accent,
                );
                self.register_hit(bx, 26.0, bw, 50.0, act);
                bx += bw + 14.0;
            }
        }

        // Optional Typography & Frontlight Sheet
        if self.state.typography_sheet_open {
            let sy = h - 340.0;
            fill_rect(pixmap, 0.0, sy, w, 340.0, Color::WHITE);
            draw_hline(pixmap, 0.0, sy, w, ink, 2.5);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Typography & Frontlight",
                26.0,
                margin,
                sy + 46.0,
                ink,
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
                stroke_rounded_rect(pixmap, cx, sy + 76.0, cw, 56.0, 10.0, ink, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    lbl,
                    22.0,
                    cx + cw / 2.0,
                    sy + 112.0,
                    ink,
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
                muted,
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
                stroke_rounded_rect(pixmap, lx, sy + 218.0, cw, 54.0, 10.0, hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    lbl,
                    21.0,
                    lx + cw / 2.0,
                    sy + 252.0,
                    ink,
                );
                self.register_hit(lx, sy + 218.0, cw, 54.0, act);
                lx += cw + 14.0;
            }
        }

        // Optional Table of Contents Drawer
        if self.state.toc_open {
            let ty = 106.0;
            let th = (h * 0.55).round();
            fill_rect(pixmap, margin, ty, w - margin * 2.0, th, Color::WHITE);
            stroke_rounded_rect(pixmap, margin, ty, w - margin * 2.0, th, 10.0, ink, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "Table of Contents",
                26.0,
                margin + 24.0,
                ty + 46.0,
                ink,
            );
            let mut cy = ty + 88.0;
            for entry in &book.document.toc {
                if cy > ty + th - 40.0 {
                    break;
                }
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &entry.title,
                    28.0,
                    margin + 24.0,
                    cy,
                    ink,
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
                draw_hline(pixmap, 0.0, sheet_y, w, ink, 2.5);

                // Row 1: Nostos Pen selector + Delete
                let mut pen_x = margin;
                let pen_y = sheet_y + 26.0;
                let pen_h = 54.0;
                for pen in HighlightColour::ALL {
                    let label = pen.label();
                    let pw = measure_text(&self.fonts.sans_bold, label, 22.0) + 52.0;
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
                        if selected { ink } else { hairline },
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
                        ink,
                    );
                    self.register_hit(pen_x, pen_y, pw, pen_h, Action::SelectPen(pen));
                    pen_x += pw + 12.0;
                }

                let del_w = 104.0;
                let del_x = w - margin - del_w;
                stroke_rounded_rect(pixmap, del_x, pen_y, del_w, pen_h, 27.0, hairline, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    "Delete",
                    21.0,
                    del_x + del_w / 2.0,
                    pen_y + 34.0,
                    muted,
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
                    muted,
                );
                chip_x += 92.0;

                for tid in &hl.topic_ids {
                    if let Some(tname) = self.state.topic_name(tid) {
                        let cw = measure_text(&self.fonts.sans, tname, 21.0) + 30.0;
                        if chip_x + cw > w - margin - 140.0 {
                            break;
                        }
                        let fill = if is_color {
                            Color::from_rgba8(233, 240, 246, 255)
                        } else {
                            Color::from_rgba8(238, 236, 232, 255)
                        };
                        fill_rounded_rect(pixmap, chip_x, chip_y, cw, chip_h, 10.0, fill);
                        stroke_rounded_rect(pixmap, chip_x, chip_y, cw, chip_h, 10.0, accent, 1.5);
                        draw_text_centered(
                            pixmap,
                            &self.fonts.sans,
                            tname,
                            21.0,
                            chip_x + cw / 2.0,
                            chip_y + 30.0,
                            accent,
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
                stroke_rounded_rect(pixmap, chip_x, chip_y, add_w, chip_h, 10.0, ink, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    "+ Topic",
                    21.0,
                    chip_x + add_w / 2.0,
                    chip_y + 30.0,
                    ink,
                );
                self.register_hit(chip_x, chip_y, add_w, chip_h, Action::OpenTopicPicker);

                // Row 3: Margin note preview (tap opens NoteComposer)
                let note_y = chip_y + 70.0;
                let note_h = 148.0;
                let note_w = w - margin * 2.0;
                fill_rounded_rect(
                    pixmap,
                    margin,
                    note_y,
                    note_w,
                    note_h,
                    12.0,
                    Color::from_rgba8(247, 246, 243, 255),
                );
                stroke_rounded_rect(pixmap, margin, note_y, note_w, note_h, 12.0, hairline, 2.0);
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "MARGIN NOTE  ·  Tap to edit (supports [[Topic]] links)",
                    18.0,
                    margin + 20.0,
                    note_y + 32.0,
                    muted,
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
                        ink,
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
                    muted,
                );
            }
        }
    }

    // =========================================================================
    // Screen 6: Topic Picker (FTS5 Prefix Search + Inline Create with Kind)
    // =========================================================================
    fn draw_topic_picker(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        draw_text(
            pixmap,
            &self.fonts.serif,
            "Attach Topics",
            42.0,
            margin,
            72.0,
            ink,
        );
        let done_w = 112.0;
        fill_rounded_rect(
            pixmap,
            w - margin - done_w,
            30.0,
            done_w,
            52.0,
            10.0,
            accent,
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
        draw_hline(pixmap, margin, 102.0, w - margin, hairline, 1.5);

        // Search input box
        let box_w = w - margin * 2.0;
        let box_y = 124.0;
        fill_rounded_rect(
            pixmap,
            margin,
            box_y,
            box_w,
            64.0,
            10.0,
            Color::from_rgba8(247, 246, 243, 255),
        );
        stroke_rounded_rect(pixmap, margin, box_y, box_w, 64.0, 10.0, accent, 2.0);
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
                muted
            } else {
                ink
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
            fill_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                122.0,
                12.0,
                Color::from_rgba8(240, 245, 249, 255),
            );
            stroke_rounded_rect(pixmap, margin, y, box_w, 122.0, 12.0, accent, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &format!("+ Create topic \"{}\"", query.trim()),
                25.0,
                margin + 20.0,
                y + 40.0,
                accent,
            );
            // One-tap TopicKind chips for creation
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
                stroke_rounded_rect(pixmap, kx, ky, kw, 40.0, 8.0, accent, 1.5);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    &kname,
                    20.0,
                    kx + kw / 2.0,
                    ky + 26.0,
                    accent,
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
                if checked { accent } else { muted },
            );
            draw_text(
                pixmap,
                &self.fonts.serif,
                &name,
                30.0,
                margin + 54.0,
                y + 44.0,
                ink,
            );
            if let Some(ref klabel) = kind_label {
                let bw = measure_text(&self.fonts.sans, klabel, 19.0) + 24.0;
                let bx = w - margin - bw;
                fill_rounded_rect(
                    pixmap,
                    bx,
                    y + 14.0,
                    bw,
                    34.0,
                    8.0,
                    Color::from_rgba8(236, 234, 230, 255),
                );
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans,
                    klabel,
                    19.0,
                    bx + bw / 2.0,
                    y + 37.0,
                    muted,
                );
            }
            draw_hline(pixmap, margin, y + 68.0, w - margin, hairline, 1.0);
            self.register_hit(margin, y, box_w, 68.0, Action::ToggleTopicOnActive(tid));
            y += 72.0;
        }

        self.draw_eink_keyboard(pixmap, kbd_top, is_color, false);
    }

    // =========================================================================
    // Screen 7: Margin Note Composer (with [[Topic]] Autocomplete + QWERTY)
    // =========================================================================
    fn draw_note_composer(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.065).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        draw_text(
            pixmap,
            &self.fonts.sans,
            "Cancel",
            24.0,
            margin,
            64.0,
            muted,
        );
        self.register_hit(margin - 8.0, 28.0, 120.0, 54.0, Action::CancelNote);

        draw_text_centered(
            pixmap,
            &self.fonts.serif,
            "Margin Note",
            38.0,
            w / 2.0,
            68.0,
            ink,
        );

        let done_w = 112.0;
        fill_rounded_rect(
            pixmap,
            w - margin - done_w,
            28.0,
            done_w,
            52.0,
            10.0,
            accent,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Done",
            22.0,
            w - margin - done_w / 2.0,
            62.0,
            Color::WHITE,
        );
        self.register_hit(w - margin - done_w, 28.0, done_w, 52.0, Action::CommitNote);
        draw_hline(pixmap, margin, 100.0, w - margin, hairline, 1.5);

        // Highlighted passage quote header
        let mut y = 128.0;
        let box_w = w - margin * 2.0;
        if let Some(hl) = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
        {
            fill_rounded_rect(
                pixmap,
                margin,
                y,
                box_w,
                114.0,
                10.0,
                Color::from_rgba8(248, 247, 244, 255),
            );
            fill_rounded_rect(
                pixmap,
                margin + 4.0,
                y + 12.0,
                8.0,
                90.0,
                4.0,
                pen_swatch_color(hl.colour, is_color),
            );
            let q_lines = wrap_text(
                &self.fonts.serif,
                &format!("\"{}\"", hl.selected_text),
                24.0,
                box_w - 40.0,
            );
            for (i, line) in q_lines.iter().take(2).enumerate() {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    24.0,
                    margin + 24.0,
                    y + 42.0 + i as f32 * 34.0,
                    muted,
                );
            }
            y += 136.0;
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
        stroke_rounded_rect(pixmap, margin, y, box_w, editor_h, 12.0, accent, 2.0);
        let text_with_cursor = format!("{}|", self.state.note_draft);
        let lines = wrap_text(&self.fonts.sans, &text_with_cursor, 28.0, box_w - 40.0);
        for (i, line) in lines.iter().enumerate() {
            let ly = y + 48.0 + i as f32 * 40.0;
            if ly > y + editor_h - 18.0 {
                break;
            }
            draw_text(pixmap, &self.fonts.sans, line, 28.0, margin + 20.0, ly, ink);
        }

        // Inline [[Topic]] autocomplete strip right above the keyboard!
        if let Some((prefix, suggestions)) = autocomplete {
            let sy = kbd_top - 72.0;
            fill_rect(
                pixmap,
                0.0,
                sy,
                w,
                72.0,
                Color::from_rgba8(240, 245, 249, 255),
            );
            draw_hline(pixmap, 0.0, sy, w, accent, 1.5);
            let mut sx = margin;
            let hdr = format!("[[{prefix}");
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &hdr,
                20.0,
                sx,
                sy + 44.0,
                accent,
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
                stroke_rounded_rect(pixmap, sx, sy + 14.0, cw, 44.0, 22.0, accent, 2.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &chip_label,
                    20.0,
                    sx + cw / 2.0,
                    sy + 42.0,
                    accent,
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
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        self.draw_top_bar(pixmap, "Sync", is_color, true);

        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &format!("Nostos Server: {}", self.state.nostos_server_url),
            24.0,
            margin,
            162.0,
            ink,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Last sync: {}  ·  Radio: {}",
                self.state.last_sync_label,
                if self.state.wifi_active {
                    "Wi-Fi ON"
                } else {
                    "Wi-Fi OFF (battery saver)"
                }
            ),
            22.0,
            margin,
            202.0,
            muted,
        );

        let mut y = 264.0;
        for step in &self.state.sync_steps {
            draw_text(
                pixmap,
                &self.fonts.sans,
                &format!("•  {step}"),
                24.0,
                margin,
                y,
                ink,
            );
            y += 46.0;
        }

        let btn_w = 240.0;
        let btn_y = h - 180.0;
        fill_rounded_rect(pixmap, margin, btn_y, btn_w, 72.0, 12.0, accent);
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
            hairline,
            2.0,
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Done",
            26.0,
            margin + btn_w + 110.0,
            btn_y + 45.0,
            ink,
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
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(96, 92, 86, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };
        let box_w = w - margin * 2.0;

        self.draw_top_bar(pixmap, "Settings", is_color, true);

        let mut y = 148.0;

        // Section 1: Nostos
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "NOSTOS",
            19.0,
            margin,
            y,
            muted,
        );
        y += 38.0;
        draw_text(
            pixmap,
            &self.fonts.serif,
            &format!("Paired: {}", self.state.nostos_server_url),
            29.0,
            margin,
            y,
            ink,
        );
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
            muted,
        );
        y += 50.0;

        // Auto progress sync toggle row
        let auto_lbl = if self.state.auto_sync_progress {
            "Auto-sync reading progress & highlights on close:  ON"
        } else {
            "Auto-sync reading progress & highlights on close:  OFF"
        };
        stroke_rounded_rect(pixmap, margin, y, box_w, 64.0, 10.0, accent, 2.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            auto_lbl,
            22.0,
            margin + 20.0,
            y + 40.0,
            accent,
        );
        self.register_hit(margin, y, box_w, 64.0, Action::ToggleAutoSyncProgress);
        y += 96.0;
        draw_hline(pixmap, margin, y, w - margin, hairline, 1.5);
        y += 40.0;

        // Section 2: Display & Frontlight
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "DISPLAY & FRONTLIGHT",
            19.0,
            margin,
            y,
            muted,
        );
        y += 38.0;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Frontlight {}%   ·   Warmth {}%   ·   Full refresh every {} pages",
                self.state.frontlight_percent,
                self.state.warmth_percent,
                self.state.typography.full_refresh_interval
            ),
            23.0,
            margin,
            y,
            ink,
        );
        y += 32.0;
        let light_btns = [
            ("Light -", Action::FrontlightDelta(-10)),
            ("Light +", Action::FrontlightDelta(10)),
            ("Warm -", Action::WarmthDelta(-10)),
            ("Warm +", Action::WarmthDelta(10)),
        ];
        let mut lx = margin;
        for (lbl, act) in light_btns {
            let cw = 152.0;
            stroke_rounded_rect(pixmap, lx, y, cw, 54.0, 10.0, hairline, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                lbl,
                21.0,
                lx + cw / 2.0,
                y + 34.0,
                ink,
            );
            self.register_hit(lx, y, cw, 54.0, act);
            lx += cw + 14.0;
        }
        y += 94.0;
        draw_hline(pixmap, margin, y, w - margin, hairline, 1.5);
        y += 40.0;

        // Section 3: Storage & USB
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "STORAGE & USB",
            19.0,
            margin,
            y,
            muted,
        );
        y += 30.0;
        stroke_rounded_rect(pixmap, margin, y, box_w, 66.0, 10.0, ink, 2.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Export all highlights, notes & Topics to Markdown on USB",
            22.0,
            margin + 20.0,
            y + 42.0,
            ink,
        );
        self.register_hit(margin, y, box_w, 66.0, Action::ExportMarkdown);
        y += 102.0;
        draw_hline(pixmap, margin, y, w - margin, hairline, 1.5);
        y += 40.0;

        // Section 4: System & Safe Revert
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "SYSTEM",
            19.0,
            margin,
            y,
            muted,
        );
        y += 34.0;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &format!(
                "Ruelle OS v{}  ·  Universal Kobo Kiosk (Reversible)",
                env!("CARGO_PKG_VERSION")
            ),
            22.0,
            margin,
            y,
            muted,
        );
        y += 34.0;

        if self.state.revert_confirmation_armed {
            fill_rounded_rect(pixmap, margin, y, box_w, 72.0, 10.0, ink);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Tap again to confirm: Return to stock Kobo Nickel",
                23.0,
                w / 2.0,
                y + 45.0,
                Color::WHITE,
            );
            self.register_hit(margin, y, box_w, 72.0, Action::ConfirmRevertToNickel);
        } else {
            stroke_rounded_rect(pixmap, margin, y, box_w, 72.0, 10.0, ink, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Return to Kobo Nickel (safe, reversible)",
                23.0,
                w / 2.0,
                y + 45.0,
                ink,
            );
            self.register_hit(margin, y, box_w, 72.0, Action::ArmRevertToNickel);
        }

        draw_text(
            pixmap,
            &self.fonts.sans,
            "Wi-Fi stays powered off outside Sync, Pairing & Wi-Fi settings.",
            20.0,
            margin,
            h - 38.0,
            muted,
        );
    }

    // =========================================================================
    // Shared Top Bar & E-Ink QWERTY Keyboard
    // =========================================================================
    fn draw_top_bar(&mut self, pixmap: &mut Pixmap, title: &str, is_color: bool, show_back: bool) {
        let w = pixmap.width() as f32;
        let margin = (w * 0.065).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let hairline = Color::from_rgba8(212, 208, 202, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        if show_back {
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "< Library",
                24.0,
                margin,
                64.0,
                accent,
            );
            self.register_hit(margin - 8.0, 26.0, 152.0, 56.0, Action::OpenLibrary);
            draw_text_centered(pixmap, &self.fonts.serif, title, 40.0, w / 2.0, 68.0, ink);
        } else {
            draw_text(pixmap, &self.fonts.serif, title, 44.0, margin, 72.0, ink);
        }

        // Right-aligned nav buttons: Topics · Sync · Settings
        let mut rx = w - margin;
        let nav_items = [
            ("Settings", Action::OpenSettings),
            ("Sync", Action::OpenSync),
            ("Topics", Action::OpenTopics),
        ];
        for (lbl, act) in nav_items {
            let bw = measure_text(&self.fonts.sans_bold, lbl, 21.0) + 28.0;
            rx -= bw;
            stroke_rounded_rect(pixmap, rx, 32.0, bw, 46.0, 10.0, hairline, 2.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                lbl,
                21.0,
                rx + bw / 2.0,
                62.0,
                ink,
            );
            self.register_hit(rx, 32.0, bw, 46.0, act);
            rx -= 10.0;
        }

        draw_hline(pixmap, margin, 102.0, w - margin, hairline, 1.5);
    }

    fn draw_eink_keyboard(
        &mut self,
        pixmap: &mut Pixmap,
        top_y: f32,
        is_color: bool,
        show_wikilink_key: bool,
    ) {
        let w = pixmap.width() as f32;
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let hairline = Color::from_rgba8(190, 186, 180, 255);
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };

        fill_rect(
            pixmap,
            0.0,
            top_y,
            w,
            pixmap.height() as f32 - top_y,
            Color::from_rgba8(239, 238, 235, 255),
        );
        draw_hline(pixmap, 0.0, top_y, w, ink, 2.0);

        let rows = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
        let pad = 16.0;
        let gap = 8.0;
        let key_h = 74.0;

        for (r_idx, row) in rows.iter().enumerate() {
            let count = row.len() as f32;
            let row_inset = pad + (r_idx as f32) * 28.0;
            let avail = w - row_inset * 2.0;
            let key_w = (avail - gap * (count - 1.0)) / count;
            let y = top_y + 18.0 + (r_idx as f32) * (key_h + 12.0);

            for (c_idx, ch) in row.chars().enumerate() {
                let x = row_inset + (c_idx as f32) * (key_w + gap);
                fill_rounded_rect(pixmap, x, y, key_w, key_h, 8.0, Color::WHITE);
                stroke_rounded_rect(pixmap, x, y, key_w, key_h, 8.0, hairline, 1.5);
                let label = ch.to_string();
                draw_text_centered(
                    pixmap,
                    &self.fonts.sans_bold,
                    &label,
                    26.0,
                    x + key_w / 2.0,
                    y + 47.0,
                    ink,
                );
                self.register_hit(x, y, key_w, key_h, Action::KeyChar(ch));
            }
        }

        // Bottom utility row: [[ | Space | Backspace
        let y = top_y + 18.0 + 3.0 * (key_h + 12.0);
        let mut x = pad;
        if show_wikilink_key {
            let wk_w = 136.0;
            fill_rounded_rect(pixmap, x, y, wk_w, key_h, 8.0, accent);
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "[[Topic",
                22.0,
                x + wk_w / 2.0,
                y + 45.0,
                Color::WHITE,
            );
            self.register_hit(x, y, wk_w, key_h, Action::KeyWikilinkPrefix);
            x += wk_w + gap;
        }

        let bk_w = 148.0;
        let space_w = (w - pad - bk_w - gap - x).max(160.0);
        fill_rounded_rect(pixmap, x, y, space_w, key_h, 8.0, Color::WHITE);
        stroke_rounded_rect(pixmap, x, y, space_w, key_h, 8.0, hairline, 1.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "space",
            22.0,
            x + space_w / 2.0,
            y + 45.0,
            ink,
        );
        self.register_hit(x, y, space_w, key_h, Action::KeyChar(' '));

        let bk_x = w - pad - bk_w;
        fill_rounded_rect(pixmap, bk_x, y, bk_w, key_h, 8.0, Color::WHITE);
        stroke_rounded_rect(pixmap, bk_x, y, bk_w, key_h, 8.0, ink, 1.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "Bksp",
            22.0,
            bk_x + bk_w / 2.0,
            y + 45.0,
            ink,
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
