//! Ruelle's visual language as reusable pieces: "the book as interface".
//!
//! Every screen is set like a printed page: a running head in letter-spaced
//! small caps, serif titles, a heavy-plus-hairline double rule that opens the
//! content, and the `r.` mark's full stop as the one sign of state (the active
//! tab, your place in a book, the chosen option, changes not yet in Nostos).
//!
//! All sizes are 300-PPI reference pixels scaled through [`Metrics`].

use crate::draw::{
    draw_chevron, draw_hline, draw_ruelle_glyph, draw_search_icon, draw_text, draw_text_centered,
    draw_tracked, fill_circle, fill_rect, fill_rounded_rect, ink, measure_text, measure_tracked,
    stroke_circle, stroke_rect, stroke_rect_dashed, truncate_to_width, truncate_tracked_to_width,
};
use crate::{Action, Metrics, Shell};
use ab_glyph::FontArc;
use ruelle_core::Screen;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

/// Running head height (hairline included).
pub(crate) const HEAD_H: f32 = 112.0;
/// Bottom navigation height.
pub(crate) const NAV_H: f32 = 112.0;
/// Minimum touch target (~9 mm) for text links, buttons and tabs.
pub(crate) const TAP_H: f32 = 108.0;
/// Status banner height.
pub(crate) const BANNER_H: f32 = TAP_H;
/// Standard button height (~9 mm).
pub(crate) const BUTTON_H: f32 = TAP_H;
/// Width of the label column on aligned pages, matching Settings.
pub(crate) const CONTROL_COL: f32 = 196.0;

