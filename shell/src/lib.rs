//! `ruelle-shell` — calm, direct-framebuffer e-ink UI shell for Kobo devices.
//!
//! Renders strictly through `ruelle_platform::Display` using pure-Rust 2D
//! vector drawing (`tiny-skia`) and glyph rasterization (`ab_glyph`), so the
//! exact same rendering code runs in `ruelle-sim` and on ARMv7 Kobo hardware.

use std::fs;
use std::path::PathBuf;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use ruelle_core::{AppState, Screen};
use ruelle_platform::{Display, HardwareButton, InputEvent, Rect, RefreshMode};
use ruelle_protocol::HighlightColour;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub struct FontPack {
    pub serif: FontArc,
    pub sans: FontArc,
    pub sans_bold: FontArc,
}

impl FontPack {
    /// Load editorial serif + clean UI sans fonts from env overrides or standard
    /// Linux/Kobo system paths.
    pub fn load_default() -> Result<Self, String> {
        let serif_candidates = [
            std::env::var("RUELLE_SERIF_FONT").ok(),
            Some("/usr/share/fonts/opentype/ebgaramond/EBGaramond12-Regular.otf".into()),
            Some("/usr/share/fonts/truetype/ebgaramond/EBGaramond12-Regular.ttf".into()),
            Some("/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf".into()),
        ];
        let sans_candidates = [
            std::env::var("RUELLE_SANS_FONT").ok(),
            Some("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into()),
        ];
        let sans_bold_candidates = [
            std::env::var("RUELLE_SANS_BOLD_FONT").ok(),
            Some("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".into()),
        ];

        let serif = load_first_font(&serif_candidates, "serif")?;
        let sans = load_first_font(&sans_candidates, "sans")?;
        let sans_bold =
            load_first_font(&sans_bold_candidates, "sans-bold").unwrap_or_else(|_| sans.clone());

        Ok(Self {
            serif,
            sans,
            sans_bold,
        })
    }
}

fn load_first_font(candidates: &[Option<String>], role: &str) -> Result<FontArc, String> {
    for path in candidates.iter().flatten() {
        let pb = PathBuf::from(path);
        if pb.is_file() {
            let bytes = fs::read(&pb)
                .map_err(|e| format!("failed reading {role} font {}: {e}", pb.display()))?;
            return FontArc::try_from_vec(bytes)
                .map_err(|_| format!("invalid {role} font data at {}", pb.display()));
        }
    }
    Err(format!("no {role} font found in system paths"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    OpenLibrary,
    OpenTopics,
    OpenBook(usize),
    SelectPen(HighlightColour),
    FilterKind(Option<usize>),
}

#[derive(Debug, Clone, Copy)]
struct HitZone {
    rect: Rect,
    action: Action,
}

pub struct Shell {
    pub state: AppState,
    fonts: FontPack,
    hit_zones: Vec<HitZone>,
}

impl Shell {
    pub fn new(state: AppState, fonts: FontPack) -> Self {
        Self {
            state,
            fonts,
            hit_zones: Vec::new(),
        }
    }

    pub fn render<D: Display>(&mut self, display: &mut D, mode: RefreshMode) {
        let spec = display.spec();
        let mut pixmap = Pixmap::new(spec.width, spec.height).expect("valid display dimensions");
        pixmap.fill(Color::WHITE);

        self.hit_zones.clear();

        match self.state.screen {
            Screen::FirstRun => self.draw_first_run(&mut pixmap, spec.is_color),
            Screen::Library => self.draw_library(&mut pixmap, spec.is_color),
            Screen::Topics => self.draw_topics(&mut pixmap, spec.is_color),
            Screen::Reader => self.draw_reader(&mut pixmap, spec.is_color),
        }

        let dst = display.pixels_mut();
        dst.copy_from_slice(pixmap.data());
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
                    .map(|z| z.action);
                if let Some(action) = hit {
                    self.apply_action(action, display);
                    return true;
                }
                false
            }
            InputEvent::ButtonPress(HardwareButton::PageNext) => {
                if self.state.screen == Screen::Reader {
                    let book = &mut self.state.books[self.state.active_book_index];
                    if book.current_page < book.total_pages {
                        book.current_page += 1;
                    }
                    self.render(display, RefreshMode::Partial);
                    return true;
                }
                false
            }
            InputEvent::ButtonPress(HardwareButton::PagePrev) => {
                if self.state.screen == Screen::Reader {
                    let book = &mut self.state.books[self.state.active_book_index];
                    if book.current_page > 1 {
                        book.current_page -= 1;
                    }
                    self.render(display, RefreshMode::Partial);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Expose a named target center for scripted simulator tests.
    pub fn hit_center(&self, target: Action) -> Option<(i32, i32)> {
        self.hit_zones.iter().find(|z| z.action == target).map(|z| {
            (
                (z.rect.x + z.rect.width / 2) as i32,
                (z.rect.y + z.rect.height / 2) as i32,
            )
        })
    }

    fn apply_action<D: Display>(&mut self, action: Action, display: &mut D) {
        match action {
            Action::OpenLibrary => {
                self.state.screen = Screen::Library;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenTopics => {
                self.state.screen = Screen::Topics;
                self.render(display, RefreshMode::Partial);
            }
            Action::OpenBook(idx) => {
                if idx < self.state.books.len() {
                    self.state.active_book_index = idx;
                    self.state.screen = Screen::Reader;
                    self.render(display, RefreshMode::Full);
                }
            }
            Action::SelectPen(colour) => {
                self.state.set_active_highlight_colour(colour);
                self.render(display, RefreshMode::Partial);
            }
            Action::FilterKind(kind_idx) => {
                self.state.active_kind_filter =
                    kind_idx.and_then(|i| self.state.topic_kinds.get(i).map(|k| k.kind_id.clone()));
                self.render(display, RefreshMode::Partial);
            }
        }
    }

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

        // Primary CTA: Connect to Nostos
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
            28.0,
            w / 2.0,
            primary_y + 52.0,
            Color::WHITE,
        );
        self.hit_zones.push(HitZone {
            rect: Rect {
                x: btn_x as u32,
                y: primary_y as u32,
                width: btn_w as u32,
                height: btn_h as u32,
            },
            action: Action::OpenLibrary,
        });

        // Secondary CTA: Use Offline over USB
        let secondary_y = primary_y + btn_h + 24.0;
        stroke_rounded_rect(pixmap, btn_x, secondary_y, btn_w, btn_h, 12.0, ink, 2.5);
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Use Offline over USB",
            27.0,
            w / 2.0,
            secondary_y + 52.0,
            ink,
        );
        self.hit_zones.push(HitZone {
            rect: Rect {
                x: btn_x as u32,
                y: secondary_y as u32,
                width: btn_w as u32,
                height: btn_h as u32,
            },
            action: Action::OpenLibrary,
        });

        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            "Wi-Fi stays off until you ask to sync.",
            22.0,
            w / 2.0,
            h - 84.0,
            muted,
        );
    }

    fn draw_library(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.08).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(95, 92, 86, 255);
        let rule = Color::from_rgba8(180, 176, 170, 255);

        self.draw_top_bar(pixmap, "Library", margin, is_color);

        let mut y = 168.0;
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "CURRENTLY READING",
            20.0,
            margin,
            y,
            muted,
        );
        y += 28.0;

        let books_snapshot: Vec<_> = self
            .state
            .books
            .iter()
            .enumerate()
            .map(|(idx, b)| {
                (
                    idx,
                    b.title.clone(),
                    b.author.clone(),
                    b.percent,
                    self.state.highlights_for_book(&b.id),
                )
            })
            .collect();

        for (idx, title, author, percent, hl_count) in books_snapshot {
            let row_h = if idx == 0 { 196.0 } else { 154.0 };
            let card_w = w - 2.0 * margin;

            if idx == 0 {
                let fill = Color::from_rgba8(244, 242, 238, 255);
                fill_rounded_rect(pixmap, margin, y, card_w, row_h, 10.0, fill);
                stroke_rounded_rect(pixmap, margin, y, card_w, row_h, 10.0, ink, 2.0);
            } else {
                draw_hline(pixmap, margin, y + row_h, w - margin, rule, 1.5);
            }

            let inner_x = margin + if idx == 0 { 28.0 } else { 4.0 };
            let title_size = if idx == 0 { 42.0 } else { 34.0 };
            draw_text(
                pixmap,
                &self.fonts.serif,
                &title,
                title_size,
                inner_x,
                y + if idx == 0 { 64.0 } else { 52.0 },
                ink,
            );
            draw_text(
                pixmap,
                &self.fonts.sans,
                &author,
                24.0,
                inner_x,
                y + if idx == 0 { 104.0 } else { 88.0 },
                muted,
            );

            // Progress bar + metadata
            let bar_y = y + if idx == 0 { 142.0 } else { 118.0 };
            let bar_w = (card_w * 0.48).round();
            fill_rounded_rect(
                pixmap,
                inner_x,
                bar_y,
                bar_w,
                8.0,
                4.0,
                Color::from_rgba8(216, 213, 208, 255),
            );
            let fill_w = (bar_w * (percent as f32 / 100.0)).max(8.0);
            let bar_color = if is_color {
                Color::from_rgba8(36, 57, 78, 255)
            } else {
                ink
            };
            fill_rounded_rect(pixmap, inner_x, bar_y, fill_w, 8.0, 4.0, bar_color);

            let hl_word = if hl_count == 1 {
                "highlight"
            } else {
                "highlights"
            };
            let meta = format!("{percent}%  ·  {hl_count} {hl_word}");
            draw_text(
                pixmap,
                &self.fonts.sans,
                &meta,
                21.0,
                inner_x + bar_w + 22.0,
                bar_y + 11.0,
                muted,
            );

            self.hit_zones.push(HitZone {
                rect: Rect {
                    x: margin as u32,
                    y: y as u32,
                    width: card_w as u32,
                    height: row_h as u32,
                },
                action: Action::OpenBook(idx),
            });

            y += row_h + if idx == 0 { 36.0 } else { 8.0 };
            if idx == 0 {
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "ALL BOOKS",
                    20.0,
                    margin,
                    y,
                    muted,
                );
                y += 22.0;
            }
            if y > h - 220.0 {
                break;
            }
        }

