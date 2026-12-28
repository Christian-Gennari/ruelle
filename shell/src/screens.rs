//! Every Ruelle screen, drawn with the page furniture from [`crate::ui`].

use crate::draw::{
    draw_chevron, draw_hline, draw_pen_mark, draw_pixmap_fit, draw_ruelle_glyph, draw_ruelle_mark,
    draw_search_icon, draw_text, draw_text_centered, fill_circle, fill_rect, ink, measure_text,
    measure_tracked, stroke_rect, truncate_to_width, truncate_tracked_to_width, wrap_clamped,
    wrap_clamped_len, wrap_edit_text, wrap_text,
};
use crate::ui::{
    count_label, fit_wrapped_text, ButtonIcon, CoverStyle, Head, HeadRight, BANNER_H, BUTTON_H,
    CONTROL_COL, NAV_H, TAP_H,
};
use crate::{Action, FontPack, Metrics, NotesLayout, Shell, SliderKind, SliderZone, TextZone};
use ruelle_core::reader::{BookFormat, FooterProgress, Typeface};
use ruelle_core::text_edit::TextField;
use ruelle_core::{
    DisplayTab, DownloadPolicy, HighlightPlace, LibraryFilter, NotesFilter, PdfViewMode, PdfZoom,
    Screen, SettingsTab, SleepScreenMode, WifiEditField,
};
use ruelle_platform::Rect;
use ruelle_protocol::{normalize_topic_name, HighlightColour};
use tiny_skia::{Color, Pixmap};

/// Bookcloth indigo from `brand/README.md` (colour panels only). In dark
/// mode it opens to a lighter bookcloth blue so it stays legible on black.
fn brand_indigo() -> Color {
    if crate::draw::dark_mode() {
        Color::from_rgba8(154, 180, 208, 255)
    } else {
        Color::from_rgba8(36, 57, 78, 255)
    }
}

/// Brass full stop from `brand/README.md` (colour panels only).
fn brand_amber() -> Color {
    Color::from_rgba8(229, 169, 59, 255)
}

/// One topic chip on the annotation sheet: id, label, kind, attached.
type SheetChip = (String, String, Option<String>, bool);
type SheetRows = Vec<Vec<SheetChip>>;

/// Highlights grouped by paragraph (index, pen colour, character span).
type ParaHighlightMarks =
    std::collections::HashMap<usize, Vec<(usize, HighlightColour, Option<(usize, usize)>)>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefinitionLineStyle {
    Pos,
    Sense,
    Message,
}

#[derive(Debug, Clone)]
struct DefinitionLine {
    style: DefinitionLineStyle,
    text: String,
    prefix: String,
    indent: f32,
    size: f32,
    line_h: f32,
    gap_before: f32,
}

#[derive(Debug, Clone)]
pub(crate) struct DefinitionLayout {
    lines: Vec<DefinitionLine>,
    pub(crate) pages: Vec<(usize, usize)>,
    sheet_h: f32,
    body_offset: f32,
    pager_offset: f32,
    has_pager: bool,
}

/// Read-only display form of a margin note: `[[Topic]]` and
/// `[[Topic|label]]` show the topic name or label without brackets. Unclosed
/// brackets show their content; empty brackets show nothing. Stored notes,
/// the editor, sync and export always keep the original markup.
pub(crate) fn display_note(note: &str) -> String {
    let mut out = String::with_capacity(note.len());
    let mut rest = note;
    while let Some(start) = rest.find("[[") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let (raw, consumed) = match after.find("]]") {
            Some(end) => (&after[..end], end + 2),
            None => (after, after.len()),
        };
        let raw = raw.trim();
        let shown = match raw.split_once('|') {
            Some((name, label)) => {
                let label = label.trim();
                if label.is_empty() {
                    name.trim()
                } else {
                    label
                }
            }
            None => raw,
        };
        out.push_str(shown);
        rest = &after[consumed..];
    }
    out.push_str(rest);
    out
}

fn push_definition_message_lines(
    font: &ab_glyph::FontArc,
    m: Metrics,
    message: &str,
    body_w: f32,
    lines: &mut Vec<DefinitionLine>,
) {
    let size = m.sp(28.0);
    let wrapped = wrap_text(font, message, size, body_w);
    let wrapped = if wrapped.is_empty() {
        vec![message.to_string()]
    } else {
        wrapped
    };
    for text in wrapped {
        lines.push(DefinitionLine {
            style: DefinitionLineStyle::Message,
            text,
            prefix: String::new(),
            indent: 0.0,
            size,
            line_h: size * 1.42,
            gap_before: 0.0,
        });
    }
}

fn status_sheet_height(
    fonts: &FontPack,
    m: Metrics,
    w: f32,
    title: &str,
    _author: &str,
    needs_download: bool,
    show_editions: bool,
) -> f32 {
    let margin = m.margin(w);
    let pw = w - margin * 2.0;
    let row_h = m.px(TAP_H);
    let header_h = m.px(TAP_H);
    let title_s = m.sp(38.0);
    let title_fit = fit_wrapped_text(&fonts.serif, title, pw, 2, title_s, m.sp(26.0), 0.0);
    let title_lines = title_fit.lines.len().max(1);
    let title_line_h = title_fit.size * 1.12;
    let title_block_h =
        title_fit.size * 0.82 + (title_lines - 1) as f32 * title_line_h + m.px(36.0) + m.px(40.0);
    let download_h = if needs_download { row_h } else { 0.0 };
    let edition_h = if show_editions { row_h } else { 0.0 };
    m.px(10.0) + header_h + title_block_h + row_h * 3.0 + download_h + edition_h + m.px(24.0)
}

fn passage_height_for(
    fonts: &FontPack,
    m: Metrics,
    w: f32,
    quote: &str,
    note: &str,
    has_topics: bool,
) -> f32 {
    let note = display_note(note);
    let max_w = w - m.margin(w) * 2.0;
    let qs = m.sp(34.0);
    let mut h = m.px(36.0) + m.sp(20.0) + m.px(18.0);
    h += wrap_clamped_len(&fonts.serif, quote, qs, max_w, 4) as f32 * qs * 1.42;
    if !note.trim().is_empty() {
        let ns = m.sp(30.0);
        h += m.px(10.0)
            + wrap_clamped_len(&fonts.serif_italic, &note, ns, max_w, 2) as f32 * ns * 1.4;
    }
    if has_topics {
        h += m.px(14.0) + m.sp(22.0);
    }
    h + m.px(32.0)
}