/// Small pure plural helper seen by UI tests: `1 book`, `0 books`, `500 books`.
pub(crate) fn count_label(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Left side of a running head.
pub(crate) enum Head<'a> {
    /// Top-level view: the `r.` glyph plus the view name.
    Section(&'a str),
    /// Sub-page: a back chevron plus where it returns to.
    Back(&'a str, Action),
}

/// Right side of a running head.
pub(crate) enum HeadRight<'a> {
    /// Sync (with pending count), Settings and battery.
    Full,
    /// Search icon plus Sync (with pending count), Settings and battery.
    FullWithSearch { action: Action, active: bool },
    /// Battery only.
    Battery,
    /// A text link (for example "Wi-Fi" or "Scan").
    Link(&'a str, Action),
}

impl Shell {
    // ---------------------------------------------------------------------
    // Text
    // ---------------------------------------------------------------------

    /// Letter-spaced uppercase label. Returns its width.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn caps(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        size: f32,
        x: f32,
        baseline: f32,
        color: Color,
    ) -> f32 {
        let upper = text.to_uppercase();
        let tracking = size * 0.16;
        draw_tracked(
            pixmap,
            &self.fonts.sans_bold,
            &upper,
            size,
            x,
            baseline,
            color,
            tracking,
        );
        measure_tracked(&self.fonts.sans_bold, &upper, size, tracking)
    }

    pub(crate) fn caps_width(&self, text: &str, size: f32) -> f32 {
        measure_tracked(
            &self.fonts.sans_bold,
            &text.to_uppercase(),
            size,
            size * 0.16,
        )
    }

    /// Letter-spaced caps fitted to `max_w` with a measured ellipsis when cut.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn caps_fit(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        size: f32,
        x: f32,
        baseline: f32,
        max_w: f32,
        color: Color,
    ) -> f32 {
        let upper = text.to_uppercase();
        let tracking = size * 0.16;
        let fitted = truncate_tracked_to_width(&self.fonts.sans_bold, &upper, size, max_w, 0.16);
        draw_tracked(
            pixmap,
            &self.fonts.sans_bold,
            &fitted,
            size,
            x,
            baseline,
            color,
            tracking,
        );
        measure_tracked(&self.fonts.sans_bold, &fitted, size, tracking)
    }

    /// Draw `text` truncated to `max_w`; returns the drawn width.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn text_fit(
        &self,
        pixmap: &mut Pixmap,
        font: &FontArc,
        text: &str,
        size: f32,
        x: f32,
        baseline: f32,
        max_w: f32,
        color: Color,
    ) -> f32 {
        let t = truncate_to_width(font, text, size, max_w);
        draw_text(pixmap, font, &t, size, x, baseline, color);
        measure_text(font, &t, size)
    }

    // ---------------------------------------------------------------------
    // Page furniture
    // ---------------------------------------------------------------------

    /// Running head across the top of a page. Returns the y below it.
    pub(crate) fn running_head(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        left: Head,
        right: HeadRight,
    ) -> f32 {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let head_h = m.px(HEAD_H);
        let mid = head_h / 2.0;
        let label = m.sp(22.0);
        let base = mid + label * 0.36;

        match left {
            Head::Section(name) => {
                let gh = m.px(34.0);
                draw_ruelle_glyph(pixmap, margin, mid - gh / 2.0, gh, ink::ink());
                self.caps(pixmap, name, label, margin + m.px(52.0), base, ink::ink());
            }
            Head::Back(name, action) => {
                draw_chevron(
                    pixmap,
                    margin + m.px(8.0),
                    mid,
                    m.px(22.0),
                    true,
                    ink::ink(),
                    m.px(4.0),
                );
                let lw = self.caps(pixmap, name, label, margin + m.px(32.0), base, ink::ink());
                self.register_hit(
                    0.0,
                    0.0,
                    margin + m.px(32.0) + lw + m.px(40.0),
                    head_h,
                    action,
                );
            }
        }

        let rx = w - margin;
        match right {
            HeadRight::Full | HeadRight::FullWithSearch { .. } => {
                let search_opt = match right {
                    HeadRight::FullWithSearch { action, active } => Some((action, active)),
                    _ => None,
                };
                let cell = m.px(TAP_H);
                let gap = m.px(6.0);
                // Battery sits at the right edge; the gear, Sync and search
                // each own a full TAP_H cell so neighbours never overlap.
                let battery_left = self.battery(pixmap, m, rx, mid);
                let gear_right = (battery_left - m.px(14.0)).max(cell);
                let gear_x = gear_right - cell;
                let gcx = gear_x + cell / 2.0;
                let gr = m.px(17.0);
                draw_gear(pixmap, gcx, mid, gr, ink::ink());
                self.register_hit(gear_x, 0.0, cell, head_h, Action::OpenSettings);

                // Sync + pending count, centred in its own cell.
                let pending = self.state.pending_sync_count();
                let sf = m.sp(24.0);
                let mut sync_w = measure_text(&self.fonts.sans_bold, "Sync", sf);
                let count = pending.to_string();
                if pending > 0 {
                    sync_w += m.px(24.0) + measure_text(&self.fonts.sans, &count, sf);
                }
                let sync_cell_w = (sync_w + m.px(24.0)).max(cell);
                let sync_right = (gear_x - gap).max(sync_cell_w);
                let sync_x = sync_right - sync_cell_w;
                let sx = sync_x + (sync_cell_w - sync_w) / 2.0;
                draw_text(
                    pixmap,
                    &self.fonts.sans_bold,
                    "Sync",
                    sf,
                    sx,
                    mid + sf * 0.36,
                    ink::ink(),
                );
                if pending > 0 {
                    let dx = sx + measure_text(&self.fonts.sans_bold, "Sync", sf) + m.px(13.0);
                    fill_circle(pixmap, dx, mid, m.px(5.0), ink::ink());
                    draw_text(
                        pixmap,
                        &self.fonts.sans,
                        &count,
                        sf,
                        dx + m.px(11.0),
                        mid + sf * 0.36,
                        ink::muted(),
                    );
                }
                self.register_hit(sync_x, 0.0, sync_cell_w, head_h, Action::OpenSync);
                if let Some((search_action, active)) = search_opt {
                    let search_right = (sync_x - gap).max(cell);
                    let search_x = search_right - cell;
                    let scx = search_x + cell / 2.0;
                    let sr = m.px(13.0);
                    draw_search_icon(pixmap, scx, mid, sr, ink::ink(), m.px(3.5));
                    if active {
                        fill_rect(
                            pixmap,
                            scx - m.px(18.0),
                            head_h - m.px(10.0),
                            m.px(36.0),
                            m.px(4.0),
                            ink::ink(),
                        );
                    }
                    self.register_hit(search_x, 0.0, cell, head_h, search_action);
                }
            }
            HeadRight::Battery => {
                self.battery(pixmap, m, rx, mid);
            }
            HeadRight::Link(text, action) => {
                let lf = m.sp(24.0);
                let lw = measure_text(&self.fonts.sans_bold, text, lf);
                self.text_link(pixmap, m, text, rx - lw, mid + lf * 0.36);
                let hit_w = (lw + m.px(48.0)).max(m.px(TAP_H));
                let hit_x = rx - lw - m.px(24.0);
                self.register_hit(hit_x, 0.0, hit_w, head_h, action);
            }
        }

        draw_hline(pixmap, 0.0, head_h - m.px(2.0), w, ink::ink(), m.px(2.0));
        head_h
    }

    /// Battery outline plus percentage, right-aligned at `right`. Returns the
    /// x where it starts.
    fn battery(&self, pixmap: &mut Pixmap, m: Metrics, right: f32, mid: f32) -> f32 {
        let pct = self.state.battery_percent.min(100);
        let tf = m.sp(24.0);
        let txt = format!("{pct}%");
        let tw = measure_text(&self.fonts.sans, &txt, tf);
        let tx = right - tw;
        draw_text(
            pixmap,
            &self.fonts.sans,
            &txt,
            tf,
            tx,
            mid + tf * 0.36,
            ink::muted(),
        );
        let bw = m.px(36.0);
        let bh = m.px(18.0);
        let bx = tx - m.px(10.0) - bw - m.px(4.0);
        let by = mid - bh / 2.0;
        let lw = m.px(2.0);
        stroke_rect(pixmap, bx, by, bw, bh, ink::muted(), lw);
        let inner = (bw - lw * 4.0) * pct as f32 / 100.0;
        fill_rect(
            pixmap,
            bx + lw * 2.0,
            by + lw * 2.0,
            inner,
            bh - lw * 4.0,
            ink::muted(),
        );
        fill_rect(
            pixmap,
            bx + bw,
            by + bh * 0.3,
            m.px(4.0),
            bh * 0.4,
            ink::muted(),
        );
        bx
    }

    /// Page title with optional small-caps kicker above and italic line below.
    /// `dot` sets the full stop after the title. Returns the y below it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn title_block(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        kicker: Option<&str>,
        title: &str,
        dot: bool,
        subtitle: Option<&str>,
    ) -> f32 {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let max_w = w - margin * 2.0;
        let mut y = top + m.px(44.0);
        if let Some(k) = kicker {
            let ks = m.sp(20.0);
            y += ks;
            self.caps(pixmap, k, ks, margin, y, ink::muted());
            y += m.px(14.0);
        }
        let ts = m.sp(80.0);
        y += ts * 0.78;
        let fitted = fit_wrapped_text(
            &self.fonts.display,
            title,
            max_w - m.px(24.0),
            2,
            ts,
            m.sp(44.0),
            0.0,
        );
        let line_h = fitted.size * 1.06;
        let lines = if fitted.lines.is_empty() {
            vec![String::new()]
        } else {
            fitted.lines
        };
        let mut baseline = y;
        for line in &lines {
            draw_text(
                pixmap,
                &self.fonts.display,
                line,
                fitted.size,
                margin,
                baseline,
                ink::ink(),
            );
            baseline += line_h;
        }
        let last_baseline = baseline - line_h;
        if dot {
            let tw = measure_text(
                &self.fonts.display,
                lines.last().map(String::as_str).unwrap_or(""),
                fitted.size,
            );
            fill_circle(
                pixmap,
                margin + tw + m.px(12.0),
                last_baseline - m.px(8.0),
                m.px(8.0),
                ink::ink(),
            );
        }
        y = last_baseline + m.px(32.0);
        if let Some(sub) = subtitle {
            let ss = m.sp(32.0);
            let fitted_sub =
                fit_wrapped_text(&self.fonts.serif_italic, sub, max_w, 2, ss, ss * 0.72, 0.0);
            let sub_size = fitted_sub.size;
            for line in fitted_sub.lines {
                y += sub_size * 1.3;
                draw_text(
                    pixmap,
                    &self.fonts.serif_italic,
                    &line,
                    sub_size,
                    margin,
                    y - sub_size * 0.3,
                    ink::muted(),
                );
            }
            y += m.px(16.0);
        }
        y
    }

    /// Heavy + hairline double rule that opens a page's content.
    pub(crate) fn double_rule(&self, pixmap: &mut Pixmap, m: Metrics, y: f32) -> f32 {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        draw_hline(pixmap, margin, y, w - margin, ink::ink(), m.px(4.0));
        draw_hline(
            pixmap,
            margin,
            y + m.px(8.0),
            w - margin,
            ink::ink(),
            m.px(2.0),
        );
        y + m.px(10.0)
    }

    /// Small-caps tabs; the active one is ink with a heavy underline.
    /// Returns the y below the row.
    pub(crate) fn tabs(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        items: &[(String, bool, Action)],
        trailing: Option<&str>,
    ) -> f32 {
        self.tabs_with_control(pixmap, m, top, items, None, trailing)
    }

    /// Small-caps tabs with an optional tappable small-caps control placed right
    /// next to the trailing count (used for Library's "Sort: Recent" control).
    pub(crate) fn tabs_with_control(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        top: f32,
        items: &[(String, bool, Action)],
        control: Option<(&str, Action)>,
        trailing: Option<&str>,
    ) -> f32 {
        let w = pixmap.width() as f32;
        let margin = m.margin(w);
        let size = m.sp(24.0);
        let ctrl_size = m.sp(22.0);
        let row_h = m.px(TAP_H);
        let first_base = top + row_h / 2.0 + size * 0.36;
        let min_slot = m.px(TAP_H);
        // Keep one uniform gap between labels, wide enough that every tab's
        // touch target (label + gap, half the gap on each side) is TAP_H wide.
        let min_tw = items
            .iter()
            .map(|(label, _, _)| self.caps_width(label, size))
            .fold(f32::INFINITY, f32::min);
        let gap = m
            .px(32.0)
            .max(min_slot - if min_tw.is_finite() { min_tw } else { 0.0 });
        let trailing_w = trailing
            .map(|t| measure_text(&self.fonts.serif_italic, t, m.sp(26.0)))
            .unwrap_or(0.0);
        let control_w = control
            .as_ref()
            .map(|(label, _)| self.caps_width(label, ctrl_size) + m.px(24.0))
            .unwrap_or(0.0);
        let right_reserved = if trailing_w > 0.0 || control_w > 0.0 {
            trailing_w + control_w + gap
        } else {
            0.0
        };
        // Tabs that do not fit wrap onto another row (many topic kinds);
        // dropping them made those kinds impossible to filter by.
        let mut limit = w - margin - right_reserved;
        let mut row_top = top;
        let mut x = margin;
        for (label, active, action) in items {
            let tw = self.caps_width(label, size);
            if x + tw > limit && x > margin {
                row_top += row_h;
                x = margin;
                limit = w - margin;
            }
            let base = row_top + row_h / 2.0 + size * 0.36;
            let color = if *active { ink::ink() } else { ink::muted() };
            self.caps(pixmap, label, size, x, base, color);
            if *active {
                fill_rect(pixmap, x, base + m.px(12.0), tw, m.px(4.0), ink::ink());
            }
            self.register_hit(x - gap / 2.0, row_top, tw + gap, row_h, action.clone());
            x += tw + gap;
        }
        let base = first_base;
        let mut rx = w - margin;
        if let Some(t) = trailing {
            let ts = m.sp(26.0);
            let tw = measure_text(&self.fonts.serif_italic, t, ts);
            rx -= tw;
            draw_text(
                pixmap,
                &self.fonts.serif_italic,
                t,
                ts,
                rx,
                base,
                ink::muted(),
            );
        }
        if let Some((label, action)) = control {
            let cw = self.caps_width(label, ctrl_size);
            if trailing.is_some() {
                rx -= m.px(24.0);
            }
            let cx = rx - cw;
            let cbase = top + row_h / 2.0 + ctrl_size * 0.36;
            self.caps(pixmap, label, ctrl_size, cx, cbase, ink::ink());
            fill_rect(pixmap, cx, cbase + m.px(10.0), cw, m.px(2.0), ink::ink());
            let hit_w = (cw + m.px(32.0)).max(m.px(TAP_H));
            let hit_x = cx - (hit_w - cw) / 2.0;
            self.register_hit(hit_x, top, hit_w, row_h, action);
        }
        row_top + row_h
    }

    /// Library · Topics · Notes, with a full stop after the active view.
    pub(crate) fn bottom_nav(&mut self, pixmap: &mut Pixmap, m: Metrics, active: Screen) {
        let w = pixmap.width() as f32;
        let h = pixmap.height() as f32;
        let nav_h = m.px(NAV_H);
        let top = h - nav_h;
        fill_rect(pixmap, 0.0, top, w, nav_h, ink::paper());
        draw_hline(pixmap, 0.0, top, w, ink::ink(), m.px(2.0));
        let items = [
            ("Library", Screen::Library, Action::OpenLibrary),
            ("Topics", Screen::Topics, Action::OpenTopics),
            ("Notes", Screen::Notes, Action::OpenNotes),
        ];
        let col = w / 3.0;
        let size = m.sp(40.0);
        let base = top + nav_h / 2.0 + size * 0.32;
        for (i, (label, screen, action)) in items.into_iter().enumerate() {
            let is_active =
                active == screen || (active == Screen::TopicDetail && screen == Screen::Topics);
            let font = if is_active {
                self.fonts.display.clone()
            } else {
                self.fonts.serif.clone()
            };
            let tw = measure_text(&font, label, size);
            let cx = col * i as f32 + col / 2.0;
            let x = cx - tw / 2.0;
            draw_text(
                pixmap,
                &font,
                label,
                size,
                x,
                base,
                if is_active { ink::ink() } else { ink::faint() },
            );
            if is_active {
                fill_circle(
                    pixmap,
                    x + tw + m.px(9.0),
                    base - m.px(5.0),
                    m.px(6.0),
                    ink::ink(),
                );
            }
            self.register_hit(col * i as f32, top, col, nav_h, action);
        }
    }

    /// Lowest y that page content may use, leaving room for the status
    /// banner and, when `with_nav`, the bottom navigation.
    pub(crate) fn content_bottom(&self, m: Metrics, h: f32, with_nav: bool) -> f32 {
        let mut b = h;
        if with_nav {
            b -= m.px(NAV_H);
        }
        // The status banner is drawn over the bottom of the content; it never
        // changes how much room the screen below it has.
        b
    }

    // ---------------------------------------------------------------------
    // Controls
    // ---------------------------------------------------------------------

    /// Solid ink button: the one action you came to the screen for.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn button_primary(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        action: Action,
    ) {
        let _audit = crate::draw::audit_scope(x, y, w, h);
        fill_rect(pixmap, x, y, w, h, ink::ink());
        let size = m.sp(28.0);
        let t = truncate_to_width(&self.fonts.sans_bold, label, size, w - m.px(24.0));
        draw_text_centered(
            pixmap,
            &self.fonts.sans_bold,
            &t,
            size,
            x + w / 2.0,
            y + h / 2.0 + size * 0.36,
            ink::paper(),
        );
        self.register_hit(x, y, w, h, action);
    }

    /// Outlined button for the second choice.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn button_secondary(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        action: Option<Action>,
    ) {
        self.button_secondary_inner(pixmap, m, x, y, w, h, label, action, None);
    }

    /// Outlined button with a small drawn icon beside its label.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn button_secondary_icon(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        icon: ButtonIcon,
        action: Option<Action>,
    ) {
        self.button_secondary_inner(pixmap, m, x, y, w, h, label, action, Some(icon));
    }

    #[allow(clippy::too_many_arguments)]
    fn button_secondary_inner(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        action: Option<Action>,
        icon: Option<ButtonIcon>,
    ) {
        let _audit = crate::draw::audit_scope(x, y, w, h);
        let enabled = action.is_some();
        fill_rect(pixmap, x, y, w, h, ink::paper());
        stroke_rect(
            pixmap,
            x,
            y,
            w,
            h,
            if enabled { ink::ink() } else { ink::rule() },
            m.px(2.0),
        );
        let size = m.sp(28.0);
        let color = if enabled { ink::ink() } else { ink::faint() };
        if let Some(icon) = icon {
            let icon_w = m.px(36.0);
            let gap = m.px(14.0);
            let max_text = (w - m.px(24.0) - icon_w - gap).max(m.px(40.0));
            let t = truncate_to_width(&self.fonts.sans_bold, label, size, max_text);
            let tw = measure_text(&self.fonts.sans_bold, &t, size);
            let start = x + (w - (icon_w + gap + tw)) / 2.0;
            let cy = y + h / 2.0;
            draw_button_icon(pixmap, m, icon, start, cy, icon_w, color);
            draw_text(
                pixmap,
                &self.fonts.sans_bold,
                &t,
                size,
                start + icon_w + gap,
                cy + size * 0.36,
                color,
            );
        } else {
            let t = truncate_to_width(&self.fonts.sans_bold, label, size, w - m.px(24.0));
            draw_text_centered(
                pixmap,
                &self.fonts.sans_bold,
                &t,
                size,
                x + w / 2.0,
                y + h / 2.0 + size * 0.36,
                color,
            );
        }
        if let Some(a) = action {
            self.register_hit(x, y, w, h, a);
        }
    }

    /// Drawn on/off switch: an outlined pill with a knob on the left when
    /// off, or a filled ink pill with a paper knob on the right when on.
    /// Registers a touch target at least `TAP_H` in both directions.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn switch(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        on: bool,
        action: Action,
    ) {
        let radius = h / 2.0;
        if on {
            fill_rounded_rect(pixmap, x, y, w, h, radius, ink::ink());
            let kr = (h / 2.0 - m.px(5.0)).max(m.px(4.0));
            fill_circle(pixmap, x + w - h / 2.0, y + h / 2.0, kr, ink::paper());
        } else {
            let border = m.px(3.0);
            fill_rounded_rect(pixmap, x, y, w, h, radius, ink::ink());
            fill_rounded_rect(
                pixmap,
                x + border,
                y + border,
                w - border * 2.0,
                h - border * 2.0,
                radius - border,
                ink::paper(),
            );
            let kr = (h / 2.0 - m.px(8.0)).max(m.px(4.0));
            fill_circle(pixmap, x + h / 2.0, y + h / 2.0, kr, ink::ink());
        }
        let pad_x = m.px(16.0);
        let hit_w = (w + pad_x * 2.0).max(m.px(TAP_H));
        let hit_h = m.px(TAP_H).max(h);
        self.register_hit(x - pad_x, y + (h - hit_h) / 2.0, hit_w, hit_h, action);
    }

    /// Underlined small sans link (hit area is registered by the caller).
    /// Returns its width.
    pub(crate) fn text_link(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        text: &str,
        x: f32,
        baseline: f32,
    ) -> f32 {
        let size = m.sp(24.0);
        draw_text(
            pixmap,
            &self.fonts.sans_bold,
            text,
            size,
            x,
            baseline,
            ink::ink(),
        );
        let tw = measure_text(&self.fonts.sans_bold, text, size);
        fill_rect(pixmap, x, baseline + m.px(6.0), tw, m.px(2.0), ink::ink());
        tw
    }

    /// Topic chip. Attached chips are solid ink; suggestions are dashed.
    /// Returns the chip width.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn chip(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        label: &str,
        kind: Option<&str>,
        attached: bool,
        action: Action,
    ) -> f32 {
        let h = m.px(72.0);
        let ls = m.sp(30.0);
        let ks = m.sp(16.0);
        let pad = m.px(24.0);
        let lw = measure_text(&self.fonts.serif, label, ls);
        let kw = kind
            .map(|k| self.caps_width(k, ks) + m.px(16.0))
            .unwrap_or(0.0);
        let cw = (pad * 2.0 + lw + kw).max(m.px(TAP_H));
        let base = y + h / 2.0 + ls * 0.32;
        let _audit = crate::draw::audit_scope(x, y, cw, h);
        if attached {
            fill_rect(pixmap, x, y, cw, h, ink::ink());
            draw_text(
                pixmap,
                &self.fonts.serif,
                label,
                ls,
                x + pad,
                base,
                ink::paper(),
            );
            if let Some(k) = kind {
                self.caps(
                    pixmap,
                    k,
                    ks,
                    x + pad + lw + m.px(16.0),
                    base - m.px(2.0),
                    ink::wash(),
                );
            }
        } else {
            stroke_rect_dashed(pixmap, x, y, cw, h, ink::faint(), m.px(2.0), m.px(6.0));
            draw_text(
                pixmap,
                &self.fonts.serif,
                label,
                ls,
                x + pad,
                base,
                ink::muted(),
            );
            if let Some(k) = kind {
                self.caps(
                    pixmap,
                    k,
                    ks,
                    x + pad + lw + m.px(16.0),
                    base - m.px(2.0),
                    ink::faint(),
                );
            }
        }
        let hit_h = m.px(TAP_H).max(h);
        self.register_hit(x, y + (h - hit_h) / 2.0, cw, hit_h, action);
        cw
    }

    pub(crate) fn chip_width(&self, m: Metrics, label: &str, kind: Option<&str>) -> f32 {
        let lw = measure_text(&self.fonts.serif, label, m.sp(30.0));
        let kw = kind
            .map(|k| self.caps_width(k, m.sp(16.0)) + m.px(16.0))
            .unwrap_or(0.0);
        (m.px(48.0) + lw + kw).max(m.px(TAP_H))
    }

    /// Page indicator with chevrons for e-ink pagination.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pager(
        &mut self,
        pixmap: &mut Pixmap,
        m: Metrics,
        y: f32,
        page_idx: usize,
        total_pages: usize,
        prev: Action,
        next: Action,
    ) {
        if total_pages <= 1 {
            return;
        }
        let w = pixmap.width() as f32;
        let cx = w / 2.0;
        let size = m.sp(22.0);
        let label = format!("{} / {}", page_idx + 1, total_pages);
        let lw = measure_tracked(&self.fonts.sans, &label, size, size * 0.16);
        let mid = y + m.px(TAP_H) / 2.0;
        draw_tracked(
            pixmap,
            &self.fonts.sans,
            &label,
            size,
            cx - lw / 2.0,
            mid + size * 0.36,
            ink::muted(),
            size * 0.16,
        );
        let off = lw / 2.0 + m.px(56.0);
        let box_w = m.px(120.0);
        if page_idx > 0 {
            draw_chevron(
                pixmap,
                cx - off,
                mid,
                m.px(20.0),
                true,
                ink::ink(),
                m.px(3.0),
            );
            self.register_hit(cx - off - box_w / 2.0, y, box_w, m.px(TAP_H), prev);
        }
        if page_idx + 1 < total_pages {
            draw_chevron(
                pixmap,
                cx + off,
                mid,
                m.px(20.0),
                false,
                ink::ink(),
                m.px(3.0),
            );
            self.register_hit(cx + off - box_w / 2.0, y, box_w, m.px(TAP_H), next);
        }
    }

    /// Thin slider track, thick filled part and round knob, shared by the
    /// reader scrubber and the Display sheet sliders.
    pub(crate) fn slider_track(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        track_y: f32,
        w: f32,
        frac: f32,
    ) {
        let frac = frac.clamp(0.0, 1.0);
        fill_rect(pixmap, x, track_y - m.px(2.0), w, m.px(4.0), ink::wash());
        fill_rect(
            pixmap,
            x,
            track_y - m.px(3.0),
            w * frac,
            m.px(6.0),
            ink::ink(),
        );
        let knob_x = x + w * frac;
        let knob_r = m.px(16.0);
        fill_circle(pixmap, knob_x, track_y, knob_r, ink::paper());
        stroke_circle(pixmap, knob_x, track_y, knob_r, ink::ink(), m.px(4.0));
    }

    /// Hairline progress rule with a heavy read portion and a dot at your
    /// place.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn progress_rule(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        percent: u8,
        fg: Color,
        bg: Color,
    ) {
        let pct = percent.min(100) as f32 / 100.0;
        draw_hline(pixmap, x, y - m.px(1.0), x + w, bg, m.px(2.0));
        draw_hline(pixmap, x, y - m.px(3.0), x + w * pct, fg, m.px(6.0));
        fill_circle(pixmap, x + w * pct, y, m.px(10.0), fg);
    }

    /// Ring (open circle) used for pending steps.
    pub(crate) fn ring(&self, pixmap: &mut Pixmap, m: Metrics, cx: f32, cy: f32, r: f32, c: Color) {
        fill_circle(pixmap, cx, cy, r, ink::paper());
        stroke_circle(pixmap, cx, cy, r - m.px(1.5), c, m.px(3.0));
    }
}