        self.draw_bottom_nav(pixmap, Screen::Library, margin);
    }

    fn draw_topics(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.08).round();
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(95, 92, 86, 255);
        let rule = Color::from_rgba8(185, 181, 175, 255);

        self.draw_top_bar(pixmap, "Topics", margin, is_color);

        // Kind filter pill row (Nostos TopicKind parity)
        let pill_y = 148.0;
        let pill_h = 48.0;
        let mut px = margin;
        let mut kind_pills: Vec<(String, Option<usize>)> = vec![("All".into(), None)];
        for (i, k) in self.state.topic_kinds.iter().take(5).enumerate() {
            kind_pills.push((k.name.clone(), Some(i)));
        }

        for (label, kind_opt) in kind_pills {
            let active = match (kind_opt, &self.state.active_kind_filter) {
                (None, None) => true,
                (Some(i), Some(active_id)) => self
                    .state
                    .topic_kinds
                    .get(i)
                    .is_some_and(|k| &k.kind_id == active_id),
                _ => false,
            };
            let tw = measure_text(&self.fonts.sans, &label, 22.0);
            let pw = tw + 36.0;
            if px + pw > w - margin {
                break;
            }
            if active {
                let bg = if is_color {
                    Color::from_rgba8(36, 57, 78, 255)
                } else {
                    ink
                };
                fill_rounded_rect(pixmap, px, pill_y, pw, pill_h, 24.0, bg);
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    &label,
                    22.0,
                    px + 18.0,
                    pill_y + 31.0,
                    Color::WHITE,
                );
            } else {
                stroke_rounded_rect(pixmap, px, pill_y, pw, pill_h, 24.0, rule, 2.0);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &label,
                    22.0,
                    px + 18.0,
                    pill_y + 31.0,
                    ink,
                );
            }
            self.hit_zones.push(HitZone {
                rect: Rect {
                    x: px as u32,
                    y: pill_y as u32,
                    width: pw as u32,
                    height: pill_h as u32,
                },
                action: Action::FilterKind(kind_opt),
            });
            px += pw + 12.0;
        }

        let mut y = 234.0;
        let rows: Vec<_> = self
            .state
            .filtered_topics("")
            .into_iter()
            .map(|t| {
                (
                    t.name.clone(),
                    self.state
                        .kind_name(t.kind_id.as_deref())
                        .unwrap_or("Topic")
                        .to_string(),
                    t.description.clone(),
                    self.state.highlights_for_topic(&t.id),
                )
            })
            .collect();

        for (name, kind_label, desc, count) in rows {
            let row_h = if desc.is_some() { 154.0 } else { 108.0 };
            draw_text(
                pixmap,
                &self.fonts.serif,
                &name,
                36.0,
                margin,
                y + 44.0,
                ink,
            );

            // Kind badge on right
            let note_word = if count == 1 { "note" } else { "notes" };
            let badge_text = format!("{kind_label}  ·  {count} {note_word}");
            let bw = measure_text(&self.fonts.sans, &badge_text, 21.0);
            draw_text(
                pixmap,
                &self.fonts.sans,
                &badge_text,
                21.0,
                w - margin - bw,
                y + 40.0,
                muted,
            );

            if let Some(d) = desc {
                let lines = wrap_text(&self.fonts.sans, &d, 23.0, w - 2.0 * margin);
                for (li, line) in lines.iter().take(2).enumerate() {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        line,
                        23.0,
                        margin,
                        y + 84.0 + li as f32 * 30.0,
                        muted,
                    );
                }
            }

            draw_hline(pixmap, margin, y + row_h, w - margin, rule, 1.5);
            y += row_h + 12.0;
            if y > h - 180.0 {
                break;
            }
        }

        self.draw_bottom_nav(pixmap, Screen::Topics, margin);
    }

    fn draw_reader(&mut self, pixmap: &mut Pixmap, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = (w * 0.095).round();
        let text_w = w - 2.0 * margin;
        let ink = Color::from_rgba8(20, 19, 18, 255);
        let muted = Color::from_rgba8(95, 92, 86, 255);
        let rule = Color::from_rgba8(185, 181, 175, 255);

        let book = self.state.active_book().clone();
        let active_hl = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .filter(|hl| hl.book_id == book.id)
            .cloned();

        // Quiet header
        draw_text(
            pixmap,
            &self.fonts.sans,
            &book.chapter_title,
            21.0,
            margin,
            66.0,
            muted,
        );
        let page_str = format!("{} / {}", book.current_page, book.total_pages);
        let pw = measure_text(&self.fonts.sans, &page_str, 21.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &page_str,
            21.0,
            w - margin - pw,
            66.0,
            muted,
        );
        draw_hline(pixmap, margin, 86.0, w - margin, rule, 1.0);

        // Book body paragraphs
        let font_size = 33.0;
        let line_height = 48.0;
        let mut y = 148.0;

        for (p_idx, para) in book.paragraphs.iter().enumerate() {
            let highlighted_here = active_hl.as_ref().filter(|hl| hl.paragraph_index == p_idx);
            let lines = wrap_text(&self.fonts.serif, para, font_size, text_w);
            for line in &lines {
                if let Some(hl) = highlighted_here {
                    draw_highlight_line(
                        pixmap,
                        margin - 6.0,
                        y - font_size * 0.82,
                        text_w + 12.0,
                        font_size * 1.12,
                        hl.colour,
                        is_color,
                    );
                }
                draw_text(pixmap, &self.fonts.serif, line, font_size, margin, y, ink);
                y += line_height;
            }
            y += 24.0;
        }

        // Compact bottom Annotation Sheet (Highlight Pen + Nostos Topics + Margin Note)
        if let Some(hl) = active_hl {
            let sheet_h = 416.0;
            let sheet_y = h - sheet_h;
            fill_rect(
                pixmap,
                0.0,
                sheet_y,
                w,
                sheet_h,
                Color::from_rgba8(248, 246, 242, 255),
            );
            draw_hline(pixmap, 0.0, sheet_y, w, ink, 2.5);

            // Row 1: Nostos pen pills
            let row1_y = sheet_y + 34.0;
            let mut px = margin;
            for pen in HighlightColour::ALL {
                let label = pen.label();
                let bw = measure_text(&self.fonts.sans, label, 22.0) + 42.0;
                let bh = 48.0;
                let active = hl.colour == pen;
                if active {
                    let fill = pen_swatch_color(pen, is_color);
                    fill_rounded_rect(pixmap, px, row1_y, bw, bh, 24.0, fill);
                    stroke_rounded_rect(pixmap, px, row1_y, bw, bh, 24.0, ink, 2.5);
                    draw_text(
                        pixmap,
                        &self.fonts.sans_bold,
                        label,
                        22.0,
                        px + 21.0,
                        row1_y + 31.0,
                        ink,
                    );
                } else {
                    stroke_rounded_rect(pixmap, px, row1_y, bw, bh, 24.0, rule, 2.0);
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        label,
                        22.0,
                        px + 21.0,
                        row1_y + 31.0,
                        muted,
                    );
                }
                self.hit_zones.push(HitZone {
                    rect: Rect {
                        x: px as u32,
                        y: row1_y as u32,
                        width: bw as u32,
                        height: bh as u32,
                    },
                    action: Action::SelectPen(pen),
                });
                px += bw + 14.0;
            }

            let sync_tag = if hl.synced {
                "Synced"
            } else {
                "Queued for Nostos"
            };
            let sw = measure_text(&self.fonts.sans, sync_tag, 20.0);
            draw_text(
                pixmap,
                &self.fonts.sans,
                sync_tag,
                20.0,
                w - margin - sw,
                row1_y + 31.0,
                muted,
            );

            // Row 2: Nostos Topic chips attached to this highlight
            let row2_y = row1_y + 72.0;
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "TOPICS",
                18.0,
                margin,
                row2_y + 28.0,
                muted,
            );
            let mut tx = margin + 92.0;
            for tid in &hl.topic_ids {
                if let Some(tname) = self.state.topic_name(tid) {
                    let chip_w = measure_text(&self.fonts.sans, tname, 21.0) + 32.0;
                    if tx + chip_w > w - margin - 130.0 {
                        break;
                    }
                    let chip_fill = if is_color {
                        Color::from_rgba8(226, 234, 242, 255)
                    } else {
                        Color::from_rgba8(232, 230, 226, 255)
                    };
                    fill_rounded_rect(pixmap, tx, row2_y, chip_w, 42.0, 21.0, chip_fill);
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        tname,
                        21.0,
                        tx + 16.0,
                        row2_y + 28.0,
                        ink,
                    );
                    tx += chip_w + 10.0;
                }
            }
            let add_w = 112.0;
            stroke_rounded_rect(pixmap, tx, row2_y, add_w, 42.0, 21.0, ink, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "+ Topic",
                21.0,
                tx + 18.0,
                row2_y + 28.0,
                ink,
            );

            // Row 3: Margin note card
            let row3_y = row2_y + 66.0;
            let note_h = 156.0;
            fill_rounded_rect(pixmap, margin, row3_y, text_w, note_h, 10.0, Color::WHITE);
            stroke_rounded_rect(pixmap, margin, row3_y, text_w, note_h, 10.0, rule, 2.0);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                "MARGIN NOTE",
                17.0,
                margin + 22.0,
                row3_y + 34.0,
                muted,
            );
            let note_lines = wrap_text(&self.fonts.serif, &hl.note, 26.0, text_w - 44.0);
            for (li, line) in note_lines.iter().take(3).enumerate() {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    26.0,
                    margin + 22.0,
                    row3_y + 72.0 + li as f32 * 34.0,
                    ink,
                );
            }
        }
    }

    fn draw_top_bar(&self, pixmap: &mut Pixmap, title: &str, margin: f32, is_color: bool) {
        let w = pixmap.width() as f32;
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(95, 92, 86, 255);
        let rule = Color::from_rgba8(190, 186, 180, 255);

        draw_text(pixmap, &self.fonts.serif, title, 48.0, margin, 82.0, ink);

        let pending = self.state.pending_sync_count();
        let sync_label = if pending > 0 {
            format!("Sync · {pending}")
        } else {
            "Sync".to_string()
        };
        let batt_label = format!("{}%", self.state.battery_percent);
        let batt_w = measure_text(&self.fonts.sans, &batt_label, 22.0);
        let sync_w = measure_text(&self.fonts.sans_bold, &sync_label, 22.0) + 32.0;

        let batt_x = w - margin - batt_w;
        let sync_x = batt_x - sync_w - 22.0;
        let pill_y = 48.0;

        let pill_stroke = if is_color && pending > 0 {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };
        stroke_rounded_rect(pixmap, sync_x, pill_y, sync_w, 44.0, 22.0, pill_stroke, 2.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            &sync_label,
            22.0,
            sync_x + 16.0,
            pill_y + 29.0,
            pill_stroke,
        );
        draw_text(
            pixmap,
            &self.fonts.sans,
            &batt_label,
            22.0,
            batt_x,
            pill_y + 29.0,
            muted,
        );

        draw_hline(pixmap, margin, 114.0, w - margin, rule, 1.5);
    }

    fn draw_bottom_nav(&mut self, pixmap: &mut Pixmap, active: Screen, margin: f32) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let nav_h = 98.0;
        let nav_y = h - nav_h;
        let ink = Color::from_rgba8(24, 23, 22, 255);
        let muted = Color::from_rgba8(115, 110, 104, 255);
        let rule = Color::from_rgba8(185, 181, 175, 255);

        fill_rect(pixmap, 0.0, nav_y, w, nav_h, Color::WHITE);
        draw_hline(pixmap, margin, nav_y, w - margin, rule, 1.5);

        let tabs = [
            ("Library", Screen::Library, Action::OpenLibrary),
            ("Topics", Screen::Topics, Action::OpenTopics),
        ];
        let tab_w = (w - 2.0 * margin) / tabs.len() as f32;

        for (i, (label, screen, action)) in tabs.into_iter().enumerate() {
            let tx = margin + i as f32 * tab_w;
            let cx = tx + tab_w / 2.0;
            let is_active = screen == active;
            let font = if is_active {
                &self.fonts.sans_bold
            } else {
                &self.fonts.sans
            };
            draw_text_centered(
                pixmap,
                font,
                label,
                26.0,
                cx,
                nav_y + 58.0,
                if is_active { ink } else { muted },
            );
            if is_active {
                fill_rect(pixmap, cx - 36.0, nav_y + 72.0, 72.0, 4.0, ink);
            }
            self.hit_zones.push(HitZone {
                rect: Rect {
                    x: tx as u32,
                    y: nav_y as u32,
                    width: tab_w as u32,
                    height: nav_h as u32,
                },
                action,
            });
        }
    }
}

