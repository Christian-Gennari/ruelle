//! Low-level e-ink typography and vector drawing primitives (`tiny-skia` + `ab_glyph`).

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use ruelle_protocol::HighlightColour;
use std::fs;
use std::path::PathBuf;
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
            Some("/mnt/onboard/.adds/ruelle/fonts/EBGaramond12-Regular.otf".into()),
            Some("/usr/share/fonts/opentype/ebgaramond/EBGaramond12-Regular.otf".into()),
            Some("/usr/share/fonts/truetype/ebgaramond/EBGaramond12-Regular.ttf".into()),
            Some("/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf".into()),
        ];
        let sans_candidates = [
            std::env::var("RUELLE_SANS_FONT").ok(),
            Some("/mnt/onboard/.adds/ruelle/fonts/DejaVuSans.ttf".into()),
            Some("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into()),
        ];
        let sans_bold_candidates = [
            std::env::var("RUELLE_SANS_BOLD_FONT").ok(),
            Some("/mnt/onboard/.adds/ruelle/fonts/DejaVuSans-Bold.ttf".into()),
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

/// Channel-aligned e-ink color palette.
///
/// All neutral grays use equal RGB channels (`r == g == b`) so 4-bit Kaleido 3
/// color panels never split channels across quantization boundaries into
/// unintended pink or lavender casts.
pub struct Palette {
    pub ink: Color,
    pub muted: Color,
    pub hairline: Color,
    pub surface: Color,
    pub surface_tint: Color,
    pub accent: Color,
    pub danger: Color,
}

impl Palette {
    pub fn for_display(is_color: bool) -> Self {
        let ink = Color::from_rgba8(20, 20, 20, 255);
        let muted = Color::from_rgba8(102, 102, 102, 255);
        let hairline = Color::from_rgba8(204, 204, 204, 255);
        let surface = Color::from_rgba8(238, 238, 238, 255);
        let surface_tint = if is_color {
            // Cool pale slate-blue that quantizes cleanly without lavender shift.
            Color::from_rgba8(220, 234, 246, 255)
        } else {
            surface
        };
        let accent = if is_color {
            Color::from_rgba8(36, 57, 78, 255)
        } else {
            ink
        };
        let danger = if is_color {
            Color::from_rgba8(138, 44, 44, 255)
        } else {
            ink
        };
        Self {
            ink,
            muted,
            hairline,
            surface,
            surface_tint,
            accent,
            danger,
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
        Color::from_rgba8(34, 34, 34, 255)
    };
    let dot_color = if is_color {
        Color::from_rgba8(229, 169, 59, 255)
    } else {
        Color::from_rgba8(34, 34, 34, 255)
    };

    // Asymmetric `r` arch constructed directly from `brand/README.md` ellipses:
    // Outer ellipse center (522, 510) rx=232 ry=234, theta from -pi to -33.5 deg.
    // Inner ellipse center (500, 510) rx=106 ry=108, theta from -35 deg to -pi.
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

pub fn pen_swatch_color(pen: HighlightColour, is_color: bool) -> Color {
    if is_color {
        match pen {
            HighlightColour::Amber => Color::from_rgba8(245, 224, 174, 255),
            HighlightColour::Sage => Color::from_rgba8(206, 229, 209, 255),
            HighlightColour::Blue => Color::from_rgba8(204, 223, 244, 255),
            HighlightColour::Rose => Color::from_rgba8(242, 210, 216, 255),
        }
    } else {
        Color::from_rgba8(221, 221, 221, 255)
    }
}

pub fn pen_dot_color(pen: HighlightColour, is_color: bool) -> Color {
    if is_color {
        match pen {
            HighlightColour::Amber => Color::from_rgba8(214, 154, 42, 255),
            HighlightColour::Sage => Color::from_rgba8(74, 134, 86, 255),
            HighlightColour::Blue => Color::from_rgba8(62, 112, 168, 255),
            HighlightColour::Rose => Color::from_rgba8(184, 82, 98, 255),
        }
    } else {
        match pen {
            HighlightColour::Amber => Color::from_rgba8(34, 34, 34, 255),
            HighlightColour::Sage => Color::from_rgba8(85, 85, 85, 255),
            HighlightColour::Blue => Color::from_rgba8(119, 119, 119, 255),
            HighlightColour::Rose => Color::from_rgba8(51, 51, 51, 255),
        }
    }
}

pub fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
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

pub fn draw_highlight_line(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pen: HighlightColour,
    is_color: bool,
) {
    let band = pen_swatch_color(pen, is_color);
    fill_rounded_rect(pixmap, x - 4.0, y, w + 8.0, h, 4.0, band);

    if !is_color {
        let underline_y = y + h - 2.0;
        let dark = Color::from_rgba8(51, 51, 51, 255);
        match pen {
            HighlightColour::Amber => draw_hline(pixmap, x, underline_y, x + w, dark, 2.0),
            HighlightColour::Sage => {
                let mut cx = x;
                while cx < x + w {
                    draw_hline(pixmap, cx, underline_y, (cx + 10.0).min(x + w), dark, 2.0);
                    cx += 16.0;
                }
            }
            HighlightColour::Blue => {
                draw_hline(pixmap, x, underline_y - 3.0, x + w, dark, 1.5);
                draw_hline(pixmap, x, underline_y, x + w, dark, 1.5);
            }
            HighlightColour::Rose => {
                let mut cx = x;
                while cx < x + w {
                    fill_rect(pixmap, cx, underline_y - 1.5, 4.0, 3.0, dark);
                    cx += 10.0;
                }
            }
        }
    }
}

pub fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color) {
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color(color);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

pub fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: Color,
) {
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
pub fn stroke_rounded_rect(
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

pub fn draw_hline(pixmap: &mut Pixmap, x0: f32, y: f32, x1: f32, color: Color, width: f32) {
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

pub fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.552_284_8;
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

pub fn measure_text(font: &FontArc, text: &str, size: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut width = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        if let Some(p) = prev {
            width += scaled.kern(p, id);
        }
        width += scaled.h_advance(id);
        prev = Some(id);
    }
    width
}

/// Truncate `text` with a trailing ellipsis (`…`) if its measured pixel width
/// exceeds `max_width`.
pub fn truncate_to_width(font: &FontArc, text: &str, size: f32, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if measure_text(font, text, size) <= max_width {
        return text.to_string();
    }
    let ellipsis = "…";
    let ellipsis_w = measure_text(font, ellipsis, size);
    let budget = (max_width - ellipsis_w).max(0.0);
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if measure_text(font, &out, size) > budget {
            out.pop();
            break;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

pub fn wrap_text(font: &FontArc, text: &str, size: f32, max_width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if !current.is_empty() && measure_text(font, &candidate, size) > max_width {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub fn draw_text_centered(
    pixmap: &mut Pixmap,
    font: &FontArc,
    text: &str,
    size: f32,
    center_x: f32,
    baseline_y: f32,
    color: Color,
) {
    let w = measure_text(font, text, size);
    draw_text(
        pixmap,
        font,
        text,
        size,
        center_x - w / 2.0,
        baseline_y,
        color,
    );
}

pub fn draw_text(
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
    let data = pixmap.data_mut();

    let sr = (color.red() * 255.0).round();
    let sg = (color.green() * 255.0).round();
    let sb = (color.blue() * 255.0).round();
    let sa = color.alpha();

    for ch in text.chars() {
        let gid = font.glyph_id(ch);
        if let Some(p) = prev {
            cursor_x += scaled.kern(p, gid);
        }
        let glyph =
            gid.with_scale_and_position(PxScale::from(size), ab_glyph::point(cursor_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let alpha = (cov * sa).clamp(0.0, 1.0);
                if alpha <= 0.004 {
                    return;
                }
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px < 0 || py < 0 || px >= pw || py >= ph {
                    return;
                }
                let idx = ((py * pw + px) * 4) as usize;
                let inv = 1.0 - alpha;
                data[idx] = (sr * alpha + data[idx] as f32 * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                data[idx + 1] = (sg * alpha + data[idx + 1] as f32 * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                data[idx + 2] = (sb * alpha + data[idx + 2] as f32 * inv)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                data[idx + 3] = 255;
            });
        }
        cursor_x += scaled.h_advance(gid);
        prev = Some(gid);
    }
}