/// Small icon centred vertically on `cy` starting at `x`.
fn draw_button_icon(
    pixmap: &mut Pixmap,
    m: Metrics,
    icon: ButtonIcon,
    x: f32,
    cy: f32,
    w: f32,
    color: Color,
) {
    match icon {
        ButtonIcon::PageArrow => {
            let page_w = m.px(17.0);
            let page_h = m.px(24.0);
            let py = cy - page_h / 2.0;
            stroke_rect(pixmap, x, py, page_w, page_h, color, m.px(2.2));
            let line_w = m.px(8.0);
            for i in 0..2 {
                fill_rect(
                    pixmap,
                    x + m.px(4.0),
                    py + m.px(7.0) + i as f32 * m.px(5.0),
                    line_w,
                    m.px(2.0).max(1.0),
                    color,
                );
            }
            let head_size = m.px(11.0);
            let tip = x + w;
            let head_cx = tip - head_size * 0.3;
            let arrow_start = x + page_w + m.px(4.0);
            let arrow_end = head_cx - m.px(1.0);
            fill_rect(
                pixmap,
                arrow_start,
                cy - m.px(1.3),
                (arrow_end - arrow_start).max(m.px(4.0)),
                m.px(2.6),
                color,
            );
            draw_chevron(pixmap, head_cx, cy, head_size, false, color, m.px(2.6));
        }
        ButtonIcon::Cable => {
            // A curved lead with a small plug at each end.
            let mut pb = PathBuilder::new();
            pb.move_to(x + m.px(4.0), cy + m.px(7.0));
            pb.cubic_to(
                x + m.px(14.0),
                cy + m.px(7.0),
                x + m.px(8.0),
                cy - m.px(7.0),
                x + m.px(18.0),
                cy - m.px(7.0),
            );
            pb.line_to(x + w - m.px(11.0), cy - m.px(7.0));
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(color);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: m.px(2.6),
                    line_cap: tiny_skia::LineCap::Round,
                    line_join: tiny_skia::LineJoin::Round,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            fill_rounded_rect(
                pixmap,
                x,
                cy + m.px(2.0),
                m.px(10.0),
                m.px(10.0),
                m.px(2.0),
                color,
            );
            fill_rounded_rect(
                pixmap,
                x + w - m.px(11.0),
                cy - m.px(12.0),
                m.px(11.0),
                m.px(12.0),
                m.px(2.0),
                color,
            );
            fill_rect(
                pixmap,
                x + w - m.px(8.0),
                cy - m.px(15.0),
                m.px(2.0),
                m.px(3.0),
                color,
            );
            fill_rect(
                pixmap,
                x + w - m.px(4.0),
                cy - m.px(15.0),
                m.px(2.0),
                m.px(3.0),
                color,
            );
        }
    }
}