/// Draw the locked Ruelle `r.` vector mark (1024-unit coordinate space from
/// `brand/README.md`).
pub fn draw_ruelle_mark(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, is_color: bool) {
    let scale = size / 1024.0;
    let tf = Transform::from_scale(scale, scale).post_translate(x, y);

    if is_color {
        // Bookcloth Indigo tile (#24394E), rx=205
        let mut tile_paint = Paint::default();
        tile_paint.set_color_rgba8(36, 57, 78, 255);
        tile_paint.anti_alias = true;
        if let Some(tile_path) = rounded_rect_path(0.0, 0.0, 1024.0, 1024.0, 205.0) {
            pixmap.fill_path(&tile_path, &tile_paint, FillRule::Winding, tf, None);
        }
    }

    let glyph_color = if is_color {
        Color::WHITE
    } else {
        Color::from_rgba8(38, 37, 35, 255)
    };
    let dot_color = if is_color {
        Color::from_rgba8(229, 169, 59, 255)
    } else {
        Color::from_rgba8(38, 37, 35, 255)
    };

    // Asymmetric `r` arch constructed directly from `brand/README.md` ellipses:
    // Outer ellipse center (522, 510) rx=232 ry=234, theta from pi to -33.5 deg.
    // Inner ellipse center (500, 510) rx=106 ry=108, theta from -35 deg to pi.
    let mut pb = PathBuilder::new();
    pb.move_to(290.0, 764.0);
    pb.line_to(290.0, 510.0);
    let steps = 48;
    let outer_start = -std::f32::consts::PI;
    let outer_end = -33.5_f32.to_radians();
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let angle = outer_start + (outer_end - outer_start) * t;
        pb.line_to(522.0 + 232.0 * angle.cos(), 510.0 + 234.0 * angle.sin());
    }
    let inner_start = -35.0_f32.to_radians();
    let inner_end = -std::f32::consts::PI;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let angle = inner_start + (inner_end - inner_start) * t;
        pb.line_to(500.0 + 106.0 * angle.cos(), 510.0 + 108.0 * angle.sin());
    }
    pb.line_to(394.0, 764.0);
    pb.close();

    if let Some(arch) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(glyph_color);
        paint.anti_alias = true;
        pixmap.fill_path(&arch, &paint, FillRule::Winding, tf, None);
    }

    // Period circle centered at (646, 676), r=88
    if let Some(dot) = PathBuilder::from_circle(646.0, 676.0, 88.0) {
        let mut paint = Paint::default();
        paint.set_color(dot_color);
        paint.anti_alias = true;
        pixmap.fill_path(&dot, &paint, FillRule::Winding, tf, None);
    }
}