/// Hash of everything `note_heights_for` reads from the highlights.
fn notes_content_hash(highlights: &[ruelle_core::Highlight], has_topics: &[bool]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (hl, has_topics) in highlights.iter().zip(has_topics) {
        if hl.note.contains("[[") {
            let note = display_note(&hl.note);
            (&hl.selected_text, note, has_topics).hash(&mut hasher);
        } else {
            (&hl.selected_text, &hl.note, has_topics).hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn note_heights_for(
    fonts: &FontPack,
    m: Metrics,
    w: f32,
    highlights: &[ruelle_core::Highlight],
    has_topics: &[bool],
) -> Vec<f32> {
    highlights
        .iter()
        .zip(has_topics)
        .map(|(hl, &has_topics)| {
            passage_height_for(fonts, m, w, &hl.selected_text, &hl.note, has_topics)
        })
        .collect()
}

impl Shell {
    /// The `r.` glyph centred on `cx` with its top at `y`.
    fn brand_glyph(&self, pixmap: &mut Pixmap, cx: f32, y: f32, height: f32, is_color: bool) {
        let width = height * 444.0 / 488.0;
        if is_color {
            let tile = height * 1024.0 / 488.0;
            let scale = tile / 1024.0;
            draw_ruelle_mark(
                pixmap,
                cx - width / 2.0 - 290.0 * scale,
                y - 276.0 * scale,
                tile,
                brand_indigo(),
                brand_amber(),
                None,
            );
        } else {
            draw_ruelle_glyph(pixmap, cx - width / 2.0, y, height, ink::ink());
        }
    }

    /// Centred paragraph in `font`; returns the y below it.
    #[allow(clippy::too_many_arguments)]
    fn centered_paragraph(
        &self,
        pixmap: &mut Pixmap,
        font: &ab_glyph::FontArc,
        text: &str,
        size: f32,
        max_w: f32,
        top_baseline: f32,
        line_h: f32,
        color: Color,
    ) -> f32 {
        let w = pixmap.width() as f32;
        let mut y = top_baseline;
        for line in wrap_text(font, text, size, max_w) {
            draw_text_centered(pixmap, font, &line, size, w / 2.0, y, color);
            y += line_h;
        }
        y
    }

    // =====================================================================
    // First run
    // =====================================================================
    pub(crate) fn draw_first_run(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        let gh = m.px(140.0);
        let gy = h * 0.19;
        self.brand_glyph(pixmap, w / 2.0, gy, gh, is_color);

        let ty = gy + gh + m.px(130.0);
        draw_text_centered(
            pixmap,
            &self.fonts.display,
            "Ruelle",
            m.sp(92.0),
            w / 2.0,
            ty,
            ink::ink(),
        );

        let bh = m.px(BUTTON_H);
        let bw = max_w;
        let sec_y = h - m.px(120.0) - bh;
        let pri_y = sec_y - m.px(24.0) - bh;
        self.button_primary(
            pixmap,
            m,
            margin,
            pri_y,
            bw,
            bh,
            "Connect to Nostos",
            Action::OpenPair,
        );
        self.button_secondary(
            pixmap,
            m,
            margin,
            sec_y,
            bw,
            bh,
            "Use offline",
            Some(Action::OpenLibrary),
        );
    }

    // =====================================================================
    // Pair with Nostos
    // =====================================================================
    pub(crate) fn draw_pair(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        if self.state.pair_editing_url {
            let top = self.running_head(
                pixmap,
                m,
                Head::Back("Pair", Action::TogglePairUrlEdit),
                HeadRight::Battery,
            );
            let mut y = self.title_block(pixmap, m, top, None, "Nostos server", false, None);
            y += m.px(24.0);
            let url = self.state.nostos_server_url.clone();
            self.input_line(pixmap, m, y, &url, "https://app.nostos.page", true);
            let kbd_top = h - m.keyboard_h();
            self.draw_eink_keyboard(pixmap, kbd_top, m, is_color);
            return;
        }

        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Back", Action::OpenLibrary),
            HeadRight::Link("Wi-Fi", Action::OpenWifi),
        );
        let bottom = self.content_bottom(m, h, false);

        // Server row pinned to the foot of the page.
        let server_top = bottom - m.px(TAP_H) - m.px(12.0);
        draw_hline(
            pixmap,
            margin,
            server_top,
            w - margin,
            ink::wash(),
            m.px(2.0),
        );
        let ss = m.sp(22.0);
        let edit_w = measure_text(&self.fonts.sans_bold, "Edit", m.sp(24.0));
        let sbase = server_top + m.px(TAP_H) / 2.0 + ss * 0.36;
        self.text_fit(
            pixmap,
            &self.fonts.sans.clone(),
            &format!("Server · {}", self.state.nostos_server_url),
            ss,
            margin,
            sbase,
            max_w - edit_w - m.px(32.0),
            ink::muted(),
        );
        self.text_link(pixmap, m, "Edit", w - margin - edit_w, sbase);
        self.register_hit(
            margin,
            server_top,
            max_w,
            m.px(TAP_H),
            Action::TogglePairUrlEdit,
        );

        let mut y = self.title_block(pixmap, m, top, None, "Pair with Nostos", false, None);
        y = self.double_rule(pixmap, m, y);

        let bs = m.sp(34.0);
        let step = |shell: &Shell, pixmap: &mut Pixmap, y: f32, num: &str, text: &str| -> f32 {
            let mut ly = y;
            let lines = wrap_text(&shell.fonts.serif, text, bs, max_w - m.px(48.0));
            draw_text(
                pixmap,
                &shell.fonts.serif_italic,
                num,
                bs,
                margin,
                ly,
                ink::faint(),
            );
            for line in lines {
                draw_text(
                    pixmap,
                    &shell.fonts.serif,
                    &line,
                    bs,
                    margin + m.px(48.0),
                    ly,
                    ink::ink(),
                );
                ly += bs * 1.36;
            }
            ly
        };

        if let Some(code) = self.state.pair_code.clone() {
            let host = self
                .state
                .nostos_server_url
                .trim_end_matches('/')
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string();
            y += m.px(36.0) + bs;
            y = step(
                self,
                pixmap,
                y,
                "i.",
                &format!("On a phone or computer, open {host}/pair"),
            );
            y = step(self, pixmap, y + m.px(8.0), "ii.", "Type this code:");

            // The code, one letter per ruled cell; '-' becomes a full stop.
            let cell_w = m.px(104.0);
            let cell_h = m.px(136.0);
            let gap = m.px(12.0);
            let chars: Vec<char> = code.chars().collect();
            let total: f32 = chars
                .iter()
                .map(|c| if *c == '-' { m.px(44.0) } else { cell_w })
                .sum::<f32>()
                + gap * (chars.len().saturating_sub(1)) as f32;
            let mut cx = (w - total) / 2.0;
            let cy = y + m.px(8.0);
            let cs = m.sp(92.0);
            for c in chars {
                if c == '-' {
                    fill_circle(
                        pixmap,
                        cx + m.px(22.0),
                        cy + cell_h * 0.6,
                        m.px(8.0),
                        ink::ink(),
                    );
                    cx += m.px(44.0) + gap;
                    continue;
                }
                draw_text_centered(
                    pixmap,
                    &self.fonts.display,
                    &c.to_string(),
                    cs,
                    cx + cell_w / 2.0,
                    cy + cell_h * 0.74,
                    ink::ink(),
                );
                fill_rect(
                    pixmap,
                    cx,
                    cy + cell_h - m.px(4.0),
                    cell_w,
                    m.px(4.0),
                    ink::ink(),
                );
                cx += cell_w + gap;
            }
            y = cy + cell_h + m.px(44.0) + bs;
            y = step(
                self,
                pixmap,
                y,
                "iii.",
                &format!("Approve “{}”, then tap Check now.", self.state.device_name),
            );

            if let Some(status) = self.state.pair_status.clone() {
                let st = m.sp(30.0);
                let mut sy = y + m.px(20.0);
                self.ring(
                    pixmap,
                    m,
                    margin + m.px(8.0),
                    sy - st * 0.3,
                    m.px(8.0),
                    ink::ink(),
                );
                for line in
                    wrap_clamped(&self.fonts.serif_italic, &status, st, max_w - m.px(32.0), 3)
                {
                    draw_text(
                        pixmap,
                        &self.fonts.serif_italic,
                        &line,
                        st,
                        margin + m.px(32.0),
                        sy,
                        ink::muted(),
                    );
                    sy += st * 1.25;
                }
            }

            let bh = m.px(BUTTON_H);
            let gap = m.px(24.0);
            let half = (max_w - gap) / 2.0;
            let by = server_top - m.px(32.0) - bh;
            self.button_primary(
                pixmap,
                m,
                margin,
                by,
                half,
                bh,
                "Check now",
                Action::PollPair,
            );
            self.button_secondary(
                pixmap,
                m,
                margin + half + gap,
                by,
                half,
                bh,
                "New code",
                Some(Action::StartPair),
            );
        } else {
            if let Some(status) = self.state.pair_status.clone() {
                let st = m.sp(30.0);
                y += m.px(36.0) + bs;
                for line in wrap_clamped(&self.fonts.serif_italic, &status, st, max_w, 3) {
                    draw_text(
                        pixmap,
                        &self.fonts.serif_italic,
                        &line,
                        st,
                        margin,
                        y,
                        ink::ink(),
                    );
                    y += st * 1.25;
                }
            }

            let bh = m.px(BUTTON_H);
            let sec_y = server_top - m.px(32.0) - bh;
            let pri_y = sec_y - m.px(24.0) - bh;
            self.button_primary(
                pixmap,
                m,
                margin,
                pri_y,
                max_w,
                bh,
                "Get a pairing code",
                Action::StartPair,
            );
            self.button_secondary(
                pixmap,
                m,
                margin,
                sec_y,
                max_w,
                bh,
                "Continue offline",
                Some(Action::OpenLibrary),
            );
        }
    }

    /// One line of the active text field: the part around the caret that fits
    /// `width`, the caret, and the touch area that moves the caret.
    #[allow(clippy::too_many_arguments)]
    fn edit_line(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        value: &str,
        size: f32,
        x: f32,
        base: f32,
        width: f32,
        touch: (f32, f32),
    ) {
        let font = self.fonts.serif.clone();
        let line = wrap_edit_text(&font, value, size, f32::INFINITY).swap_remove(0);
        let stops = &line.stops;
        let caret = self.state.caret.index(value);
        let caret = stops.iter().rposition(|(i, _)| *i <= caret).unwrap_or(0);
        let last = stops.len() - 1;
        let span = |a: usize, b: usize| stops[b].1 - stops[a].1;
        // Scroll only as far as the caret needs, so the text under the finger
        // stays in place.
        let mut first = self.text_scroll.min(caret);
        while first < caret && span(first, caret) > width {
            first += 1;
        }
        while first > 0 && span(first - 1, last) <= width {
            first -= 1;
        }
        self.text_scroll = first;
        let end = (first..=last)
            .take_while(|&i| span(first, i) <= width)
            .last()
            .unwrap_or(first);
        draw_text(
            pixmap,
            &font,
            &value[stops[first].0..stops[end].0],
            size,
            x,
            base,
            ink::ink(),
        );
        draw_caret(pixmap, m, x + span(first, caret), base, size, caret == last);
        // One hidden character on each side lets a drag scroll the text.
        let reach = first.saturating_sub(1)..=(end + 1).min(last);
        let stops = stops[reach]
            .iter()
            .map(|(i, sx)| (*i, x + sx - stops[first].1))
            .collect();
        let pad = m.px(16.0);
        self.text_zone = Some(TextZone {
            touch: Rect {
                x: (x - pad).max(0.0) as u32,
                y: touch.0 as u32,
                width: (width + pad * 2.0) as u32,
                height: touch.1 as u32,
            },
            lines: vec![(f32::INFINITY, stops)],
        });
    }

    /// Underlined single-line input with a caret while active.
    fn input_line(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        value: &str,
        placeholder: &str,
        active: bool,
    ) -> f32 {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let _audit = crate::draw::audit_scope(margin, top, w - margin * 2.0, m.px(TAP_H));
        self.input_line_at(
            pixmap,
            m,
            margin,
            w - margin * 2.0,
            top,
            value,
            placeholder,
            active,
        )
    }

    /// Underlined input inside an explicit horizontal span, so a clear button
    /// or link can share the row without the value running under it.
    #[allow(clippy::too_many_arguments)]
    fn input_line_at(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        width: f32,
        top: f32,
        value: &str,
        placeholder: &str,
        active: bool,
    ) -> f32 {
        let size = m.sp(38.0);
        let row_h = m.px(TAP_H);
        let _audit = crate::draw::audit_scope(x, top, width, row_h);
        let base = top + row_h * 0.62;
        if value.is_empty() && !active {
            draw_text(
                pixmap,
                &self.fonts.serif_italic,
                placeholder,
                size,
                x,
                base,
                ink::faint(),
            );
        } else {
            let avail = width - m.px(24.0);
            if active {
                self.edit_line(pixmap, m, value, size, x, base, avail, (top, row_h));
            } else {
                let shown = tail_fitted_text(&self.fonts.serif, value, size, avail);
                draw_text(pixmap, &self.fonts.serif, &shown, size, x, base, ink::ink());
            }
        }
        fill_rect(
            pixmap,
            x,
            top + row_h - m.px(4.0),
            width,
            if active { m.px(4.0) } else { m.px(2.0) },
            ink::ink(),
        );
        top + row_h
    }

    // =====================================================================
    // Library
    // =====================================================================

    pub(crate) fn draw_library(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        self.last_library_total_pages = 1;
        self.last_library_filtered_count = 0;
        self.last_library_count_label.clear();

        let search_open = self.state.library_search_open;
        let search_has_query = !self.state.library_search_query.trim().is_empty();
        let search_active = search_open || search_has_query;
        let show_keyboard = search_open && self.state.library_search_keyboard_open;

        let mut y = self.running_head(
            pixmap,
            m,
            Head::Section("Library"),
            HeadRight::FullWithSearch {
                action: Action::ToggleLibrarySearch,
                active: search_active,
            },
        );
        let bottom = if show_keyboard {
            // The status banner is an overlay and never resizes the shelf.
            h - m.keyboard_h()
        } else {
            self.bottom_nav(pixmap, m, Screen::Library);
            self.content_bottom(m, h, true)
        };

        // Inline search bar (#83): opens with keyboard, updates results as you type.
        if search_open {
            let row_h = m.px(TAP_H);
            let mid = y + row_h * 0.5;
            let icon_r = m.px(11.0);
            draw_search_icon(
                pixmap,
                margin + icon_r,
                mid,
                icon_r,
                ink::muted(),
                m.px(3.0),
            );

            let lf = m.sp(24.0);
            let lbase = mid + lf * 0.36;
            // Links stand at equal distances; each one owns the space to the
            // next, so the tap areas are large and never overlap.
            let half_gap = m.px(20.0);
            let mut right = w;
            let mut text_right = w - margin;
            let mut links = vec![
                ("Done", Action::CloseLibrarySearch),
                (
                    if show_keyboard {
                        "Hide keyboard"
                    } else {
                        "Keyboard"
                    },
                    Action::ToggleLibrarySearchKeyboard,
                ),
            ];
            if !self.state.library_search_query.is_empty() {
                links.push(("Clear", Action::ClearLibrarySearch));
            }
            for (label, action) in links {
                let tx = text_right - measure_text(&self.fonts.sans_bold, label, lf);
                self.text_link(pixmap, m, label, tx, lbase);
                let left = (tx - half_gap).min(right - m.px(TAP_H));
                self.register_hit(left, y, right - left, row_h, action);
                right = left;
                text_right = left - half_gap;
            }
            let rx = right;

            let field_x = margin + m.px(42.0);
            let field_w = (rx - m.px(24.0) - field_x).max(m.px(120.0));
            let qs = m.sp(34.0);
            let qbase = y + row_h * 0.62;
            let query = self.state.library_search_query.clone();
            if query.is_empty() {
                self.text_fit(
                    pixmap,
                    &self.fonts.serif_italic.clone(),
                    "Search",
                    qs,
                    field_x,
                    qbase,
                    field_w,
                    ink::faint(),
                );
            }
            let avail = field_w - m.px(16.0);
            if show_keyboard {
                self.edit_line(pixmap, m, &query, qs, field_x, qbase, avail, (y, row_h));
            } else {
                let shown = tail_fitted_text(&self.fonts.serif, &query, qs, avail);
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &shown,
                    qs,
                    field_x,
                    qbase,
                    ink::ink(),
                );
            }
            if !show_keyboard {
                self.register_hit(
                    margin,
                    y,
                    (rx - m.px(8.0) - margin).max(m.px(80.0)),
                    row_h,
                    Action::ToggleLibrarySearchKeyboard,
                );
            }
            fill_rect(
                pixmap,
                margin,
                y + row_h - m.px(4.0),
                max_w,
                if show_keyboard { m.px(4.0) } else { m.px(2.0) },
                ink::ink(),
            );
            y += row_h;
        }

        if !self
            .state
            .books
            .iter()
            .any(|b| b.has_file || b.file_path.is_some())
        {
            self.draw_library_empty(pixmap, m, y, bottom, is_color);
            if show_keyboard {
                self.draw_eink_keyboard(pixmap, h - m.keyboard_h(), m, is_color);
            }
            return;
        }

        // Continue reading: the open work, else the first work in progress.
        // Hidden while searching so matching books appear immediately above the keyboard.
        let hero_book = if self.state.library_filter == LibraryFilter::All && !search_active {
            self.state.continue_reading_book()
        } else {
            None
        };

        let continue_idx = hero_book.filter(|_| self.state.library_page == 0);
        // Height the continue-reading block adds above the grid
        // (36 + cover 284 + 32 + double rule 10, instead of 8).
        let hero_extra = m.px(354.0);
        if let Some(idx) = continue_idx {
            let book = self.state.books[idx].clone();
            let hl = self.state.highlights_for_entry(idx);
            let cw = m.px(196.0);
            let ch = m.px(284.0);
            let top = y + m.px(36.0);
            self.cover(
                pixmap,
                m,
                margin,
                top,
                cw,
                ch,
                &book.title,
                &book.author,
                CoverStyle::for_title(&book.title),
            );
            let tx = margin + cw + m.px(44.0);
            let tw = w - margin - tx;
            let mut ty = top + m.px(20.0);
            self.caps(pixmap, "Continue reading", m.sp(22.0), tx, ty, ink::ink());
            let ts = m.sp(60.0);
            let fitted =
                fit_wrapped_text(&self.fonts.display, &book.title, tw, 2, ts, m.sp(34.0), 0.0);
            ty += m.px(16.0);
            let line_h = fitted.size * 1.12;
            let lines = if fitted.lines.is_empty() {
                vec![String::new()]
            } else {
                fitted.lines
            };
            for line in &lines {
                ty += line_h;
                draw_text(
                    pixmap,
                    &self.fonts.display,
                    line,
                    fitted.size,
                    tx,
                    ty,
                    ink::ink(),
                );
            }
            ty += m.px(44.0);
            let author_fit = fit_wrapped_text(
                &self.fonts.serif_italic,
                &book.author,
                tw,
                1,
                m.sp(32.0),
                m.sp(22.0),
                0.0,
            );
            for line in author_fit.lines {
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &line,
                    author_fit.size,
                    tx,
                    ty,
                    ink::muted(),
                );
            }
            let py = top + ch - m.px(46.0);
            // The chapter line goes under the author only when it says
            // something new and clears the progress rule: a two-line title
            // leaves no room for it.
            let chapter_y = ty + m.px(48.0);
            if hero_chapter_shown(&book.title, &book.chapter_title) && chapter_y <= py - m.px(24.0)
            {
                let chapter_fit = fit_wrapped_text(
                    &self.fonts.sans,
                    &book.chapter_title,
                    tw,
                    1,
                    m.sp(24.0),
                    m.sp(18.0),
                    0.0,
                );
                for line in chapter_fit.lines {
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &line,
                        chapter_fit.size,
                        tx,
                        chapter_y,
                        ink::muted(),
                    );
                }
            }
            self.progress_rule(pixmap, m, tx, py, tw, book.percent, ink::ink(), ink::rule());
            let ms = m.sp(22.0);
            let left = if book.needs_download {
                if book.percent > 0 {
                    format!("In Nostos · {}%", book.percent)
                } else {
                    "In Nostos".to_string()
                }
            } else if book.loaded {
                format!("p. {} of {}", book.current_page + 1, book.total_pages)
            } else {
                "On this Kobo".to_string()
            };
            let right = match hl {
                0 => format!("{}%", book.percent),
                1 => format!("{}% · 1 highlight", book.percent),
                _ => format!("{}% · {hl} highlights", book.percent),
            };
            draw_text(
                pixmap,
                &self.fonts.sans,
                &left,
                ms,
                tx,
                py + m.px(44.0),
                ink::muted(),
            );
            let rw = measure_text(&self.fonts.sans, &right, ms);
            draw_text(
                pixmap,
                &self.fonts.sans,
                &right,
                ms,
                w - margin - rw,
                py + m.px(44.0),
                ink::muted(),
            );
            self.register_hit(margin, top, max_w, ch, Action::OpenBook(idx));
            y = top + ch + m.px(32.0);
            y = self.double_rule(pixmap, m, y);
        } else {
            y += m.px(8.0);
        }

        let filtered: Vec<usize> = self
            .state
            .filtered_books()
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        let filtered_len = filtered.len();
        self.last_library_filtered_count = filtered_len;
        let count = if search_has_query {
            match filtered_len {
                1 => "1 match".to_string(),
                n => format!("{n} matches"),
            }
        } else {
            match filtered_len {
                1 => "1 book".to_string(),
                n => format!("{n} books"),
            }
        };
        self.last_library_count_label = count.clone();
        let sort_label = format!("Sort: {}", self.state.library_sort.label());
        let current = self.state.library_filter;
        let tabs: Vec<(String, bool, Action)> = [
            (LibraryFilter::All, "All"),
            (LibraryFilter::Reading, "Reading"),
            (LibraryFilter::Unread, "Unread"),
            (LibraryFilter::Highlights, "Highlights"),
        ]
        .into_iter()
        .map(|(f, l)| (l.to_string(), current == f, Action::SetLibraryFilter(f)))
        .collect();
        y = self.tabs_with_control(
            pixmap,
            m,
            y,
            &tabs,
            Some((&sort_label, Action::CycleLibrarySort)),
            Some(&count),
        );

        if filtered_len == 0 {
            let cy = (y + bottom) / 2.0 - m.px(48.0);
            let msg = if search_has_query {
                let q = truncate_to_width(
                    &self.fonts.serif_italic,
                    self.state.library_search_query.trim(),
                    m.sp(36.0),
                    max_w * 0.5,
                );
                format!("No books match “{q}”.")
            } else {
                "No books match this filter.".to_string()
            };
            draw_text_centered(
                pixmap,
                &self.fonts.serif_italic,
                &msg,
                m.sp(36.0),
                w / 2.0,
                cy,
                ink::muted(),
            );
            let bw = m.px(380.0);
            let (btn_label, btn_action) = if search_has_query {
                ("Clear", Action::ClearLibrarySearch)
            } else {
                (
                    "Show all books",
                    Action::SetLibraryFilter(LibraryFilter::All),
                )
            };
            self.button_secondary(
                pixmap,
                m,
                (w - bw) / 2.0,
                cy + m.px(44.0),
                bw,
                m.px(BUTTON_H),
                btn_label,
                Some(btn_action),
            );
            if show_keyboard {
                self.draw_eink_keyboard(pixmap, h - m.keyboard_h(), m, is_color);
            }
            return;
        }

        // Shelf grid of bound covers.
        let gap = m.px(32.0);
        let min_cover = m.px(200.0);
        let cols = (((max_w + gap) / (min_cover + gap)).floor() as usize).max(2);
        let cover_w = (max_w - gap * (cols as f32 - 1.0)) / cols as f32;
        let ts = m.sp(26.0);
        let label_size = m.sp(15.0);
        let label_slot = m.px(22.0);
        let status_extra = if search_active { m.px(14.0) } else { 0.0 };
        let below_cover = m.px(12.0) + ts * 1.2 + label_slot + status_extra + m.px(28.0);
        let grid_top = y + m.px(16.0);
        let pager_h = m.px(TAP_H);
        let avail = bottom - grid_top - pager_h + m.px(28.0);
        // Natural covers; when that leaves room for only one row with a big
        // gap below, use slightly shorter covers so a second row fits (8
        // books a page instead of 4).
        let natural_h = (cover_w * 1.36).round();
        let fit = |avail: f32| -> (usize, f32) {
            let rows = ((avail / (natural_h + below_cover)).floor() as usize).max(1);
            let shorter_raw = avail / (rows + 1) as f32 - below_cover;
            if shorter_raw >= natural_h * 0.80 {
                (rows + 1, shorter_raw.floor().min(natural_h))
            } else {
                (rows, natural_h)
            }
        };
        // Grid space on the first page (below the continue-reading block)
        // and on the pages after it.
        let (avail_first, avail_rest) = match (hero_book.is_some(), continue_idx.is_some()) {
            (false, _) => (avail, avail),
            (true, true) => (avail, avail + hero_extra),
            (true, false) => (avail - hero_extra, avail),
        };
        let per_first = fit(avail_first).0 * cols;
        let per_rest = fit(avail_rest).0 * cols;
        let total_pages = if filtered_len <= per_first {
            1
        } else {
            1 + (filtered_len - per_first).div_ceil(per_rest)
        };
        self.last_library_total_pages = total_pages;
        if self.state.library_page >= total_pages {
            self.state.library_page = total_pages - 1;
        }
        let page = self.state.library_page;
        let (rows, cover_h) = fit(if page == 0 { avail_first } else { avail_rest });
        let cell_h = cover_h + m.px(12.0) + ts * 1.2 + label_slot + status_extra;
        let row_h = cell_h + m.px(28.0);
        let per_page = rows * cols;
        let start = if page == 0 {
            0
        } else {
            per_first + (page - 1) * per_rest
        }
        .min(filtered_len);
        let end = (start + per_page).min(filtered_len);
        let visible: Vec<(usize, String, String, u8, bool)> = filtered[start..end]
            .iter()
            .map(|&idx| {
                let b = &self.state.books[idx];
                (
                    idx,
                    b.title.clone(),
                    b.author.clone(),
                    b.percent,
                    b.needs_download,
                )
            })
            .collect();

        // When the reading-status sheet is open over the grid, skip any cover
        // or caption the sheet edge would cut through.
        let menu_top = self.state.status_menu_book.and_then(|idx| {
            self.state.books.get(idx).map(|book| {
                let show_editions = self.state.editions_for_book(&book.id).len() > 1;
                let sh = status_sheet_height(
                    &self.fonts,
                    m,
                    w,
                    &book.title,
                    &book.author,
                    book.needs_download,
                    show_editions,
                );
                (h - sh).max(0.0)
            })
        });
        for (n, (idx, title, author, percent, needs_download)) in visible.iter().enumerate() {
            let col = n % cols;
            let row = n / cols;
            let x = margin + col as f32 * (cover_w + gap);
            let cy = grid_top + row as f32 * row_h;
            if let Some(top) = menu_top {
                if cy + cover_h > top - m.px(8.0) {
                    continue;
                }
            }
            self.cover(
                pixmap,
                m,
                x,
                cy,
                cover_w,
                cover_h,
                title,
                author,
                CoverStyle::for_title(title),
            );
            if let Some(top) = menu_top {
                if cy + cell_h > top - m.px(8.0) {
                    self.register_hit(x, cy, cover_w, cell_h, Action::OpenBook(*idx));
                    continue;
                }
            }
            let _cell_audit = crate::draw::audit_scope(x, cy + cover_h, cover_w, cell_h - cover_h);
            let tb = cy + cover_h + m.px(12.0) + ts;
            self.text_fit(
                pixmap,
                &self.fonts.serif.clone(),
                title,
                ts,
                x,
                tb,
                cover_w,
                ink::ink(),
            );
            let py = tb + m.px(16.0);
            if *needs_download {
                self.ring(
                    pixmap,
                    m,
                    x + m.px(4.5),
                    py + m.px(4.0),
                    m.px(4.5),
                    ink::muted(),
                );
                let label = if *percent > 0 {
                    format!("In Nostos · {}%", percent)
                } else {
                    "In Nostos".to_string()
                };
                self.caps(
                    pixmap,
                    &label,
                    label_size,
                    x + m.px(15.0),
                    py + m.px(9.0),
                    ink::ink(),
                );
            } else if *percent >= 100 {
                let label = if search_active {
                    "On Kobo · Finished"
                } else {
                    "Finished"
                };
                let fw = self.caps(pixmap, label, label_size, x, py + m.px(9.0), ink::ink());
                fill_circle(
                    pixmap,
                    x + fw + m.px(10.0),
                    py + m.px(4.0),
                    m.px(4.0),
                    ink::ink(),
                );
            } else {
                draw_hline(pixmap, x, py, x + cover_w, ink::wash(), m.px(4.0));
                if *percent > 0 {
                    draw_hline(
                        pixmap,
                        x,
                        py,
                        x + cover_w * (*percent as f32 / 100.0),
                        ink::ink(),
                        m.px(4.0),
                    );
                }
                if search_active {
                    let label = if *percent > 0 {
                        format!("On Kobo · {}%", percent)
                    } else {
                        "On Kobo".to_string()
                    };
                    self.caps(pixmap, &label, label_size, x, py + m.px(20.0), ink::ink());
                }
            }
            self.register_hit(x, cy, cover_w, cell_h, Action::OpenBook(*idx));
        }

        self.pager(
            pixmap,
            m,
            bottom - pager_h,
            page,
            total_pages,
            Action::LibraryPrevPage,
            Action::LibraryNextPage,
        );

        if show_keyboard {
            self.draw_eink_keyboard(pixmap, h - m.keyboard_h(), m, is_color);
        }
    }

    /// Reading-status sheet over the library (long-press a book): Not
    /// started, Reading or Finished. The choice syncs to Nostos.
    pub(crate) fn draw_status_menu(&mut self, pixmap: &mut Pixmap, m: Metrics) {
        let Some(idx) = self.state.status_menu_book else {
            return;
        };
        let Some(book) = self.state.books.get(idx) else {
            return;
        };
        let book_id = book.id.clone();
        let needs_download = book.needs_download;
        let (title, author, current) = (book.title.clone(), book.author.clone(), book.status_key());
        let preferred_edition = self.state.preferred_edition_of_book(&book_id);
        let editions: Vec<(String, String, bool)> = self
            .state
            .editions_for_book(&book_id)
            .into_iter()
            .filter_map(|edition_idx| {
                let edition = self.state.books.get(edition_idx)?;
                Some((
                    edition.id.clone(),
                    edition.format.as_str().to_uppercase(),
                    Some(edition_idx) == preferred_edition,
                ))
            })
            .collect();
        let show_editions = editions.len() > 1;
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let pw = w - margin * 2.0;
        let label_col = m.px(CONTROL_COL);
        let control_x = margin + label_col;
        let control_w = (w - margin - control_x).max(m.px(160.0));
        let row_h = m.px(TAP_H);
        let header_h = m.px(TAP_H);

        let title_s = m.sp(38.0);
        let title_fit =
            fit_wrapped_text(&self.fonts.serif, &title, pw, 2, title_s, m.sp(26.0), 0.0);
        let title_line_h = title_fit.size * 1.12;
        let author_s = m.sp(24.0);
        let author_fit =
            fit_wrapped_text(&self.fonts.sans, &author, pw, 1, author_s, m.sp(18.0), 0.0);
        let top_rule = m.px(10.0);
        let sh = status_sheet_height(
            &self.fonts,
            m,
            w,
            &title,
            &author,
            needs_download,
            show_editions,
        );
        let sy = (h - sh).max(0.0);

        // Taps outside the sheet close it.
        self.register_hit(0.0, 0.0, w, sy, Action::CloseStatusMenu);
        fill_rect(pixmap, 0.0, sy, w, sh, ink::paper());
        draw_hline(pixmap, 0.0, sy, w, ink::ink(), m.px(4.0));
        draw_hline(pixmap, 0.0, sy + m.px(8.0), w, ink::ink(), m.px(2.0));
        self.register_hit(0.0, sy, w, sh, Action::Noop);

        let mut y = sy + top_rule;
        let header_mid = y + header_h / 2.0;
        self.caps(
            pixmap,
            "Reading status",
            m.sp(20.0),
            margin,
            header_mid + m.sp(20.0) * 0.36,
            ink::ink(),
        );
        let done_w = measure_text(&self.fonts.sans_bold, "Done", m.sp(24.0));
        let done_x = w - margin - done_w;
        self.text_link(pixmap, m, "Done", done_x, header_mid + m.sp(24.0) * 0.36);
        let done_hit_w = (done_w + m.px(48.0)).max(m.px(TAP_H));
        self.register_hit(
            done_x - m.px(24.0),
            y,
            done_hit_w,
            header_h,
            Action::CloseStatusMenu,
        );
        y += header_h;

        let mut baseline = y + title_fit.size * 0.82;
        let lines = if title_fit.lines.is_empty() {
            vec![String::new()]
        } else {
            title_fit.lines
        };
        for line in &lines {
            draw_text(
                pixmap,
                &self.fonts.serif,
                line,
                title_fit.size,
                margin,
                baseline,
                ink::ink(),
            );
            baseline += title_line_h;
        }
        let last_baseline = baseline - title_line_h;
        let author_baseline = last_baseline + m.px(36.0);
        if let Some(line) = author_fit.lines.first() {
            draw_text(
                pixmap,
                &self.fonts.sans,
                line,
                author_fit.size,
                margin,
                author_baseline,
                ink::muted(),
            );
        }
        let title_lines = lines.len().max(1);
        let title_block_h = title_fit.size * 0.82
            + (title_lines - 1) as f32 * title_line_h
            + m.px(36.0)
            + m.px(40.0);
        y += title_block_h;

        for (label, key) in [
            ("Not started", "unread"),
            ("Reading", "reading"),
            ("Finished", "finished"),
        ] {
            draw_hline(pixmap, margin, y, margin + pw, ink::wash(), m.px(2.0));
            let selected = key == current;
            let font = if selected {
                self.fonts.display.clone()
            } else {
                self.fonts.serif.clone()
            };
            let size = m.sp(34.0);
            let base = y + row_h / 2.0 + size * 0.32;
            draw_text(pixmap, &font, label, size, margin, base, ink::ink());
            if selected {
                fill_circle(
                    pixmap,
                    margin + pw - m.px(12.0),
                    base - m.px(10.0),
                    m.px(8.0),
                    ink::ink(),
                );
            }
            self.register_hit(0.0, y, w, row_h, Action::SetReadingStatus(idx, key));
            y += row_h;
        }

        if needs_download {
            draw_hline(pixmap, margin, y, margin + pw, ink::wash(), m.px(2.0));
            let size = m.sp(24.0);
            let base = y + row_h / 2.0 + size * 0.36;
            self.text_link(pixmap, m, "Download", margin, base);
            self.register_hit(margin, y, pw, row_h, Action::OpenBook(idx));
            y += row_h;
        }

        if show_editions {
            draw_hline(pixmap, margin, y, margin + pw, ink::wash(), m.px(2.0));
            let label_s = m.sp(18.0);
            let mid = y + row_h / 2.0;
            self.caps(
                pixmap,
                "Edition",
                label_s,
                margin,
                mid + label_s * 0.36,
                ink::faint(),
            );
            let size = m.sp(28.0);
            let mut tx = control_x;
            for (edition_id, label, selected) in editions.iter() {
                let font = if *selected {
                    self.fonts.display.clone()
                } else {
                    self.fonts.serif.clone()
                };
                let tw = measure_text(&font, label, size);
                let cell_w = (tw + m.px(32.0)).max(m.px(TAP_H));
                let cell_x = tx.min(w - margin - cell_w).max(control_x);
                let cx = cell_x + cell_w / 2.0;
                let base = mid + size * 0.32;
                draw_text(pixmap, &font, label, size, cx - tw / 2.0, base, ink::ink());
                if *selected {
                    draw_hline(
                        pixmap,
                        cx - tw / 2.0,
                        base + m.px(12.0),
                        cx + tw / 2.0,
                        ink::ink(),
                        m.px(4.0),
                    );
                }
                self.register_hit(
                    cell_x,
                    y,
                    cell_w,
                    row_h,
                    Action::SelectEdition(edition_id.clone()),
                );
                tx = cell_x + cell_w;
                if tx > control_x + control_w {
                    break;
                }
            }
        }
    }

    fn draw_library_empty(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        bottom: f32,
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let cy = top + (bottom - top) * 0.30;
        let gh = m.px(96.0);
        self.brand_glyph(pixmap, w / 2.0, cy - gh, gh, is_color);
        draw_text_centered(
            pixmap,
            &self.fonts.display,
            "Your shelf is empty",
            m.sp(60.0),
            w / 2.0,
            cy + m.px(110.0),
            ink::ink(),
        );
        let y = cy + m.px(130.0);
        let max_w = w - margin * 2.0;
        let bw = max_w;
        let bx = margin;
        let bh = m.px(BUTTON_H);
        let (label, action) = if self.state.nostos_connected {
            ("Sync with Nostos", Action::OpenSync)
        } else {
            ("Connect to Nostos", Action::OpenPair)
        };
        let py = y + m.px(36.0);
        self.button_primary(pixmap, m, bx, py, bw, bh, label, action);
        self.button_secondary(
            pixmap,
            m,
            bx,
            py + bh + m.px(24.0),
            bw,
            bh,
            "Connect to computer",
            Some(Action::ConnectUsb),
        );
    }

    // =====================================================================
    // Topics: the index at the back of the book
    // =====================================================================
    pub(crate) fn draw_topics(&mut self, pixmap: &mut Pixmap, m: Metrics, _is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);

        let mut y = self.running_head(pixmap, m, Head::Section("Topics"), HeadRight::Full);
        let bottom = self.content_bottom(m, h, true);
        self.bottom_nav(pixmap, m, Screen::Topics);

        let mut tabs: Vec<(String, bool, Action)> = vec![(
            "All".into(),
            self.state.active_kind_filter.is_none(),
            Action::FilterKind(None),
        )];
        for (i, k) in self.state.topic_kinds.iter().enumerate() {
            tabs.push((
                k.name.clone(),
                self.state.active_kind_filter.as_deref() == Some(k.kind_id.as_str()),
                Action::FilterKind(Some(i)),
            ));
        }
        y = self.tabs(pixmap, m, y + m.px(8.0), &tabs, None);
        draw_hline(pixmap, margin, y, w - margin, ink::wash(), m.px(2.0));

        let gutter = m.px(84.0);
        let row_h = m.px(132.0);
        let list_top = y + m.px(8.0);
        let pager_h = m.px(TAP_H);
        let per_page = (((bottom - list_top - pager_h) / row_h).floor() as usize).max(1);
        let (total_pages, page, visible) = {
            let topics = self.state.filtered_topics("");
            if topics.is_empty() {
                let cy = (y + bottom) / 2.0 - m.px(40.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.display,
                    "No topics yet",
                    m.sp(52.0),
                    w / 2.0,
                    cy,
                    ink::ink(),
                );
                return;
            }
            let total_pages = topics.len().div_ceil(per_page).max(1);
            let page = self.state.topics_page.min(total_pages - 1);
            let start = (page * per_page).min(topics.len());
            let end = (start + per_page).min(topics.len());
            let visible: Vec<TopicRow> = topics[start..end]
                .iter()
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
            (total_pages, page, visible)
        };
        self.state.topics_page = page;

        let mut last_letter: Option<char> = None;
        let mut ry = list_top;
        for (tid, name, kind, desc, count) in &visible {
            let letter = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().next().unwrap_or(c));
            if letter != last_letter {
                if let Some(l) = letter {
                    draw_text(
                        pixmap,
                        &self.fonts.serif_italic,
                        &l.to_string(),
                        m.sp(60.0),
                        margin,
                        ry + m.px(66.0),
                        ink::faint(),
                    );
                }
                last_letter = letter;
            }
            let x = margin + gutter;
            let rw = w - margin - x;
            let ns = m.sp(40.0);
            let has_desc = desc.as_deref().is_some_and(|d| !d.trim().is_empty());
            let nb = if has_desc {
                ry + m.px(58.0)
            } else {
                ry + row_h / 2.0 + ns * 0.32
            };
            let cs = m.sp(24.0);
            let count_txt = count.to_string();
            let cw = measure_text(&self.fonts.sans, &count_txt, cs);
            let kw = kind
                .as_deref()
                .map(|k| self.caps_width(k, m.sp(16.0)) + m.px(20.0))
                .unwrap_or(0.0);
            let name_fit = fit_wrapped_text(
                &self.fonts.serif,
                name,
                (rw - cw - kw - m.px(24.0)).max(m.px(80.0)),
                1,
                ns,
                m.sp(28.0),
                0.0,
            );
            let nw = if let Some(line) = name_fit.lines.first() {
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    name_fit.size,
                    x,
                    nb,
                    ink::ink(),
                );
                measure_text(&self.fonts.serif, line, name_fit.size)
            } else {
                0.0
            };
            if let Some(k) = kind {
                self.caps(pixmap, k, m.sp(16.0), x + nw + m.px(20.0), nb, ink::muted());
            }
            draw_text(
                pixmap,
                &self.fonts.sans,
                &count_txt,
                cs,
                w - margin - cw,
                nb,
                ink::muted(),
            );
            if let Some(d) = desc.as_deref().filter(|d| !d.trim().is_empty()) {
                let desc_fit = fit_wrapped_text(
                    &self.fonts.serif_italic,
                    d,
                    rw,
                    1,
                    m.sp(28.0),
                    m.sp(20.0),
                    0.0,
                );
                if let Some(line) = desc_fit.lines.first() {
                    draw_text(
                        pixmap,
                        &self.fonts.serif_italic,
                        line,
                        desc_fit.size,
                        x,
                        ry + m.px(102.0),
                        ink::muted(),
                    );
                }
            }
            draw_hline(
                pixmap,
                x,
                ry + row_h - m.px(2.0),
                w - margin,
                ink::wash(),
                m.px(2.0),
            );
            self.register_hit(
                margin,
                ry,
                w - margin * 2.0,
                row_h,
                Action::OpenTopicDetail(tid.clone()),
            );
            ry += row_h;
        }

        self.pager(
            pixmap,
            m,
            bottom - pager_h,
            page,
            total_pages,
            Action::TopicsPrevPage,
            Action::TopicsNextPage,
        );
    }

    // =====================================================================
    // Topic detail
    // =====================================================================
    pub(crate) fn draw_topic_detail(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Topics", Action::OpenTopics),
            HeadRight::Battery,
        );
        let bottom = self.content_bottom(m, h, true);
        self.bottom_nav(pixmap, m, Screen::TopicDetail);

        let topic_id = self.state.selected_topic_id.clone().unwrap_or_default();
        let topic = self.state.topics.iter().find(|t| t.id == topic_id).cloned();
        let title = topic
            .as_ref()
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Topic".into());
        let kind = topic
            .as_ref()
            .and_then(|t| self.state.kind_name(t.kind_id.as_deref()))
            .map(str::to_string);
        let desc = topic.as_ref().and_then(|t| t.description.clone());

        let entries: Vec<(usize, String, String, String, HighlightColour)> = self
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

        let mut y = self.title_block(
            pixmap,
            m,
            top,
            kind.as_deref(),
            &title,
            true,
            desc.as_deref().filter(|d| !d.trim().is_empty()),
        );
        let books: std::collections::BTreeSet<&str> =
            entries.iter().map(|e| e.1.as_str()).collect();
        let notes = entries
            .iter()
            .filter(|e| !display_note(&e.3).trim().is_empty())
            .count();
        let plural = |n: usize, one: &str, many: &str| {
            if n == 1 {
                format!("1 {one}")
            } else {
                format!("{n} {many}")
            }
        };
        let meta = format!(
            "{} · {} · {}",
            plural(entries.len(), "passage", "passages"),
            plural(books.len(), "book", "books"),
            plural(notes, "margin note", "margin notes")
        );
        y += m.px(14.0) + m.sp(24.0);
        draw_text(
            pixmap,
            &self.fonts.sans,
            &meta,
            m.sp(24.0),
            margin,
            y,
            ink::muted(),
        );
        y += m.px(20.0);
        y = self.double_rule(pixmap, m, y);

        if entries.is_empty() {
            let cy = (y + bottom) / 2.0;
            self.centered_paragraph(
                pixmap,
                &self.fonts.serif_italic.clone(),
                "No passages yet.",
                m.sp(32.0),
                w - margin * 4.0,
                cy - m.px(40.0),
                m.px(46.0),
                ink::muted(),
            );
            return;
        }

        let pager_h = m.px(TAP_H);
        let limit = bottom - pager_h;
        let heights: Vec<f32> = entries
            .iter()
            .map(|(_, _, quote, note, _)| self.passage_height(m, w, quote, note, false))
            .collect();
        let pages = Self::page_ranges(&heights, limit - y);
        let total_pages = pages.len();
        if self.state.topic_detail_page >= total_pages {
            self.state.topic_detail_page = total_pages - 1;
        }
        let page = self.state.topic_detail_page;
        let (start, end) = pages[page];
        let count = end - start;
        for (n, (idx, book, quote, note, pen)) in entries[start..end].iter().enumerate() {
            let last = n + 1 == count;
            y = self.passage(
                pixmap,
                m,
                y,
                limit,
                book,
                quote,
                note,
                &[],
                *pen,
                None,
                Some("Open"),
                is_color,
                !last,
                Action::OpenHighlight(*idx),
            );
            if y >= limit {
                break;
            }
        }
        let _ = max_w;
        self.pager(
            pixmap,
            m,
            bottom - pager_h,
            page,
            total_pages,
            Action::TopicDetailPrevPage,
            Action::TopicDetailNextPage,
        );
    }

    /// Height `passage` will use for an entry, without drawing it.
    fn passage_height(&self, m: Metrics, w: f32, quote: &str, note: &str, has_topics: bool) -> f32 {
        passage_height_for(&self.fonts, m, w, quote, note, has_topics)
    }

    /// Same page split as `page_ranges`, reading heights through `indices`.
    fn page_ranges_for_indices(
        heights: &[f32],
        indices: &[usize],
        avail: f32,
    ) -> Vec<(usize, usize)> {
        let mut pages = Vec::new();
        let mut start = 0;
        let mut used = 0.0;
        for (pos, &idx) in indices.iter().enumerate() {
            let h = heights.get(idx).copied().unwrap_or(0.0);
            if pos > start && used + h > avail {
                pages.push((start, pos));
                start = pos;
                used = 0.0;
            }
            used += h;
        }
        if start < indices.len() || pages.is_empty() {
            pages.push((start, indices.len()));
        }
        pages
    }

    /// Split entries of the given heights into pages that each fit `avail`.
    /// Every entry lands on exactly one page; one taller than a page gets a
    /// page of its own.
    fn page_ranges(heights: &[f32], avail: f32) -> Vec<(usize, usize)> {
        let mut pages = Vec::new();
        let mut start = 0;
        let mut used = 0.0;
        for (i, h) in heights.iter().enumerate() {
            if i > start && used + h > avail {
                pages.push((start, i));
                start = i;
                used = 0.0;
            }
            used += h;
        }
        if start < heights.len() || pages.is_empty() {
            pages.push((start, heights.len()));
        }
        pages
    }

    /// One kept passage: small-caps source, quotation with its pen mark,
    /// italic note and topic names. Returns the y below it.
    #[allow(clippy::too_many_arguments)]
    fn passage(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        limit: f32,
        source: &str,
        quote: &str,
        note: &str,
        topics: &[String],
        pen: HighlightColour,
        unsynced: Option<bool>,
        link: Option<&str>,
        is_color: bool,
        divider: bool,
        action: Action,
    ) -> f32 {
        let note = display_note(note);
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let mut y = top + m.px(36.0);
        let ls = m.sp(20.0);
        let link_w = link
            .map(|l| measure_text(&self.fonts.sans_bold, l, m.sp(24.0)) + m.px(24.0))
            .unwrap_or(0.0);
        y += ls;
        self.caps_fit(
            pixmap,
            source,
            ls,
            margin,
            y,
            (max_w - link_w - m.px(40.0)).max(m.px(80.0)),
            ink::ink(),
        );
        if let Some(l) = link {
            let lw = measure_text(&self.fonts.sans_bold, l, m.sp(24.0));
            self.text_link(pixmap, m, l, w - margin - lw, y);
        } else if unsynced == Some(true) {
            fill_circle(
                pixmap,
                w - margin - m.px(6.0),
                y - ls * 0.36,
                m.px(6.0),
                ink::ink(),
            );
        }

        let qs = m.sp(34.0);
        let line_h = qs * 1.42;
        y += m.px(18.0);
        for line in wrap_clamped(&self.fonts.serif, quote, qs, max_w, 4) {
            if y + line_h > limit {
                break;
            }
            y += line_h;
            let lw = measure_text(&self.fonts.serif, &line, qs);
            draw_pen_mark(pixmap, margin, y, lw, qs, pen, is_color, m.px(2.0));
            draw_text(pixmap, &self.fonts.serif, &line, qs, margin, y, ink::ink());
        }
        if !note.trim().is_empty() {
            let ns = m.sp(30.0);
            y += m.px(10.0);
            for line in wrap_clamped(&self.fonts.serif_italic, &note, ns, max_w, 2) {
                if y + ns * 1.4 > limit {
                    break;
                }
                y += ns * 1.4;
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &line,
                    ns,
                    margin,
                    y,
                    ink::muted(),
                );
            }
        }
        if !topics.is_empty() {
            let ts = m.sp(22.0);
            y += m.px(14.0) + ts;
            self.text_fit(
                pixmap,
                &self.fonts.sans.clone(),
                &topics.join(" · "),
                ts,
                margin,
                y,
                max_w,
                ink::muted(),
            );
        }
        y += m.px(32.0);
        if divider {
            draw_hline(pixmap, margin, y, w - margin, ink::wash(), m.px(2.0));
        }
        self.register_hit(margin, top, max_w, y - top, action);
        y
    }

    // =====================================================================
    // Notes: a commonplace book of everything kept
    // =====================================================================
    pub(crate) fn draw_notes(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);

        let mut y = self.running_head(pixmap, m, Head::Section("Notes"), HeadRight::Full);
        let bottom = self.content_bottom(m, h, true);
        self.bottom_nav(pixmap, m, Screen::Notes);

        let current = self.state.notes_filter;
        let tabs: Vec<(String, bool, Action)> = [
            (NotesFilter::All, "All"),
            (NotesFilter::WithNotes, "With notes"),
            (NotesFilter::Unsynced, "Not synced"),
        ]
        .into_iter()
        .map(|(f, l)| (l.to_string(), current == f, Action::SetNotesFilter(f)))
        .collect();
        let indices = self.state.filtered_notes();
        let count = match indices.len() {
            1 => "1 passage".to_string(),
            n => format!("{n} passages"),
        };
        y = self.tabs(pixmap, m, y + m.px(8.0), &tabs, Some(&count));
        draw_hline(pixmap, margin, y, w - margin, ink::wash(), m.px(2.0));

        if indices.is_empty() {
            let cy = (y + bottom) / 2.0 - m.px(40.0);
            let title = match current {
                NotesFilter::Unsynced => "All synced",
                NotesFilter::WithNotes => "No margin notes yet",
                NotesFilter::All => "No highlights yet",
            };
            draw_text_centered(
                pixmap,
                &self.fonts.display,
                title,
                m.sp(52.0),
                w / 2.0,
                cy,
                ink::ink(),
            );
            return;
        }

        let pager_h = m.px(TAP_H);
        let limit = bottom - pager_h;
        let font_scale = m.sp(100.0).to_bits();
        let has_topics: Vec<bool> = self
            .state
            .highlights
            .iter()
            .map(|hl| {
                hl.topic_ids
                    .iter()
                    .any(|t| self.state.topic_name(t).is_some())
            })
            .collect();
        let content = notes_content_hash(&self.state.highlights, &has_topics);
        let cached = self.notes_layout.as_ref().is_some_and(|layout| {
            layout.width == pixmap.width()
                && layout.font_scale == font_scale
                && layout.content == content
        });
        if !cached {
            let heights = note_heights_for(&self.fonts, m, w, &self.state.highlights, &has_topics);
            self.notes_layout = Some(NotesLayout {
                width: pixmap.width(),
                font_scale,
                content,
                heights,
            });
        }
        let pages = {
            let heights = &self
                .notes_layout
                .as_ref()
                .expect("notes layout cached")
                .heights;
            Self::page_ranges_for_indices(heights, &indices, limit - y)
        };
        let total_pages = pages.len();
        if self.state.notes_page >= total_pages {
            self.state.notes_page = total_pages - 1;
        }
        let page = self.state.notes_page;
        let (start, end) = pages[page];
        let entries: Vec<_> = indices[start..end]
            .iter()
            .filter_map(|&i| self.state.highlights.get(i).map(|hl| (i, hl.clone())))
            .collect();
        let count = entries.len();
        for (n, (idx, hl)) in entries.into_iter().enumerate() {
            let topics: Vec<String> = hl
                .topic_ids
                .iter()
                .filter_map(|t| self.state.topic_name(t).map(str::to_string))
                .collect();
            let source = self.state.book_title(&hl.book_id).to_string();
            y = self.passage(
                pixmap,
                m,
                y,
                limit,
                &source,
                &hl.selected_text,
                &hl.note,
                &topics,
                hl.colour,
                Some(!hl.synced),
                None,
                is_color,
                n + 1 < count,
                Action::OpenHighlight(idx),
            );
            if y >= limit {
                break;
            }
        }
        self.pager(
            pixmap,
            m,
            bottom - pager_h,
            page,
            total_pages,
            Action::NotesPrevPage,
            Action::NotesNextPage,
        );
    }

    // =====================================================================
    // Reader
    // =====================================================================
    pub(crate) fn draw_reader(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        dpi: u16,
        is_color: bool,
    ) {
        let Some(book) = self.state.active_book().cloned() else {
            self.draw_library(pixmap, m, is_color);
            return;
        };
        if book.open_failed {
            self.draw_open_error(pixmap, m, &book);
            return;
        }
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let scaled_typo = self.state.typography.scaled_for_dpi(dpi);
        let margin = scaled_typo.margin_px as f32;
        let max_w = w - margin * 2.0;

        let definition_open = self.state.definition_sheet_open;
        let definition_layout = definition_open.then(|| self.definition_layout(m, w, h));
        let active_hl = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .cloned();

        let sheet_h = if let Some(layout) = &definition_layout {
            layout.sheet_h
        } else if self.state.annotation_sheet_open {
            if let Some(hl) = &active_hl {
                self.annotation_sheet_height(m, w, &book.id, hl)
            } else {
                m.px(680.0)
            }
        } else {
            m.px(680.0)
        };

        // Tap zones: left and right thirds turn pages; the centre third opens
        // and closes the reader menu. When the reader menu or annotation
        // sheet is open, page taps dismiss the modal rather than turning pages
        // behind it. The Definition sheet's outside backdrop is registered
        // after its header/body controls so it sits above page highlight hit
        // zones only outside the sheet.
        if self.state.annotation_sheet_open && !definition_open {
            self.register_hit(0.0, 0.0, w, h * 0.10, Action::ToggleReaderOverlay);
            self.register_hit(
                0.0,
                h * 0.10,
                w,
                (h - sheet_h - h * 0.10).max(m.px(80.0)),
                Action::CloseAnnotationSheet,
            );
        } else if !definition_open && !self.state.reader_overlay_open && !self.word_select_mode {
            let third = w / 3.0;
            self.register_hit(0.0, 0.0, third, h, Action::PrevPage);
            self.register_hit(third, 0.0, third, h, Action::ToggleReaderOverlay);
            self.register_hit(third * 2.0, 0.0, w - third * 2.0, h, Action::NextPage);
        }

        if book.is_pdf_page_view()
            || (book.is_pdf() && book.pdf.is_some() && !book.pdf_text_ready())
        {
            self.draw_pdf_page(pixmap, m, &book);
            let lookup_visible = !self.state.annotation_sheet_open
                && !definition_open
                && !self.state.reader_overlay_open
                && !self.word_select_mode
                && !self.state.lookup.confirm_read_again
                && self.state.lookup.has_strip();
            if lookup_visible {
                let include_back = self.state.lookup.active
                    && !self.state.lookup.finished
                    && self.state.lookup.place_moved_undo.is_none()
                    && self.state.lookup.resume_offer.is_none()
                    && book.jump_back_page.is_some();
                self.draw_lookup_strip(pixmap, m, w, margin, &book, &[], include_back);
            }
            if self.state.reader_overlay_open {
                self.draw_reader_overlay(pixmap, m, &book, is_color, &[]);
            }
            if self.state.lookup.confirm_read_again {
                self.draw_lookup_confirm_overlay(pixmap, m, w, h);
            }
            return;
        }

        let body_font = match scaled_typo.typeface {
            Typeface::Libron => self.fonts.libron.clone(),
            Typeface::Serif => self.fonts.serif.clone(),
            Typeface::Sans => self.fonts.sans.clone(),
        };
        let font_size = scaled_typo.font_size_px;
        let line_h = font_size * scaled_typo.line_height;
        let remote_banner_pct = if !self.state.annotation_sheet_open
            && !definition_open
            && !self.word_select_mode
            && !self.state.reader_overlay_open
            && !book.open_failed
        {
            self.state.should_show_remote_progress_banner()
        } else {
            None
        };
        let frame = reader_page_frame(m, h, font_size, scaled_typo.footer_progress);
        let mut line_bands: Vec<(f32, f32)> = Vec::new();

        let mut y = frame.first_baseline;
        let page_paragraphs = book
            .active_page()
            .map(|p| p.paragraphs.clone())
            .unwrap_or_default();
        let page_chapter = book.active_page().map(|p| p.chapter_index).unwrap_or(0);
        let search_marker = self
            .state
            .book_search_marker
            .filter(|m| m.chapter_index == page_chapter && m.start_char < m.end_char);

        let rich_page = ruelle_core::layout::rich_pages_for(
            &book.document,
            w as u32,
            h as u32,
            &scaled_typo,
            frame,
        )
        .filter(|(_, layouts)| book.current_page < layouts.len());
        if let Some((rich, pages_owned)) = rich_page.as_ref() {
            if let Some(page_layout) = pages_owned.get(book.current_page) {
                self.draw_rich_reader_page(
                    pixmap,
                    m,
                    &book,
                    rich,
                    page_layout,
                    &scaled_typo,
                    is_color,
                    &mut line_bands,
                    margin,
                    max_w,
                    w,
                    h,
                );
            }
        } else {
            let mut para_highlights_map: ParaHighlightMarks = std::collections::HashMap::new();
            if !book.open_failed {
                for (i, hl) in self.state.highlights.iter().enumerate() {
                    if hl.book_id != book.id {
                        continue;
                    }
                    let HighlightPlace::Text {
                        chapter_index,
                        start_paragraph,
                        end_paragraph,
                        ..
                    } = hl.place
                    else {
                        continue;
                    };
                    if chapter_index != page_chapter {
                        continue;
                    }
                    for p in start_paragraph..=end_paragraph {
                        if let Some(span) = hl.mark_span_in(page_chapter, p) {
                            para_highlights_map
                                .entry(p)
                                .or_default()
                                .push((i, hl.colour, span));
                        }
                    }
                }
            }
            let page_lines: Vec<Vec<String>> = page_paragraphs
                .iter()
                .map(|pp| wrap_text(&body_font, &pp.text, font_size, max_w))
                .collect();
            // Spread the space below the last line over the page, as the rich
            // layout does, so that full pages end at the bottom margin.
            let line_gaps = page_lines
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_sub(1);
            let text_h = line_gaps as f32 * line_h
                + page_lines.len().saturating_sub(1) as f32 * frame.paragraph_gap;
            let chapter_end = book
                .pages
                .get(book.current_page + 1)
                .is_none_or(|next| next.chapter_index != page_chapter);
            let line_step = line_h
                + ruelle_core::layout::page_fill_gap(
                    frame.last_baseline - frame.first_baseline - text_h,
                    line_gaps,
                    line_h,
                    chapter_end,
                );
            for (pp, lines) in page_paragraphs.iter().zip(&page_lines) {
                if y > frame.last_baseline + 0.5 {
                    break;
                }
                let para_start_y = y - font_size * 0.85;
                let full_para_chars: Option<Vec<char>> = book
                    .document
                    .chapters
                    .get(page_chapter)
                    .and_then(|c| c.paragraphs.get(pp.paragraph_index))
                    .map(|p| p.chars().collect());

                // Highlights matching this paragraph (supports multiple & sub-paragraph spans).
                let para_highlights = para_highlights_map
                    .get(&pp.paragraph_index)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);

                let live_span = self
                    .active_selection
                    .filter(|s| {
                        s.chapter_index == page_chapter && s.paragraph_index == pp.paragraph_index
                    })
                    .map(|s| s.char_range());
                let search_span = search_marker
                    .filter(|m| m.paragraph_index == pp.paragraph_index)
                    .map(|m| (m.start_char, m.end_char));

                let mut line_char_start = pp.start_char;
                for line in lines {
                    if y > frame.last_baseline + 0.5 {
                        break;
                    }
                    if !line.trim().is_empty() {
                        line_bands.push((y - font_size * 0.90, y + font_size * 0.32));
                    }
                    let line_chars: Vec<(usize, char)> = line.char_indices().collect();
                    let line_char_len = line_chars.len();
                    let line_char_end = line_char_start + line_char_len;
                    let line_top = (y - font_size * 0.85).max(0.0);

                    // Record each word's hit box for long-press+drag and tap-word selection (#76).
                    let mut wi = 0usize;
                    while wi < line_char_len {
                        while wi < line_char_len && line_chars[wi].1.is_whitespace() {
                            wi += 1;
                        }
                        if wi >= line_char_len {
                            break;
                        }
                        let w_start = wi;
                        while wi < line_char_len && !line_chars[wi].1.is_whitespace() {
                            wi += 1;
                        }
                        let w_end = wi;
                        let b0 = line_chars[w_start].0;
                        let b1 = if w_end < line_char_len {
                            line_chars[w_end].0
                        } else {
                            line.len()
                        };
                        let wx = margin + measure_text(&body_font, &line[..b0], font_size);
                        let wx_end = margin + measure_text(&body_font, &line[..b1], font_size);
                        let pad = m.px(4.0);
                        self.word_boxes.push(crate::WordBox {
                            rect: Rect {
                                x: (wx - pad).max(0.0) as u32,
                                y: line_top as u32,
                                width: ((wx_end - wx) + pad * 2.0).max(m.px(12.0)) as u32,
                                height: line_h.max(1.0) as u32,
                            },
                            chapter_index: page_chapter,
                            paragraph_index: pp.paragraph_index,
                            start_char: line_char_start + w_start,
                            end_char: line_char_start + w_end,
                        });
                    }

                    // Helper to map a paragraph-relative char span onto this line's [sx, width].
                    let span_rect = |span: Option<(usize, usize)>| -> Option<(f32, f32)> {
                        match span {
                            None => {
                                let lw = measure_text(&body_font, line, font_size);
                                (lw > 0.0).then_some((margin, lw))
                            }
                            Some((hs, he)) => {
                                let lo = hs.max(line_char_start);
                                let hi = he.min(line_char_end);
                                if lo >= hi {
                                    return None;
                                }
                                let local_lo = lo - line_char_start;
                                let local_hi = hi - line_char_start;
                                let b0 = line_chars[local_lo].0;
                                let b1 = if local_hi < line_char_len {
                                    line_chars[local_hi].0
                                } else {
                                    line.len()
                                };
                                let sx = margin + measure_text(&body_font, &line[..b0], font_size);
                                let ex = margin + measure_text(&body_font, &line[..b1], font_size);
                                Some((sx, (ex - sx).max(m.px(8.0))))
                            }
                        }
                    };

                    for &(hl_idx, pen, span) in para_highlights {
                        if let Some((sx, sw)) = span_rect(span) {
                            draw_pen_mark(pixmap, sx, y, sw, font_size, pen, is_color, m.px(2.0));
                            if !self.reader_has_modal() {
                                self.register_hit(
                                    sx,
                                    line_top,
                                    sw,
                                    line_h,
                                    Action::OpenHighlight(hl_idx),
                                );
                            }
                        }
                    }
                    if let Some((sx, sw)) = live_span.and_then(|s| span_rect(Some(s))) {
                        draw_pen_mark(
                            pixmap,
                            sx,
                            y,
                            sw,
                            font_size,
                            self.state.active_pen,
                            is_color,
                            m.px(2.0),
                        );
                    }
                    if let Some((sx, sw)) = search_span.and_then(|s| span_rect(Some(s))) {
                        draw_pen_mark(
                            pixmap,
                            sx,
                            y,
                            sw,
                            font_size,
                            HighlightColour::Blue,
                            is_color,
                            m.px(2.0),
                        );
                    }

                    draw_text(pixmap, &body_font, line, font_size, margin, y, ink::ink());
                    if let Some(ref chars) = full_para_chars {
                        line_char_start = advance_line_char_offset(chars, line_char_start, line);
                    } else {
                        line_char_start = line_char_end + 1;
                    }
                    y += line_step;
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

                y += frame.paragraph_gap;
            }
        }

        // Bottom prompt bar during tap-start -> tap-end word selection (#76).
        if self.word_select_mode {
            let bh = m.px(196.0);
            let by = h - m.px(24.0) - bh;
            erase_lines_overlapping(pixmap, &line_bands, by, by + bh, 0.0, w);
            fill_rect(pixmap, margin, by, max_w, bh, ink::paper());
            stroke_rect(pixmap, margin, by, max_w, bh, ink::ink(), m.px(3.0));
            let prompt = if self.active_selection.is_some() {
                "Tap the last word to finish"
            } else {
                "Tap a first word, then a last word"
            };
            draw_text(
                pixmap,
                &self.fonts.serif_italic,
                prompt,
                m.sp(28.0),
                margin + m.px(24.0),
                by + m.px(46.0),
                ink::ink(),
            );
            let act_y = by + m.px(68.0);
            let act_h = m.px(TAP_H);
            let mut rx = margin + max_w - m.px(16.0);
            let ls = m.sp(22.0);
            let base = act_y + act_h / 2.0 + ls * 0.34;
            let cancel_w =
                (measure_text(&self.fonts.sans_bold, "Cancel", ls) + m.px(28.0)).max(m.px(TAP_H));
            rx -= cancel_w;
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "Cancel",
                ls,
                rx + cancel_w / 2.0,
                base,
                ink::muted(),
            );
            self.register_hit(rx, act_y, cancel_w, act_h, Action::CancelWordSelection);

            let para_label = "Whole paragraph";
            let para_w =
                (measure_text(&self.fonts.sans_bold, para_label, ls) + m.px(28.0)).max(m.px(TAP_H));
            rx -= para_w + m.px(8.0);
            self.text_link(pixmap, m, para_label, rx + m.px(14.0), base);
            self.register_hit(rx, act_y, para_w, act_h, Action::SelectWholeParagraph);

            if self.active_selection.is_some() {
                let word_label = "This word";
                let ww = (measure_text(&self.fonts.sans_bold, word_label, ls) + m.px(28.0))
                    .max(m.px(TAP_H));
                rx -= ww + m.px(8.0);
                self.text_link(pixmap, m, word_label, rx + m.px(14.0), base);
                self.register_hit(rx, act_y, ww, act_h, Action::CommitWordSelection);
            }
        }

        // Reader notices overlay the bottom of the page in a `TAP_H` strip.
        // They paint paper over any overlapping text line first, so the page
        // never reflows and no half-cut glyphs show. The newest action
        // (jump-back) has priority; the remote notice returns when it clears.
        let strips_visible = !self.state.annotation_sheet_open
            && !definition_open
            && !self.state.reader_overlay_open
            && !self.word_select_mode;
        if strips_visible {
            if self.state.lookup.confirm_read_again {
                // The confirmation overlay covers the page; no footer strip.
            } else if self.state.lookup.has_strip() {
                let include_back = self.state.lookup.active
                    && !self.state.lookup.finished
                    && self.state.lookup.place_moved_undo.is_none()
                    && self.state.lookup.resume_offer.is_none()
                    && book.jump_back_page.is_some();
                self.draw_lookup_strip(pixmap, m, w, margin, &book, &line_bands, include_back);
            } else if let Some(back_page) = book.jump_back_page {
                self.draw_jump_back_strip(pixmap, m, w, margin, back_page, &line_bands);
            } else if let Some(remote_pct) = remote_banner_pct {
                self.draw_remote_progress_strip(pixmap, m, w, margin, remote_pct, &line_bands);
            } else if scaled_typo.footer_progress.is_visible() {
                self.draw_progress_footer(pixmap, m, w, margin, &book, scaled_typo.footer_progress);
            }
        }

        if self.state.reader_overlay_open {
            self.draw_reader_overlay(pixmap, m, &book, is_color, &line_bands);
        }

        if let Some(layout) = &definition_layout {
            let sy = (h - layout.sheet_h).max(0.0);
            erase_lines_overlapping(pixmap, &line_bands, sy, h, 0.0, w);
            self.draw_definition_sheet(pixmap, m, layout);
            if sy > 0.0 {
                self.register_hit(0.0, 0.0, w, sy, Action::CloseDefinition);
            }
        } else if self.state.annotation_sheet_open {
            if let Some(hl) = active_hl {
                let sy = h - sheet_h;
                erase_lines_overlapping(pixmap, &line_bands, sy, h, 0.0, w);
                self.draw_annotation_sheet(pixmap, m, &book.id, &hl, sheet_h, is_color);
            }
        }
        if self.state.lookup.confirm_read_again {
            self.draw_lookup_confirm_overlay(pixmap, m, w, h);
        }
    }

    /// Persistent calm lookup strip in the bottom notice band, plus optional
    /// jump-back controls in the same band so old and new navigation coexist
    /// without covering book text or shifting pagination.
    #[allow(clippy::too_many_arguments)]
    fn draw_lookup_strip(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        w: f32,
        margin: f32,
        book: &ruelle_core::Book,
        line_bands: &[(f32, f32)],
        include_back: bool,
    ) {
        let h = pixmap.height() as f32;
        let (strip_top, strip_h) = reader_banner_strip(m, h);
        erase_lines_overlapping(pixmap, line_bands, strip_top, h, 0.0, w);
        fill_rect(pixmap, 0.0, strip_top, w, strip_h, ink::paper());
        self.register_hit(0.0, strip_top, w, strip_h, Action::Noop);
        draw_hline(
            pixmap,
            margin,
            strip_top,
            w - margin,
            ink::wash(),
            m.px(2.0),
        );

        let sans_bold = self.fonts.sans_bold.clone();
        let serif_italic = self.fonts.serif_italic.clone();
        let ls = m.sp(24.0);
        let ts = m.sp(29.0);
        let mid = strip_top + strip_h / 2.0;
        let base = mid + ls * 0.34;
        let min_w = m.px(TAP_H);

        let mut label = String::new();
        let mut actions: Vec<(String, Action, bool, bool)> = Vec::new();
        let lookup = &self.state.lookup;
        if lookup.place_moved_undo.is_some() {
            label.push_str("Place moved");
            actions.push(("Undo".into(), Action::PlaceMovedUndo, false, false));
        } else if let Some(offer) = &lookup.resume_offer {
            label = format!("Continue from p. {}?", offer.page_index.saturating_add(1));
            actions.push(("Continue".into(), Action::ResumeOfferContinue, false, false));
            actions.push(("Dismiss".into(), Action::ResumeOfferDismiss, false, true));
        } else if lookup.active {
            if lookup.finished {
                label.push_str("Finished");
                actions.push(("Read again".into(), Action::LookupReadAgain, false, false));
            } else if let Some(saved) = &lookup.saved_place {
                label = format!("Your place: {}%", saved.percent.min(100));
                actions.push(("Go back".into(), Action::LookupGoBack, false, false));
                actions.push((
                    "Read from here".into(),
                    Action::LookupReadFromHere,
                    lookup.emphasize_read_from_here,
                    false,
                ));
            } else {
                label.push_str("Not started");
                actions.push((
                    "Read from here".into(),
                    Action::LookupReadFromHere,
                    lookup.emphasize_read_from_here,
                    false,
                ));
            }
        }

        let gap = m.px(8.0);
        let widths: Vec<f32> = actions
            .iter()
            .map(|(text, _, _, _)| (measure_text(&sans_bold, text, ls) + m.px(30.0)).max(min_w))
            .collect();
        let actions_total: f32 =
            widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let buttons_left = (w - margin - actions_total).max(margin + m.px(40.0));
        let mut positions: Vec<(f32, f32)> = vec![(0.0, 0.0); actions.len()];
        let mut cx = w - margin;
        for i in (0..actions.len()).rev() {
            let bw = widths[i];
            let bx = (cx - bw).max(buttons_left);
            positions[i] = (bx, bw);
            cx = bx - gap;
        }

        // Optional jump-back chip stays in the same bottom band, on the left.
        let mut label_x = margin + m.px(8.0);
        if include_back {
            if let Some(back_page) = book.jump_back_page {
                let back_label = format!("Back to p. {}", back_page + 1);
                let close_w = min_w;
                let avail = (buttons_left - m.px(16.0) - label_x).max(min_w);
                let want_back = (measure_text(&sans_bold, &back_label, ls) + m.px(48.0)).max(min_w);
                let back_w = want_back.min((avail - close_w - m.px(10.0)).max(min_w));
                draw_chevron(
                    pixmap,
                    margin + m.px(26.0),
                    mid,
                    m.px(18.0),
                    true,
                    ink::ink(),
                    m.px(3.0),
                );
                let fitted = truncate_to_width(
                    &sans_bold,
                    &back_label,
                    ls,
                    (back_w - m.px(44.0)).max(m.px(20.0)),
                );
                draw_text(
                    pixmap,
                    &sans_bold,
                    &fitted,
                    ls,
                    margin + m.px(46.0),
                    base,
                    ink::ink(),
                );
                self.register_hit(margin, strip_top, back_w, strip_h, Action::JumpBack);
                let close_x = margin + back_w + m.px(4.0);
                if close_x + close_w < buttons_left - m.px(8.0) {
                    draw_text_centered(
                        pixmap,
                        &sans_bold,
                        "×",
                        m.sp(30.0),
                        close_x + close_w / 2.0,
                        mid + m.sp(30.0) * 0.30,
                        ink::muted(),
                    );
                    fill_rect(
                        pixmap,
                        close_x - m.px(2.0),
                        strip_top + m.px(26.0),
                        m.px(2.0),
                        strip_h - m.px(52.0),
                        ink::wash(),
                    );
                    self.register_hit(
                        close_x,
                        strip_top,
                        close_w,
                        strip_h,
                        Action::DismissJumpBack,
                    );
                    label_x = close_x + close_w + m.px(14.0);
                }
            }
        }

        let label_max = (buttons_left - m.px(12.0) - label_x).max(0.0);
        if !label.is_empty() && label_max > m.px(18.0) {
            let fitted = truncate_to_width(&serif_italic, &label, ts, label_max);
            draw_text(
                pixmap,
                &serif_italic,
                &fitted,
                ts,
                label_x,
                mid + ts * 0.32,
                ink::ink(),
            );
            if self.state.lookup.place_moved_undo.is_some() {
                self.register_hit(
                    label_x,
                    strip_top,
                    label_max.max(min_w),
                    strip_h,
                    Action::DismissPlaceMovedUndo,
                );
            }
        }

        for (i, (text, action, emphasized, muted)) in actions.into_iter().enumerate() {
            let (bx, bw) = positions[i];
            if emphasized {
                fill_rect(
                    pixmap,
                    bx,
                    strip_top + m.px(14.0),
                    bw,
                    strip_h - m.px(28.0),
                    ink::ink(),
                );
                draw_text_centered(
                    pixmap,
                    &sans_bold,
                    &text,
                    ls,
                    bx + bw / 2.0,
                    base,
                    ink::paper(),
                );
            } else {
                let color = if muted { ink::muted() } else { ink::ink() };
                draw_text_centered(pixmap, &sans_bold, &text, ls, bx + bw / 2.0, base, color);
            }
            self.register_hit(bx, strip_top, bw, strip_h, action);
        }
    }

    /// Clean, calm confirmation overlay for "Read again" on a finished book.
    fn draw_lookup_confirm_overlay(&mut self, pixmap: &mut Pixmap, m: Metrics, w: f32, h: f32) {
        fill_rect(pixmap, 0.0, 0.0, w, h, ink::paper());
        self.register_hit(0.0, 0.0, w, h, Action::Noop);
        let margin = m.margin(w);
        let card_w = (w - margin * 2.0).min(m.px(760.0));
        let x = (w - card_w) / 2.0;
        let top = (h * 0.5 - m.px(230.0)).max(m.px(48.0));
        draw_hline(pixmap, x, top, x + card_w, ink::ink(), m.px(4.0));
        draw_hline(
            pixmap,
            x,
            top + m.px(12.0),
            x + card_w,
            ink::ink(),
            m.px(1.5),
        );

        let sans_bold = self.fonts.sans_bold.clone();
        let serif_italic = self.fonts.serif_italic.clone();
        let display = self.fonts.display.clone();
        let title_s = m.sp(58.0);
        let title = truncate_to_width(&display, "Read this book again?", title_s, card_w);
        draw_text(
            pixmap,
            &display,
            &title,
            title_s,
            x,
            top + m.px(112.0),
            ink::ink(),
        );

        let page = self
            .state
            .active_book()
            .map(|b| b.current_page + 1)
            .unwrap_or(1);
        let body_s = m.sp(30.0);
        let body = format!("Clear Finished and start again from p. {page}?");
        let body = truncate_to_width(&serif_italic, &body, body_s, card_w);
        draw_text(
            pixmap,
            &serif_italic,
            &body,
            body_s,
            x,
            top + m.px(196.0),
            ink::muted(),
        );

        let btn_h = m.px(TAP_H);
        let btn_y = top + m.px(360.0);
        draw_hline(
            pixmap,
            x,
            btn_y - m.px(20.0),
            x + card_w,
            ink::wash(),
            m.px(2.0),
        );
        let ls = m.sp(24.0);
        let base = btn_y + btn_h / 2.0 + ls * 0.34;
        let cancel_w = (measure_text(&sans_bold, "Cancel", ls) + m.px(44.0)).max(m.px(TAP_H));
        let again_text = "Read again";
        let again_w = (measure_text(&sans_bold, again_text, ls) + m.px(44.0)).max(m.px(TAP_H));
        let gap = m.px(24.0);
        let total = cancel_w + gap + again_w;
        let bx = x + card_w - total;
        draw_text_centered(
            pixmap,
            &sans_bold,
            "Cancel",
            ls,
            bx + cancel_w / 2.0,
            base,
            ink::muted(),
        );
        self.register_hit(bx, btn_y, cancel_w, btn_h, Action::LookupCancelReadAgain);
        draw_text_centered(
            pixmap,
            &sans_bold,
            again_text,
            ls,
            bx + cancel_w + gap + again_w / 2.0,
            base,
            ink::ink(),
        );
        self.register_hit(
            bx + cancel_w + gap,
            btn_y,
            again_w,
            btn_h,
            Action::LookupConfirmReadAgain,
        );
    }

    /// Nostos remote-progress row in the transient bottom notice strip:
    /// message left, `Jump there` and `Dismiss` right, each touch area `TAP_H`
    /// high. Overlapping book text is cleared to paper so pagination never
    /// shifts and no half-cut line shows at the strip edge.
    #[allow(clippy::too_many_arguments)]
    fn draw_remote_progress_strip(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        w: f32,
        margin: f32,
        remote_pct: u8,
        line_bands: &[(f32, f32)],
    ) {
        let h = pixmap.height() as f32;
        let (strip_top, strip_h) = reader_banner_strip(m, h);
        erase_lines_overlapping(pixmap, line_bands, strip_top, h, 0.0, w);
        fill_rect(pixmap, 0.0, strip_top, w, strip_h, ink::paper());
        self.register_hit(0.0, strip_top, w, strip_h, Action::Noop);
        draw_hline(
            pixmap,
            margin,
            strip_top,
            w - margin,
            ink::wash(),
            m.px(2.0),
        );
        let mid = strip_top + strip_h / 2.0;
        let ts = m.sp(30.0);
        let base = mid + ts * 0.32;
        let ls = m.sp(24.0);
        let dismiss = "Dismiss";
        let jump = "Jump there";
        let dw = measure_text(&self.fonts.sans_bold, dismiss, ls);
        let jw = measure_text(&self.fonts.sans_bold, jump, ls);
        let dismiss_hit_w = (dw + m.px(40.0)).max(m.px(TAP_H));
        let dismiss_x = w - margin - dismiss_hit_w;
        let left_x = margin;
        let left_w = (dismiss_x - m.px(8.0) - left_x).max(m.px(TAP_H));
        let left_end = left_x + left_w;
        let jump_text_x = (left_end - m.px(16.0) - jw).max(left_x + m.px(12.0));
        let msg_x = left_x + m.px(12.0);
        let msg_w = (jump_text_x - m.px(24.0) - msg_x).max(m.px(40.0));
        self.text_fit(
            pixmap,
            &self.fonts.serif_italic.clone(),
            &format!("Nostos has you at {remote_pct}%."),
            ts,
            msg_x,
            base,
            msg_w,
            ink::ink(),
        );
        self.text_link(pixmap, m, jump, jump_text_x, base);
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            dismiss,
            ls,
            dismiss_x + dismiss_hit_w / 2.0,
            base,
            ink::muted(),
        );
        self.register_hit(
            left_x,
            strip_top,
            left_w,
            strip_h,
            Action::JumpToRemoteProgress,
        );
        self.register_hit(
            dismiss_x,
            strip_top,
            dismiss_hit_w,
            strip_h,
            Action::DismissRemoteProgress,
        );
    }

    /// Jump-back row (#74) in the same transient bottom notice strip.
    #[allow(clippy::too_many_arguments)]
    fn draw_jump_back_strip(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        w: f32,
        margin: f32,
        back_page: usize,
        line_bands: &[(f32, f32)],
    ) {
        let h = pixmap.height() as f32;
        let (strip_top, strip_h) = reader_banner_strip(m, h);
        erase_lines_overlapping(pixmap, line_bands, strip_top, h, 0.0, w);
        fill_rect(pixmap, 0.0, strip_top, w, strip_h, ink::paper());
        self.register_hit(0.0, strip_top, w, strip_h, Action::Noop);
        draw_hline(
            pixmap,
            margin,
            strip_top,
            w - margin,
            ink::wash(),
            m.px(2.0),
        );
        let ls = m.sp(24.0);
        let mid = strip_top + strip_h / 2.0;
        let base = mid + ls * 0.34;
        let close_w = m.px(TAP_H);
        let close_x = w - margin - close_w;
        draw_chevron(
            pixmap,
            margin + m.px(28.0),
            mid,
            m.px(18.0),
            true,
            ink::ink(),
            m.px(3.0),
        );
        let label = format!("Back to p. {}", back_page + 1);
        self.text_fit(
            pixmap,
            &self.fonts.sans_bold,
            &label,
            ls,
            margin + m.px(48.0),
            base,
            (close_x - m.px(16.0) - (margin + m.px(48.0))).max(m.px(40.0)),
            ink::ink(),
        );
        fill_rect(
            pixmap,
            close_x,
            strip_top + m.px(18.0),
            m.px(2.0),
            strip_h - m.px(36.0),
            ink::wash(),
        );
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            "×",
            m.sp(30.0),
            close_x + close_w / 2.0,
            mid + m.sp(30.0) * 0.30,
            ink::muted(),
        );
        self.register_hit(
            margin,
            strip_top,
            (close_x - margin).max(m.px(TAP_H)),
            strip_h,
            Action::JumpBack,
        );
        self.register_hit(
            close_x,
            strip_top,
            close_w,
            strip_h,
            Action::DismissJumpBack,
        );
    }

    /// Quiet optional progress footer in the compact strip below the page:
    /// a fine rule across the reading width and a small Hanken Grotesk
    /// readout. `Book` shows page and book percent; `Chapter` shows pages
    /// left in the chapter and chapter percent. No boxes, no touch target.
    fn draw_progress_footer(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        w: f32,
        margin: f32,
        book: &ruelle_core::Book,
        mode: FooterProgress,
    ) {
        let h = pixmap.height() as f32;
        let (strip_top, _) = reader_progress_strip(m, h);
        let (fraction, left, right) = match mode {
            FooterProgress::Off => return,
            FooterProgress::Book => {
                let pct = book.percent.min(100);
                (
                    pct as f32 / 100.0,
                    format!(
                        "p. {} of {}",
                        book.current_page + 1,
                        book.total_pages.max(1)
                    ),
                    format!("{pct}%"),
                )
            }
            FooterProgress::Chapter => {
                let (pages_left, pct) = book.chapter_progress();
                let left = match pages_left {
                    0 => "End of chapter".to_string(),
                    1 => "1 page left in chapter".to_string(),
                    n => format!("{n} pages left in chapter"),
                };
                (pct as f32 / 100.0, left, format!("{pct}%"))
            }
        };
        let feature_w = (w - margin * 2.0).max(0.0);
        let rule_y = strip_top + m.px(12.0);
        fill_rect(pixmap, margin, rule_y, feature_w, m.px(2.0), ink::wash());
        let filled_w = feature_w * fraction.clamp(0.0, 1.0);
        if filled_w > 0.0 {
            fill_rect(
                pixmap,
                margin,
                rule_y - m.px(1.0),
                filled_w,
                m.px(3.0),
                ink::faint(),
            );
        }
        let label_s = m.sp(18.0);
        let label_base = strip_top + m.px(42.0);
        self.caps(pixmap, &left, label_s, margin, label_base, ink::faint());
        let right_w = self.caps_width(&right, label_s);
        self.caps(
            pixmap,
            &right,
            label_s,
            w - margin - right_w,
            label_base,
            ink::faint(),
        );
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::type_complexity
    )]
    fn draw_rich_reader_page(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        book: &ruelle_core::Book,
        rich: &ruelle_core::layout::RichDocument,
        page: &ruelle_core::layout::RichPageLayout,
        typo: &ruelle_core::reader::TypographySettings,
        is_color: bool,
        line_bands: &mut Vec<(f32, f32)>,
        margin: f32,
        max_w: f32,
        w: f32,
        h: f32,
    ) {
        let page_chapter = book.active_page().map(|p| p.chapter_index).unwrap_or(0);
        let Some(chapter) = book.document.chapters.get(page_chapter) else {
            return;
        };
        let Some(rich_chapter) = rich.chapters.get(page_chapter) else {
            return;
        };
        let mut para_highlights: std::collections::HashMap<
            usize,
            Vec<(
                usize,
                ruelle_protocol::HighlightColour,
                Option<(usize, usize)>,
            )>,
        > = std::collections::HashMap::new();
        if !book.open_failed {
            for (i, hl) in self.state.highlights.iter().enumerate() {
                if hl.book_id != book.id {
                    continue;
                }
                let HighlightPlace::Text {
                    chapter_index,
                    start_paragraph,
                    end_paragraph,
                    ..
                } = hl.place
                else {
                    continue;
                };
                if chapter_index != page_chapter {
                    continue;
                }
                for p in start_paragraph..=end_paragraph {
                    if let Some(span) = hl.mark_span_in(page_chapter, p) {
                        para_highlights
                            .entry(p)
                            .or_default()
                            .push((i, hl.colour, span));
                    }
                }
            }
        }
        let live_span = self
            .active_selection
            .filter(|s| s.chapter_index == page_chapter)
            .map(|s| (s.paragraph_index, s.char_range()));
        let search_span = self
            .state
            .book_search_marker
            .filter(|m| m.chapter_index == page_chapter && m.start_char < m.end_char)
            .map(|m| (m.paragraph_index, (m.start_char, m.end_char)));
        let body_font = match typo.typeface {
            Typeface::Libron => self.fonts.libron.clone(),
            Typeface::Serif => self.fonts.serif.clone(),
            Typeface::Sans => self.fonts.sans.clone(),
        };
        let mut paragraph_zones: Vec<(usize, f32, f32)> = Vec::new();
        let dark = self.state.typography.night_mode;
        let _ = (w, h);
        let has_inline_units = page
            .units
            .iter()
            .any(|u| matches!(u, ruelle_core::layout::RichUnit::InlineImage(_)));
        let mut inline_by_line: Vec<Vec<ruelle_core::layout::RichInlineImageBox>> = Vec::new();
        if has_inline_units {
            let line_count = page
                .units
                .iter()
                .filter(|u| matches!(u, ruelle_core::layout::RichUnit::Line(_)))
                .count();
            inline_by_line.resize_with(line_count, Vec::new);
            for unit in &page.units {
                if let ruelle_core::layout::RichUnit::InlineImage(img) = unit {
                    if let Some(slot) = inline_by_line.get_mut(img.line_index as usize) {
                        slot.push(img.clone());
                    }
                }
            }
        }
        let mut line_cursor = 0usize;

        for unit in &page.units {
            match unit {
                ruelle_core::layout::RichUnit::Line(line) => {
                    let line_imgs: &[ruelle_core::layout::RichInlineImageBox] = if has_inline_units
                    {
                        let idx = line_cursor;
                        line_cursor += 1;
                        inline_by_line.get(idx).map(Vec::as_slice).unwrap_or(&[])
                    } else {
                        &[]
                    };
                    let Some(para) = rich_chapter.paragraphs.get(line.paragraph_index as usize)
                    else {
                        continue;
                    };
                    let Some(text) = chapter.paragraphs.get(line.paragraph_index as usize) else {
                        continue;
                    };
                    let y = line.baseline;
                    let font_size = line.font_size.max(1.0);
                    let line_h = font_size * typo.line_height;
                    if line.end_char > line.start_char {
                        line_bands.push((y - font_size * 0.90, y + font_size * 0.32));
                    }
                    let top = (y - font_size * 0.85).max(0.0);
                    // Pen marks go under the glyphs; positions come from a
                    // cheap advance-only pass that matches the drawing pass.
                    let line_para = line.paragraph_index as usize;
                    let intersects = |paragraph: usize, span: Option<(usize, usize)>| {
                        paragraph == line_para
                            && span.is_none_or(|(hs, he)| {
                                hs < line.end_char as usize && he > line.start_char as usize
                            })
                    };
                    let line_highlights = para_highlights
                        .get(&line_para)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let has_pen = line_highlights
                        .iter()
                        .any(|&(_, _, span)| intersects(line_para, span))
                        || live_span.is_some_and(|(p, span)| intersects(p, Some(span)))
                        || search_span.is_some_and(|(p, span)| intersects(p, Some(span)));
                    let (metrics, draw_after_marks) = if has_pen {
                        (
                            crate::draw::rich_line_positions_with_images(
                                &self.fonts,
                                typo.typeface,
                                para,
                                text,
                                line,
                                line_imgs,
                            ),
                            true,
                        )
                    } else {
                        (
                            crate::draw::draw_rich_line_with_images(
                                pixmap,
                                &self.fonts,
                                typo.typeface,
                                para,
                                text,
                                line,
                                line_imgs,
                            ),
                            false,
                        )
                    };
                    let char_x = &metrics.char_x;
                    let char_count = char_x.len().saturating_sub(1);
                    let line_x_end = if char_count > 0 {
                        char_x[char_count]
                    } else {
                        line.x
                    };
                    // An inline image between two characters advances the cursor
                    // before the following character. A word or span that ends
                    // at that boundary stops before the image, not after it.
                    let boundary_before_image = |abs_char: u32, x: f32| -> f32 {
                        line_imgs
                            .iter()
                            .filter(|img| img.at_char == abs_char)
                            .fold(x, |best, img| best.min(img.x))
                    };
                    let span_rect = |span: Option<(usize, usize)>| -> Option<(f32, f32)> {
                        match span {
                            None => {
                                let end = boundary_before_image(line.end_char, line_x_end);
                                let lw = end - line.x;
                                (lw > 0.0).then_some((line.x, lw))
                            }
                            Some((hs, he)) => {
                                let ls = line.start_char as usize;
                                let le = line.end_char as usize;
                                let lo = hs.max(ls);
                                let hi = he.min(le);
                                if lo >= hi {
                                    return None;
                                }
                                let local_lo = (lo - ls).min(char_count);
                                let local_hi = (hi - ls).min(char_count);
                                let sx = char_x[local_lo];
                                let ex = boundary_before_image(
                                    line.start_char + local_hi as u32,
                                    char_x[local_hi],
                                );
                                Some((sx, (ex - sx).max(m.px(8.0))))
                            }
                        }
                    };
                    for &(hl_idx, pen, span) in line_highlights {
                        if intersects(line_para, span) {
                            if let Some((sx, sw)) = span_rect(span) {
                                draw_pen_mark(
                                    pixmap,
                                    sx,
                                    y,
                                    sw,
                                    font_size,
                                    pen,
                                    is_color,
                                    m.px(2.0),
                                );
                                if !self.reader_has_modal() {
                                    self.register_hit(
                                        sx,
                                        top,
                                        sw,
                                        line_h,
                                        Action::OpenHighlight(hl_idx),
                                    );
                                }
                            }
                        }
                    }
                    if let Some((live_para, span)) = live_span {
                        if intersects(live_para, Some(span)) {
                            if let Some((sx, sw)) = span_rect(Some(span)) {
                                draw_pen_mark(
                                    pixmap,
                                    sx,
                                    y,
                                    sw,
                                    font_size,
                                    self.state.active_pen,
                                    is_color,
                                    m.px(2.0),
                                );
                            }
                        }
                    }
                    if let Some((search_para, span)) = search_span {
                        if intersects(search_para, Some(span)) {
                            if let Some((sx, sw)) = span_rect(Some(span)) {
                                draw_pen_mark(
                                    pixmap,
                                    sx,
                                    y,
                                    sw,
                                    font_size,
                                    HighlightColour::Blue,
                                    is_color,
                                    m.px(2.0),
                                );
                            }
                        }
                    }

                    // List markers sit in the hanging indent before the text.
                    if line.flags & ruelle_core::layout::LINE_FIRST != 0 {
                        if let Some(marker) = para.block.marker_text() {
                            let msize = font_size * 0.92;
                            let mw = measure_text(&body_font, &marker, msize);
                            let mx = (line.x - mw - font_size * 0.35).max(margin * 0.5);
                            draw_text(pixmap, &body_font, &marker, msize, mx, y, ink::ink());
                        }
                    }

                    // Word hit boxes for long-press selection.
                    if (line.start_byte as usize) <= (line.end_byte as usize)
                        && (line.end_byte as usize) <= text.len()
                    {
                        let slice = &text[line.start_byte as usize..line.end_byte as usize];
                        let mut local_char = 0usize;
                        let mut word_start: Option<usize> = None;
                        for ch in slice.chars() {
                            if ch.is_whitespace() {
                                if let Some(ws) = word_start.take() {
                                    if local_char < char_x.len() {
                                        let wx = char_x[ws];
                                        let end_pos = local_char.min(char_count);
                                        let wx_end = boundary_before_image(
                                            line.start_char + end_pos as u32,
                                            char_x[end_pos],
                                        );
                                        let pad = m.px(4.0);
                                        self.word_boxes.push(crate::WordBox {
                                            rect: Rect {
                                                x: (wx - pad).max(0.0) as u32,
                                                y: top as u32,
                                                width: ((wx_end - wx) + pad * 2.0).max(m.px(12.0))
                                                    as u32,
                                                height: line_h.max(1.0) as u32,
                                            },
                                            chapter_index: page_chapter,
                                            paragraph_index: line.paragraph_index as usize,
                                            start_char: line.start_char as usize + ws,
                                            end_char: line.start_char as usize + local_char,
                                        });
                                    }
                                }
                            } else if word_start.is_none() {
                                word_start = Some(local_char);
                            }
                            local_char += 1;
                            if local_char > char_count {
                                break;
                            }
                        }
                        if let Some(ws) = word_start {
                            if local_char > ws && local_char <= char_x.len() {
                                let wx = char_x[ws];
                                let end_pos = local_char.min(char_count);
                                let wx_end = boundary_before_image(
                                    line.start_char + end_pos as u32,
                                    char_x[end_pos],
                                );
                                let pad = m.px(4.0);
                                self.word_boxes.push(crate::WordBox {
                                    rect: Rect {
                                        x: (wx - pad).max(0.0) as u32,
                                        y: top as u32,
                                        width: ((wx_end - wx) + pad * 2.0).max(m.px(12.0)) as u32,
                                        height: line_h.max(1.0) as u32,
                                    },
                                    chapter_index: page_chapter,
                                    paragraph_index: line.paragraph_index as usize,
                                    start_char: line.start_char as usize + ws,
                                    end_char: line.start_char as usize + local_char,
                                });
                            }
                        }
                    }

                    if draw_after_marks {
                        crate::draw::draw_rich_line_with_images(
                            pixmap,
                            &self.fonts,
                            typo.typeface,
                            para,
                            text,
                            line,
                            line_imgs,
                        );
                    }
                    if !self.reader_has_modal() {
                        for link in para.links() {
                            let Some(target) = link.target else {
                                continue;
                            };
                            let lo = (link.start as usize).max(line.start_char as usize);
                            let hi = (link.end as usize).min(line.end_char as usize);
                            if lo >= hi {
                                continue;
                            }
                            let local_lo = (lo - line.start_char as usize).min(char_count);
                            let local_hi = (hi - line.start_char as usize).min(char_count);
                            let sx = char_x[local_lo];
                            let ex = boundary_before_image(
                                line.start_char + local_hi as u32,
                                char_x[local_hi],
                            );
                            let pad_x = m.px(6.0);
                            let min_w = m.px(44.0);
                            let inset = ((min_w - (ex - sx)) / 2.0).max(0.0);
                            let x = (sx - pad_x - inset).max(0.0);
                            let width = ((ex - sx) + inset * 2.0 + pad_x * 2.0).max(min_w);
                            let top = (y - font_size * 0.95).max(0.0);
                            let height = line_h.max(m.px(28.0));
                            self.register_hit(
                                x,
                                top,
                                width,
                                height,
                                Action::FollowLink {
                                    chapter_index: target.chapter_index,
                                    paragraph_index: target.paragraph_index,
                                    char_offset: target.char_offset,
                                },
                            );
                        }
                    }
                    for img in line_imgs {
                        if let Some(orig) = para.inline_images().get(img.image_index as usize) {
                            crate::draw::draw_epub_image_at(
                                pixmap,
                                &book.document,
                                &orig.href,
                                img.x,
                                img.y,
                                img.width,
                                img.height,
                                &self.fonts,
                                dark,
                                is_color,
                            );
                        }
                    }
                    if let Some(zone) = paragraph_zones
                        .iter_mut()
                        .find(|z| z.0 == line.paragraph_index as usize)
                    {
                        zone.2 = zone.2.max(y + font_size * 0.35);
                    } else {
                        paragraph_zones.push((
                            line.paragraph_index as usize,
                            top,
                            y + font_size * 0.35,
                        ));
                    }
                }
                ruelle_core::layout::RichUnit::Image(img) => {
                    crate::draw::draw_epub_image(
                        pixmap,
                        &book.document,
                        img,
                        &self.fonts,
                        dark,
                        is_color,
                    );
                }
                ruelle_core::layout::RichUnit::Rule(rule) => {
                    fill_rect(pixmap, rule.x, rule.y, rule.width, rule.height, ink::rule());
                }
                ruelle_core::layout::RichUnit::InlineImage(_) => {}
                ruelle_core::layout::RichUnit::TableLabel(label) => {
                    draw_text(
                        pixmap,
                        &self.fonts.display,
                        &label.text,
                        label.font_size,
                        label.x,
                        label.baseline,
                        ink::ink(),
                    );
                }
            }
        }
        for (p_idx, top, bottom) in paragraph_zones {
            self.paragraph_zones.push((
                Rect {
                    x: margin.max(0.0) as u32,
                    y: top.max(0.0) as u32,
                    width: max_w.max(1.0) as u32,
                    height: (bottom - top).max(1.0) as u32,
                },
                p_idx,
            ));
        }
    }

    /// Calm error page when a book file is missing or damaged: keeps the
    /// running head and a way back, and shows the stored error text as data.
    fn draw_open_error(&mut self, pixmap: &mut Pixmap, m: Metrics, book: &ruelle_core::Book) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Library", Action::OpenLibrary),
            HeadRight::Battery,
        );
        let title = if book.title.trim().is_empty() {
            "This book".to_string()
        } else {
            book.title.clone()
        };
        let mut y = self.title_block(pixmap, m, top, Some("Could not open"), &title, false, None);
        y = self.double_rule(pixmap, m, y);
        y += m.px(32.0);

        let bh = m.px(TAP_H);
        let btn_y = h - margin - bh - m.px(8.0);
        let limit = btn_y - m.px(24.0);
        let paragraphs: Vec<String> = book
            .document
            .chapters
            .first()
            .map(|c| c.paragraphs.clone())
            .unwrap_or_default();
        let mut cursor = y;
        let mut first = true;
        for para in paragraphs {
            // The title block already says this.
            let text = para.trim();
            let text = text
                .strip_prefix("Ruelle could not open this book.")
                .unwrap_or(text)
                .trim();
            if text.is_empty() {
                continue;
            }
            let (font, size, line_h, color) = if first {
                (
                    self.fonts.serif.clone(),
                    m.sp(34.0),
                    m.sp(34.0) * 1.36,
                    ink::ink(),
                )
            } else {
                (
                    self.fonts.sans.clone(),
                    m.sp(24.0),
                    m.sp(24.0) * 1.42,
                    ink::muted(),
                )
            };
            first = false;
            let avail = (limit - cursor).max(0.0);
            if avail < line_h {
                break;
            }
            let max_lines = (avail / line_h).floor() as usize;
            let lines = wrap_clamped(&font, text, size, max_w, max_lines);
            for line in lines {
                cursor += line_h;
                draw_text(
                    pixmap,
                    &font,
                    &line,
                    size,
                    margin,
                    cursor - size * 0.30,
                    color,
                );
            }
            cursor += m.px(18.0);
            if cursor >= limit {
                break;
            }
        }

        if let Some(idx) = self.state.books.iter().position(|b| b.id == book.id) {
            self.button_primary(
                pixmap,
                m,
                margin,
                btn_y,
                max_w,
                bh,
                "Try again",
                Action::OpenBook(idx),
            );
        }
    }

    fn draw_pdf_page(&mut self, pixmap: &mut Pixmap, m: Metrics, book: &ruelle_core::Book) {
        let w = pixmap.width();
        let h = pixmap.height();
        let Some(pdf) = book.pdf.as_ref() else {
            return;
        };
        let parts = pdf.parts_for_page(book.current_page, w, h, book.pdf_zoom);
        let part = book.pdf_part.min(parts.saturating_sub(1));
        let key = pdf.key_for(book.current_page, part, w, h, book.pdf_zoom);
        let failed = pdf.failed_for(&key);
        let displayed = if failed {
            None
        } else {
            pdf.displayed_page().map(|(_, page)| page)
        };
        if let Some(page) = displayed {
            let dark = self.state.typography.night_mode;
            let dst = pixmap.data_mut();
            let pw = page.width.min(w) as usize;
            let ph = page.height.min(h) as usize;
            let dst_w = w as usize;
            for y in 0..ph {
                for x in 0..pw {
                    let src = page.pixels[y * page.width as usize + x];
                    let v = if dark { 255u8.saturating_sub(src) } else { src };
                    let i = (y * dst_w + x) * 4;
                    dst[i] = v;
                    dst[i + 1] = v;
                    dst[i + 2] = v;
                    dst[i + 3] = 255;
                }
            }
        } else {
            // Blank page with its page number (first frame, empty page, or
            // broken/refused page).
            let label = format!("{}", book.current_page + 1);
            let size = m.sp(34.0);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                &label,
                size,
                w as f32 / 2.0,
                h as f32 / 2.0 + size * 0.34,
                ink::muted(),
            );
        }
    }

    fn draw_reader_overlay(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        book: &ruelle_core::Book,
        is_color: bool,
        line_bands: &[(f32, f32)],
    ) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let bar_h = m.px(HEAD_BAR);

        // Any tap on the exposed page outside the top bar or open panel closes
        // the overlay without turning the page (#71).
        self.register_hit(0.0, 0.0, w, h, Action::CloseReaderOverlay);

        erase_lines_overlapping(pixmap, line_bands, 0.0, bar_h, 0.0, w);
        fill_rect(pixmap, 0.0, 0.0, w, bar_h, ink::paper());
        draw_hline(pixmap, 0.0, bar_h - m.px(2.0), w, ink::ink(), m.px(2.0));
        self.register_hit(0.0, 0.0, w, bar_h, Action::Noop);

        let ls = m.sp(22.0);
        let base = bar_h / 2.0 + ls * 0.36;
        draw_chevron(
            pixmap,
            margin + m.px(8.0),
            bar_h / 2.0,
            m.px(22.0),
            true,
            ink::ink(),
            m.px(4.0),
        );
        let lw = self.caps(pixmap, "Library", ls, margin + m.px(32.0), base, ink::ink());
        self.register_hit(
            0.0,
            0.0,
            margin + m.px(72.0) + lw,
            bar_h,
            Action::OpenLibrary,
        );

        let items = [
            (
                "Display",
                Action::ToggleTypography,
                self.state.typography_sheet_open,
            ),
            (
                "Highlights",
                Action::ToggleHighlightsPanel,
                self.state.highlights_panel_open,
            ),
            ("Contents", Action::ToggleToc, self.state.toc_open),
            ("Search", Action::OpenBookSearch, false),
        ];
        let mut rx = w - margin;
        let gap = m.px(28.0);
        for (label, action, active) in items {
            let tw = self.caps_width(label, ls);
            let x = rx - tw;
            self.caps(
                pixmap,
                label,
                ls,
                x,
                base,
                if active { ink::ink() } else { ink::muted() },
            );
            if active {
                fill_rect(pixmap, x, base + m.px(12.0), tw, m.px(4.0), ink::ink());
            }
            self.register_hit(x - gap / 2.0, 0.0, tw + gap, bar_h, action);
            rx = x - gap;
        }

        let panel_top = bar_h + m.px(24.0);
        let pw = w - margin * 2.0;
        if self.state.highlights_panel_open || self.state.toc_open {
            fill_rect(pixmap, 0.0, bar_h, w, panel_top - bar_h, ink::paper());
        }

        if self.state.highlights_panel_open {
            let mut order: Vec<(usize, usize, usize)> = self
                .state
                .highlights
                .iter()
                .enumerate()
                .filter(|(_, hl)| hl.book_id == book.id)
                .map(|(i, hl)| (hl.chapter_index, hl.paragraph_index, i))
                .collect();
            order.sort_unstable();
            let count = order.len();
            let row_h = m.px(140.0);
            let max_ph = (h * 0.66).round();
            let fits = ((max_ph - m.px(156.0)) / row_h).floor().max(1.0) as usize;
            let per_page = if count > fits {
                ((max_ph - m.px(156.0) - m.px(TAP_H)) / row_h)
                    .floor()
                    .max(1.0) as usize
            } else {
                fits
            };
            let total_pages = count.div_ceil(per_page).max(1);
            let page = self.state.highlights_page.min(total_pages - 1);
            self.state.highlights_page = page;
            let shown = count.saturating_sub(page * per_page).min(per_page);
            let pager_h = if total_pages > 1 { m.px(TAP_H) } else { 0.0 };
            let rows_h = if count == 0 {
                m.px(260.0)
            } else {
                shown as f32 * row_h
            };
            let ph = (m.px(156.0) + rows_h + pager_h).min(max_ph);
            erase_lines_overlapping(pixmap, line_bands, bar_h, panel_top + ph, 0.0, w);
            fill_rect(pixmap, margin, panel_top, pw, ph, ink::paper());
            stroke_rect(pixmap, margin, panel_top, pw, ph, ink::ink(), m.px(4.0));
            self.register_hit(margin, panel_top, pw, ph, Action::Noop);
            let inner = margin + m.px(36.0);
            let iw = pw - m.px(72.0);
            let ts = m.sp(52.0);
            let title_base = panel_top + m.px(92.0);
            draw_text(
                pixmap,
                &self.fonts.display,
                "Highlights",
                ts,
                inner,
                title_base,
                ink::ink(),
            );
            let done_w = measure_text(&self.fonts.sans_bold, "Done", m.sp(24.0));
            let done_x = inner + iw - done_w;
            self.text_link(pixmap, m, "Done", done_x, title_base - m.px(4.0));
            self.register_hit(
                done_x - m.px(32.0),
                panel_top,
                done_w + m.px(68.0),
                m.px(122.0),
                Action::CloseReaderOverlay,
            );
            let mut y = panel_top + m.px(122.0);
            draw_hline(pixmap, inner, y, inner + iw, ink::ink(), m.px(4.0));
            draw_hline(
                pixmap,
                inner,
                y + m.px(8.0),
                inner + iw,
                ink::ink(),
                m.px(2.0),
            );
            y += m.px(10.0);

            // In reading order, one page at a time. Only the visible rows are
            // copied out of the highlight list.
            let items: Vec<(usize, HighlightColour, String, String)> = order
                .iter()
                .skip(page * per_page)
                .take(per_page)
                .filter_map(|&(_, _, i)| {
                    self.state
                        .highlights
                        .get(i)
                        .map(|hl| (i, hl.colour, hl.selected_text.clone(), hl.note.clone()))
                })
                .collect();
            if items.is_empty() {
                let cy = panel_top + ph * 0.5;
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif_italic,
                    "No highlights yet.",
                    m.sp(34.0),
                    w / 2.0,
                    cy,
                    ink::muted(),
                );
            } else {
                for (idx, pen, quote, note) in items {
                    let qs = m.sp(32.0);
                    let q = truncate_to_width(&self.fonts.serif, &quote, qs, iw);
                    let qb = y + m.px(58.0);
                    let qw = measure_text(&self.fonts.serif, &q, qs);
                    if !q.is_empty() {
                        draw_pen_mark(pixmap, inner, qb, qw, qs, pen, is_color, m.px(2.0));
                    }
                    draw_text(pixmap, &self.fonts.serif, &q, qs, inner, qb, ink::ink());
                    let meta = display_note(&note);
                    self.text_fit(
                        pixmap,
                        &self.fonts.serif_italic.clone(),
                        &meta,
                        m.sp(28.0),
                        inner,
                        y + m.px(108.0),
                        iw,
                        ink::muted(),
                    );
                    draw_hline(
                        pixmap,
                        inner,
                        y + row_h - m.px(2.0),
                        inner + iw,
                        ink::wash(),
                        m.px(2.0),
                    );
                    self.register_hit(margin, y, pw, row_h, Action::OpenHighlight(idx));
                    y += row_h;
                }
                self.pager(
                    pixmap,
                    m,
                    panel_top + ph - pager_h,
                    page,
                    total_pages,
                    Action::HighlightsPrevPage,
                    Action::HighlightsNextPage,
                );
            }
        }

        if self.state.toc_open {
            let row_h = m.px(TAP_H);
            let toc = &book.document.toc;
            // Entry of the chapter on screen: the last one starting at or
            // before it (untitled continuation files have no entry).
            let here = if book.is_pdf_page_view() {
                book.document
                    .chapters
                    .iter()
                    .rposition(|c| c.spine_index <= book.current_page)
                    .unwrap_or(0)
            } else {
                book.pages
                    .get(book.current_page)
                    .map(|p| p.chapter_index)
                    .unwrap_or(0)
            };
            let current_entry = toc.iter().rposition(|e| e.chapter_index <= here);
            let max_ph = (h * 0.62).round();
            let fits = ((max_ph - m.px(156.0)) / row_h).floor().max(1.0) as usize;
            let per_page = if toc.len() > fits {
                // Room for the pager row.
                ((max_ph - m.px(156.0) - m.px(TAP_H)) / row_h)
                    .floor()
                    .max(1.0) as usize
            } else {
                fits
            };
            let total_pages = toc.len().div_ceil(per_page).max(1);
            let page = self
                .state
                .toc_page
                .unwrap_or_else(|| current_entry.unwrap_or(0) / per_page)
                .min(total_pages - 1);
            self.state.toc_page = Some(page);
            let shown = toc
                .len()
                .saturating_sub(page * per_page)
                .min(per_page)
                .max(1);
            let pager_h = if total_pages > 1 { m.px(TAP_H) } else { 0.0 };
            let ph = (m.px(156.0) + shown as f32 * row_h + pager_h).min(max_ph);
            erase_lines_overlapping(pixmap, line_bands, bar_h, panel_top + ph, 0.0, w);
            fill_rect(pixmap, margin, panel_top, pw, ph, ink::paper());
            stroke_rect(pixmap, margin, panel_top, pw, ph, ink::ink(), m.px(4.0));
            self.register_hit(margin, panel_top, pw, ph, Action::Noop);
            let inner = margin + m.px(36.0);
            let iw = pw - m.px(72.0);
            let title_base = panel_top + m.px(92.0);
            draw_text(
                pixmap,
                &self.fonts.display,
                "Contents",
                m.sp(52.0),
                inner,
                title_base,
                ink::ink(),
            );
            let done_w = measure_text(&self.fonts.sans_bold, "Done", m.sp(24.0));
            let done_x = inner + iw - done_w;
            self.text_link(pixmap, m, "Done", done_x, title_base - m.px(4.0));
            self.register_hit(
                done_x - m.px(32.0),
                panel_top,
                done_w + m.px(68.0),
                m.px(122.0),
                Action::CloseReaderOverlay,
            );
            let mut y = panel_top + m.px(122.0);
            draw_hline(pixmap, inner, y, inner + iw, ink::ink(), m.px(4.0));
            draw_hline(
                pixmap,
                inner,
                y + m.px(8.0),
                inner + iw,
                ink::ink(),
                m.px(2.0),
            );
            y += m.px(10.0);
            // Numeral column as wide as the widest numeral on this page.
            let num_col = (page * per_page..(page * per_page + per_page).min(toc.len()))
                .map(|n| measure_text(&self.fonts.serif_italic, &roman(n + 1), m.sp(28.0)))
                .fold(0.0f32, f32::max)
                .max(m.px(56.0))
                + m.px(16.0);
            for (n, entry) in toc.iter().enumerate().skip(page * per_page).take(per_page) {
                let base = y + row_h / 2.0 + m.sp(34.0) * 0.32;
                let current = current_entry == Some(n);
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &roman(n + 1),
                    m.sp(28.0),
                    inner,
                    base,
                    ink::faint(),
                );
                let font = if current {
                    self.fonts.display.clone()
                } else {
                    self.fonts.serif.clone()
                };
                let tw = self.text_fit(
                    pixmap,
                    &font,
                    &entry.title,
                    m.sp(34.0),
                    inner + num_col,
                    base,
                    iw - num_col - m.px(38.0),
                    ink::ink(),
                );
                if current {
                    fill_circle(
                        pixmap,
                        inner + num_col + tw + m.px(14.0),
                        base - m.px(6.0),
                        m.px(6.0),
                        ink::ink(),
                    );
                }
                draw_hline(
                    pixmap,
                    inner,
                    y + row_h - m.px(2.0),
                    inner + iw,
                    ink::wash(),
                    m.px(2.0),
                );
                self.register_hit(
                    margin,
                    y,
                    pw,
                    row_h,
                    Action::JumpToChapter(entry.chapter_index),
                );
                y += row_h;
            }
            self.pager(
                pixmap,
                m,
                panel_top + ph - pager_h,
                page,
                total_pages,
                Action::TocPrevPage,
                Action::TocNextPage,
            );
        }

        if self.state.typography_sheet_open {
            self.draw_display_sheet(pixmap, m, line_bands);
        } else if self.state.goto_page_open {
            // "Go to page" number keypad sheet (#73)
            let top_rule = m.px(10.0);
            let header_h = m.px(TAP_H);
            let field_h = m.px(TAP_H);
            let key_gap = m.px(14.0);
            let key_h = m.px(TAP_H);
            let pad_bottom = m.px(20.0);
            let sh = top_rule
                + header_h
                + field_h
                + m.px(24.0)
                + key_h * 4.0
                + key_gap * 3.0
                + pad_bottom;
            let sy = h - sh;
            erase_lines_overlapping(pixmap, line_bands, sy, h, 0.0, w);
            fill_rect(pixmap, 0.0, sy, w, sh, ink::paper());
            draw_hline(pixmap, 0.0, sy, w, ink::ink(), m.px(4.0));
            draw_hline(pixmap, 0.0, sy + m.px(8.0), w, ink::ink(), m.px(2.0));
            self.register_hit(0.0, sy, w, sh, Action::Noop);

            let header_mid = sy + top_rule + header_h / 2.0;
            let label_base = header_mid + m.sp(20.0) * 0.36;
            self.caps(
                pixmap,
                "Go to page",
                m.sp(20.0),
                margin,
                label_base,
                ink::ink(),
            );
            let range_lbl = format!("1 – {}", book.total_pages);
            let rw = self.caps_width(&range_lbl, m.sp(18.0));
            self.caps(
                pixmap,
                &range_lbl,
                m.sp(18.0),
                w - margin - rw,
                header_mid + m.sp(18.0) * 0.36,
                ink::muted(),
            );
            let mut y = sy + top_rule + header_h;

            // Input field + Go button
            let go_w = m.px(160.0);
            let gap = m.px(16.0);
            let field_w = pw - go_w - gap;
            stroke_rect(pixmap, margin, y, field_w, field_h, ink::ink(), m.px(3.0));
            let draft = self.state.goto_page_draft.clone();
            let parsed = draft.parse::<usize>().ok();
            let valid_page = parsed.filter(|&n| n >= 1 && n <= book.total_pages);
            let fs = m.sp(38.0);
            let base = y + field_h / 2.0 + fs * 0.34;
            if draft.is_empty() {
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    "Enter page number",
                    m.sp(30.0),
                    margin + m.px(24.0),
                    y + field_h / 2.0 + m.sp(30.0) * 0.32,
                    ink::faint(),
                );
            } else {
                let shown = format!("{draft}|");
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    &shown,
                    fs,
                    margin + m.px(24.0),
                    base,
                    ink::ink(),
                );
                let dw = measure_text(&self.fonts.sans_bold, &shown, fs);
                let preview = if let Some(n) = valid_page {
                    let title = book.page_title_at(n - 1);
                    if title.is_empty() {
                        String::new()
                    } else {
                        title
                    }
                } else {
                    "Out of range".to_string()
                };
                if !preview.is_empty() {
                    let px_start = margin + m.px(44.0) + dw;
                    let avail = (margin + field_w - m.px(20.0) - px_start).max(0.0);
                    if avail > m.px(40.0) {
                        self.text_fit(
                            pixmap,
                            &self.fonts.serif_italic.clone(),
                            &preview,
                            m.sp(26.0),
                            px_start,
                            y + field_h / 2.0 + m.sp(26.0) * 0.32,
                            avail,
                            ink::muted(),
                        );
                    }
                }
            }
            if valid_page.is_some() {
                self.button_primary(
                    pixmap,
                    m,
                    margin + field_w + gap,
                    y,
                    go_w,
                    field_h,
                    "Go",
                    Action::ConfirmGoToPage,
                );
            } else {
                self.button_secondary(
                    pixmap,
                    m,
                    margin + field_w + gap,
                    y,
                    go_w,
                    field_h,
                    "Go",
                    None,
                );
            }
            y += field_h + m.px(24.0);

            // 4x3 numeric keypad
            let key_w = (pw - key_gap * 2.0) / 3.0;
            let rows: [[(&str, Action); 3]; 4] = [
                [
                    ("1", Action::GoToPageDigit('1')),
                    ("2", Action::GoToPageDigit('2')),
                    ("3", Action::GoToPageDigit('3')),
                ],
                [
                    ("4", Action::GoToPageDigit('4')),
                    ("5", Action::GoToPageDigit('5')),
                    ("6", Action::GoToPageDigit('6')),
                ],
                [
                    ("7", Action::GoToPageDigit('7')),
                    ("8", Action::GoToPageDigit('8')),
                    ("9", Action::GoToPageDigit('9')),
                ],
                [
                    ("Cancel", Action::CloseGoToPage),
                    ("0", Action::GoToPageDigit('0')),
                    ("Delete", Action::GoToPageBackspace),
                ],
            ];
            for row in rows {
                for (c, (label, act)) in row.into_iter().enumerate() {
                    let kx = margin + c as f32 * (key_w + key_gap);
                    stroke_rect(pixmap, kx, y, key_w, key_h, ink::rule(), m.px(2.0));
                    let is_digit = label.len() == 1;
                    let ks = if is_digit { m.sp(38.0) } else { m.sp(26.0) };
                    let font = if is_digit {
                        &self.fonts.sans_bold
                    } else {
                        &self.fonts.sans
                    };
                    draw_text_centered(
                        pixmap,
                        font,
                        label,
                        ks,
                        kx + key_w / 2.0,
                        y + key_h / 2.0 + ks * 0.34,
                        if is_digit { ink::ink() } else { ink::muted() },
                    );
                    self.register_hit(kx, y, key_w, key_h, act);
                }
                y += key_h + key_gap;
            }
        } else {
            // Interactive progress bar: book/title metadata, page/chapter/
            // percent, Go to page, and the scrubber at the bottom.
            let sh = m.px(264.0);
            let sy = h - sh;
            erase_lines_overlapping(pixmap, line_bands, sy, h, 0.0, w);
            fill_rect(pixmap, 0.0, sy, w, sh, ink::paper());
            draw_hline(pixmap, 0.0, sy, w, ink::ink(), m.px(4.0));
            draw_hline(pixmap, 0.0, sy + m.px(8.0), w, ink::ink(), m.px(2.0));
            self.register_hit(0.0, sy, w, sh, Action::Noop);

            let preview_page = self
                .state
                .scrubber_preview_page
                .unwrap_or(book.current_page)
                .min(book.total_pages.saturating_sub(1));
            let has_pending_jump = self
                .state
                .scrubber_preview_page
                .is_some_and(|p| p != book.current_page);
            let preview_chapter = Some(book.page_title_at(preview_page))
                .filter(|chapter| hero_chapter_shown(&book.title, chapter))
                .unwrap_or_default();

            // Running metadata row: book title left, chapter right (both the
            // information the old header and footer carried).
            let ms = m.sp(18.0);
            let mb = sy + m.px(44.0);
            let side_max = ((pw - m.px(32.0)) / 2.0).max(m.px(80.0));
            self.caps_fit(pixmap, &book.title, ms, margin, mb, side_max, ink::muted());
            let chap_caps = truncate_tracked_to_width(
                &self.fonts.sans_bold,
                &preview_chapter.to_uppercase(),
                ms,
                side_max,
                0.16,
            );
            let chw = measure_tracked(&self.fonts.sans_bold, &chap_caps, ms, ms * 0.16);
            self.caps(pixmap, &chap_caps, ms, w - margin - chw, mb, ink::faint());

            // Progress row: page, percent and chapter left; Go (when
            // scrubbing) and Go to page right.
            let btn_h = m.px(TAP_H);
            let row_y = sy + m.px(50.0);
            let ls = m.sp(24.0);
            let row_base = row_y + btn_h / 2.0 + m.sp(28.0) * 0.32;
            let goto_lbl = "Go to page";
            let goto_tw = measure_text(&self.fonts.sans_bold, goto_lbl, ls);
            let go_w = if has_pending_jump { m.px(TAP_H) } else { 0.0 };
            let btn_gap = if has_pending_jump { m.px(32.0) } else { 0.0 };
            let right_reserved = goto_tw + m.px(48.0) + go_w + btn_gap + m.px(16.0);

            let goto_x = w - margin - goto_tw;
            self.text_link(pixmap, m, goto_lbl, goto_x, row_base);
            self.register_hit(
                goto_x - m.px(20.0),
                row_y,
                (goto_tw + m.px(40.0)).max(m.px(TAP_H)),
                btn_h,
                Action::OpenGoToPage,
            );

            if has_pending_jump {
                let go_x = goto_x - m.px(20.0) - btn_gap - go_w;
                self.button_primary(
                    pixmap,
                    m,
                    go_x,
                    row_y,
                    go_w,
                    btn_h,
                    "Go",
                    Action::ConfirmScrubberJump,
                );
            }

            let pct = if has_pending_jump {
                if book.total_pages <= 1 {
                    book.percent
                } else {
                    ((preview_page * 100) / (book.total_pages - 1)).min(100) as u8
                }
            } else {
                book.percent
            };
            let preview_line = {
                let base = format!(
                    "p. {} of {} · {}%",
                    preview_page + 1,
                    book.total_pages.max(1),
                    pct
                );
                let chapter = if book.is_pdf_page_view() {
                    None
                } else {
                    book.chapter_progress_at(preview_page).map(
                        |(pages_left, _, _)| match pages_left {
                            0 => "End of chapter".to_string(),
                            1 => "1 p. left in ch.".to_string(),
                            n => format!("{n} pp. left in ch."),
                        },
                    )
                };
                match chapter {
                    Some(chapter) => format!("{base} · {chapter}"),
                    None => base,
                }
            };
            self.text_fit(
                pixmap,
                &self.fonts.serif.clone(),
                &preview_line,
                m.sp(28.0),
                margin,
                row_base,
                (pw - right_reserved).max(m.px(120.0)),
                ink::ink(),
            );

            // Interactive progress track
            let track_y = sy + m.px(186.0);
            let frac = if book.total_pages <= 1 {
                0.0
            } else {
                (preview_page as f32 / (book.total_pages - 1) as f32).clamp(0.0, 1.0)
            };
            self.slider_track(pixmap, m, margin, track_y, pw, frac);
            if has_pending_jump {
                fill_circle(pixmap, margin + pw * frac, track_y, m.px(6.0), ink::ink());
            }
            self.scrubber_track = Some(Rect {
                x: margin.max(0.0) as u32,
                y: (track_y - m.px(TAP_H) / 2.0).max(0.0) as u32,
                width: pw.max(1.0) as u32,
                height: m.px(TAP_H) as u32,
            });

            // Endpoints
            let es = m.sp(18.0);
            let eb = sy + m.px(252.0);
            self.caps(pixmap, "1", es, margin, eb, ink::faint());
            let end_lbl = format!("{}", book.total_pages);
            let ew = self.caps_width(&end_lbl, es);
            self.caps(pixmap, &end_lbl, es, w - margin - ew, eb, ink::faint());
        }
    }

    /// The reader's Display sheet: at most 40% of the screen high, three tabs
    /// (Text / Page / Light; Page / Light for PDF page view) in the head,
    /// label-left rows with sliders and drawn icon choices, and no boxes around
    /// choices.
    fn draw_display_sheet(&mut self, pixmap: &mut Pixmap, m: Metrics, line_bands: &[(f32, f32)]) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let row_h = m.px(TAP_H);
        let head_h = m.px(TAP_H);
        let top_rule = m.px(10.0);
        let bottom_pad = m.px(14.0);
        let active_book = self.state.active_book().cloned();
        let is_pdf = active_book
            .as_ref()
            .is_some_and(|b| b.is_pdf() && b.pdf.is_some() && !b.open_failed);
        let pdf_has_text = active_book.as_ref().is_some_and(|b| b.pdf_has_text());
        let pdf_page_view = active_book.as_ref().is_some_and(|b| b.is_pdf_page_view());
        let pdf_text_ready = active_book.as_ref().is_some_and(|b| b.pdf_text_ready());
        // A PDF page (or text extraction still in progress) has no typography
        // controls, so the sheet offers Page and Light only.
        let pdf_page_only = is_pdf && (pdf_page_view || !pdf_text_ready);
        let show_pdf_view_row = is_pdf && pdf_has_text;
        let tab = if pdf_page_only && self.state.display_tab == DisplayTab::Text {
            DisplayTab::Page
        } else {
            self.state.display_tab
        };
        let light_rows = if self.has_warmth { 2 } else { 1 };
        let page_rows = if pdf_page_only {
            usize::from(show_pdf_view_row) + usize::from(pdf_page_view) + 1
        } else {
            usize::from(show_pdf_view_row) + 3
        };
        let row_count = match tab {
            DisplayTab::Text => 3,
            DisplayTab::Page => page_rows,
            DisplayTab::Light => light_rows,
        };
        let desired = top_rule + head_h + row_h * row_count as f32 + bottom_pad;
        let max_sh = (h * 0.40).floor();
        let sh = desired.min(max_sh);
        let sy = h - sh;
        erase_lines_overlapping(pixmap, line_bands, sy, h, 0.0, w);
        fill_rect(pixmap, 0.0, sy, w, sh, ink::paper());
        draw_hline(pixmap, 0.0, sy, w, ink::ink(), m.px(4.0));
        draw_hline(pixmap, 0.0, sy + m.px(8.0), w, ink::ink(), m.px(2.0));
        self.register_hit(0.0, sy, w, sh, Action::Noop);

        // Head: letter-spaced caps tabs, active ink with underline, Done right.
        let ls = m.sp(22.0);
        let head_base = sy + top_rule + head_h * 0.5 + ls * 0.36;
        let head_hit_y = sy + m.px(2.0);
        let head_hit_h = (top_rule + head_h - m.px(4.0)).max(m.px(TAP_H));
        let tab_specs: &[(&str, DisplayTab)] = if pdf_page_only {
            &[("Page", DisplayTab::Page), ("Light", DisplayTab::Light)]
        } else {
            &[
                ("Text", DisplayTab::Text),
                ("Page", DisplayTab::Page),
                ("Light", DisplayTab::Light),
            ]
        };
        let mut tx = margin;
        for &(label, value) in tab_specs {
            let tw = self.caps_width(label, ls);
            let slot_w = (tw + m.px(40.0)).max(m.px(TAP_H) + m.px(16.0));
            let hit_w = (tw + m.px(28.0)).max(m.px(TAP_H));
            let active = tab == value;
            self.caps(
                pixmap,
                label,
                ls,
                tx,
                head_base,
                if active { ink::ink() } else { ink::muted() },
            );
            if active {
                fill_rect(
                    pixmap,
                    tx,
                    head_base + m.px(12.0),
                    tw,
                    m.px(4.0),
                    ink::ink(),
                );
            }
            self.register_hit(
                tx - m.px(10.0),
                head_hit_y,
                hit_w,
                head_hit_h,
                Action::SetDisplayTab(value),
            );
            tx += slot_w;
        }
        let done_s = m.sp(24.0);
        let done_w = measure_text(&self.fonts.sans_bold, "Done", done_s);
        let done_x = w - margin - done_w;
        self.text_link(pixmap, m, "Done", done_x, head_base);
        let done_hit_w = (done_w + m.px(40.0)).max(m.px(TAP_H));
        let done_hit_right = (w - margin + m.px(20.0)).min(w);
        let done_hit_x = (done_hit_right - done_hit_w).max(0.0);
        self.register_hit(
            done_hit_x,
            head_hit_y,
            done_hit_w,
            head_hit_h,
            Action::CloseReaderOverlay,
        );

        let rows_top = sy + top_rule + head_h;
        let label_s = m.sp(18.0);
        let label_col = m.px(CONTROL_COL);
        let control_x = margin + label_col;
        let control_w = (w - margin - control_x).max(m.px(160.0));
        let typo = self.state.typography.clone();
        let separator = |pixmap: &mut Pixmap, row_y: f32| {
            draw_hline(
                pixmap,
                margin,
                row_y + row_h - m.px(1.0),
                w - margin,
                ink::wash(),
                m.px(2.0),
            );
        };

        match tab {
            DisplayTab::Text => {
                // 1. Size: small A, fixed-stop slider, value, large A.
                let row_y = rows_top;
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Size",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let btn_w = row_h;
                let small_x = control_x;
                let large_x = control_x + control_w - btn_w;
                let small_s = m.sp(26.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif,
                    "A",
                    small_s,
                    small_x + btn_w / 2.0,
                    mid + small_s * 0.34,
                    ink::muted(),
                );
                let large_s = m.sp(42.0);
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif,
                    "A",
                    large_s,
                    large_x + btn_w / 2.0,
                    mid + large_s * 0.34,
                    ink::muted(),
                );
                self.register_hit(small_x, row_y, btn_w, row_h, Action::FontSmaller);
                self.register_hit(large_x, row_y, btn_w, row_h, Action::FontLarger);
                let value = self.slider_display_value(SliderKind::FontSize);
                let value_w = m.px(64.0);
                let vs = m.sp(24.0);
                let value_str = format!("{}", value.round() as i32);
                let vw = measure_text(&self.fonts.sans, &value_str, vs);
                let value_x = large_x - m.px(8.0) - value_w;
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &value_str,
                    vs,
                    value_x + value_w - vw,
                    mid + vs * 0.34,
                    ink::ink(),
                );
                let track_x = control_x + btn_w + m.px(16.0);
                let track_w = (value_x - m.px(16.0) - track_x).max(m.px(80.0));
                let first = ruelle_core::reader::FONT_SIZE_STOPS[0];
                let last = *ruelle_core::reader::FONT_SIZE_STOPS
                    .last()
                    .unwrap_or(&first);
                let frac = ((value - first) / (last - first)).clamp(0.0, 1.0);
                self.slider_track(pixmap, m, track_x, mid, track_w, frac);
                self.slider_zones.push(SliderZone {
                    kind: SliderKind::FontSize,
                    track_x,
                    track_w,
                    touch: hit_rect(track_x - m.px(8.0), row_y, track_w + m.px(16.0), row_h),
                    row: hit_rect(control_x, row_y, control_w, row_h),
                });
                separator(pixmap, row_y);

                // 2. Typeface: three names set in their own face, active has `r.`.
                let row_y = rows_top + row_h;
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Typeface",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let face_s = m.sp(30.0);
                let face_base = mid + face_s * 0.34;
                let cell_w = control_w / 3.0;
                let faces = [
                    (Typeface::Libron, "Libron", self.fonts.libron.clone()),
                    (Typeface::Serif, "Newsreader", self.fonts.serif.clone()),
                    (Typeface::Sans, "Hanken Grotesk", self.fonts.sans.clone()),
                ];
                for (i, (face, name, font)) in faces.into_iter().enumerate() {
                    let active = typo.typeface == face;
                    let tw = measure_text(&font, name, face_s);
                    let center_x = control_x + (i as f32 + 0.5) * cell_w;
                    let text_x = center_x - tw / 2.0;
                    draw_text(
                        pixmap,
                        &font,
                        name,
                        face_s,
                        text_x,
                        face_base,
                        if active { ink::ink() } else { ink::muted() },
                    );
                    if active {
                        fill_circle(pixmap, center_x, mid + m.px(30.0), m.px(5.0), ink::ink());
                    }
                    let hit_x = control_x + i as f32 * cell_w;
                    let hit_w = if i == 2 {
                        control_w - 2.0 * cell_w
                    } else {
                        cell_w
                    };
                    self.register_hit(hit_x, row_y, hit_w, row_h, Action::SetTypeface(face));
                }
                separator(pixmap, row_y);

                // 3. Line spacing: four drawn rows of lines, closer to wider.
                let row_y = rows_top + row_h * 2.0;
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Line spacing",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let cell_w = control_w / 4.0;
                for i in 0..4usize {
                    let cx = control_x + (i as f32 + 0.5) * cell_w;
                    let active = typo.line_height_stop_index() == Some(i);
                    let color = if active { ink::ink() } else { ink::faint() };
                    draw_spacing_icon(pixmap, m, cx, mid - m.px(2.0), i as f32 / 3.0, color);
                    if active {
                        fill_circle(pixmap, cx, mid + m.px(30.0), m.px(5.0), ink::ink());
                    }
                    self.register_hit(
                        control_x + i as f32 * cell_w,
                        row_y,
                        cell_w,
                        row_h,
                        Action::SetLineHeightStop(i),
                    );
                }
            }
            DisplayTab::Page => {
                let mut row_y = rows_top;
                if show_pdf_view_row {
                    self.draw_display_choice_row(
                        pixmap,
                        m,
                        row_y,
                        row_h,
                        "View",
                        &[
                            (
                                "Page",
                                active_book
                                    .as_ref()
                                    .is_some_and(|b| b.pdf_view_mode == PdfViewMode::Page),
                                Action::SetPdfViewMode(PdfViewMode::Page),
                            ),
                            (
                                "Text",
                                active_book
                                    .as_ref()
                                    .is_some_and(|b| b.pdf_view_mode == PdfViewMode::Text),
                                Action::SetPdfViewMode(PdfViewMode::Text),
                            ),
                        ],
                        margin,
                        label_s,
                        control_x,
                        control_w,
                    );
                    separator(pixmap, row_y);
                    row_y += row_h;
                }
                if pdf_page_only {
                    if pdf_page_view {
                        self.draw_display_choice_row(
                            pixmap,
                            m,
                            row_y,
                            row_h,
                            "Zoom",
                            &[
                                (
                                    "Fit page",
                                    active_book
                                        .as_ref()
                                        .is_some_and(|b| b.pdf_zoom == PdfZoom::FitPage),
                                    Action::SetPdfZoom(PdfZoom::FitPage),
                                ),
                                (
                                    "Fit width",
                                    active_book
                                        .as_ref()
                                        .is_some_and(|b| b.pdf_zoom == PdfZoom::FitWidth),
                                    Action::SetPdfZoom(PdfZoom::FitWidth),
                                ),
                            ],
                            margin,
                            label_s,
                            control_x,
                            control_w,
                        );
                        separator(pixmap, row_y);
                        row_y += row_h;
                    }
                    self.draw_page_choice_row(
                        pixmap, m, row_y, row_h, margin, control_x, control_w,
                    );
                } else {
                    // Margins: four page outlines with narrower text blocks.
                    let mid = row_y + row_h / 2.0;
                    self.caps(
                        pixmap,
                        "Margins",
                        label_s,
                        margin,
                        mid + label_s * 0.36,
                        ink::faint(),
                    );
                    let cell_w = control_w / 4.0;
                    for i in 0..4usize {
                        let cx = control_x + (i as f32 + 0.5) * cell_w;
                        let active = typo.margin_stop_index() == Some(i);
                        let color = if active { ink::ink() } else { ink::faint() };
                        draw_margin_icon(pixmap, m, cx, mid - m.px(2.0), i, color);
                        if active {
                            fill_circle(pixmap, cx, mid + m.px(30.0), m.px(5.0), ink::ink());
                        }
                        self.register_hit(
                            control_x + i as f32 * cell_w,
                            row_y,
                            cell_w,
                            row_h,
                            Action::SetMarginStop(i),
                        );
                    }
                    separator(pixmap, row_y);
                    row_y += row_h;

                    // Theme: Light / Dark page swatches.
                    self.draw_page_choice_row(
                        pixmap, m, row_y, row_h, margin, control_x, control_w,
                    );
                    separator(pixmap, row_y);
                    row_y += row_h;

                    // Progress: Off / Book / Chapter.
                    self.draw_display_choice_row(
                        pixmap,
                        m,
                        row_y,
                        row_h,
                        "Progress",
                        &[
                            (
                                "Off",
                                typo.footer_progress == FooterProgress::Off,
                                Action::SetFooterProgress(FooterProgress::Off),
                            ),
                            (
                                "Book",
                                typo.footer_progress == FooterProgress::Book,
                                Action::SetFooterProgress(FooterProgress::Book),
                            ),
                            (
                                "Chapter",
                                typo.footer_progress == FooterProgress::Chapter,
                                Action::SetFooterProgress(FooterProgress::Chapter),
                            ),
                        ],
                        margin,
                        label_s,
                        control_x,
                        control_w,
                    );
                }
            }
            DisplayTab::Light => {
                let mut row_y = rows_top;
                let brightness = self.slider_display_value(SliderKind::Brightness);
                self.draw_display_slider_row(
                    pixmap,
                    m,
                    row_y,
                    row_h,
                    "Brightness",
                    SliderKind::Brightness,
                    brightness,
                    Action::FrontlightDelta(-10),
                    Action::FrontlightDelta(10),
                    margin,
                    control_x,
                    control_w,
                );
                if self.has_warmth {
                    separator(pixmap, row_y);
                    row_y += row_h;
                    let warmth = self.slider_display_value(SliderKind::Warmth);
                    self.draw_display_slider_row(
                        pixmap,
                        m,
                        row_y,
                        row_h,
                        "Warmth",
                        SliderKind::Warmth,
                        warmth,
                        Action::WarmthDelta(-10),
                        Action::WarmthDelta(10),
                        margin,
                        control_x,
                        control_w,
                    );
                }
            }
        }
    }

    /// Theme palette row with Light and Dark page swatches, shared by the
    /// reader's Display sheet (Page tab) and the Settings Display tab.
    #[allow(clippy::too_many_arguments)]
    fn draw_page_choice_row(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        margin: f32,
        control_x: f32,
        control_w: f32,
    ) {
        let label_s = m.sp(18.0);
        let mid = row_y + row_h / 2.0;
        self.caps(
            pixmap,
            "Theme",
            label_s,
            margin,
            mid + label_s * 0.36,
            ink::faint(),
        );
        let page_s = m.sp(30.0);
        let page_base = mid + page_s * 0.34;
        let sw = m.px(40.0);
        let sw_gap = m.px(14.0);
        let half_w = control_w / 2.0;
        for (i, (name, dark)) in [("Light", false), ("Dark", true)].into_iter().enumerate() {
            let active = self.state.typography.night_mode == dark;
            let tw = measure_text(&self.fonts.serif, name, page_s);
            let group_w = sw + sw_gap + tw;
            let group_x = control_x + (i as f32 + 0.5) * half_w - group_w / 2.0;
            draw_page_swatch(pixmap, m, group_x, mid - sw / 2.0, sw, dark);
            let text_x = group_x + sw + sw_gap;
            draw_text(
                pixmap,
                &self.fonts.serif,
                name,
                page_s,
                text_x,
                page_base,
                if active { ink::ink() } else { ink::muted() },
            );
            if active {
                fill_circle(
                    pixmap,
                    text_x + tw / 2.0,
                    mid + m.px(30.0),
                    m.px(5.0),
                    ink::ink(),
                );
            }
            self.register_hit(
                control_x + i as f32 * half_w,
                row_y,
                if i == 0 { half_w } else { control_w - half_w },
                row_h,
                Action::SetNightMode(dark),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_display_choice_row(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        label: &str,
        choices: &[(&str, bool, Action)],
        margin: f32,
        _label_s: f32,
        control_x: f32,
        control_w: f32,
    ) {
        let options: Vec<(&str, bool, Option<Action>)> = choices
            .iter()
            .map(|(name, active, action)| (*name, *active, Some(action.clone())))
            .collect();
        self.draw_text_choice_row(
            pixmap, m, row_y, row_h, margin, label, control_x, control_w, &options,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_display_slider_row(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        label: &str,
        kind: SliderKind,
        value: f32,
        minus: Action,
        plus: Action,
        margin: f32,
        control_x: f32,
        control_w: f32,
    ) {
        let label_s = m.sp(18.0);
        let mid = row_y + row_h / 2.0;
        self.caps(
            pixmap,
            label,
            label_s,
            margin,
            mid + label_s * 0.36,
            ink::faint(),
        );
        let btn_w = m.px(TAP_H).min(row_h);
        let minus_x = control_x;
        let plus_x = control_x + control_w - btn_w;
        let arm = m.px(12.0);
        let thick = m.px(3.0);
        let mcx = minus_x + btn_w / 2.0;
        fill_rect(
            pixmap,
            mcx - arm,
            mid - thick / 2.0,
            arm * 2.0,
            thick,
            ink::ink(),
        );
        let pcx = plus_x + btn_w / 2.0;
        fill_rect(
            pixmap,
            pcx - arm,
            mid - thick / 2.0,
            arm * 2.0,
            thick,
            ink::ink(),
        );
        fill_rect(
            pixmap,
            pcx - thick / 2.0,
            mid - arm,
            thick,
            arm * 2.0,
            ink::ink(),
        );
        self.register_hit(minus_x, row_y, btn_w, row_h, minus);
        self.register_hit(plus_x, row_y, btn_w, row_h, plus);
        let value_w = m.px(76.0);
        let vs = m.sp(24.0);
        let value_str = format!("{}%", value.round().clamp(0.0, 100.0) as i32);
        let vw = measure_text(&self.fonts.sans, &value_str, vs);
        let value_x = plus_x - m.px(12.0) - value_w;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &value_str,
            vs,
            value_x + value_w - vw,
            mid + vs * 0.34,
            ink::ink(),
        );
        let track_x = control_x + btn_w + m.px(16.0);
        let track_w = (value_x - m.px(16.0) - track_x).max(m.px(80.0));
        let frac = (value / 100.0).clamp(0.0, 1.0);
        self.slider_track(pixmap, m, track_x, mid, track_w, frac);
        self.slider_zones.push(SliderZone {
            kind,
            track_x,
            track_w,
            touch: hit_rect(track_x - m.px(8.0), row_y, track_w + m.px(16.0), row_h),
            row: hit_rect(control_x, row_y, control_w, row_h),
        });
    }

    /// Topic chips for the annotation sheet, wrapped into rows, in the order
    /// attached topics then suggestions from other highlights in this book.
    fn annotation_chips(
        &self,
        m: Metrics,
        w: f32,
        book_id: &str,
        hl: &ruelle_core::Highlight,
    ) -> (SheetRows, f32, f32) {
        let margin = m.margin(w);
        let label_w = self.caps_width("Topics", m.sp(20.0));
        let add_w = measure_text(&self.fonts.sans_bold, "+ Topic", m.sp(26.0)) + m.px(24.0);
        let chips_x = margin + label_w + m.px(20.0);
        let limit = w - margin - add_w;
        let mut chips: Vec<SheetChip> = hl
            .topic_ids
            .iter()
            .filter_map(|tid| {
                self.state.topics.iter().find(|t| &t.id == tid).map(|t| {
                    (
                        t.id.clone(),
                        t.name.clone(),
                        self.state
                            .kind_name(t.kind_id.as_deref())
                            .map(str::to_string),
                        true,
                    )
                })
            })
            .collect();
        let mut suggestions: Vec<(String, String)> = Vec::new();
        for other in self
            .state
            .highlights
            .iter()
            .filter(|o| o.book_id == book_id && o.id != hl.id)
        {
            for tid in &other.topic_ids {
                if !hl.topic_ids.contains(tid) && !suggestions.iter().any(|(id, _)| id == tid) {
                    if let Some(name) = self.state.topic_name(tid) {
                        suggestions.push((tid.clone(), name.to_string()));
                    }
                }
            }
        }
        for (tid, name) in suggestions.into_iter().take(3) {
            chips.push((tid, name, None, false));
        }
        let max_chip_w = (limit - chips_x).max(m.px(TAP_H));
        let mut rows: SheetRows = Vec::new();
        let mut current: Vec<SheetChip> = Vec::new();
        let mut x = chips_x;
        for mut chip in chips {
            let kind = chip.2.as_deref();
            if self.chip_width(m, &chip.1, kind) > max_chip_w {
                let kw = kind
                    .map(|k| self.caps_width(k, m.sp(16.0)) + m.px(16.0))
                    .unwrap_or(0.0);
                let max_label_w = (max_chip_w - m.px(48.0) - kw).max(m.px(24.0));
                chip.1 = truncate_to_width(&self.fonts.serif, &chip.1, m.sp(30.0), max_label_w);
            }
            let cw = self.chip_width(m, &chip.1, chip.2.as_deref());
            if x + cw > limit && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                x = chips_x;
            }
            current.push(chip);
            x += cw + m.px(12.0);
        }
        if !current.is_empty() || rows.is_empty() {
            rows.push(current);
        }
        (rows, label_w, add_w)
    }

    fn annotation_sheet_height(
        &self,
        m: Metrics,
        w: f32,
        book_id: &str,
        hl: &ruelle_core::Highlight,
    ) -> f32 {
        let (rows, _, _) = self.annotation_chips(m, w, book_id, hl);
        let visible_rows = rows.len().clamp(1, 3) as f32;
        let header_h = m.px(TAP_H);
        let pen_h = m.px(TAP_H);
        let gap = m.px(16.0);
        let topics_h = visible_rows * m.px(TAP_H);
        let note_h = m.px(180.0);
        let actions_h = m.px(TAP_H);
        let bottom = m.px(20.0);
        m.px(10.0) + header_h + pen_h + gap + topics_h + gap + note_h + gap + actions_h + bottom
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_annotation_sheet(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        book_id: &str,
        hl: &ruelle_core::Highlight,
        sheet_h: f32,
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let sy = (h - sheet_h).max(0.0);
        fill_rect(pixmap, 0.0, sy, w, sheet_h, ink::paper());
        draw_hline(pixmap, 0.0, sy, w, ink::ink(), m.px(4.0));
        draw_hline(pixmap, 0.0, sy + m.px(8.0), w, ink::ink(), m.px(2.0));
        let gap = m.px(16.0);
        let header_h = m.px(TAP_H);
        let top_rule = m.px(10.0);

        // Header row: label + "Select words" refinement link + sync dot.
        let header_top = sy + top_rule;
        let header_mid = header_top + header_h / 2.0;
        self.caps(
            pixmap,
            "Highlight",
            m.sp(20.0),
            margin,
            header_mid + m.sp(20.0) * 0.36,
            ink::ink(),
        );
        let right_edge = if !hl.synced {
            fill_circle(
                pixmap,
                w - margin - m.px(5.0),
                header_mid,
                m.px(5.0),
                ink::ink(),
            );
            w - margin - m.px(28.0)
        } else {
            w - margin
        };
        let sw_label = "Select words";
        let sw_w = measure_text(&self.fonts.sans_bold, sw_label, m.sp(24.0));
        let sw_x = right_edge - sw_w;
        let sw_base = header_mid + m.sp(24.0) * 0.36;
        self.text_link(pixmap, m, sw_label, sw_x, sw_base);
        let sw_hit_w = (sw_w + m.px(48.0)).max(m.px(TAP_H));
        self.register_hit(
            sw_x - m.px(24.0),
            header_top,
            sw_hit_w,
            header_h,
            Action::StartWordSelection,
        );

        // Quiet single-word dictionary lookup. Never shown for a multi-word
        // paragraph or passage selection.
        if ruelle_core::dictionary::is_lookup_word(&hl.selected_text) {
            let def_label = "Define";
            let def_w = measure_text(&self.fonts.sans_bold, def_label, m.sp(24.0));
            let def_x = sw_x - m.px(52.0) - def_w;
            let title_end = margin + self.caps_width("Highlight", m.sp(20.0));
            if def_x > title_end + m.px(16.0) {
                self.text_link(pixmap, m, def_label, def_x, sw_base);
                let def_hit_w = (def_w + m.px(32.0)).max(m.px(TAP_H));
                let def_hit_x = def_x - (def_hit_w - def_w) / 2.0;
                self.register_hit(
                    def_hit_x,
                    header_top,
                    def_hit_w,
                    header_h,
                    Action::DefineActiveWord,
                );
            }
        }

        // Pens.
        let mut y = sy + top_rule + header_h;
        let gap_x = m.px(16.0);
        let pen_w = (max_w - gap_x * 3.0) / 4.0;
        let pen_h = m.px(TAP_H);
        for (i, pen) in HighlightColour::ALL.into_iter().enumerate() {
            let x = margin + i as f32 * (pen_w + gap_x);
            let selected = hl.colour == pen;
            if selected {
                stroke_rect(pixmap, x, y, pen_w, pen_h, ink::ink(), m.px(4.0));
                fill_circle(
                    pixmap,
                    x + pen_w - m.px(16.0),
                    y + m.px(16.0),
                    m.px(6.0),
                    ink::ink(),
                );
            } else {
                stroke_rect(pixmap, x, y, pen_w, pen_h, ink::rule(), m.px(2.0));
            }
            let ls = m.sp(32.0);
            let label = pen.label();
            let lw = measure_text(&self.fonts.serif, label, ls);
            let lx = x + (pen_w - lw) / 2.0;
            let base = y + pen_h / 2.0 + ls * 0.28;
            draw_pen_mark(pixmap, lx, base, lw, ls, pen, is_color, m.px(2.0));
            draw_text(pixmap, &self.fonts.serif, label, ls, lx, base, ink::ink());
            self.register_hit(x, y, pen_w, pen_h, Action::SelectPen(pen));
        }
        y += pen_h + gap;

        // Topics: every attached chip wraps onto another row; suggestions
        // follow in dashed chips; + Topic stays at the right of the first row.
        let (rows, label_w, add_w) = self.annotation_chips(m, w, book_id, hl);
        let visible_rows = rows.len().clamp(1, 3);
        let topics_top = y;
        let tl = m.sp(20.0);
        for (r, chips) in rows.iter().take(visible_rows).enumerate() {
            let row_top = topics_top + r as f32 * m.px(TAP_H);
            let row_mid = row_top + m.px(TAP_H) / 2.0;
            if r == 0 {
                self.caps(
                    pixmap,
                    "Topics",
                    tl,
                    margin,
                    row_mid + tl * 0.36,
                    ink::muted(),
                );
                let add_label = "+ Topic";
                let ax = w - margin - add_w;
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    add_label,
                    m.sp(26.0),
                    ax + m.px(12.0),
                    row_mid + m.sp(26.0) * 0.36,
                    ink::ink(),
                );
                self.register_hit(ax, row_top, w - ax, m.px(TAP_H), Action::OpenTopicPicker);
            }
            let mut cx = margin + label_w + m.px(20.0);
            let chip_y = row_top + (m.px(TAP_H) - m.px(72.0)) / 2.0;
            for (tid, name, kind, attached) in chips {
                cx += self.chip(
                    pixmap,
                    m,
                    cx,
                    chip_y,
                    name,
                    kind.as_deref(),
                    *attached,
                    Action::ToggleTopicOnActive(tid.clone()),
                ) + m.px(12.0);
            }
        }
        y += visible_rows as f32 * m.px(TAP_H) + gap;

        // Margin note preview (three lines before it opens in the composer).
        let note_h = m.px(180.0);
        let note_audit = crate::draw::audit_scope(margin, y, max_w, note_h);
        fill_rect(pixmap, margin, y, max_w, note_h, ink::quiet());
        let nx = margin + m.px(28.0);
        self.caps(
            pixmap,
            "Margin note",
            m.sp(18.0),
            nx,
            y + m.px(40.0),
            ink::muted(),
        );
        let ns = m.sp(30.0);
        let note = display_note(&hl.note);
        if note.trim().is_empty() {
            draw_text(
                pixmap,
                &self.fonts.serif_italic,
                "Add a note…",
                ns,
                nx,
                y + m.px(100.0),
                ink::faint(),
            );
        } else {
            for (i, line) in
                wrap_clamped(&self.fonts.serif_italic, &note, ns, max_w - m.px(56.0), 3)
                    .iter()
                    .enumerate()
            {
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    line,
                    ns,
                    nx,
                    y + m.px(88.0) + i as f32 * ns * 1.25,
                    ink::ink(),
                );
            }
        }
        self.register_hit(margin, y, max_w, note_h, Action::OpenNoteComposer);
        drop(note_audit);
        y += note_h + gap;

        // Actions.
        let bh = m.px(TAP_H);
        let done_w = m.px(220.0);
        self.button_primary(
            pixmap,
            m,
            w - margin - done_w,
            y,
            done_w,
            bh,
            "Done",
            Action::CloseAnnotationSheet,
        );
        let del = "Delete highlight";
        let base = y + bh / 2.0 + m.sp(24.0) * 0.36;
        let dw = self.text_link(pixmap, m, del, margin, base);
        self.register_hit(
            margin,
            y,
            (dw + m.px(24.0)).max(m.px(TAP_H)),
            bh,
            Action::DeleteActiveHighlight,
        );
    }

    // =====================================================================
    // Offline word definition sheet (Issue #175)
    // =====================================================================
    pub(crate) fn definition_layout(&self, m: Metrics, w: f32, h: f32) -> DefinitionLayout {
        use ruelle_core::dictionary::DictionaryLookup;
        let margin = m.margin(w);
        let body_w = (w - margin * 2.0).max(m.px(80.0));
        let mut lines: Vec<DefinitionLine> = Vec::new();

        match &self.state.definition_lookup {
            Some(DictionaryLookup::Found(entry)) if !entry.senses.is_empty() => {
                let def_size = m.sp(30.0);
                let pos_size = m.sp(17.0);
                let total = entry.senses.len();
                let sense_indent = if total > 1 { m.px(42.0) } else { 0.0 };
                let mut previous_pos: Option<String> = None;
                for (index, sense) in entry.senses.iter().enumerate() {
                    let pos_key = sense.pos.trim().to_lowercase();
                    if previous_pos.as_deref() != Some(pos_key.as_str()) {
                        let label = if sense.pos.trim().is_empty() {
                            "UNKNOWN".to_string()
                        } else {
                            sense.pos.trim().to_uppercase()
                        };
                        lines.push(DefinitionLine {
                            style: DefinitionLineStyle::Pos,
                            text: label,
                            prefix: String::new(),
                            indent: 0.0,
                            size: pos_size,
                            line_h: pos_size * 1.5,
                            gap_before: if lines.is_empty() { 0.0 } else { m.px(16.0) },
                        });
                        previous_pos = Some(pos_key);
                    }
                    let prefix = if total > 1 {
                        format!("{}.", index + 1)
                    } else {
                        String::new()
                    };
                    let wrap_w = (body_w - sense_indent).max(m.px(80.0));
                    let wrapped = wrap_text(&self.fonts.serif, &sense.definition, def_size, wrap_w);
                    let wrapped = if wrapped.is_empty() {
                        vec![String::new()]
                    } else {
                        wrapped
                    };
                    for (line_index, text) in wrapped.into_iter().enumerate() {
                        lines.push(DefinitionLine {
                            style: DefinitionLineStyle::Sense,
                            text,
                            prefix: if line_index == 0 {
                                prefix.clone()
                            } else {
                                String::new()
                            },
                            indent: sense_indent,
                            size: def_size,
                            line_h: def_size * 1.36,
                            gap_before: if line_index == 0 { m.px(10.0) } else { 0.0 },
                        });
                    }
                }
            }
            Some(DictionaryLookup::NotFound { queried, .. }) => {
                let queried = queried.trim();
                let message = if queried.is_empty() {
                    "No definition found.".to_string()
                } else {
                    format!("No definition found for \"{queried}\".")
                };
                push_definition_message_lines(
                    &self.fonts.serif_italic,
                    m,
                    &message,
                    body_w,
                    &mut lines,
                );
            }
            _ => {
                let message = "No offline English dictionary is installed. Add /mnt/onboard/dictionaries/en.dict.sqlite over USB.";
                push_definition_message_lines(
                    &self.fonts.serif_italic,
                    m,
                    message,
                    body_w,
                    &mut lines,
                );
            }
        }

        if lines.is_empty() {
            lines.push(DefinitionLine {
                style: DefinitionLineStyle::Message,
                text: "No definition found.".to_string(),
                prefix: String::new(),
                indent: 0.0,
                size: m.sp(28.0),
                line_h: m.sp(28.0) * 1.42,
                gap_before: 0.0,
            });
        }

        let total_content: f32 = lines.iter().map(|l| l.gap_before + l.line_h).sum();
        let top_rule = m.px(10.0);
        let header_h = m.px(TAP_H);
        let body_offset = top_rule + header_h + m.px(10.0);
        let bottom_pad = m.px(18.0);
        let pager_h = m.px(TAP_H);
        let max_sheet_h = (h * 0.46).max(m.px(320.0)).min(h);

        let (sheet_h, has_pager, body_h, pager_offset) =
            if body_offset + total_content + bottom_pad <= max_sheet_h {
                let sh = (body_offset + total_content + bottom_pad).min(max_sheet_h);
                (sh, false, total_content, 0.0)
            } else {
                let body_h = (max_sheet_h - body_offset - pager_h - bottom_pad).max(m.px(80.0));
                (
                    max_sheet_h,
                    true,
                    body_h,
                    max_sheet_h - bottom_pad - pager_h,
                )
            };

        let mut pages: Vec<(usize, usize)> = Vec::new();
        let mut start = 0usize;
        let mut used = 0.0f32;
        for (index, line) in lines.iter().enumerate() {
            let need = if index == start {
                line.line_h
            } else {
                line.gap_before + line.line_h
            };
            if index > start && used + need > body_h + 0.01 {
                pages.push((start, index));
                start = index;
                used = line.line_h;
            } else {
                used += need;
            }
        }
        if start < lines.len() {
            pages.push((start, lines.len()));
        }
        if pages.is_empty() {
            pages.push((0, lines.len()));
        }
        let has_pager = has_pager && pages.len() > 1;

        DefinitionLayout {
            lines,
            pages,
            sheet_h,
            body_offset,
            pager_offset,
            has_pager,
        }
    }

    fn draw_definition_sheet(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        layout: &DefinitionLayout,
    ) {
        use ruelle_core::dictionary::DictionaryLookup;
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let sy = h - layout.sheet_h;
        let top_rule = m.px(10.0);
        let header_h = m.px(TAP_H);

        fill_rect(pixmap, 0.0, sy, w, layout.sheet_h, ink::paper());
        draw_hline(pixmap, 0.0, sy, w, ink::ink(), m.px(4.0));
        draw_hline(pixmap, 0.0, sy + m.px(8.0), w, ink::ink(), m.px(2.0));

        // Header: headword (and quiet inflected form) on the left; Highlight
        // (only when this word is not already saved) and Done on the right.
        let header_top = sy + top_rule;
        let header_mid = header_top + header_h / 2.0;
        let link_size = m.sp(24.0);
        let link_base = header_mid + link_size * 0.36;
        let right_edge = w - margin;

        let done_label = "Done";
        let done_w = measure_text(&self.fonts.sans_bold, done_label, link_size);
        let done_hit_w = (done_w + m.px(32.0)).max(m.px(TAP_H));
        let done_hit_x = right_edge - done_hit_w;
        self.text_link(pixmap, m, done_label, right_edge - done_w, link_base);
        self.register_hit(
            done_hit_x,
            header_top,
            done_hit_w,
            header_h,
            Action::CloseDefinition,
        );

        let target = self.state.definition_target.clone();
        let show_highlight = target
            .as_ref()
            .is_some_and(|t| !self.word_target_is_highlighted(t));
        let mut title_right = done_hit_x - m.px(16.0);
        if show_highlight {
            let label = "Highlight";
            let label_w = measure_text(&self.fonts.sans_bold, label, link_size);
            let hit_w = (label_w + m.px(32.0)).max(m.px(TAP_H));
            let hit_right = done_hit_x - m.px(8.0);
            let hit_x = hit_right - hit_w;
            self.text_link(pixmap, m, label, hit_right - m.px(8.0) - label_w, link_base);
            self.register_hit(
                hit_x,
                header_top,
                hit_w,
                header_h,
                Action::HighlightDefinitionWord,
            );
            title_right = hit_x - m.px(16.0);
        }

        let (headword, inflected_from) = match &self.state.definition_lookup {
            Some(DictionaryLookup::Found(entry)) => {
                (entry.headword.clone(), entry.inflected_from.clone())
            }
            Some(DictionaryLookup::NotFound {
                queried,
                normalized,
            }) => {
                let queried = queried.trim();
                (
                    if queried.is_empty() {
                        normalized.clone()
                    } else {
                        queried.to_string()
                    },
                    None,
                )
            }
            _ => (self.state.definition_word.trim().to_string(), None),
        };
        let head_size = m.sp(36.0);
        let head_base = header_mid + head_size * 0.34;
        let avail_w = (title_right - margin).max(m.px(80.0));
        let extra = inflected_from
            .as_ref()
            .filter(|f| !f.trim().is_empty())
            .map(|f| format!("· {f}"));
        let extra_size = m.sp(26.0);
        let extra_reserve = extra
            .as_ref()
            .map(|e| measure_text(&self.fonts.serif_italic, e, extra_size) + m.px(14.0))
            .unwrap_or(0.0);
        let head_max = (avail_w - extra_reserve).max(m.px(60.0));
        let fitted_head = truncate_to_width(&self.fonts.display, &headword, head_size, head_max);
        let head_w = measure_text(&self.fonts.display, &fitted_head, head_size);
        draw_text(
            pixmap,
            &self.fonts.display,
            &fitted_head,
            head_size,
            margin,
            head_base,
            ink::ink(),
        );
        if let Some(extra) = extra {
            let ex = margin + head_w + m.px(14.0);
            let remaining = (title_right - ex).max(0.0);
            if remaining > m.px(24.0) {
                let fitted_extra =
                    truncate_to_width(&self.fonts.serif_italic, &extra, extra_size, remaining);
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &fitted_extra,
                    extra_size,
                    ex,
                    header_mid + extra_size * 0.34,
                    ink::muted(),
                );
            }
        }

        // Body page.
        let page = self
            .state
            .definition_page
            .min(layout.pages.len().saturating_sub(1));
        let (start, end) = layout.pages.get(page).copied().unwrap_or((0, 0));
        let mut y = sy + layout.body_offset;
        for line in &layout.lines[start..end] {
            let top = y + line.gap_before;
            let baseline = top + line.size * 1.02;
            match line.style {
                DefinitionLineStyle::Pos => {
                    let _ = self.caps(
                        pixmap,
                        &line.text,
                        line.size,
                        margin,
                        baseline - line.size * 0.04,
                        ink::muted(),
                    );
                }
                DefinitionLineStyle::Sense => {
                    if !line.prefix.is_empty() {
                        let prefix_size = m.sp(21.0);
                        draw_text(
                            pixmap,
                            &self.fonts.sans_bold,
                            &line.prefix,
                            prefix_size,
                            margin,
                            baseline,
                            ink::muted(),
                        );
                    }
                    draw_text(
                        pixmap,
                        &self.fonts.serif,
                        &line.text,
                        line.size,
                        margin + line.indent,
                        baseline,
                        ink::ink(),
                    );
                }
                DefinitionLineStyle::Message => {
                    draw_text(
                        pixmap,
                        &self.fonts.serif_italic,
                        &line.text,
                        line.size,
                        margin,
                        baseline,
                        ink::muted(),
                    );
                }
            }
            y = top + line.line_h;
        }

        if layout.has_pager {
            self.pager(
                pixmap,
                m,
                sy + layout.pager_offset,
                page,
                layout.pages.len(),
                Action::DefinitionPrevPage,
                Action::DefinitionNextPage,
            );
        }
    }

    // =====================================================================
    // Search in open book (#75)
    // =====================================================================
    pub(crate) fn draw_book_search(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        let kbd_open = self.state.book_search_keyboard_open;
        let toggle_label = if kbd_open {
            "Hide keyboard"
        } else {
            "Keyboard"
        };
        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Back to book", Action::CloseBookSearch),
            HeadRight::Link(toggle_label, Action::ToggleBookSearchKeyboard),
        );

        let book_title = self
            .state
            .active_book()
            .map(|b| b.title.clone())
            .unwrap_or_default();
        let mut y = top + m.px(44.0);
        let label = if book_title.is_empty() {
            "Search book".to_string()
        } else {
            format!("Search · {book_title}")
        };
        self.caps_fit(pixmap, &label, m.sp(18.0), margin, y, max_w, ink::muted());
        y += m.px(12.0);

        let query = self.state.book_search_query.clone();
        let input_y = y;
        let clear_w = if query.is_empty() { 0.0 } else { m.px(TAP_H) };
        y = self.input_line_at(
            pixmap,
            m,
            margin,
            (max_w - clear_w).max(m.px(120.0)),
            input_y,
            &query,
            "Search",
            kbd_open,
        );
        if !kbd_open {
            self.register_hit(
                margin,
                input_y,
                (max_w - clear_w).max(0.0),
                y - input_y,
                Action::ToggleBookSearchKeyboard,
            );
        }
        if !query.is_empty() {
            let cx = w - margin - clear_w;
            let row_h = y - input_y;
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                "×",
                m.sp(38.0),
                cx + clear_w / 2.0,
                input_y + row_h / 2.0 + m.sp(38.0) * 0.30,
                ink::muted(),
            );
            self.register_hit(cx, input_y, clear_w, row_h, Action::ClearBookSearch);
        }

        let total_hits = self.state.book_search_results.total_hits;
        let shown_hits_total = self.state.book_search_results.hits.len();
        let pending = self.state.book_search_pending;
        y += m.px(36.0);
        let summary = if query.trim().is_empty() {
            None
        } else if pending {
            Some("Searching…".to_string())
        } else if total_hits == 0 {
            Some(format!("No matches for “{}”", query.trim()))
        } else if total_hits == 1 {
            Some("1 match".to_string())
        } else if total_hits > shown_hits_total {
            Some(format!("{shown_hits_total} of {total_hits} matches"))
        } else {
            Some(format!("{total_hits} matches"))
        };
        if let Some(summary) = summary {
            self.caps_fit(pixmap, &summary, m.sp(18.0), margin, y, max_w, ink::muted());
            y += m.px(16.0);
            draw_hline(pixmap, margin, y, w - margin, ink::ink(), m.px(2.0));
        }
        y += m.px(12.0);

        let bottom = if kbd_open {
            h - m.keyboard_h() - m.px(8.0)
        } else {
            h - m.px(24.0)
        };
        let avail_h = (bottom - y).max(0.0);
        let row_h = m.px(156.0);
        let pager_h = m.px(TAP_H);

        if query.trim().is_empty() || shown_hits_total == 0 || pending {
            // No filler text; the field and its result count carry the state.
        } else {
            let fits_no_pager = (avail_h / row_h).floor().max(1.0) as usize;
            let per_page = if shown_hits_total > fits_no_pager {
                ((avail_h - pager_h) / row_h).floor().max(1.0) as usize
            } else {
                fits_no_pager
            };
            let total_pages = shown_hits_total.div_ceil(per_page).max(1);
            let page = self.state.book_search_page.min(total_pages - 1);
            self.state.book_search_page = page;

            let start = page * per_page;
            let end = (start + per_page).min(shown_hits_total);
            let slice: Vec<(usize, String, usize, String, String, String)> =
                self.state.book_search_results.hits[start..end]
                    .iter()
                    .enumerate()
                    .map(|(offset, hit)| {
                        let chapter = if hit.chapter_title.trim().is_empty() {
                            book_title.clone()
                        } else {
                            hit.chapter_title.clone()
                        };
                        (
                            start + offset,
                            chapter,
                            hit.page_index,
                            hit.excerpt_before.clone(),
                            hit.excerpt_match.clone(),
                            hit.excerpt_after.clone(),
                        )
                    })
                    .collect();

            for (hit_idx, chapter, page_index, before, matched, after) in slice {
                let page_str = format!("p. {}", page_index + 1);
                let ps = m.sp(22.0);
                let pw_str = measure_text(&self.fonts.sans_bold, &page_str, ps);
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    &page_str,
                    ps,
                    w - margin - pw_str,
                    y + m.px(36.0),
                    ink::muted(),
                );
                let ch_w = (max_w - pw_str - m.px(24.0)).max(m.px(120.0));
                let ch_fit = truncate_to_width(&self.fonts.sans_bold, &chapter, m.sp(22.0), ch_w);
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    &ch_fit,
                    m.sp(22.0),
                    margin,
                    y + m.px(36.0),
                    ink::muted(),
                );

                self.draw_bold_excerpt(
                    pixmap,
                    m,
                    margin,
                    y + m.px(82.0),
                    max_w,
                    m.sp(30.0),
                    &before,
                    &matched,
                    &after,
                );

                draw_hline(
                    pixmap,
                    margin,
                    y + row_h - m.px(2.0),
                    w - margin,
                    ink::wash(),
                    m.px(2.0),
                );
                self.register_hit(
                    margin,
                    y,
                    max_w,
                    row_h,
                    Action::SelectBookSearchHit(hit_idx),
                );
                y += row_h;
            }

            if total_pages > 1 {
                self.pager(
                    pixmap,
                    m,
                    bottom - pager_h,
                    page,
                    total_pages,
                    Action::BookSearchPrevPage,
                    Action::BookSearchNextPage,
                );
            }
        }

        if kbd_open {
            self.draw_eink_keyboard(pixmap, h - m.keyboard_h(), m, is_color);
        }
    }

    /// Render a 2-line wrapped search excerpt with the matched substring in bold.
    #[allow(clippy::too_many_arguments)]
    fn draw_bold_excerpt(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        first_base: f32,
        max_w: f32,
        size: f32,
        before: &str,
        matched: &str,
        after: &str,
    ) {
        // Split into atomic runs preserving exact boundaries around `matched`.
        let mut tokens: Vec<(String, bool)> = Vec::new();
        for (segment, bold) in [(before, false), (matched, true), (after, false)] {
            if segment.is_empty() {
                continue;
            }
            // Split segment into alternating whitespace and non-whitespace runs so
            // bold matches inside words stay attached cleanly.
            let mut cur = String::new();
            let mut cur_ws: Option<bool> = None;
            for ch in segment.chars() {
                let ws = ch.is_whitespace();
                if cur_ws == Some(ws) {
                    cur.push(ch);
                } else {
                    if !cur.is_empty() {
                        tokens.push((std::mem::take(&mut cur), bold));
                    }
                    cur.push(ch);
                    cur_ws = Some(ws);
                }
            }
            if !cur.is_empty() {
                tokens.push((cur, bold));
            }
        }

        let line_h = size * 1.32;
        let mut line = 0usize;
        let mut cx = x;
        let bold_dx = m.px(0.9).max(0.6);

        for (tok, is_bold) in tokens {
            let is_ws = tok.chars().all(char::is_whitespace);
            if is_ws && cx == x {
                continue;
            }
            let font = if is_bold {
                &self.fonts.display
            } else {
                &self.fonts.serif
            };
            let tw = measure_text(font, &tok, size);
            if !is_ws && cx > x && cx + tw > x + max_w {
                if line == 0 {
                    line = 1;
                    cx = x;
                } else {
                    let avail = (x + max_w - cx).max(0.0);
                    if avail > m.px(20.0) {
                        let clipped = truncate_to_width(font, &tok, size, avail);
                        let base = first_base + line as f32 * line_h;
                        draw_text(pixmap, font, &clipped, size, cx, base, ink::ink());
                        if is_bold {
                            draw_text(pixmap, font, &clipped, size, cx + bold_dx, base, ink::ink());
                        }
                    }
                    break;
                }
            }
            let base = first_base + line as f32 * line_h;
            let avail = (x + max_w - cx).max(0.0);
            if tw > avail && !is_ws {
                let clipped = truncate_to_width(font, &tok, size, avail);
                let cw = measure_text(font, &clipped, size);
                draw_text(pixmap, font, &clipped, size, cx, base, ink::ink());
                if is_bold {
                    draw_text(pixmap, font, &clipped, size, cx + bold_dx, base, ink::ink());
                    draw_hline(pixmap, cx, base + m.px(5.0), cx + cw, ink::ink(), m.px(2.0));
                }
                if line == 1 {
                    break;
                }
                cx += cw;
            } else {
                draw_text(pixmap, font, &tok, size, cx, base, ink::ink());
                if is_bold {
                    draw_text(pixmap, font, &tok, size, cx + bold_dx, base, ink::ink());
                    draw_hline(pixmap, cx, base + m.px(5.0), cx + tw, ink::ink(), m.px(2.0));
                }
                cx += tw;
            }
        }
    }

    // =====================================================================
    // Topic picker
    // =====================================================================
    pub(crate) fn draw_topic_picker(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Back to book", Action::CloseTopicPicker),
            HeadRight::Battery,
        );
        let mut y = top + m.px(48.0);
        self.caps(pixmap, "Attach topics", m.sp(20.0), margin, y, ink::muted());
        y += m.px(8.0);
        let query = self.state.topic_search_query.clone();
        y = self.input_line(pixmap, m, y, &query, "Search", true);

        let attached: Vec<String> = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .map(|h| h.topic_ids.clone())
            .unwrap_or_default();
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
        let kbd_top = h - m.keyboard_h();

        let exact_exists = !query.trim().is_empty()
            && self
                .state
                .topics
                .iter()
                .any(|t| t.normalized_name == normalize_topic_name(&query));
        if !query.trim().is_empty() && !exact_exists {
            y += m.px(20.0);
            let row_h = m.px(TAP_H);
            let cs = m.sp(34.0);
            let label = format!("+ Create “{}”", query.trim());
            self.text_fit(
                pixmap,
                &self.fonts.serif.clone(),
                &label,
                cs,
                margin,
                y + row_h / 2.0 + cs * 0.32,
                max_w,
                ink::ink(),
            );
            self.register_hit(margin, y, max_w, row_h, Action::CreateSearchedTopic(None));
            y += row_h;
            let kinds: Vec<(String, String)> = self
                .state
                .topic_kinds
                .iter()
                .map(|k| (k.kind_id.clone(), k.name.clone()))
                .collect();
            let chip_top = y + m.px(18.0);
            let mut kx = margin;
            for (kid, name) in kinds {
                let cw = self.chip_width(m, &name, None);
                if kx + cw > w - margin {
                    break;
                }
                kx += self.chip(
                    pixmap,
                    m,
                    kx,
                    chip_top,
                    &name,
                    None,
                    false,
                    Action::CreateSearchedTopic(Some(kid)),
                ) + m.px(12.0);
            }
            y += m.px(TAP_H) + m.px(16.0);
            draw_hline(pixmap, margin, y, w - margin, ink::wash(), m.px(2.0));
        }

        let row_h = m.px(TAP_H);
        for (tid, name, kind) in matches {
            if y + row_h > kbd_top - m.px(8.0) {
                break;
            }
            let checked = attached.iter().any(|id| id == &tid);
            let bx = m.px(40.0);
            let by = y + (row_h - bx) / 2.0;
            if checked {
                fill_rect(pixmap, margin, by, bx, bx, ink::ink());
                fill_circle(
                    pixmap,
                    margin + bx / 2.0,
                    by + bx / 2.0,
                    m.px(6.0),
                    ink::paper(),
                );
            } else {
                stroke_rect(pixmap, margin, by, bx, bx, ink::ink(), m.px(2.0));
            }
            let ns = m.sp(36.0);
            let kw = kind
                .as_deref()
                .map(|k| self.caps_width(k, m.sp(16.0)))
                .unwrap_or(0.0);
            self.text_fit(
                pixmap,
                &self.fonts.serif.clone(),
                &name,
                ns,
                margin + bx + m.px(24.0),
                y + row_h / 2.0 + ns * 0.32,
                max_w - bx - kw - m.px(56.0),
                ink::ink(),
            );
            if let Some(k) = kind {
                self.caps(
                    pixmap,
                    &k,
                    m.sp(16.0),
                    w - margin - kw,
                    y + row_h / 2.0 + m.px(6.0),
                    ink::muted(),
                );
            }
            draw_hline(
                pixmap,
                margin,
                y + row_h - m.px(2.0),
                w - margin,
                ink::wash(),
                m.px(2.0),
            );
            self.register_hit(margin, y, max_w, row_h, Action::ToggleTopicOnActive(tid));
            y += row_h;
        }

        self.draw_eink_keyboard(pixmap, kbd_top, m, is_color);
    }

    // =====================================================================
    // Margin note composer
    // =====================================================================
    pub(crate) fn draw_note_composer(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        // Head: Cancel · MARGIN NOTE · Save
        let head_h = m.px(128.0);
        let mid = m.px(64.0);
        let cs = m.sp(26.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            "Cancel",
            cs,
            margin,
            mid + cs * 0.36,
            ink::muted(),
        );
        let cw = measure_text(&self.fonts.sans_bold, "Cancel", cs);
        self.register_hit(
            0.0,
            0.0,
            margin + cw + m.px(40.0),
            head_h,
            Action::CancelNote,
        );
        let lw = self.caps_width("Margin note", m.sp(22.0));
        self.caps(
            pixmap,
            "Margin note",
            m.sp(22.0),
            w / 2.0 - lw / 2.0,
            mid + m.sp(22.0) * 0.36,
            ink::ink(),
        );
        let save_w = m.px(176.0);
        self.button_primary(
            pixmap,
            m,
            w - margin - save_w,
            mid - m.px(TAP_H) / 2.0,
            save_w,
            m.px(TAP_H),
            "Save",
            Action::CommitNote,
        );
        draw_hline(pixmap, 0.0, head_h - m.px(2.0), w, ink::ink(), m.px(2.0));

        let mut y = head_h + m.px(28.0);
        if let Some(hl) = self
            .state
            .active_highlight_index
            .and_then(|i| self.state.highlights.get(i))
            .cloned()
        {
            let src = self.state.book_title(&hl.book_id).to_uppercase();
            y += m.sp(18.0);
            self.caps_fit(pixmap, &src, m.sp(18.0), margin, y, max_w, ink::muted());
            let qs = m.sp(30.0);
            for line in wrap_clamped(&self.fonts.serif, &hl.selected_text, qs, max_w, 2) {
                y += qs * 1.4;
                let lw = measure_text(&self.fonts.serif, &line, qs);
                draw_pen_mark(pixmap, margin, y, lw, qs, hl.colour, is_color, m.px(2.0));
                draw_text(
                    pixmap,
                    &self.fonts.serif,
                    &line,
                    qs,
                    margin,
                    y,
                    ink::muted(),
                );
            }
            y += m.px(32.0);
        }
        draw_hline(pixmap, margin, y, w - margin, ink::ink(), m.px(4.0));
        y += m.px(4.0);

        let kbd_top = h - m.keyboard_h();
        let autocomplete = self.state.wikilink_autocomplete().map(|(prefix, topics)| {
            (
                prefix,
                topics
                    .into_iter()
                    .map(|t| t.name.clone())
                    .collect::<Vec<_>>(),
            )
        });
        let strip_h = if autocomplete.is_some() {
            m.px(TAP_H) + m.px(24.0)
        } else {
            0.0
        };

        let es = m.sp(40.0);
        let line_h = es * 1.45;
        let font = self.fonts.serif_italic.clone();
        let draft = self.state.note_draft.clone();
        let lines = wrap_edit_text(&font, &draft, es, max_w);
        let caret = self.state.caret.index(&draft);
        let caret_line = lines.iter().rposition(|l| l.start <= caret).unwrap_or(0);
        let text_top = y + m.px(28.0);
        let max_lines = (((kbd_top - strip_h - text_top) / line_h).floor() as usize).max(1);
        // Scroll only as far as the caret needs.
        let first = self
            .text_scroll
            .min(lines.len().saturating_sub(max_lines))
            .clamp((caret_line + 1).saturating_sub(max_lines), caret_line);
        self.text_scroll = first;
        let base_of = |i: usize| text_top + es + (i as f32 - first as f32) * line_h;
        for (i, line) in lines.iter().enumerate().skip(first).take(max_lines) {
            draw_text(
                pixmap,
                &font,
                draft[line.start..line.end].trim_end(),
                es,
                margin,
                base_of(i),
                ink::ink(),
            );
        }
        let caret_x = lines[caret_line].x_of(caret).min(max_w);
        draw_caret(
            pixmap,
            m,
            margin + caret_x,
            base_of(caret_line),
            es,
            caret == draft.len(),
        );
        // One hidden line on each side lets a drag scroll the note.
        self.text_zone = Some(TextZone {
            touch: Rect {
                x: 0,
                y: y as u32,
                width: w as u32,
                height: (kbd_top - strip_h - y).max(0.0) as u32,
            },
            lines: lines
                .iter()
                .enumerate()
                .take(first + max_lines + 1)
                .skip(first.saturating_sub(1))
                .map(|(i, line)| {
                    let stops = line.stops.iter().map(|(at, x)| (*at, margin + x)).collect();
                    (base_of(i) + es * 0.35, stops)
                })
                .collect(),
        });

        if let Some((_, suggestions)) = autocomplete {
            let sy = kbd_top - strip_h;
            fill_rect(pixmap, 0.0, sy, w, strip_h, ink::paper());
            draw_hline(pixmap, margin, sy, w - margin, ink::wash(), m.px(2.0));
            let chip_y = sy + (strip_h - m.px(72.0)) / 2.0;
            let lwid = self.caps(
                pixmap,
                "Link",
                m.sp(20.0),
                margin,
                chip_y + m.px(36.0) + m.sp(20.0) * 0.36,
                ink::muted(),
            );
            let mut sx = margin + lwid + m.px(24.0);
            for (i, name) in suggestions.into_iter().enumerate() {
                let cw = self.chip_width(m, &name, None);
                if sx + cw > w - margin {
                    break;
                }
                sx += self.chip(
                    pixmap,
                    m,
                    sx,
                    chip_y,
                    &name,
                    None,
                    i == 0,
                    Action::InsertWikilink(name.clone()),
                ) + m.px(12.0);
            }
        }

        self.draw_eink_keyboard(pixmap, kbd_top, m, is_color);
    }

    // =====================================================================
    // Sync
    // =====================================================================
    pub(crate) fn draw_sync(&mut self, pixmap: &mut Pixmap, m: Metrics, _is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Library", Action::OpenLibrary),
            HeadRight::Battery,
        );
        // The status banner is an overlay; the Sync layout always uses the
        // full screen height so no button moves when state or banner changes.
        let bottom = h;

        if !self.state.nostos_connected {
            let y = self.title_block(pixmap, m, top, None, "Sync", false, Some("Not paired"));
            self.double_rule(pixmap, m, y);
            let bh = m.px(BUTTON_H);
            let sec_y = bottom - m.px(48.0) - bh;
            let pri_y = sec_y - m.px(24.0) - bh;
            self.button_primary(
                pixmap,
                m,
                margin,
                pri_y,
                max_w,
                bh,
                "Connect to Nostos",
                Action::OpenPair,
            );
            self.button_secondary(
                pixmap,
                m,
                margin,
                sec_y,
                max_w,
                bh,
                "Wi-Fi networks",
                Some(Action::OpenWifi),
            );
            return;
        }

        let host = self
            .state
            .nostos_server_url
            .trim_end_matches('/')
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .to_string();
        let pending = self.state.pending_sync_count();
        let mut sub = format!("With {host}");
        if pending > 0 {
            sub.push_str(&format!(
                " · {pending} {} waiting",
                if pending == 1 { "change" } else { "changes" }
            ));
        }
        let sub = truncate_to_width(&self.fonts.serif_italic, &sub, m.sp(32.0), max_w);
        let y = self.title_block(pixmap, m, top, None, "Sync", false, Some(&sub));
        let y = self.double_rule(pixmap, m, y);

        let bh = m.px(BUTTON_H);
        let link_y = h - m.px(20.0) - m.px(TAP_H);
        let actions_top = link_y - m.px(16.0) - bh;

        // One state line, in one place, with room for a long error message.
        let state_top = y + m.px(16.0);
        let state = self.state.sync_state();
        let state_text = match &state {
            ruelle_core::SyncState::Idle => {
                if self.state.last_sync_label.trim().is_empty() {
                    "Not synced yet".to_string()
                } else {
                    format!(
                        "Last sync {}",
                        ruelle_core::friendly_time(&self.state.last_sync_label, chrono::Utc::now())
                    )
                }
            }
            ruelle_core::SyncState::Running => "Syncing".to_string(),
            ruelle_core::SyncState::Done => "Sync done".to_string(),
            ruelle_core::SyncState::Failed(reason) if reason == ruelle_protocol::SYNC_CANCELLED => {
                "Sync stopped".into()
            }
            ruelle_core::SyncState::Failed(reason) => format!("Sync failed: {reason}"),
        };
        let ss = m.sp(30.0);
        let state_lines = wrap_clamped(&self.fonts.serif_italic, &state_text, ss, max_w, 3);
        let state_h = (m.px(92.0)).max(state_lines.len() as f32 * ss * 1.25 + m.px(18.0));
        let mut state_base = state_top + ss;
        for line in state_lines {
            draw_text(
                pixmap,
                &self.fonts.serif_italic,
                &line,
                ss,
                margin,
                state_base,
                ink::ink(),
            );
            state_base += ss * 1.25;
        }

        // Fixed list of seven steps, the same names and order before, during
        // and after a sync. Steps fill in as the daemon reports each one.
        let timeline_top = state_top + state_h;
        let timeline_bottom = actions_top - m.px(18.0);
        let step_count = ruelle_core::SYNC_STEP_LABELS.len();
        let row_h = (((timeline_bottom - timeline_top) / step_count as f32).max(m.px(72.0)))
            .min(m.px(104.0));
        let running = matches!(state, ruelle_core::SyncState::Running);
        let done = matches!(state, ruelle_core::SyncState::Done);
        let failed = matches!(state, ruelle_core::SyncState::Failed(_));
        let active_idx = if running || failed {
            self.state.sync_progress_step()
        } else {
            None
        };
        let results = if done {
            self.state.sync_steps.clone()
        } else {
            Vec::new()
        };
        let dot_x = margin + m.px(12.0);
        let name_s = m.sp(32.0);
        let res_s = m.sp(22.0);
        for (i, label) in ruelle_core::SYNC_STEP_LABELS.iter().enumerate() {
            let cy = timeline_top + i as f32 * row_h + row_h / 2.0;
            let filled = done || active_idx.is_some_and(|a| i < a);
            let active = active_idx == Some(i);
            if i + 1 < step_count {
                fill_rect(
                    pixmap,
                    dot_x - m.px(1.0),
                    cy,
                    m.px(2.0),
                    row_h,
                    if filled { ink::ink() } else { ink::wash() },
                );
            }
            if filled {
                fill_circle(pixmap, dot_x, cy, m.px(12.0), ink::ink());
            } else if active {
                self.ring(pixmap, m, dot_x, cy, m.px(12.0), ink::ink());
                fill_circle(pixmap, dot_x, cy, m.px(5.0), ink::ink());
            } else {
                self.ring(pixmap, m, dot_x, cy, m.px(12.0), ink::rule());
            }
            let text_x = margin + m.px(52.0);
            draw_text(
                pixmap,
                &self.fonts.serif,
                label,
                name_s,
                text_x,
                cy + name_s * 0.32,
                if filled || active {
                    ink::ink()
                } else {
                    ink::muted()
                },
            );
            let count = self
                .state
                .sync_progress_count()
                .filter(|_| running && active);
            let result = results.get(i).map(String::as_str).or(count);
            // The last step is named "Wi-Fi off"; repeating "Off" on the right
            // shows the same state twice.
            let result = if i + 1 == step_count && result == Some("Off") {
                None
            } else {
                result
            };
            if let Some(result) = result {
                let lw = measure_text(&self.fonts.serif, label, name_s);
                let res_w = (w - margin - text_x - lw - m.px(32.0)).max(m.px(120.0));
                let fitted = truncate_to_width(&self.fonts.sans, result, res_s, res_w);
                let rw = measure_text(&self.fonts.sans, &fitted, res_s);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &fitted,
                    res_s,
                    w - margin - rw,
                    cy + res_s * 0.35,
                    ink::muted(),
                );
            }
        }

        if running {
            self.button_secondary(
                pixmap,
                m,
                margin,
                actions_top,
                max_w,
                bh,
                "Stop",
                Some(Action::CancelSync),
            );
        } else {
            self.button_primary(
                pixmap,
                m,
                margin,
                actions_top,
                max_w,
                bh,
                "Sync now",
                Action::RunSyncNow,
            );
        }
        let base = link_y + m.px(TAP_H) / 2.0 + m.sp(24.0) * 0.36;
        let ww = self.text_link(pixmap, m, "Wi-Fi networks", margin, base);
        self.register_hit(
            margin,
            link_y,
            (ww + m.px(24.0)).max(m.px(TAP_H)),
            m.px(TAP_H),
            Action::OpenWifi,
        );
        let sw = measure_text(&self.fonts.sans_bold, "Storage", m.sp(24.0));
        let sx = (w - sw) / 2.0;
        self.text_link(pixmap, m, "Storage", sx, base);
        let storage_hit_w = (sw + m.px(32.0)).max(m.px(TAP_H));
        self.register_hit(
            sx + sw / 2.0 - storage_hit_w / 2.0,
            link_y,
            storage_hit_w,
            m.px(TAP_H),
            Action::OpenStorage,
        );
        let dw = measure_text(&self.fonts.sans_bold, "Done", m.sp(24.0));
        let done_x = w - margin - dw;
        self.text_link(pixmap, m, "Done", done_x, base);
        let done_hit_w = (dw + m.px(48.0)).max(m.px(TAP_H));
        self.register_hit(
            (w - margin - dw - m.px(24.0)).min(w - done_hit_w),
            link_y,
            done_hit_w,
            m.px(TAP_H),
            Action::OpenLibrary,
        );
    }

    // =====================================================================
    // Settings: four tabs of quiet controls
    // =====================================================================
    pub(crate) fn draw_settings(&mut self, pixmap: &mut Pixmap, m: Metrics, _is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let label_s = m.sp(18.0);
        let row_h = m.px(152.0);
        let label_col = m.px(CONTROL_COL);
        let control_x = margin + label_col;
        let control_w = (w - margin - control_x).max(m.px(160.0));
        let btn_h = m.px(TAP_H);

        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Library", Action::OpenLibrary),
            HeadRight::Battery,
        );
        let y = self.title_block(pixmap, m, top, None, "Settings", false, None);
        let mut y = self.double_rule(pixmap, m, y);
        y += m.px(8.0);

        let tabs: Vec<(String, bool, Action)> = [
            (SettingsTab::Display, "Display"),
            (SettingsTab::Sync, "Sync"),
            (SettingsTab::Books, "Books"),
            (SettingsTab::Device, "Device"),
        ]
        .into_iter()
        .map(|(tab, label)| {
            (
                label.to_string(),
                self.state.settings_tab == tab,
                Action::SetSettingsTab(tab),
            )
        })
        .collect();
        y = self.tabs(pixmap, m, y, &tabs, None);
        let rows_top = y + m.px(22.0);
        let sep = |pixmap: &mut Pixmap, row_y: f32| {
            draw_hline(
                pixmap,
                margin,
                row_y + row_h - m.px(1.0),
                w - margin,
                ink::wash(),
                m.px(2.0),
            );
        };

        match self.state.settings_tab {
            SettingsTab::Display => {
                let total = if self.has_warmth { 6 } else { 5 };
                let mut idx = 0usize;
                let mut row_y = rows_top;
                let brightness = self.slider_display_value(SliderKind::Brightness);
                self.draw_display_slider_row(
                    pixmap,
                    m,
                    row_y,
                    row_h,
                    "Brightness",
                    SliderKind::Brightness,
                    brightness,
                    Action::FrontlightDelta(-10),
                    Action::FrontlightDelta(10),
                    margin,
                    control_x,
                    control_w,
                );
                if idx + 1 < total {
                    sep(pixmap, row_y);
                }
                idx += 1;
                row_y += row_h;
                if self.has_warmth {
                    let warmth = self.slider_display_value(SliderKind::Warmth);
                    self.draw_display_slider_row(
                        pixmap,
                        m,
                        row_y,
                        row_h,
                        "Warmth",
                        SliderKind::Warmth,
                        warmth,
                        Action::WarmthDelta(-10),
                        Action::WarmthDelta(10),
                        margin,
                        control_x,
                        control_w,
                    );
                    if idx + 1 < total {
                        sep(pixmap, row_y);
                    }
                    idx += 1;
                    row_y += row_h;
                }
                self.draw_page_choice_row(pixmap, m, row_y, row_h, margin, control_x, control_w);
                // Tapping the row label keeps the old row-wide toggle reachable.
                self.register_hit(margin, row_y, label_col, row_h, Action::ToggleNightMode);
                if idx + 1 < total {
                    sep(pixmap, row_y);
                }
                idx += 1;
                row_y += row_h;
                let footer_progress = self.state.typography.footer_progress;
                let progress_options = [
                    (FooterProgress::Off, "Off"),
                    (FooterProgress::Book, "Book"),
                    (FooterProgress::Chapter, "Chapter"),
                ]
                .map(|(mode, label)| {
                    (
                        label,
                        footer_progress == mode,
                        Some(Action::SetFooterProgress(mode)),
                    )
                });
                self.draw_text_choice_row(
                    pixmap,
                    m,
                    row_y,
                    row_h,
                    margin,
                    "Progress",
                    control_x,
                    control_w,
                    &progress_options,
                );
                if idx + 1 < total {
                    sep(pixmap, row_y);
                }
                idx += 1;
                row_y += row_h;
                // The thumbnails need a taller row than one line of text.
                let sleep_h = m.px(200.0);
                self.draw_sleep_choice_row(pixmap, m, row_y, sleep_h, margin, control_x, control_w);
                row_y += sleep_h;
                if idx + 1 < total {
                    sep(pixmap, row_y - row_h);
                }
                let interval = self.state.typography.full_refresh_interval;
                let options = [
                    (1u32, "Every page"),
                    (6, "6 pages"),
                    (12, "12 pages"),
                    (0, "Chapters"),
                ]
                .map(|(value, label)| {
                    (
                        label,
                        interval == value,
                        Some(Action::SetFullRefreshInterval(value)),
                    )
                });
                self.draw_text_choice_row(
                    pixmap,
                    m,
                    row_y,
                    row_h,
                    margin,
                    "Full refresh",
                    control_x,
                    control_w,
                    &options,
                );
                // Tapping the row label keeps the old cycle action reachable.
                self.register_hit(
                    margin,
                    row_y,
                    label_col,
                    row_h,
                    Action::CycleFullRefreshInterval,
                );
            }
            SettingsTab::Sync => {
                let mut row_y = rows_top;
                // 1. Account block: host, device and last sync, Pair link right.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Nostos",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let host = self
                    .state
                    .nostos_server_url
                    .trim_end_matches('/')
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .to_string();
                let link = if self.state.nostos_connected {
                    "Pair again"
                } else {
                    "Pair"
                };
                let link_s = m.sp(24.0);
                let lw = measure_text(&self.fonts.sans_bold, link, link_s);
                let link_x = control_x + control_w - lw;
                let host_base = row_y + m.px(64.0);
                let sub_base = row_y + m.px(106.0);
                self.text_fit(
                    pixmap,
                    &self.fonts.serif.clone(),
                    &host,
                    m.sp(34.0),
                    control_x,
                    host_base,
                    (control_w - lw - m.px(24.0)).max(m.px(120.0)),
                    ink::ink(),
                );
                let last_raw = self.state.last_sync_label.trim();
                let last = if last_raw.is_empty() || last_raw.eq_ignore_ascii_case("not synced yet")
                {
                    "never".to_string()
                } else {
                    ruelle_core::friendly_time(last_raw, chrono::Utc::now())
                };
                let sub = if self.state.nostos_connected {
                    format!("{} · Last sync {}", self.state.device_name, last)
                } else {
                    "Not paired".to_string()
                };
                self.text_fit(
                    pixmap,
                    &self.fonts.sans.clone(),
                    &sub,
                    m.sp(22.0),
                    control_x,
                    sub_base,
                    control_w,
                    ink::muted(),
                );
                self.text_link(pixmap, m, link, link_x, host_base - m.px(2.0));
                self.register_hit(control_x, row_y, control_w, row_h, Action::OpenPair);
                sep(pixmap, row_y);
                row_y += row_h;

                // 2. Sync on close switch.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Sync on close",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let sw_w = m.px(88.0);
                let sw_h = m.px(48.0);
                let sw_x = control_x + control_w - sw_w;
                let sw_y = mid - sw_h / 2.0;
                self.switch(
                    pixmap,
                    m,
                    sw_x,
                    sw_y,
                    sw_w,
                    sw_h,
                    self.state.auto_sync_progress,
                    Action::ToggleAutoSyncProgress,
                );
                sep(pixmap, row_y);
                row_y += row_h;

                // 3. Wi-Fi state and network, chevron to the Wi-Fi screen.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Wi-Fi",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let wifi_value = if self.state.wifi_active {
                    let saved = self
                        .state
                        .wifi_networks
                        .iter()
                        .find(|n| n.saved && n.ssid == self.state.wifi_ssid_draft)
                        .or_else(|| self.state.wifi_networks.iter().find(|n| n.saved));
                    if let Some(net) = saved {
                        net.ssid.clone()
                    } else if !self.state.wifi_ssid_draft.trim().is_empty() {
                        self.state.wifi_ssid_draft.trim().to_string()
                    } else {
                        "On".to_string()
                    }
                } else {
                    "Off".to_string()
                };
                let vs = m.sp(24.0);
                let chev_size = m.px(18.0);
                let chev_cx = control_x + control_w - chev_size * 0.3;
                let value_max_w =
                    (chev_cx - chev_size * 0.3 - m.px(14.0) - control_x).max(m.px(60.0));
                let fitted_value =
                    truncate_to_width(&self.fonts.sans, &wifi_value, vs, value_max_w);
                let vw = measure_text(&self.fonts.sans, &fitted_value, vs);
                let val_x = (chev_cx - chev_size * 0.3 - m.px(14.0) - vw).max(control_x);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &fitted_value,
                    vs,
                    val_x,
                    mid + vs * 0.34,
                    ink::muted(),
                );
                draw_chevron(
                    pixmap,
                    chev_cx,
                    mid,
                    chev_size,
                    false,
                    ink::muted(),
                    m.px(3.0),
                );
                self.register_hit(control_x, row_y, control_w, row_h, Action::OpenWifi);
                sep(pixmap, row_y);
                row_y += row_h;

                // 4. Primary Sync now button.
                if self.state.nostos_connected {
                    self.button_primary(
                        pixmap,
                        m,
                        control_x,
                        row_y + (row_h - btn_h) / 2.0,
                        control_w,
                        btn_h,
                        "Sync now",
                        Action::RunSyncNow,
                    );
                }
            }
            SettingsTab::Books => {
                let mut row_y = rows_top;
                let total = 4;
                self.draw_storage_summary_row(
                    pixmap, m, row_y, row_h, margin, control_x, control_w,
                );
                if 1 < total {
                    sep(pixmap, row_y);
                }
                row_y += row_h;

                let dictionary_status = if self.state.dictionary.english_info().is_some() {
                    "English"
                } else {
                    "None"
                };
                self.draw_dictionary_status_row(
                    pixmap,
                    m,
                    row_y,
                    row_h,
                    margin,
                    control_x,
                    control_w,
                    dictionary_status,
                );
                if 2 < total {
                    sep(pixmap, row_y);
                }
                row_y += row_h;

                let policy = self.state.download_policy;
                let options: Vec<(&str, bool, Option<Action>)> =
                    [DownloadPolicy::All, DownloadPolicy::ReadingOnly]
                        .into_iter()
                        .map(|p| {
                            (
                                p.label(),
                                p == policy,
                                (p != policy).then_some(Action::ToggleDownloadPolicy),
                            )
                        })
                        .collect();
                self.draw_text_choice_row(
                    pixmap, m, row_y, row_h, margin, "Download", control_x, control_w, &options,
                );
                if 3 < total {
                    sep(pixmap, row_y);
                }
                row_y += row_h;

                let gap = m.px(24.0);
                let bw = (control_w - gap) / 2.0;
                let by = row_y + (row_h - btn_h) / 2.0;
                self.button_secondary_icon(
                    pixmap,
                    m,
                    control_x,
                    by,
                    bw,
                    btn_h,
                    "Connect to computer",
                    ButtonIcon::Cable,
                    Some(Action::ConnectUsb),
                );
                self.button_secondary_icon(
                    pixmap,
                    m,
                    control_x + bw + gap,
                    by,
                    control_w - bw - gap,
                    btn_h,
                    "Export notes",
                    ButtonIcon::PageArrow,
                    Some(Action::ExportMarkdown),
                );
            }
            SettingsTab::Device => {
                let mut row_y = rows_top;
                // 1. Ruelle mark and version.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Version",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let gh = m.px(30.0);
                draw_ruelle_glyph(pixmap, control_x, mid - gh / 2.0, gh, ink::ink());
                let gw = gh * 444.0 / 488.0;
                let version = format!("Ruelle {}", env!("CARGO_PKG_VERSION"));
                let vs = m.sp(28.0);
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &version,
                    vs,
                    control_x + gw + m.px(16.0),
                    mid + vs * 0.34,
                    ink::muted(),
                );
                sep(pixmap, row_y);
                row_y += row_h;

                // 2. Update control as a normal button in every state.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Update",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                use ruelle_core::UpdateState;
                let (label, action, primary) = match &self.state.update_state {
                    UpdateState::Idle => (
                        "Check for update".to_string(),
                        Some(Action::CheckForUpdate),
                        false,
                    ),
                    UpdateState::Checking => ("Checking".to_string(), None, false),
                    UpdateState::UpToDate => (
                        "Up to date".to_string(),
                        Some(Action::CheckForUpdate),
                        false,
                    ),
                    UpdateState::Available {
                        version,
                        size_bytes,
                    } => (
                        format!(
                            "Install {version} · {}",
                            ruelle_core::format_bytes(*size_bytes)
                        ),
                        Some(Action::InstallUpdate),
                        true,
                    ),
                    UpdateState::Installing { version } => {
                        (format!("Installing {version}"), None, false)
                    }
                    UpdateState::Failed => (
                        "Update failed · Retry".to_string(),
                        Some(Action::CheckForUpdate),
                        false,
                    ),
                };
                let by = row_y + (row_h - btn_h) / 2.0;
                if primary {
                    self.button_primary(
                        pixmap,
                        m,
                        control_x,
                        by,
                        control_w,
                        btn_h,
                        &label,
                        action.unwrap_or(Action::CheckForUpdate),
                    );
                } else {
                    self.button_secondary(
                        pixmap, m, control_x, by, control_w, btn_h, &label, action,
                    );
                }
                sep(pixmap, row_y);
                row_y += row_h;

                // 3. Device name plain state.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Device",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let ns = m.sp(28.0);
                self.text_fit(
                    pixmap,
                    &self.fonts.serif.clone(),
                    &self.state.device_name,
                    ns,
                    control_x,
                    mid + ns * 0.34,
                    control_w,
                    ink::ink(),
                );
                sep(pixmap, row_y);
                row_y += row_h;

                // 4. Battery percentage plain state.
                let mid = row_y + row_h / 2.0;
                self.caps(
                    pixmap,
                    "Battery",
                    label_s,
                    margin,
                    mid + label_s * 0.36,
                    ink::faint(),
                );
                let battery = format!("{}%", self.state.battery_percent.min(100));
                let bs = m.sp(26.0);
                draw_text(
                    pixmap,
                    &self.fonts.sans,
                    &battery,
                    bs,
                    control_x,
                    mid + bs * 0.34,
                    ink::muted(),
                );

                // Return to Kobo Nickel: the armed step is above the first
                // button's position, so a double tap on the first cannot
                // confirm it.
                let open_y = h - margin - btn_h;
                if self.state.revert_confirmation_armed {
                    let gap = m.px(24.0);
                    let confirm_y = open_y - gap - btn_h;
                    let half = (control_w - gap) / 2.0;
                    self.button_primary(
                        pixmap,
                        m,
                        control_x,
                        confirm_y,
                        half,
                        btn_h,
                        "Return to Kobo Nickel",
                        Action::ConfirmRevertToNickel,
                    );
                    self.button_secondary(
                        pixmap,
                        m,
                        control_x + half + gap,
                        confirm_y,
                        control_w - half - gap,
                        btn_h,
                        "Cancel",
                        Some(Action::CancelRevertToNickel),
                    );
                } else {
                    self.button_secondary(
                        pixmap,
                        m,
                        control_x,
                        open_y,
                        control_w,
                        btn_h,
                        "Return to Kobo Nickel",
                        Some(Action::ArmRevertToNickel),
                    );
                }
            }
        }
    }

    /// One row of short text choices across the control column, each with
    /// the full stop below the selected one.
    #[allow(clippy::too_many_arguments)]
    fn draw_text_choice_row(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        margin: f32,
        label: &str,
        control_x: f32,
        control_w: f32,
        options: &[(&str, bool, Option<Action>)],
    ) {
        let label_s = m.sp(18.0);
        let mid = row_y + row_h / 2.0;
        self.caps(
            pixmap,
            label,
            label_s,
            margin,
            mid + label_s * 0.36,
            ink::faint(),
        );
        if options.is_empty() {
            return;
        }
        let cell_w = control_w / options.len() as f32;
        let size = m.sp(30.0);
        let base = mid + size * 0.34;
        for (i, (text, active, action)) in options.iter().enumerate() {
            let cell_x = control_x + i as f32 * cell_w;
            let _cell_audit = crate::draw::audit_scope(cell_x, row_y, cell_w, row_h);
            let cx = cell_x + cell_w / 2.0;
            let fitted = truncate_to_width(
                &self.fonts.serif,
                text,
                size,
                (cell_w - m.px(16.0)).max(m.px(20.0)),
            );
            let tw = measure_text(&self.fonts.serif, &fitted, size);
            draw_text(
                pixmap,
                &self.fonts.serif,
                &fitted,
                size,
                cx - tw / 2.0,
                base,
                if *active { ink::ink() } else { ink::muted() },
            );
            if *active {
                fill_circle(pixmap, cx, mid + m.px(30.0), m.px(5.0), ink::ink());
            }
            if let Some(action) = action {
                self.register_hit(cell_x, row_y, cell_w, row_h, action.clone());
            }
        }
    }

    /// Sleep screen choices: two small drawn page thumbnails with a name
    /// below and a strong frame and full stop on the selected one.
    #[allow(clippy::too_many_arguments)]
    fn draw_sleep_choice_row(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        margin: f32,
        control_x: f32,
        control_w: f32,
    ) {
        let label_s = m.sp(18.0);
        let mid = row_y + row_h / 2.0;
        self.caps(
            pixmap,
            "Sleep screen",
            label_s,
            margin,
            mid + label_s * 0.36,
            ink::faint(),
        );
        let cell_w = control_w / 2.0;
        let tw = m.px(66.0);
        let th = m.px(82.0);
        let name_s = m.sp(24.0);
        let frame_pad = m.px(5.0);
        let gap = m.px(12.0);
        let dot_gap = m.px(16.0);
        let dot_r = m.px(5.0);
        let block_h = th + frame_pad * 2.0 + gap + name_s * 0.76 + dot_gap + dot_r;
        let frame_top = row_y + (row_h - block_h) / 2.0;
        let thumb_top = frame_top + frame_pad;
        let name_base = frame_top + th + frame_pad * 2.0 + gap + name_s * 0.76;
        let dot_y = name_base + dot_gap;
        for (i, (mode, name, thumb)) in [
            (SleepScreenMode::BookCover, "Cover", SleepThumb::Cover),
            (SleepScreenMode::RuelleDesign, "Ruelle", SleepThumb::Ruelle),
        ]
        .into_iter()
        .enumerate()
        {
            let cell_x = control_x + i as f32 * cell_w;
            let cx = cell_x + cell_w / 2.0;
            let x = cx - tw / 2.0;
            let active = self.state.sleep_screen_mode == mode;
            if active {
                stroke_rect(
                    pixmap,
                    x - frame_pad,
                    frame_top,
                    tw + frame_pad * 2.0,
                    th + frame_pad * 2.0,
                    ink::ink(),
                    m.px(5.0),
                );
            } else {
                stroke_rect(
                    pixmap,
                    x - frame_pad,
                    frame_top,
                    tw + frame_pad * 2.0,
                    th + frame_pad * 2.0,
                    ink::wash(),
                    m.px(2.0),
                );
            }
            draw_sleep_thumb(pixmap, m, x, thumb_top, tw, th, thumb);
            let nw = measure_text(&self.fonts.serif, name, name_s);
            draw_text(
                pixmap,
                &self.fonts.serif,
                name,
                name_s,
                cx - nw / 2.0,
                name_base,
                if active { ink::ink() } else { ink::muted() },
            );
            if active {
                fill_circle(pixmap, cx, dot_y, dot_r, ink::ink());
            } else {
                self.register_hit(cell_x, row_y, cell_w, row_h, Action::ToggleSleepScreenMode);
            }
        }
    }

    /// Storage picture: one bar for books used, other used and free space,
    /// with the two short values below it. Tapping opens Storage.
    #[allow(clippy::too_many_arguments)]
    fn draw_storage_summary_row(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        margin: f32,
        control_x: f32,
        control_w: f32,
    ) {
        let label_s = m.sp(18.0);
        let mid = row_y + row_h / 2.0;
        self.caps(
            pixmap,
            "Storage",
            label_s,
            margin,
            mid + label_s * 0.36,
            ink::faint(),
        );
        let books_bytes = self.state.downloaded_bytes();
        let disk = ruelle_core::disk_space_bytes(&self.state.storage_probe_path());
        let bar_h = m.px(18.0);
        let gap = m.px(16.0);
        let value_s = m.sp(22.0);
        let block_h = bar_h + gap + value_s;
        let bar_y = row_y + (row_h - block_h) / 2.0;
        fill_rect(pixmap, control_x, bar_y, control_w, bar_h, ink::wash());
        if let Some((free, total)) = disk {
            let total_f = total.max(1) as f32;
            let used = total.saturating_sub(free);
            let books = books_bytes.min(used);
            let other = used.saturating_sub(books);
            let mut bw = control_w * (books as f32 / total_f).clamp(0.0, 1.0);
            let mut ow = control_w * (other as f32 / total_f).clamp(0.0, 1.0);
            let min_w = m.px(8.0);
            if books > 0 {
                bw = bw.max(min_w);
            }
            if other > 0 {
                ow = ow.max(min_w);
            }
            let sum = bw + ow;
            if sum > control_w {
                let scale = control_w / sum;
                bw *= scale;
                ow *= scale;
            }
            fill_rect(pixmap, control_x, bar_y, bw, bar_h, ink::ink());
            fill_rect(pixmap, control_x + bw, bar_y, ow, bar_h, ink::linen());
        } else if books_bytes > 0 {
            let bw = m.px(4.0).min(control_w);
            fill_rect(pixmap, control_x, bar_y, bw, bar_h, ink::ink());
        }
        stroke_rect(
            pixmap,
            control_x,
            bar_y,
            control_w,
            bar_h,
            ink::rule(),
            m.px(2.0),
        );
        let base = bar_y + bar_h + gap + value_s * 0.78;
        let books_txt = format!("{} books", ruelle_core::format_bytes(books_bytes));
        draw_text(
            pixmap,
            &self.fonts.sans,
            &books_txt,
            value_s,
            control_x,
            base,
            ink::muted(),
        );
        if let Some((free, _)) = disk {
            let free_txt = format!("{} free", ruelle_core::format_bytes(free));
            let fw = measure_text(&self.fonts.sans, &free_txt, value_s);
            draw_text(
                pixmap,
                &self.fonts.sans,
                &free_txt,
                value_s,
                control_x + control_w - fw,
                base,
                ink::muted(),
            );
        }
        self.register_hit(control_x, row_y, control_w, row_h, Action::OpenStorage);
    }

    /// Quiet read-only row in Settings -> Books (Storage & USB): names the
    /// installed offline dictionary language, or `None`. Never touches Wi-Fi.
    #[allow(clippy::too_many_arguments)]
    fn draw_dictionary_status_row(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        row_y: f32,
        row_h: f32,
        margin: f32,
        control_x: f32,
        control_w: f32,
        value: &str,
    ) {
        let label_s = m.sp(18.0);
        let mid = row_y + row_h / 2.0;
        self.caps(
            pixmap,
            "Dictionary",
            label_s,
            margin,
            mid + label_s * 0.36,
            ink::faint(),
        );
        let size = m.sp(28.0);
        self.text_fit(
            pixmap,
            &self.fonts.serif,
            value,
            size,
            control_x,
            mid + size * 0.34,
            control_w,
            ink::muted(),
        );
    }

    // =====================================================================
    // Storage manager (#82)
    // =====================================================================
    pub(crate) fn draw_storage(&mut self, pixmap: &mut Pixmap, m: Metrics, _is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Settings", Action::OpenSettings),
            HeadRight::Battery,
        );
        let bottom = self.content_bottom(m, h, false);

        if let Some(pending) = self.state.pending_removal.clone() {
            self.draw_removal_confirmation(pixmap, m, top, &pending);
            return;
        }

        struct StorageEntry {
            id: String,
            title: String,
            author: String,
            file_size: u64,
            badge: Option<&'static str>,
        }
        let entries: Vec<StorageEntry> = self
            .state
            .downloaded_books()
            .into_iter()
            .map(|(_, b)| {
                let badge = if b.is_protected_from_auto_removal() {
                    if b.shelf_tags.iter().any(|t| t.eq_ignore_ascii_case("kobo")) {
                        Some("kobo")
                    } else {
                        Some("reading")
                    }
                } else if b.is_finished() {
                    Some("finished")
                } else {
                    None
                };
                StorageEntry {
                    id: b.id.clone(),
                    title: b.title.clone(),
                    author: b.author.clone(),
                    file_size: b.file_size,
                    badge,
                }
            })
            .collect();
        let downloaded_count = entries.len();
        let used_label = ruelle_core::format_bytes(self.state.downloaded_bytes());
        let sub = if let Some((free, total)) =
            ruelle_core::disk_space_bytes(&self.state.storage_probe_path())
        {
            format!(
                "{used_label} in {} · {} free of {}",
                count_label(downloaded_count, "book", "books"),
                ruelle_core::format_bytes(free),
                ruelle_core::format_bytes(total)
            )
        } else {
            format!(
                "{used_label} in {}",
                count_label(downloaded_count, "downloaded book", "downloaded books")
            )
        };

        let mut y = self.title_block(pixmap, m, top, None, "Storage", false, Some(&sub));
        y = self.double_rule(pixmap, m, y);
        y += m.px(8.0);

        let row_h = m.px(120.0);
        let label_col = m.px(CONTROL_COL);
        let control_x = margin + label_col;
        let control_w = (w - margin - control_x).max(m.px(160.0));
        let sep = |pixmap: &mut Pixmap, y: f32| {
            draw_hline(
                pixmap,
                margin,
                y + row_h - m.px(1.0),
                w - margin,
                ink::wash(),
                m.px(2.0),
            );
        };

        // Download policy: the same aligned choice row as Settings.
        let policy = self.state.download_policy;
        let options: Vec<(&str, bool, Option<Action>)> =
            [DownloadPolicy::All, DownloadPolicy::ReadingOnly]
                .into_iter()
                .map(|p| {
                    (
                        p.label(),
                        p == policy,
                        (p != policy).then_some(Action::ToggleDownloadPolicy),
                    )
                })
                .collect();
        self.draw_text_choice_row(
            pixmap, m, y, row_h, margin, "Download", control_x, control_w, &options,
        );
        sep(pixmap, y);
        y += row_h;

        // Find new books: an outlined control in the aligned column.
        let bh = m.px(TAP_H);
        self.button_secondary(
            pixmap,
            m,
            control_x,
            y + m.px(24.0),
            control_w,
            bh,
            "Find new books",
            Some(Action::ReindexBooks),
        );
        y += bh + m.px(48.0);
        draw_hline(pixmap, margin, y, w - margin, ink::wash(), m.px(2.0));

        let selected_count = self.state.storage_selected_book_ids.len();
        let finished_count = self.state.removable_finished_count();
        let has_selected = selected_count > 0;
        let actions_h = if has_selected {
            bh * 2.0 + m.px(16.0)
        } else {
            bh
        };
        let actions_top = bottom - m.px(24.0) - actions_h;
        let pager_h = m.px(TAP_H);
        let list_limit = actions_top - m.px(16.0) - pager_h;

        if entries.is_empty() {
            let cy = (y + actions_top) / 2.0 - m.px(20.0);
            draw_text_centered(
                pixmap,
                &self.fonts.display,
                "No downloaded books",
                m.sp(46.0),
                w / 2.0,
                cy,
                ink::ink(),
            );
        } else {
            let list_row_h = m.px(116.0);
            let per_page = (((list_limit - y) / list_row_h).floor() as usize).max(1);
            let total_pages = entries.len().div_ceil(per_page).max(1);
            if self.state.storage_page >= total_pages {
                self.state.storage_page = total_pages - 1;
            }
            let page = self.state.storage_page;
            let start = page * per_page;
            let end = (start + per_page).min(entries.len());

            for (
                i,
                StorageEntry {
                    id,
                    title,
                    author,
                    file_size,
                    badge,
                },
            ) in entries[start..end].iter().enumerate()
            {
                let selected = self.state.storage_selected_book_ids.iter().any(|s| s == id);
                let box_sz = m.px(36.0);
                let bx = margin;
                let by = y + (list_row_h - box_sz) / 2.0;
                if selected {
                    fill_rect(pixmap, bx, by, box_sz, box_sz, ink::ink());
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans_bold,
                        "✓",
                        m.sp(24.0),
                        bx + box_sz / 2.0,
                        by + box_sz * 0.78,
                        ink::paper(),
                    );
                } else {
                    stroke_rect(pixmap, bx, by, box_sz, box_sz, ink::ink(), m.px(2.5));
                }

                let size_str = ruelle_core::format_bytes(*file_size);
                let sw = measure_text(&self.fonts.sans_bold, &size_str, m.sp(24.0));
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    &size_str,
                    m.sp(24.0),
                    w - margin - sw,
                    y + m.px(50.0),
                    ink::ink(),
                );

                let text_x = bx + box_sz + m.px(24.0);
                let text_w = (w - margin - sw - m.px(24.0) - text_x).max(m.px(120.0));
                let title_fit = fit_wrapped_text(
                    &self.fonts.serif,
                    title,
                    text_w,
                    1,
                    m.sp(32.0),
                    m.sp(22.0),
                    0.0,
                );
                if let Some(line) = title_fit.lines.first() {
                    draw_text(
                        pixmap,
                        &self.fonts.serif,
                        line,
                        title_fit.size,
                        text_x,
                        y + m.px(50.0),
                        ink::ink(),
                    );
                }

                let meta = match badge {
                    Some(tag) => format!("{author} · {tag}"),
                    None => author.clone(),
                };
                self.text_fit(
                    pixmap,
                    &self.fonts.sans.clone(),
                    &meta,
                    m.sp(21.0),
                    text_x,
                    y + m.px(86.0),
                    text_w,
                    ink::muted(),
                );

                if start + i + 1 < end {
                    draw_hline(
                        pixmap,
                        text_x,
                        y + list_row_h - m.px(2.0),
                        w - margin,
                        ink::wash(),
                        m.px(2.0),
                    );
                }
                self.register_hit(
                    margin,
                    y,
                    max_w,
                    list_row_h,
                    Action::ToggleStorageSelect(id.clone()),
                );
                y += list_row_h;
            }

            if total_pages > 1 {
                self.pager(
                    pixmap,
                    m,
                    actions_top - m.px(12.0) - pager_h,
                    page,
                    total_pages,
                    Action::StoragePrevPage,
                    Action::StorageNextPage,
                );
            }
        }

        let mut btn_y = actions_top;
        if has_selected {
            let label = format!("Remove selected ({selected_count})");
            self.button_primary(
                pixmap,
                m,
                control_x,
                btn_y,
                control_w,
                bh,
                &label,
                Action::RemoveSelectedDownloads,
            );
            btn_y += bh + m.px(16.0);
        }
        let finished_label = if finished_count > 0 {
            format!("Remove finished books ({finished_count})")
        } else {
            "Remove finished books".to_string()
        };
        self.button_secondary(
            pixmap,
            m,
            control_x,
            btn_y,
            control_w,
            bh,
            &finished_label,
            (finished_count > 0).then_some(Action::RemoveFinishedDownloads),
        );
    }

    /// Confirmation for removing more than one downloaded book. Its buttons
    /// sit well away from the Storage buttons that opened it, so a double tap
    /// on the opener cannot confirm the removal.
    fn draw_removal_confirmation(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        pending: &ruelle_core::PendingRemoval,
    ) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let y = self.title_block(pixmap, m, top, None, "Storage", false, None);
        let mut y = self.double_rule(pixmap, m, y);
        let count = pending.count();
        let noun = if count == 1 { "book" } else { "books" };
        y += m.px(120.0);
        let head = format!("Remove {count} {noun}?");
        self.text_fit(
            pixmap,
            &self.fonts.display.clone(),
            &head,
            m.sp(52.0),
            margin,
            y,
            max_w,
            ink::ink(),
        );
        y += m.px(56.0);
        let data = format!("{} freed", ruelle_core::format_bytes(pending.bytes_freed));
        draw_text(
            pixmap,
            &self.fonts.serif.clone(),
            &data,
            m.sp(32.0),
            margin,
            y,
            ink::muted(),
        );

        let bh = m.px(BUTTON_H);
        let gap = m.px(24.0);
        let bw = (max_w - gap) / 2.0;
        let btn_y = (h * 0.42).max(y + m.px(96.0));
        let remove_label = format!("Remove {count} {noun}");
        self.button_primary(
            pixmap,
            m,
            margin,
            btn_y,
            bw,
            bh,
            &remove_label,
            Action::ConfirmRemoveDownloads,
        );
        self.button_secondary(
            pixmap,
            m,
            margin + bw + gap,
            btn_y,
            bw,
            bh,
            "Cancel",
            Some(Action::CancelRemoveDownloads),
        );
    }

    // =====================================================================
    // Wi-Fi
    // =====================================================================
    pub(crate) fn draw_wifi(&mut self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;

        let top = self.running_head(
            pixmap,
            m,
            Head::Back("Settings", Action::OpenSettings),
            HeadRight::Link("Scan", Action::ScanWifi),
        );
        let status = self.state.wifi_status.clone();
        let mut y = self.title_block(pixmap, m, top, None, "Wi-Fi", false, status.as_deref());
        y += m.px(12.0);

        let label_s = m.sp(18.0);
        let label_col = m.px(CONTROL_COL);
        let control_x = margin + label_col;
        let control_w = (w - margin - control_x).max(m.px(160.0));
        let row_h = m.px(128.0);
        let editing = self.state.wifi_editing;
        for field in [WifiEditField::Ssid, WifiEditField::Password] {
            let (label, value) = match field {
                WifiEditField::Ssid => ("Network", self.state.wifi_ssid_draft.clone()),
                WifiEditField::Password => (
                    "Password",
                    if editing == WifiEditField::Password {
                        self.state.wifi_password_draft.clone()
                    } else {
                        "•".repeat(self.state.wifi_password_draft.chars().count())
                    },
                ),
                WifiEditField::None => continue,
            };
            let active = editing == field;
            let mid = y + row_h / 2.0;
            self.caps(
                pixmap,
                label,
                label_s,
                margin,
                mid + label_s * 0.36,
                if active { ink::ink() } else { ink::faint() },
            );
            let link = if active { "Done" } else { "Edit" };
            let ln_s = m.sp(24.0);
            let lw = measure_text(&self.fonts.sans_bold, link, ln_s);
            self.text_link(pixmap, m, link, w - margin - lw, mid + ln_s * 0.36);
            let value_w = (w - margin - lw - m.px(20.0) - control_x).max(m.px(80.0));
            let vs = m.sp(36.0);
            let vbase = mid + vs * 0.34;
            if value.is_empty() && !active {
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    "Not set",
                    m.sp(30.0),
                    control_x,
                    mid + m.sp(30.0) * 0.32,
                    ink::faint(),
                );
            } else if active {
                self.edit_line(
                    pixmap,
                    m,
                    &value,
                    vs,
                    control_x,
                    vbase,
                    value_w - m.px(16.0),
                    (y, row_h),
                );
            } else {
                self.text_fit(
                    pixmap,
                    &self.fonts.serif.clone(),
                    &value,
                    vs,
                    control_x,
                    vbase,
                    value_w,
                    ink::ink(),
                );
            }
            fill_rect(
                pixmap,
                control_x,
                y + row_h - m.px(4.0),
                w - margin - control_x,
                if active { m.px(4.0) } else { m.px(2.0) },
                if active { ink::ink() } else { ink::rule() },
            );
            self.register_hit(
                margin,
                y,
                max_w,
                row_h,
                Action::EditWifiField(if active { WifiEditField::None } else { field }),
            );
            y += row_h;
        }

        let bh = m.px(TAP_H);
        y += m.px(28.0);
        if editing != WifiEditField::None {
            let gap = m.px(20.0);
            let side = m.px(280.0).min(control_w * 0.45);
            let save_w = (control_w - side - gap).max(m.px(180.0));
            self.button_primary(
                pixmap,
                m,
                control_x,
                y,
                save_w,
                bh,
                "Save & test",
                Action::ConnectWifi,
            );
            self.button_secondary(
                pixmap,
                m,
                control_x + save_w + gap,
                y,
                control_w - save_w - gap,
                bh,
                "Hide keyboard",
                Some(Action::EditWifiField(WifiEditField::None)),
            );
            let kbd_top = h - m.keyboard_h();
            self.draw_eink_keyboard(pixmap, kbd_top, m, is_color);
            return;
        }
        self.button_primary(
            pixmap,
            m,
            control_x,
            y,
            control_w,
            bh,
            "Save & test",
            Action::ConnectWifi,
        );
        y += bh + m.px(40.0);
        y = self.double_rule(pixmap, m, y);
        y += m.px(48.0);
        self.caps(pixmap, "Networks", m.sp(20.0), margin, y, ink::ink());
        y += m.px(16.0);

        let bottom = self.content_bottom(m, h, false);
        let networks = self.state.wifi_networks.clone();
        if networks.is_empty() {
            for line in wrap_text(
                &self.fonts.serif_italic,
                "No networks found.",
                m.sp(30.0),
                max_w,
            ) {
                y += m.px(44.0);
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &line,
                    m.sp(30.0),
                    margin,
                    y,
                    ink::muted(),
                );
            }
            return;
        }
        let net_row_h = m.px(120.0);
        for (idx, net) in networks.iter().enumerate() {
            if y + net_row_h > bottom - m.px(16.0) {
                break;
            }
            let selected = self.state.wifi_ssid_draft == net.ssid;
            let mut meta = Vec::new();
            if net.saved {
                meta.push("saved".to_string());
            }
            meta.push(if net.secured { "WPA" } else { "open" }.to_string());
            if net.signal != 0 {
                meta.push(format!("{} dBm", net.signal));
            }
            let meta = meta.join(" · ");
            let ms = m.sp(21.0);
            let mw = measure_text(&self.fonts.sans, &meta, ms);
            let mid = y + net_row_h / 2.0;
            let x = margin + m.px(32.0);
            if selected {
                fill_circle(pixmap, margin + m.px(8.0), mid, m.px(7.0), ink::ink());
            }
            let font = if selected {
                self.fonts.display.clone()
            } else {
                self.fonts.serif.clone()
            };
            let name_w = (w - margin - x - mw - m.px(24.0)).max(m.px(120.0));
            let ns = m.sp(34.0);
            let fitted = fit_wrapped_text(&font, &net.ssid, name_w, 2, ns, m.sp(24.0), 0.0);
            let lines = if fitted.lines.is_empty() {
                vec![String::new()]
            } else {
                fitted.lines
            };
            let line_h = fitted.size * 1.16;
            let first_base = mid + fitted.size * 0.32 - (lines.len() - 1) as f32 * line_h / 2.0;
            for (i, line) in lines.iter().enumerate() {
                draw_text(
                    pixmap,
                    &font,
                    line,
                    fitted.size,
                    x,
                    first_base + i as f32 * line_h,
                    ink::ink(),
                );
            }
            draw_text(
                pixmap,
                &self.fonts.sans,
                &meta,
                ms,
                w - margin - mw,
                mid + ms * 0.35,
                ink::muted(),
            );
            draw_hline(
                pixmap,
                margin,
                y + net_row_h - m.px(2.0),
                w - margin,
                ink::wash(),
                m.px(2.0),
            );
            self.register_hit(margin, y, max_w, net_row_h, Action::SelectWifiNetwork(idx));
            y += net_row_h;
        }
    }

    // =====================================================================
    // Status banner, keyboard, sleep and USB screens
    // =====================================================================
    pub(crate) fn draw_status_banner(&mut self, pixmap: &mut Pixmap, m: Metrics, with_nav: bool) {
        let Some(msg) = self.state.status_banner.clone() else {
            return;
        };
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let margin = m.margin(w);
        let bh = m.px(BANNER_H);
        let by = h - bh - if with_nav { m.px(NAV_H) } else { 0.0 };
        let _audit = crate::draw::audit_scope(0.0, by, w, bh);
        fill_rect(pixmap, 0.0, by, w, bh, ink::ink());
        let ts = m.sp(26.0);
        let base = by + bh / 2.0 + ts * 0.36;
        self.text_fit(
            pixmap,
            &self.fonts.sans_bold.clone(),
            &msg,
            ts,
            margin,
            base,
            w - margin * 2.0 - m.px(72.0),
            ink::paper(),
        );
        let xs = m.px(14.0);
        let cx = w - margin - xs;
        let cy = by + bh / 2.0;
        for (dx, dy) in [(1.0f32, 1.0f32), (1.0, -1.0)] {
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(cx - xs * dx, cy - xs * dy);
            pb.line_to(cx + xs * dx, cy + xs * dy);
            if let Some(path) = pb.finish() {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color(ink::paper());
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: m.px(3.0),
                    ..Default::default()
                };
                pixmap.stroke_path(
                    &path,
                    &paint,
                    &stroke,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
        self.register_hit(0.0, by, w, bh, Action::DismissStatusBanner);
    }

    pub(crate) fn draw_eink_keyboard(
        &mut self,
        pixmap: &mut Pixmap,
        top_y: f32,
        m: Metrics,
        _is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        fill_rect(
            pixmap,
            0.0,
            top_y,
            w,
            pixmap.height() as f32 - top_y,
            ink::quiet(),
        );
        draw_hline(pixmap, 0.0, top_y, w, ink::ink(), m.px(2.0));

        let symbols = self.state.kbd_symbols;
        let shift = self.state.kbd_shift;
        let rows = keyboard_rows(symbols, shift);

        let mut accent_anchor: Option<(f32, f32, f32, usize, f32)> = None;
        let pad = m.px(14.0);
        let gap = m.px(8.0);
        let key_h = m.px(TAP_H);
        let row_gap = m.px(10.0);
        let top_pad = m.px(12.0);
        let key_font = m.sp(36.0);
        let util_font = m.sp(24.0);
        // Every row stands on the same ten columns.
        let col = (w - pad * 2.0 - gap * 9.0) / 10.0;
        let col_x = |c: f32| pad + c * (col + gap);
        let span = |c: f32| c * (col + gap) - gap;
        // Middle of the gap before column `c`.
        let edge = |c: f32| (col_x(c) - gap / 2.0).ceil();

        let word = |label: &'static str, cols: f32, action| (KeyFace::Word(label), cols, action);
        let char_key = |ch: char| (KeyFace::Char(ch), 1.0, Action::KeyChar(ch));
        let mut third = vec![word(
            match (symbols, shift) {
                (false, _) => "Shift",
                (true, false) => "#+=",
                (true, true) => "123",
            },
            1.5,
            Action::ToggleShift,
        )];
        third.extend(rows[2].chars().map(char_key));
        third.push(word("Delete", 1.5, Action::KeyBackspace));

        let field = self.state.active_text_field();
        let mut bottom = vec![word(
            if symbols { "ABC" } else { "123" },
            1.5,
            Action::ToggleSymbols,
        )];
        let mut space = 4.5;
        if field == Some(TextField::Note) {
            bottom.push(word("Topic", 1.0, Action::KeyWikilinkPrefix));
            space -= 1.0;
        }
        bottom.push(char_key(if field == Some(TextField::PairUrl) {
            '/'
        } else {
            ','
        }));
        bottom.push((KeyFace::Space, space, Action::KeyChar(' ')));
        bottom.push(char_key('.'));
        bottom.push((KeyFace::Arrow(-1.0), 1.0, Action::CaretLeft));
        bottom.push((KeyFace::Arrow(1.0), 1.0, Action::CaretRight));

        let layout = [
            rows[0].chars().map(char_key).collect::<Vec<_>>(),
            rows[1].chars().map(char_key).collect(),
            third,
            bottom,
        ];
        for (r, keys) in layout.into_iter().enumerate() {
            let y = top_y + top_pad + r as f32 * (key_h + row_gap);
            let used: f32 = keys.iter().map(|(_, cols, _)| cols).sum();
            let mut c = (10.0 - used) / 2.0;
            let last = keys.len() - 1;
            for (i, (face, cols, action)) in keys.into_iter().enumerate() {
                let (x, kw) = (col_x(c), span(cols));
                let on = action == Action::ToggleShift && shift && !symbols;
                if on {
                    fill_rect(pixmap, x, y, kw, key_h, ink::ink());
                } else {
                    fill_rect(pixmap, x, y, kw, key_h, ink::paper());
                    stroke_rect(pixmap, x, y, kw, key_h, ink::rule(), m.px(2.0));
                }
                let color = if on { ink::paper() } else { ink::ink() };
                let (cx, cy) = (x + kw / 2.0, y + key_h / 2.0);
                match face {
                    KeyFace::Char(ch) => {
                        if !symbols && self.accent_key == Some(ch.to_ascii_lowercase()) {
                            accent_anchor = Some((x, y, kw, r, c));
                        }
                        draw_text_centered(
                            pixmap,
                            &self.fonts.sans,
                            ch.encode_utf8(&mut [0; 4]),
                            key_font,
                            cx,
                            cy + key_font * 0.34,
                            color,
                        );
                    }
                    KeyFace::Word(label) => draw_text_centered(
                        pixmap,
                        &self.fonts.sans_bold,
                        label,
                        util_font,
                        cx,
                        cy + util_font * 0.36,
                        color,
                    ),
                    KeyFace::Space => draw_text_centered(
                        pixmap,
                        &self.fonts.sans,
                        "space",
                        util_font,
                        cx,
                        cy + util_font * 0.36,
                        ink::muted(),
                    ),
                    KeyFace::Arrow(dir) => draw_arrow(pixmap, m, cx, cy, dir, color),
                }
                // The touch areas meet halfway between the keys, and the outer
                // keys reach the edge of the screen.
                let left = if i == 0 { 0.0 } else { edge(c) };
                let right = if i == last { w } else { edge(c + cols) };
                let top = if r == 0 {
                    top_y.ceil()
                } else {
                    (y - row_gap / 2.0).ceil()
                };
                let base = if r == 3 {
                    pixmap.height() as f32
                } else {
                    (y + key_h + row_gap / 2.0).ceil()
                };
                self.register_hit(left, top, right - left, base - top, action);
                c += cols;
            }
        }

        // Accent row above a long-pressed letter. Taps outside it close it.
        if let (Some(base), Some((ax, ay, aw, r, c))) = (self.accent_key, accent_anchor) {
            let variants = crate::ui::accent_variants(base, self.state.kbd_shift);
            if !variants.is_empty() {
                self.register_hit(0.0, 0.0, w, pixmap.height() as f32, Action::DismissAccents);
                // The row covers whole keys of the row above.
                let cell = col + gap;
                let n = variants.len() as f32;
                let offset = if r == 2 { 0.5 } else { 0.0 };
                let first = (c + 0.5 - n / 2.0 - offset)
                    .round()
                    .clamp(0.0, (10.0 - n - offset * 2.0).max(0.0))
                    + offset;
                let total = cell * n;
                let px = edge(first);
                let py = ay - key_h - m.px(16.0);
                fill_rect(pixmap, px, py, total, key_h, ink::paper());
                for (i, v) in variants.iter().enumerate() {
                    let cx = px + i as f32 * cell;
                    if i > 0 {
                        fill_rect(
                            pixmap,
                            cx,
                            py + m.px(12.0),
                            m.px(2.0),
                            key_h - m.px(24.0),
                            ink::wash(),
                        );
                    }
                    draw_text_centered(
                        pixmap,
                        &self.fonts.sans,
                        &v.to_string(),
                        key_font,
                        cx + cell / 2.0,
                        py + key_h / 2.0 + key_font * 0.34,
                        ink::ink(),
                    );
                    self.register_hit(cx, py, cell, key_h, Action::KeyChar(*v));
                }
                stroke_rect(pixmap, px, py, total, key_h, ink::ink(), m.px(4.0));
                // Tie the row to its key.
                fill_rect(
                    pixmap,
                    ax + aw / 2.0 - m.px(2.0),
                    py + key_h,
                    m.px(4.0),
                    m.px(16.0),
                    ink::ink(),
                );
                stroke_rect(pixmap, ax, ay, aw, key_h, ink::ink(), m.px(4.0));
            }
        }
    }

    /// Sleep screen (#78): shows the current/last-read book's cover (embedded
    /// EPUB image when present, else the generated typographic cover), title,
    /// author and progress by default, or the classic dark bookcloth Ruelle design.
    pub(crate) fn paint_sleep(&self, pixmap: &mut Pixmap, m: Metrics, is_color: bool) {
        // The sleep screen (real cover, typographic cover or Ruelle design)
        // is always painted with the light palette, identical in dark mode.
        let _light = crate::draw::force_light_palette();
        if self.state.sleep_screen_mode == SleepScreenMode::BookCover {
            if let Some(book) = self.state.sleep_screen_book() {
                self.paint_sleep_book_cover(pixmap, m, book, is_color);
                return;
            }
        }
        self.paint_sleep_ruelle_design(pixmap, m);
    }

    fn paint_sleep_book_cover(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        book: &ruelle_core::Book,
        is_color: bool,
    ) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        pixmap.fill(ink::paper());

        let inset = m.px(32.0);
        stroke_rect(
            pixmap,
            inset,
            inset,
            w - inset * 2.0,
            h - inset * 2.0,
            ink::wash(),
            m.px(2.0),
        );

        let cover_top = m.px(108.0);
        let max_cw = w * 0.66;
        let max_ch = h * 0.54;

        let embedded_cover = book
            .file_path
            .as_deref()
            .filter(|_| book.format == BookFormat::Epub)
            .and_then(ruelle_core::reader::extract_epub_cover)
            .and_then(|bytes| {
                crate::draw::decode_image_to_pixmap_with_fonts(&bytes, Some(&self.fonts))
            });

        let cover_bottom = if let Some(cover_pm) = embedded_cover {
            let (dx, dy, dw, dh) = draw_pixmap_fit(
                pixmap,
                &cover_pm,
                (w - max_cw) / 2.0,
                cover_top,
                max_cw,
                max_ch,
                !is_color,
            );
            stroke_rect(pixmap, dx, dy, dw, dh, ink::ink(), m.px(2.0));
            dy + dh
        } else {
            let cw = (max_ch * 0.67).min(max_cw).round();
            let ch = (cw / 0.67).min(max_ch).round();
            let cx = ((w - cw) / 2.0).round();
            let cy = (cover_top + (max_ch - ch) / 2.0).round();
            self.cover(
                pixmap,
                m,
                cx,
                cy,
                cw,
                ch,
                &book.title,
                &book.author,
                CoverStyle::for_title(&book.title),
            );
            cy + ch
        };

        let mut y = cover_bottom + m.px(52.0);
        let ts = m.sp(52.0);
        let title_fit = fit_wrapped_text(
            &self.fonts.display,
            &book.title,
            w * 0.78,
            2,
            ts,
            m.sp(36.0),
            0.0,
        );
        for line in &title_fit.lines {
            y += title_fit.size * 1.12;
            draw_text_centered(
                pixmap,
                &self.fonts.display,
                line,
                title_fit.size,
                w / 2.0,
                y,
                ink::ink(),
            );
        }

        y += m.px(44.0);
        let author_fit = fit_wrapped_text(
            &self.fonts.serif_italic,
            &book.author,
            w * 0.78,
            1,
            m.sp(30.0),
            m.sp(22.0),
            0.0,
        );
        if let Some(line) = author_fit.lines.first() {
            draw_text_centered(
                pixmap,
                &self.fonts.serif_italic,
                line,
                author_fit.size,
                w / 2.0,
                y,
                ink::muted(),
            );
        }

        y += m.px(46.0);
        let pw = m.px(380.0);
        self.progress_rule(
            pixmap,
            m,
            w / 2.0 - pw / 2.0,
            y,
            pw,
            book.percent,
            ink::ink(),
            ink::rule(),
        );

        y += m.px(46.0);
        let progress_caption = if book.percent >= 100 {
            "Finished".to_string()
        } else if book.loaded && book.total_pages > 1 {
            format!(
                "{}% · p. {} of {}",
                book.percent,
                book.current_page + 1,
                book.total_pages
            )
        } else {
            format!("{}%", book.percent)
        };
        draw_text_centered(
            pixmap,
            &self.fonts.sans,
            &progress_caption,
            m.sp(22.0),
            w / 2.0,
            y,
            ink::muted(),
        );

        // Quiet Ruelle colophon at the foot when vertical space allows.
        let foot_y = h - m.px(64.0);
        if foot_y > y + m.px(48.0) {
            let gh = m.px(24.0);
            let label = "Asleep";
            let ls = m.sp(20.0);
            let lw = self.caps_width(label, ls);
            let total = gh * 0.91 + m.px(16.0) + lw;
            let sx = w / 2.0 - total / 2.0;
            draw_ruelle_glyph(pixmap, sx, foot_y - gh * 0.85, gh, ink::muted());
            self.caps(
                pixmap,
                label,
                ls,
                sx + gh * 0.91 + m.px(16.0),
                foot_y,
                ink::faint(),
            );
        }
    }

    /// Dark bookcloth sleep screen with the mark and the book in hand.
    fn paint_sleep_ruelle_design(&self, pixmap: &mut Pixmap, m: Metrics) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        pixmap.fill(ink::cloth());
        let inset = m.px(32.0);
        stroke_rect(
            pixmap,
            inset,
            inset,
            w - inset * 2.0,
            h - inset * 2.0,
            ink::linen(),
            m.px(2.0),
        );
        let inset2 = inset + m.px(10.0);
        stroke_rect(
            pixmap,
            inset2,
            inset2,
            w - inset2 * 2.0,
            h - inset2 * 2.0,
            Color::from_rgba8(90, 90, 90, 255),
            m.px(2.0),
        );

        let gh = m.px(212.0);
        let gy = h * 0.28;
        let gw = gh * 444.0 / 488.0;
        draw_ruelle_glyph(pixmap, w / 2.0 - gw / 2.0, gy, gh, ink::paper());

        let mut y = gy + gh + m.px(128.0);
        if let Some(book) = self.state.sleep_screen_book() {
            let title_fit = fit_wrapped_text(
                &self.fonts.serif_italic,
                &book.title,
                w * 0.7,
                2,
                m.sp(60.0),
                m.sp(38.0),
                0.0,
            );
            for line in &title_fit.lines {
                y += title_fit.size * 1.1;
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif_italic,
                    line,
                    title_fit.size,
                    w / 2.0,
                    y,
                    ink::paper(),
                );
            }
            y += m.px(52.0);
            let author_fit = fit_wrapped_text(
                &self.fonts.serif,
                &book.author,
                w * 0.7,
                1,
                m.sp(32.0),
                m.sp(24.0),
                0.0,
            );
            if let Some(line) = author_fit.lines.first() {
                draw_text_centered(
                    pixmap,
                    &self.fonts.serif,
                    line,
                    author_fit.size,
                    w / 2.0,
                    y,
                    ink::wash(),
                );
            }
            y += m.px(56.0);
            let pw = m.px(360.0);
            self.progress_rule(
                pixmap,
                m,
                w / 2.0 - pw / 2.0,
                y,
                pw,
                book.percent,
                ink::paper(),
                ink::linen(),
            );
            y += m.px(52.0);
            let page = format!("p. {} of {}", book.current_page + 1, book.total_pages);
            draw_text_centered(
                pixmap,
                &self.fonts.sans,
                &page,
                m.sp(22.0),
                w / 2.0,
                y,
                ink::wash(),
            );
        } else {
            draw_text_centered(
                pixmap,
                &self.fonts.serif_italic,
                "Ruelle",
                m.sp(72.0),
                w / 2.0,
                y + m.px(40.0),
                ink::paper(),
            );
        }
    }

    /// Calm page shown while the Kobo's storage belongs to the computer.
    pub(crate) fn paint_usb(&self, pixmap: &mut Pixmap, m: Metrics) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        pixmap.fill(ink::paper());
        let gh = m.px(120.0);
        let gy = h * 0.24;
        let gw = gh * 444.0 / 488.0;
        draw_ruelle_glyph(pixmap, w / 2.0 - gw / 2.0, gy, gh, ink::ink());
        let mut y = gy + gh + m.px(120.0);
        y += m.px(88.0);
        draw_text_centered(
            pixmap,
            &self.fonts.display,
            "Connected to a computer",
            m.sp(64.0),
            w / 2.0,
            y,
            ink::ink(),
        );
        y += m.px(40.0);
        draw_hline(
            pixmap,
            w / 2.0 - m.px(48.0),
            y,
            w / 2.0 + m.px(48.0),
            ink::ink(),
            m.px(2.0),
        );
    }
}