/// Eight-tooth settings gear.
pub(crate) fn draw_gear(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    let teeth = 8;
    let mut pb = PathBuilder::new();
    let outer = r;
    let inner = r * 0.74;
    let steps = teeth * 4;
    for i in 0..steps {
        let a = (i as f32 / steps as f32) * std::f32::consts::TAU;
        let rr = if (i % 4) < 2 { outer } else { inner };
        let (px, py) = (cx + rr * a.cos(), cy + rr * a.sin());
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    if let Some(path) = pb.finish() {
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
    fill_circle(pixmap, cx, cy, r * 0.36, ink::paper());
}

/// One of five bookcloth cover styles, picked from the title so a book keeps
/// its look. Used when a book has no cover image.
/// Small drawn icon shown inside a secondary button.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ButtonIcon {
    Cable,
    PageArrow,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum CoverStyle {
    /// Dark cloth, white italic title, inner frame line.
    Cloth,
    /// Paper with a double inset frame and centred title.
    Framed,
    /// Linen gray, title at the foot under a rule.
    Linen,
    /// Paper with a solid ink band across the top.
    Banded,
    /// Light wash, author at the head, title at the foot.
    Wash,
}

impl CoverStyle {
    pub(crate) fn for_title(title: &str) -> Self {
        let hash = title.bytes().fold(2_166_136_261u32, |h, b| {
            (h ^ b as u32).wrapping_mul(16_777_619)
        });
        match hash % 5 {
            0 => Self::Cloth,
            1 => Self::Framed,
            2 => Self::Linen,
            3 => Self::Banded,
            _ => Self::Wash,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FittedText {
    pub(crate) size: f32,
    pub(crate) lines: Vec<String>,
}

/// Fit `text` inside `max_width` and at most `max_lines`, stepping the size
/// down from `max_size` to `min_size` in 1 px steps.
///
/// Wrapping breaks at spaces and at existing hyphens first. Only when a word
/// is still wider than the line at `min_size` is it broken with a visible
/// hyphen, so a word is never split silently.
pub(crate) fn fit_wrapped_text(
    font: &FontArc,
    text: &str,
    max_width: f32,
    max_lines: usize,
    max_size: f32,
    min_size: f32,
    tracking_em: f32,
) -> FittedText {
    let min_size = min_size.min(max_size);
    let mut size = max_size;
    loop {
        if let Some(lines) =
            wrap_at_size(font, text, max_width, max_lines, size, tracking_em, false)
        {
            return FittedText { size, lines };
        }
        if size <= min_size + 0.01 {
            break;
        }
        size = (size - 1.0).max(min_size);
    }
    let lines = wrap_at_size(
        font,
        text,
        max_width,
        max_lines,
        min_size,
        tracking_em,
        true,
    )
    .unwrap_or_default();
    let lines = clamp_lines_wordwise(font, lines, max_width, max_lines, min_size, tracking_em);
    FittedText {
        size: min_size,
        lines,
    }
}

fn text_width(font: &FontArc, text: &str, size: f32, tracking_em: f32) -> f32 {
    measure_tracked(font, text, size, size * tracking_em)
}

fn hyphen_chunks(word: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut chars = word.chars().peekable();
    while let Some(ch) = chars.next() {
        current.push(ch);
        if matches!(ch, '-' | '\u{2010}') && chars.peek().is_some() {
            chunks.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Break an overlong word at character boundaries with a visible hyphen on
/// every piece except the last.
fn hyphenate_word(
    font: &FontArc,
    word: &str,
    size: f32,
    max_width: f32,
    tracking_em: f32,
) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut pieces = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let mut end = start + 1;
        let mut candidate = String::new();
        for (offset, ch) in chars[start..].iter().enumerate() {
            candidate.push(*ch);
            let is_last = start + offset + 1 == chars.len();
            let test = if is_last {
                candidate.clone()
            } else {
                format!("{candidate}-")
            };
            if text_width(font, &test, size, tracking_em) <= max_width || offset == 0 {
                end = start + offset + 1;
            } else {
                break;
            }
        }
        let mut piece: String = chars[start..end].iter().collect();
        if end < chars.len() {
            piece.push('-');
        }
        pieces.push(piece);
        start = end;
    }
    pieces
}

/// Wrap one candidate size. Returns `None` when the size cannot fit `max_lines`
/// (and in non-emergency mode cannot fit a word without splitting it).
fn wrap_at_size(
    font: &FontArc,
    text: &str,
    max_width: f32,
    max_lines: usize,
    size: f32,
    tracking_em: f32,
    emergency: bool,
) -> Option<Vec<String>> {
    let mut units: Vec<(String, bool)> = Vec::new();
    for word in text.split_whitespace() {
        let chunks = hyphen_chunks(word);
        let has_existing_break = chunks.len() > 1;
        for (i, chunk) in chunks.into_iter().enumerate() {
            let space_before = i == 0;
            if text_width(font, &chunk, size, tracking_em) > max_width {
                if !emergency {
                    return None;
                }
                for (j, piece) in hyphenate_word(font, &chunk, size, max_width, tracking_em)
                    .into_iter()
                    .enumerate()
                {
                    units.push((piece, space_before && j == 0));
                }
            } else {
                units.push((chunk, space_before || !has_existing_break));
            }
        }
    }
    if units.is_empty() {
        return Some(Vec::new());
    }

    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for (unit, space_before) in units {
        let sep = if current.is_empty() {
            ""
        } else if space_before {
            " "
        } else {
            ""
        };
        let candidate = format!("{current}{sep}{unit}");
        if text_width(font, &candidate, size, tracking_em) <= max_width {
            current = candidate;
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        if text_width(font, &unit, size, tracking_em) > max_width && !emergency {
            return None;
        }
        current = unit;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if !emergency && max_lines > 0 && lines.len() > max_lines {
        return None;
    }
    Some(lines)
}

fn clamp_lines_wordwise(
    font: &FontArc,
    mut lines: Vec<String>,
    max_width: f32,
    max_lines: usize,
    size: f32,
    tracking_em: f32,
) -> Vec<String> {
    if max_lines == 0 || lines.len() <= max_lines {
        return lines;
    }
    lines.truncate(max_lines);
    if let Some(last) = lines.last_mut() {
        let mut text = last.clone();
        loop {
            let candidate = format!("{text}…");
            if text_width(font, &candidate, size, tracking_em) <= max_width {
                *last = candidate;
                break;
            }
            if let Some(pos) = text.rfind(' ') {
                text.truncate(pos);
            } else {
                *last = truncate_to_width(font, &format!("{text}…"), size, max_width);
                break;
            }
        }
    }
    lines
}

impl Shell {
    /// Typographic bound cover with a spine strip on the left.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cover(
        &self,
        pixmap: &mut Pixmap,
        m: Metrics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        title: &str,
        author: &str,
        style: CoverStyle,
    ) {
        let _audit = crate::draw::audit_scope(x, y, w, h);
        // Covers always use the light palette, never the dark page tokens.
        let _light = crate::draw::force_light_palette();
        let spine = (w * 0.05).max(m.px(6.0));
        let pad_l = spine + w * 0.09;
        let pad_r = w * 0.08;
        let text_w = w - pad_l - pad_r;
        let (bg, spine_c, fg, sub) = match style {
            CoverStyle::Cloth => (ink::cloth(), ink::ink(), ink::paper(), ink::wash()),
            CoverStyle::Framed => (ink::paper(), ink::ink(), ink::ink(), ink::ink()),
            CoverStyle::Linen => (
                ink::linen(),
                Color::from_rgba8(58, 58, 58, 255),
                ink::ink(),
                ink::ink(),
            ),
            CoverStyle::Banded => (ink::paper(), ink::ink(), ink::ink(), ink::ink()),
            CoverStyle::Wash => (ink::wash(), ink::linen(), ink::ink(), ink::ink()),
        };
        fill_rect(pixmap, x, y, w, h, bg);
        if matches!(style, CoverStyle::Framed | CoverStyle::Banded) {
            stroke_rect(pixmap, x, y, w, h, ink::ink(), m.px(2.0));
        }
        fill_rect(pixmap, x, y, spine, h, spine_c);

        let italic = matches!(style, CoverStyle::Cloth | CoverStyle::Linen);
        let font = if italic {
            self.fonts.serif_italic.clone()
        } else {
            self.fonts.serif.clone()
        };
        let author_upper = author.to_uppercase();
        let author_pref = (w * 0.068).clamp(m.sp(13.5), m.sp(21.5));
        let author_fit = fit_wrapped_text(
            &self.fonts.sans_bold,
            &author_upper,
            text_w,
            2,
            author_pref,
            m.sp(11.0),
            0.16,
        );
        let as_ = author_fit.size;
        let author_lines = author_fit.lines;
        let author_line_h = as_ * 1.4;
        let author_span = author_line_h * author_lines.len().saturating_sub(1) as f32;

        let title_pref = (w * 0.15).clamp(m.sp(20.0), m.sp(44.0));
        let title_min = m.sp(20.0);
        let mut max_ts = title_pref;
        let title_fit = loop {
            let fitted = fit_wrapped_text(&font, title, text_w, 3, max_ts, title_min, 0.0);
            if cover_title_fits(style, h, fitted.size, fitted.lines.len(), as_, author_span)
                || fitted.size <= title_min + 0.01
            {
                break fitted;
            }
            if max_ts <= title_min + 0.01 {
                break fitted;
            }
            max_ts = (fitted.size - 1.0).max(title_min);
        };
        let ts = title_fit.size;
        let lines = title_fit.lines;
        let line_h = ts * 1.08;
        let block_h = line_h * lines.len() as f32;

        match style {
            CoverStyle::Cloth | CoverStyle::Framed => {
                if matches!(style, CoverStyle::Cloth) {
                    stroke_rect(
                        pixmap,
                        x + spine + w * 0.05,
                        y + h * 0.04,
                        w - spine - w * 0.10,
                        h * 0.92,
                        ink::linen(),
                        m.px(2.0),
                    );
                } else {
                    stroke_rect(
                        pixmap,
                        x + spine + w * 0.05,
                        y + h * 0.04,
                        w - spine - w * 0.10,
                        h * 0.92,
                        ink::ink(),
                        m.px(2.0),
                    );
                }
                let cx = x + spine + (w - spine) / 2.0;
                let mut by = y + (h - block_h) / 2.0 - h * 0.04 + ts * 0.8;
                for line in &lines {
                    draw_text_centered(pixmap, &font, line, ts, cx, by, fg);
                    by += line_h;
                }
                let rule_y = by - line_h + ts * 0.55;
                draw_hline(pixmap, cx - w * 0.08, rule_y, cx + w * 0.08, fg, m.px(2.0));
                let mut ay = rule_y + as_ * 1.9;
                for line in &author_lines {
                    let aw = self.caps_width(line, as_);
                    self.caps(pixmap, line, as_, cx - aw / 2.0, ay, sub);
                    ay += author_line_h;
                }
            }
            CoverStyle::Linen => {
                draw_hline(
                    pixmap,
                    x + pad_l,
                    y + h * 0.10,
                    x + w - pad_r,
                    ink::ink(),
                    m.px(2.0),
                );
                let mut ay = y + h - h * 0.08 - author_span;
                for line in &author_lines {
                    self.caps(pixmap, line, as_, x + pad_l, ay, sub);
                    ay += author_line_h;
                }
                let mut by = y + h - h * 0.10 - as_ * 1.8 - author_span - block_h + ts * 0.8;
                for line in &lines {
                    draw_text(pixmap, &font, line, ts, x + pad_l, by, fg);
                    by += line_h;
                }
            }
            CoverStyle::Banded => {
                fill_rect(pixmap, x + spine, y, w - spine, h * 0.34, ink::ink());
                let mut by = y + h * 0.34 + h * 0.08 + ts * 0.8;
                for line in &lines {
                    draw_text(pixmap, &font, line, ts, x + pad_l, by, fg);
                    by += line_h;
                }
                let mut ay = by - line_h + ts * 0.3 + as_ * 1.8;
                for line in &author_lines {
                    self.caps(pixmap, line, as_, x + pad_l, ay, sub);
                    ay += author_line_h;
                }
            }
            CoverStyle::Wash => {
                let mut ay = y + h * 0.08 + as_;
                for line in &author_lines {
                    self.caps(pixmap, line, as_, x + pad_l, ay, sub);
                    ay += author_line_h;
                }
                let mut by = y + h - h * 0.08 - block_h + ts * 0.8;
                for line in &lines {
                    draw_text(pixmap, &font, line, ts, x + pad_l, by, fg);
                    by += line_h;
                }
            }
        }
    }
}

/// Whether a title size and author block keep the cover furniture inside the
/// card for the given cover style.
fn cover_title_fits(
    style: CoverStyle,
    h: f32,
    ts: f32,
    title_lines: usize,
    as_: f32,
    author_span: f32,
) -> bool {
    let line_h = ts * 1.08;
    let block_h = line_h * title_lines.max(1) as f32;
    match style {
        CoverStyle::Cloth | CoverStyle::Framed => {
            let first = (h - block_h) / 2.0 - h * 0.04 + ts * 0.8;
            let last = first + line_h * title_lines.saturating_sub(1) as f32;
            let rule = last + ts * 0.55;
            let author_bottom = rule + as_ * 1.9 + author_span + as_ * 0.2;
            first - ts * 0.78 >= h * 0.04 && author_bottom <= h * 0.96
        }
        CoverStyle::Linen => {
            let by = h - h * 0.10 - as_ * 1.8 - author_span - block_h + ts * 0.8;
            by - ts * 0.78 >= h * 0.10 + ts * 0.30
        }
        CoverStyle::Banded => {
            let first = h * 0.34 + h * 0.08 + ts * 0.8;
            let last = first + line_h * title_lines.saturating_sub(1) as f32;
            let author_bottom = last + ts * 0.3 + as_ * 1.8 + author_span + as_ * 0.2;
            author_bottom <= h * 0.96
        }
        CoverStyle::Wash => {
            let author_bottom = h * 0.08 + as_ + author_span;
            let title_top = h - h * 0.08 - block_h + ts * 0.8 - ts * 0.78;
            title_top >= author_bottom + ts * 0.20
        }
    }
}

/// Accented letters offered on a long press, for the Latin languages the
/// bundled fonts cover (Nordic, Western, Central and Southern European,
/// Turkish). With `upper`, letters without a single-letter capital drop out.
pub(crate) fn accent_variants(base: char, upper: bool) -> Vec<char> {
    let set = match base {
        'a' => "àáâäæãåąā",
        'c' => "çćč",
        'd' => "ď",
        'e' => "èéêëęěē",
        'g' => "ğ",
        'i' => "ìíîïı",
        'l' => "ł",
        'n' => "ñńň",
        'o' => "òóôöõøœő",
        'r' => "ř",
        's' => "śšşß",
        't' => "ť",
        'u' => "ùúûüůűū",
        'y' => "ýÿ",
        'z' => "źżž",
        _ => "",
    };
    set.chars()
        .filter_map(|c| {
            if !upper {
                return Some(c);
            }
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) if u != c && c != 'ı' => Some(u),
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{accent_variants, fit_wrapped_text};
    use crate::draw::{measure_text, measure_tracked, FontPack};

    #[test]
    fn accent_rows_cover_nordic_and_central_european_letters() {
        assert!(accent_variants('a', false).contains(&'å'));
        assert!(accent_variants('o', false).contains(&'ö'));
        assert!(accent_variants('l', false).contains(&'ł'));
        assert!(accent_variants('z', false).contains(&'ż'));
        assert!(accent_variants('q', false).is_empty());
        let upper = accent_variants('s', true);
        assert_eq!(upper, vec!['Ś', 'Š', 'Ş'], "ß has no one-letter capital");
        assert!(!accent_variants('i', true).contains(&'I'));
    }

    #[test]
    fn long_title_word_shrinks_instead_of_splitting() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let fitted = fit_wrapped_text(&fonts.serif, "Uncontrollability", 168.0, 3, 32.4, 20.0, 0.0);
        assert_eq!(fitted.lines, vec!["Uncontrollability"]);
        assert!(fitted.size < 32.4 && fitted.size >= 20.0);
        assert!(measure_text(&fonts.serif, &fitted.lines[0], fitted.size) <= 168.0);
    }

    #[test]
    fn title_wraps_at_spaces_and_existing_hyphens_first() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let spaced = fit_wrapped_text(&fonts.serif, "Postmodern Ethics", 155.0, 3, 32.4, 20.0, 0.0);
        assert_eq!(spaced.lines, vec!["Postmodern", "Ethics"]);

        let hyphenated =
            fit_wrapped_text(&fonts.serif, "Data-Intensive", 130.0, 3, 30.0, 20.0, 0.0);
        assert_eq!(hyphenated.size, 30.0, "existing hyphen needs no shrink");
        assert_eq!(hyphenated.lines, vec!["Data-", "Intensive"]);
    }

    #[test]
    fn word_too_long_at_minimum_size_gets_a_visible_hyphen() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let fitted = fit_wrapped_text(&fonts.serif, "Uncontrollability", 50.0, 8, 20.0, 20.0, 0.0);
        assert!(fitted.lines.len() > 1);
        for (i, line) in fitted.lines.iter().enumerate() {
            assert!(measure_text(&fonts.serif, line, fitted.size) <= 50.0);
            if i + 1 < fitted.lines.len() {
                assert!(line.ends_with('-'), "missing visible hyphen: {line:?}");
            }
        }
        let joined: String = fitted
            .lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                if i + 1 < fitted.lines.len() {
                    line.strip_suffix('-').unwrap_or(line)
                } else {
                    line.as_str()
                }
            })
            .collect();
        assert_eq!(joined, "Uncontrollability");
    }

    #[test]
    fn long_author_wraps_onto_a_second_line() {
        let fonts = FontPack::load_default().expect("fonts embedded");
        let fitted = fit_wrapped_text(
            &fonts.sans_bold,
            "MICHEL EYQUEM DE MONTAIGNE",
            168.0,
            2,
            14.7,
            11.0,
            0.16,
        );
        assert_eq!(fitted.lines.len(), 2);
        assert_eq!(fitted.lines.join(" "), "MICHEL EYQUEM DE MONTAIGNE");
        for line in &fitted.lines {
            assert!(
                measure_tracked(&fonts.sans_bold, line, fitted.size, fitted.size * 0.16) <= 168.0
            );
        }
    }
}

#[cfg(test)]
mod plural_tests {
    use super::count_label;

    #[test]
    fn count_labels_use_singular_for_one_and_plural_otherwise() {
        assert_eq!(count_label(0, "book", "books"), "0 books");
        assert_eq!(count_label(1, "book", "books"), "1 book");
        assert_eq!(count_label(2, "book", "books"), "2 books");
        assert_eq!(count_label(500, "book", "books"), "500 books");
        assert_eq!(count_label(1, "passage", "passages"), "1 passage");
        assert_eq!(count_label(0, "change", "changes"), "0 changes");
    }
}