fn pen_swatch_color(pen: HighlightColour, is_color: bool) -> Color {
    if is_color {
        match pen {
            HighlightColour::Amber => Color::from_rgba8(245, 224, 174, 255),
            HighlightColour::Sage => Color::from_rgba8(206, 229, 209, 255),
            HighlightColour::Blue => Color::from_rgba8(204, 223, 244, 255),
            HighlightColour::Rose => Color::from_rgba8(242, 210, 216, 255),
        }
    } else {
        Color::from_rgba8(226, 224, 220, 255)
    }
}

fn draw_highlight_line(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pen: HighlightColour,
    is_color: bool,
) {
    if is_color {
        fill_rect(pixmap, x, y, w, h, pen_swatch_color(pen, true));
    } else {
        match pen {
            HighlightColour::Amber => {
                fill_rect(pixmap, x, y, w, h, Color::from_rgba8(230, 230, 230, 255));
            }
            HighlightColour::Sage => {
                fill_rect(pixmap, x, y, w, h, Color::from_rgba8(240, 240, 240, 255));
                draw_hline(
                    pixmap,
                    x,
                    y + h - 3.0,
                    x + w,
                    Color::from_rgba8(70, 70, 70, 255),
                    2.5,
                );
            }
            HighlightColour::Blue => {
                draw_hline(
                    pixmap,
                    x,
                    y + h - 3.0,
                    x + w,
                    Color::from_rgba8(30, 30, 30, 255),
                    3.0,
                );
            }
            HighlightColour::Rose => {
                draw_hline(
                    pixmap,
                    x,
                    y + h - 6.0,
                    x + w,
                    Color::from_rgba8(30, 30, 30, 255),
                    2.0,
                );
                draw_hline(
                    pixmap,
                    x,
                    y + h - 1.5,
                    x + w,
                    Color::from_rgba8(30, 30, 30, 255),
                    2.0,
                );
            }
        }
    }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color) {
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color(color);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn fill_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: Color,
    width: f32,
) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_hline(pixmap: &mut Pixmap, x0: f32, y: f32, x1: f32, color: Color, width: f32) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y);
    pb.line_to(x1, y);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn measure_text(font: &FontArc, text: &str, size: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut width = 0.0;
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, id);
        }
        width += scaled.h_advance(id);
        prev = Some(id);
    }
    width
}