/// Topics index row: id, name, kind, description, passage count.
type TopicRow = (String, String, Option<String>, Option<String>, usize);

/// Height of the reader's top overlay bar.
const HEAD_BAR: f32 = crate::ui::HEAD_H;

/// Lower-case roman numeral followed by a full stop (contents numbering).
fn roman(mut n: usize) -> String {
    const TABLE: [(usize, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (v, s) in TABLE {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out.push('.');
    out
}

/// Keep the end of a long single-line value visible, measuring only a bounded
/// tail instead of rescanning a megabyte-long query for every removed char.
enum KeyFace {
    Char(char),
    Word(&'static str),
    Space,
    /// -1 points left, 1 points right.
    Arrow(f32),
}

/// Characters of the first three keyboard rows. `shift` selects capitals, or
/// the second page of symbols. Together with the comma, the full stop and the
/// space on the bottom row they cover all of printable ASCII, which Wi-Fi
/// passwords need.
fn keyboard_rows(symbols: bool, shift: bool) -> [&'static str; 3] {
    match (symbols, shift) {
        (false, false) => ["qwertyuiop", "asdfghjkl", "zxcvbnm"],
        (false, true) => ["QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"],
        (true, false) => ["1234567890", "-/:;()&@\"'", "?!#$*_+"],
        (true, true) => ["[]{}<>^~|\\", "=%€£§°•…–—", "`“”„«»’"],
    }
}

fn draw_arrow(pixmap: &mut Pixmap, m: Metrics, cx: f32, cy: f32, dir: f32, color: Color) {
    let (reach, head) = (m.px(17.0) * dir, m.px(11.0));
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(cx - reach, cy);
    pb.line_to(cx + reach, cy);
    pb.move_to(cx + reach - head * dir, cy - head);
    pb.line_to(cx + reach, cy);
    pb.line_to(cx + reach - head * dir, cy + head);
    if let Some(path) = pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = tiny_skia::Stroke {
            width: m.px(3.0),
            ..Default::default()
        };
        pixmap.stroke_path(
            &path,
            &paint,
            &stroke,
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

/// Caret at `x`: between two characters, or a little after the last one.
fn draw_caret(pixmap: &mut Pixmap, m: Metrics, x: f32, base: f32, size: f32, at_end: bool) {
    fill_rect(
        pixmap,
        x + m.px(if at_end { 4.0 } else { -2.0 }),
        base - size * 0.8,
        m.px(3.0),
        size,
        ink::ink(),
    );
}

fn tail_fitted_text(font: &ab_glyph::FontArc, value: &str, size: f32, max_w: f32) -> String {
    const TAIL_CHARS: usize = 256;
    let mut shown = if value.chars().count() > TAIL_CHARS {
        let start = value
            .char_indices()
            .rev()
            .nth(TAIL_CHARS - 1)
            .map(|(i, _)| i)
            .unwrap_or(0);
        value[start..].to_string()
    } else {
        value.to_string()
    };
    while measure_text(font, &shown, size) > max_w && !shown.is_empty() {
        let mut chars = shown.chars();
        chars.next();
        shown = chars.as_str().to_string();
    }
    shown
}

fn advance_line_char_offset(para_chars: &[char], from: usize, line: &str) -> usize {
    let mut i = from;
    let n = para_chars.len();
    while i < n && para_chars[i].is_whitespace() {
        i += 1;
    }
    for ch in line.chars() {
        if ch.is_whitespace() {
            while i < n && para_chars[i].is_whitespace() {
                i += 1;
            }
        } else {
            while i < n && para_chars[i].is_whitespace() {
                i += 1;
            }
            if i < n && para_chars[i] == ch {
                i += 1;
            }
        }
    }
    while i < n && para_chars[i].is_whitespace() {
        i += 1;
    }
    i
}

fn hit_rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect {
        x: x.max(0.0) as u32,
        y: y.max(0.0) as u32,
        width: w.max(1.0) as u32,
        height: h.max(1.0) as u32,
    }
}

/// Four horizontal lines standing closer to wider.
fn draw_spacing_icon(pixmap: &mut Pixmap, m: Metrics, cx: f32, cy: f32, spread: f32, color: Color) {
    let line_w = m.px(54.0);
    let thickness = m.px(3.0);
    let spacing = m.px(6.0) + spread.clamp(0.0, 1.0) * m.px(8.0);
    let span = spacing * 3.0;
    for i in 0..4 {
        let y = cy - span / 2.0 + i as f32 * spacing - thickness / 2.0;
        fill_rect(pixmap, cx - line_w / 2.0, y, line_w, thickness, color);
    }
}

/// Page outline with a text block: index 0 narrow margins to 3 wide margins.
fn draw_margin_icon(pixmap: &mut Pixmap, m: Metrics, cx: f32, cy: f32, index: usize, color: Color) {
    let page_w = m.px(38.0);
    let page_h = m.px(50.0);
    let x = cx - page_w / 2.0;
    let y = cy - page_h / 2.0;
    stroke_rect(pixmap, x, y, page_w, page_h, color, m.px(2.0));
    let inset = m.px(5.0) + (index.min(3) as f32 / 3.0) * m.px(8.0);
    let block_w = (page_w - inset * 2.0).max(m.px(6.0));
    let block_h = m.px(26.0);
    fill_rect(
        pixmap,
        x + inset,
        cy - block_h / 2.0,
        block_w,
        block_h,
        color,
    );
}

#[derive(Clone, Copy)]
enum SleepThumb {
    Cover,
    Ruelle,
}

/// Small drawn page previews for the two sleep screen choices.
fn draw_sleep_thumb(
    pixmap: &mut Pixmap,
    m: Metrics,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    kind: SleepThumb,
) {
    fill_rect(pixmap, x, y, w, h, ink::paper());
    stroke_rect(pixmap, x, y, w, h, ink::ink(), m.px(2.0));
    match kind {
        SleepThumb::Cover => {
            let inset_x = m.px(10.0);
            let inset_y = m.px(12.0);
            let cx = x + inset_x;
            let cy = y + inset_y;
            let cw = w - inset_x * 2.0;
            let ch = h - inset_y * 2.0;
            fill_rect(pixmap, cx, cy, cw, ch, ink::ink());
            let line_h = m.px(2.0).max(1.0);
            let line_x = cx + m.px(8.0);
            let line_w = (cw - m.px(16.0)).max(m.px(6.0));
            for i in 0..3 {
                let width = if i == 2 { line_w * 0.62 } else { line_w };
                fill_rect(
                    pixmap,
                    line_x,
                    cy + ch * 0.26 + i as f32 * ch * 0.16,
                    width,
                    line_h,
                    ink::paper(),
                );
            }
        }
        SleepThumb::Ruelle => {
            let gh = h * 0.48;
            let gw = gh * 444.0 / 488.0;
            draw_ruelle_glyph(
                pixmap,
                x + (w - gw) / 2.0,
                y + (h - gh) / 2.0,
                gh,
                ink::ink(),
            );
        }
    }
}

/// Small page swatch for the Light and Dark choices. Uses fixed neutral grey
/// values because it depicts the page colour in both themes.
fn draw_page_swatch(pixmap: &mut Pixmap, m: Metrics, x: f32, y: f32, size: f32, dark: bool) {
    let (paper, line) = if dark {
        (
            Color::from_rgba8(20, 20, 20, 255),
            Color::from_rgba8(214, 214, 214, 255),
        )
    } else {
        (
            Color::from_rgba8(246, 246, 246, 255),
            Color::from_rgba8(52, 52, 52, 255),
        )
    };
    fill_rect(pixmap, x, y, size, size, paper);
    stroke_rect(
        pixmap,
        x,
        y,
        size,
        size,
        Color::from_rgba8(128, 128, 128, 255),
        m.px(2.0),
    );
    let line_w = size * 0.58;
    let line_h = m.px(2.0).max(1.0);
    for i in 0..3 {
        let ly = y + size * (0.30 + i as f32 * 0.18);
        fill_rect(pixmap, x + (size - line_w) / 2.0, ly, line_w, line_h, line);
    }
}

/// Transient reader notice strip at the bottom of the page (remote progress
/// notice or jump-back chip). It is `TAP_H` tall so every notice control keeps
/// a comfortable touch target. Pagination does not depend on it: when a notice
/// appears, the strip clears overlapping text lines to paper instead of
/// shifting the page.
pub(crate) fn reader_banner_strip(m: Metrics, screen_h: f32) -> (f32, f32) {
    let height = m.px(TAP_H);
    (screen_h - height, height)
}

/// Compact bottom progress strip reserved when a reading footer is shown:
/// a fine rule and a small readout, much shorter than the `TAP_H` notice
/// strip so the page keeps nearly all its text space.
pub(crate) fn reader_progress_strip(m: Metrics, screen_h: f32) -> (f32, f32) {
    let height = m.px(56.0);
    (screen_h - height, height)
}

/// Body text frame of the reader page; shared with the paginator so a page
/// never holds more lines than the reader draws. With `FooterProgress::Off`
/// reading is full-screen with balanced narrow paper margins above the first
/// line and below the last line's descender. `Book` and `Chapter` share the
/// exact same compact progress-strip frame, so switching between them never
/// reflows text.
pub(crate) fn reader_page_frame(
    m: Metrics,
    screen_h: f32,
    font_px: f32,
    footer_progress: FooterProgress,
) -> ruelle_core::reader::PageFrame {
    let last_baseline = if footer_progress.is_visible() {
        let (strip_top, _) = reader_progress_strip(m, screen_h);
        strip_top - font_px * 0.32 - m.px(10.0)
    } else {
        screen_h - m.px(36.0) - font_px * 0.32
    };
    ruelle_core::reader::PageFrame {
        first_baseline: m.px(36.0) + font_px,
        // Line boxes reach 0.32 em below the baseline (see line bands), so
        // the bottom paper clearance matches the 36 px top clearance.
        last_baseline,
        paragraph_gap: font_px * 0.52,
    }
}

/// Paint paper over any body-text line that an overlay bar or sheet would
/// cut in half. Text positions never change; the paper simply extends across
/// the whole line so no half glyphs peek past a bar or sheet edge.
fn erase_lines_overlapping(
    pixmap: &mut Pixmap,
    bands: &[(f32, f32)],
    top: f32,
    bottom: f32,
    x: f32,
    width: f32,
) {
    for &(band_top, band_bottom) in bands {
        if band_bottom > top && band_top < bottom {
            fill_rect(
                pixmap,
                x,
                band_top,
                width,
                band_bottom - band_top,
                ink::paper(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        display_note, erase_lines_overlapping, notes_content_hash, passage_height_for,
        reader_banner_strip, reader_page_frame, reader_progress_strip, roman,
    };
    use crate::draw::{fill_rect, ink};
    use crate::{FontPack, Metrics};
    use ruelle_core::reader::FooterProgress;
    use ruelle_core::AppState;
    use tiny_skia::Pixmap;

    #[test]
    fn roman_numerals_for_contents() {
        assert_eq!(roman(1), "i.");
        assert_eq!(roman(4), "iv.");
        assert_eq!(roman(14), "xiv.");
    }

    #[test]
    fn reader_page_frame_balances_margins_and_fits_more_lines() {
        for (dpi, screen_h) in [(300u16, 1448.0f32), (227, 1872.0)] {
            let m = Metrics::for_dpi(dpi);
            let (strip_top, strip_h) = reader_banner_strip(m, screen_h);
            assert!((strip_h - m.px(crate::ui::TAP_H)).abs() < 0.01);
            for base_font in [36.0f32, 48.0, 84.0] {
                let font = base_font * dpi as f32 / 300.0;
                let frame = reader_page_frame(m, screen_h, font, FooterProgress::Off);
                let expected_first = m.px(36.0) + font;
                let expected_last = screen_h - m.px(36.0) - font * 0.32;
                assert!((frame.first_baseline - expected_first).abs() < 0.01);
                assert!((frame.last_baseline - expected_last).abs() < 0.01);
                let top_clearance = frame.first_baseline - font;
                let bottom_clearance = screen_h - (frame.last_baseline + font * 0.32);
                assert!((top_clearance - m.px(36.0)).abs() < 0.01);
                assert!((bottom_clearance - top_clearance).abs() < 0.01);
                assert!(
                    frame.last_baseline + font * 0.32 > strip_top,
                    "dpi={dpi} font={font}: bottom strip is still reserved"
                );
                let line_h = font * 1.48;
                let old_last = strip_top - font * 0.32 - m.px(6.0);
                let old_lines = ((old_last - frame.first_baseline) / line_h).floor() as usize + 1;
                let new_lines =
                    ((frame.last_baseline - frame.first_baseline) / line_h).floor() as usize + 1;
                assert!(
                    new_lines > old_lines,
                    "dpi={dpi} font={font}: {new_lines} lines vs old {old_lines}"
                );
            }
        }
    }

    #[test]
    fn reader_page_frame_reserves_compact_strip_for_book_and_chapter_only() {
        for (dpi, screen_h) in [(300u16, 1448.0f32), (227, 1872.0)] {
            let m = Metrics::for_dpi(dpi);
            let (strip_top, strip_h) = reader_progress_strip(m, screen_h);
            assert!((strip_h - m.px(56.0)).abs() < 0.01);
            assert!(strip_h < m.px(crate::ui::TAP_H));
            assert!((strip_top - (screen_h - strip_h)).abs() < 0.01);
            for base_font in [36.0f32, 48.0, 84.0] {
                let font = base_font * dpi as f32 / 300.0;
                let off = reader_page_frame(m, screen_h, font, FooterProgress::Off);
                let book = reader_page_frame(m, screen_h, font, FooterProgress::Book);
                let chapter = reader_page_frame(m, screen_h, font, FooterProgress::Chapter);
                assert_eq!(book, chapter, "Book and Chapter share one frame");
                assert!(book.last_baseline < off.last_baseline);
                assert_eq!(book.first_baseline, off.first_baseline);
                let expected = strip_top - font * 0.32 - m.px(10.0);
                assert!((book.last_baseline - expected).abs() < 0.01);
                assert!(book.last_baseline + font * 0.32 <= strip_top - m.px(10.0) + 0.01);
            }
        }
    }

    #[test]
    fn erase_lines_overlapping_clears_the_whole_line_above_the_strip() {
        let mut pixmap = Pixmap::new(200, 200).unwrap();
        pixmap.fill(ink::paper());
        fill_rect(&mut pixmap, 10.0, 40.0, 180.0, 30.0, ink::ink());
        fill_rect(&mut pixmap, 10.0, 95.0, 180.0, 20.0, ink::ink());
        let paper = pixmap.pixel(0, 0).unwrap();
        let ink_colour = pixmap.pixel(20, 50).unwrap();
        erase_lines_overlapping(
            &mut pixmap,
            &[(40.0, 70.0), (90.0, 110.0)],
            100.0,
            200.0,
            0.0,
            200.0,
        );
        assert_eq!(pixmap.pixel(20, 50), Some(ink_colour));
        assert_eq!(pixmap.pixel(20, 95), Some(paper));
        assert_eq!(pixmap.pixel(20, 105), Some(paper));
    }

    #[test]
    fn wiki_links_display_as_plain_names_without_brackets() {
        assert_eq!(
            display_note("Compare with [[Solitude]] and [[Stoicism]]."),
            "Compare with Solitude and Stoicism."
        );
        assert_eq!(display_note("[[Name|label]]"), "label");
        assert_eq!(display_note("[[ Name | label ]]"), "label");
        assert_eq!(display_note("[[Name|]]"), "Name");
        assert_eq!(display_note("unclosed [[Stoic"), "unclosed Stoic");
        assert_eq!(display_note("empty [[]] brackets"), "empty  brackets");
        assert_eq!(display_note("[[]]"), "");
        assert_eq!(display_note("plain note"), "plain note");
    }

    #[test]
    fn notes_heights_and_cache_hash_use_the_displayed_note() {
        let fonts = FontPack::load_default().expect("fonts");
        let m = Metrics::for_dpi(300);
        let raw = "one [[Stoicism]] and [[Inner Citadel|the Citadel]]";
        let plain = "one Stoicism and the Citadel";
        assert_eq!(
            passage_height_for(&fonts, m, 1072.0, "quote", raw, false),
            passage_height_for(&fonts, m, 1072.0, "quote", plain, false)
        );

        let mut hl = AppState::sample().highlights[0].clone();
        hl.note = raw.into();
        let raw_hash = notes_content_hash(std::slice::from_ref(&hl), &[false]);
        hl.note = plain.into();
        let plain_hash = notes_content_hash(std::slice::from_ref(&hl), &[false]);
        assert_eq!(raw_hash, plain_hash);
        hl.note = "a much longer displayed note that needs more height".into();
        assert_ne!(
            raw_hash,
            notes_content_hash(std::slice::from_ref(&hl), &[false])
        );
    }
}

/// Whether the Continue reading block shows the chapter under the author:
/// not when it is empty or only repeats the book title (EPUBs often name the
/// first chapter after the book).
fn hero_chapter_shown(title: &str, chapter: &str) -> bool {
    let norm = |t: &str| {
        t.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let chapter = norm(chapter);
    // A PDF without chapters names each page "Page N"; the number is already
    // shown next to the progress rule.
    let page_number = chapter
        .strip_prefix("page")
        .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    !chapter.is_empty() && !page_number && chapter != norm(title)
}

#[cfg(test)]
mod hero_tests {
    use super::hero_chapter_shown;

    #[test]
    fn hero_chapter_hides_empty_and_repeated_titles() {
        let t = "The Uncontrollability of the World";
        assert!(!hero_chapter_shown(t, ""));
        assert!(!hero_chapter_shown(t, "The Uncontrollability of the World"));
        assert!(!hero_chapter_shown(
            t,
            "THE UNCONTROLLABILITY OF THE WORLD."
        ));
        assert!(hero_chapter_shown(t, "II. Resonance"));
        assert!(!hero_chapter_shown(t, "Page 30"));
        assert!(hero_chapter_shown(t, "Page One"));
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use crate::{ui::TAP_H, FontPack, Shell};
    use ruelle_core::AppState;
    use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
    use ruelle_protocol::WifiNetworkDto;

    struct LayoutDisplay {
        spec: DisplaySpec,
        pixels: Vec<u8>,
    }

    impl LayoutDisplay {
        fn new(profile: DeviceProfile) -> Self {
            let spec = profile.spec();
            Self {
                pixels: vec![255; (spec.width * spec.height * 4) as usize],
                spec,
            }
        }
    }

    impl Display for LayoutDisplay {
        fn spec(&self) -> DisplaySpec {
            self.spec
        }

        fn pixels_mut(&mut self) -> &mut [u8] {
            &mut self.pixels
        }

        fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {}
    }

    fn overlaps(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
    }

    fn is_tab(action: &Action) -> bool {
        matches!(
            action,
            Action::SetLibraryFilter(_)
                | Action::FilterKind(_)
                | Action::SetNotesFilter(_)
                | Action::SetSettingsTab(_)
        )
    }

    fn is_keyboard_key(action: &Action) -> bool {
        matches!(
            action,
            Action::KeyChar(_)
                | Action::KeyBackspace
                | Action::ToggleShift
                | Action::ToggleSymbols
                | Action::KeyWikilinkPrefix
                | Action::CaretLeft
                | Action::CaretRight
        )
    }

    fn check_layout(
        profile: DeviceProfile,
        name: &str,
        check_overlap: bool,
        setup: impl FnOnce(&mut Shell, &mut LayoutDisplay),
    ) {
        let mut display = LayoutDisplay::new(profile);
        let mut shell = Shell::new(AppState::sample(), FontPack::load_default().expect("fonts"));
        setup(&mut shell, &mut display);
        shell.render(&mut display, RefreshMode::Full);
        let m = Metrics::for_dpi(display.spec.dpi);
        let tap = m.px(TAP_H) - 1.0;
        let zones: Vec<(Rect, Action)> = shell
            .hit_zones
            .iter()
            .map(|z| (z.rect, z.action.clone()))
            .collect();
        assert!(!zones.is_empty(), "{profile:?} {name}: no hit zones");
        for (rect, action) in &zones {
            assert!(
                rect.height as f32 >= tap,
                "{profile:?} {name}: {action:?} height {} < TAP_H for {:?}",
                rect.height,
                rect
            );
            if !is_tab(action) && !is_keyboard_key(action) {
                assert!(
                    rect.width as f32 >= tap,
                    "{profile:?} {name}: {action:?} width {} < TAP_H for {:?}",
                    rect.width,
                    rect
                );
            }
        }
        if check_overlap {
            for i in 0..zones.len() {
                for j in (i + 1)..zones.len() {
                    assert!(
                        !overlaps(zones[i].0, zones[j].0),
                        "{profile:?} {name}: {:?} {:?} overlaps {:?} {:?}",
                        zones[i].1,
                        zones[i].0,
                        zones[j].1,
                        zones[j].0
                    );
                }
            }
        }
    }

    #[test]
    fn every_screen_click_target_is_at_least_tap_high_and_clear() {
        for profile in [DeviceProfile::ClaraBw, DeviceProfile::LibraColour] {
            check_layout(profile, "first-run", true, |_s, _d| {});
            check_layout(profile, "pair-start", true, |s, d| {
                s.apply_action(Action::OpenPair, d);
            });
            check_layout(profile, "pair-code", true, |s, d| {
                s.apply_action(Action::OpenPair, d);
                s.state.pair_code = Some("K7M-4QP".into());
                s.state.pair_id = Some("pair-1".into());
                s.state.pair_status =
                    Some("Nostos answered with error 503 while waiting for approval.".into());
            });
            check_layout(profile, "pair-url", true, |s, d| {
                s.apply_action(Action::OpenPair, d);
                s.state.pair_editing_url = true;
            });
            check_layout(profile, "library", true, |s, d| {
                s.apply_action(Action::OpenLibrary, d);
            });
            check_layout(profile, "library-search", true, |s, d| {
                s.apply_action(Action::OpenLibrary, d);
                s.apply_action(Action::ToggleLibrarySearch, d);
                for ch in "med".chars() {
                    s.apply_action(Action::KeyChar(ch), d);
                }
            });
            check_layout(profile, "library-status-menu", false, |s, d| {
                s.apply_action(Action::OpenLibrary, d);
                s.apply_action(Action::OpenStatusMenu(0), d);
            });
            check_layout(profile, "storage", true, |s, d| {
                s.apply_action(Action::OpenStorage, d);
            });
            check_layout(profile, "storage-confirm", true, |s, d| {
                s.apply_action(Action::OpenStorage, d);
                s.state.pending_removal = Some(ruelle_core::PendingRemoval {
                    book_ids: vec!["b-meditations".into(), "b-essays".into()],
                    bytes_freed: 3_500_000,
                });
            });
            check_layout(profile, "sync-idle", true, |s, d| {
                s.apply_action(Action::OpenSync, d);
            });
            check_layout(profile, "sync-running", true, |s, d| {
                s.apply_action(Action::OpenSync, d);
                s.state.begin_sync();
                s.state.set_sync_progress(Some("books 2 of 10"));
            });
            check_layout(profile, "sync-failed", true, |s, d| {
                s.apply_action(Action::OpenSync, d);
                s.state.begin_sync();
                s.state.fail_sync(
                    "Nostos answered with error 503 while fetching topics and notes from the server",
                );
            });
            check_layout(profile, "wifi-list", true, |s, d| {
                s.state.wifi_networks = vec![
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
                ];
                s.apply_action(Action::OpenWifi, d);
                s.state.wifi_status = None;
            });
            check_layout(profile, "wifi-password", true, |s, d| {
                s.state.wifi_networks = vec![WifiNetworkDto {
                    ssid: "Studio-5G".into(),
                    signal: -52,
                    secured: true,
                    saved: false,
                }];
                s.apply_action(Action::OpenWifi, d);
                s.state.wifi_status = None;
                s.apply_action(Action::SelectWifiNetwork(0), d);
                for ch in "secret".chars() {
                    s.apply_action(Action::KeyChar(ch), d);
                }
            });
            check_layout(profile, "book-search", true, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::OpenBookSearch, d);
                for ch in "retire".chars() {
                    s.apply_action(Action::KeyChar(ch), d);
                }
            });
            check_layout(profile, "topic-picker", true, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::HighlightParagraph(0), d);
                s.apply_action(Action::OpenTopicPicker, d);
                for ch in "So".chars() {
                    s.apply_action(Action::KeyChar(ch), d);
                }
            });
            check_layout(profile, "note-composer", true, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::HighlightParagraph(0), d);
                s.apply_action(Action::OpenNoteComposer, d);
                s.state.note_draft = "A note with [[So".into();
            });
            check_layout(profile, "topics", true, |s, d| {
                s.apply_action(Action::OpenTopics, d);
            });
            check_layout(profile, "topic-detail", true, |s, d| {
                s.apply_action(Action::OpenTopicDetail("t-solitude".into()), d);
            });
            check_layout(profile, "notes", true, |s, d| {
                s.apply_action(Action::OpenNotes, d);
            });
            check_layout(profile, "reader-error", true, |s, d| {
                s.state.books[0].loaded = false;
                s.state.books[0].file_path = Some("/nonexistent/missing.epub".into());
                s.state.books[0].needs_download = false;
                s.apply_action(Action::OpenBook(0), d);
            });
            check_layout(profile, "reader-menu", false, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::ToggleReaderOverlay, d);
            });
            check_layout(profile, "reader-annotation", false, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::OpenHighlight(0), d);
            });
            check_layout(profile, "reader-contents", false, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::ToggleReaderOverlay, d);
                s.apply_action(Action::ToggleToc, d);
            });
            check_layout(profile, "reader-goto-page", false, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::ToggleReaderOverlay, d);
                s.apply_action(Action::OpenGoToPage, d);
                s.apply_action(Action::GoToPageDigit('1'), d);
            });
            check_layout(profile, "reader-highlights", false, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::ToggleReaderOverlay, d);
                s.apply_action(Action::ToggleHighlightsPanel, d);
            });
            check_layout(profile, "reader-word-select", false, |s, d| {
                s.apply_action(Action::OpenBook(0), d);
                s.apply_action(Action::HighlightParagraph(0), d);
                s.apply_action(Action::StartWordSelection, d);
            });
        }
    }
}