fn wrap_text(font: &FontArc, text: &str, size: f32, max_width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if !current.is_empty() && measure_text(font, &candidate, size) > max_width {
            lines.push(current);
            current = word.to_string();
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn draw_text_centered(
    pixmap: &mut Pixmap,
    font: &FontArc,
    text: &str,
    size: f32,
    cx: f32,
    baseline_y: f32,
    color: Color,
) {
    let w = measure_text(font, text, size);
    draw_text(pixmap, font, text, size, cx - w / 2.0, baseline_y, color);
}

fn draw_text(
    pixmap: &mut Pixmap,
    font: &FontArc,
    text: &str,
    size: f32,
    start_x: f32,
    baseline_y: f32,
    color: Color,
) {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut cursor_x = start_x;
    let mut prev = None;

    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let src_r = (color.red() * 255.0).round() as u32;
    let src_g = (color.green() * 255.0).round() as u32;
    let src_b = (color.blue() * 255.0).round() as u32;
    let data = pixmap.data_mut();

    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            cursor_x += scaled.kern(p, id);
        }
        let glyph =
            id.with_scale_and_position(PxScale::from(size), ab_glyph::point(cursor_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px >= 0 && px < pw && py >= 0 && py < ph {
                    let a = (cov.clamp(0.0, 1.0) * 255.0).round() as u32;
                    if a == 0 {
                        return;
                    }
                    let idx = ((py * pw + px) * 4) as usize;
                    let inv = 255 - a;
                    data[idx] = ((src_r * a + data[idx] as u32 * inv) / 255) as u8;
                    data[idx + 1] = ((src_g * a + data[idx + 1] as u32 * inv) / 255) as u8;
                    data[idx + 2] = ((src_b * a + data[idx + 2] as u32 * inv) / 255) as u8;
                    data[idx + 3] = 255;
                }
            });
        }
        cursor_x += scaled.h_advance(id);
        prev = Some(id);
    }
}
