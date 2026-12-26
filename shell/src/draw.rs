//! Low-level e-ink typography and vector drawing primitives (`tiny-skia` + `ab_glyph`).

use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};
use ruelle_core::layout::{
    block_base_style, font_face, inline_style_at, is_nbsp, transform_text, FontFace, GlyphMeasure,
    InlineStyle, LaidItem, RichImageBox, RichInlineImageBox, RichLayoutRequest, RichLineBox,
    RichParagraph,
};
use ruelle_core::reader::Typeface;
use ruelle_protocol::HighlightColour;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

thread_local! {
    /// Current palette for this render thread. A thread-local keeps parallel
    /// tests and multiple shells independent.
    static DARK_THEME: Cell<bool> = const { Cell::new(false) };
}

/// One drawn text run recorded by the debug-only UI audit.
///
/// Coordinates are inclusive integer pixel bounds of the inked glyphs.
#[cfg(debug_assertions)]
#[derive(Debug, Clone)]
pub struct DrawTextBox {
    pub text: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// Foreground colour as sRGB bytes.
    pub color: [u8; 3],
    /// Background colour sampled just before the text was drawn.
    pub background: [u8; 3],
    pub size: f32,
    /// Innermost component container active when the text was drawn.
    pub container: Option<(i32, i32, i32, i32)>,
    /// A later opaque fill overlaps part of this text box.
    pub clipped_by_fill: bool,
}

/// Debug-only component container scope. Text drawn inside the scope is
/// checked against this rectangle by the UI audit.
#[cfg(debug_assertions)]
pub struct AuditScope;
#[cfg(not(debug_assertions))]
pub struct AuditScope;

#[cfg(debug_assertions)]
thread_local! {
    static AUDIT_CONTAINERS: RefCell<Vec<(i32, i32, i32, i32)>> = const { RefCell::new(Vec::new()) };
}

#[cfg(debug_assertions)]
pub fn audit_scope(x: f32, y: f32, w: f32, h: f32) -> AuditScope {
    AUDIT_CONTAINERS.with(|c| {
        c.borrow_mut().push((
            x.floor() as i32,
            y.floor() as i32,
            (x + w).ceil() as i32,
            (y + h).ceil() as i32,
        ));
    });
    AuditScope
}

#[cfg(not(debug_assertions))]
pub fn audit_scope(_x: f32, _y: f32, _w: f32, _h: f32) -> AuditScope {
    AuditScope
}

#[cfg(debug_assertions)]
impl Drop for AuditScope {
    fn drop(&mut self) {
        AUDIT_CONTAINERS.with(|c| {
            c.borrow_mut().pop();
        });
    }
}

#[cfg(debug_assertions)]
#[derive(Debug, Clone, Copy)]
struct AuditFill {
    seq: u64,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

#[cfg(debug_assertions)]
struct AuditState {
    active: bool,
    seq: u64,
    texts: Vec<(u64, DrawTextBox)>,
    fills: Vec<AuditFill>,
}

#[cfg(debug_assertions)]
thread_local! {
    static TEXT_AUDIT: RefCell<AuditState> = const {
        RefCell::new(AuditState {
            active: false,
            seq: 0,
            texts: Vec::new(),
            fills: Vec::new(),
        })
    };
}

/// Start recording every text run and opaque fill for one frame. Debug builds
/// only; release builds compile the audit out entirely.
#[cfg(debug_assertions)]
pub fn begin_text_audit() {
    TEXT_AUDIT.with(|a| {
        let mut a = a.borrow_mut();
        a.active = true;
        a.seq = 0;
        a.texts.clear();
        a.fills.clear();
    });
    AUDIT_CONTAINERS.with(|c| c.borrow_mut().clear());
}

#[cfg(debug_assertions)]
fn audit_next_seq() -> Option<u64> {
    TEXT_AUDIT.with(|a| {
        let mut a = a.borrow_mut();
        if !a.active {
            return None;
        }
        let seq = a.seq;
        a.seq += 1;
        Some(seq)
    })
}

#[cfg(debug_assertions)]
fn audit_record_fill(x0: f32, y0: f32, x1: f32, y1: f32, color: Color) {
    if color.alpha() < 0.99 || x1 - x0 < 8.0 || y1 - y0 < 8.0 {
        return;
    }
    TEXT_AUDIT.with(|a| {
        let mut a = a.borrow_mut();
        if !a.active {
            return;
        }
        let seq = a.seq;
        a.seq += 1;
        a.fills.push(AuditFill {
            seq,
            x0,
            y0,
            x1,
            y1,
        });
    });
}

#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
fn audit_record_text(
    seq: u64,
    text: &str,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color: [u8; 3],
    background: [u8; 3],
    size: f32,
) {
    if text.trim().is_empty() || right <= left || bottom <= top {
        return;
    }
    let container = AUDIT_CONTAINERS.with(|c| c.borrow().last().copied());
    TEXT_AUDIT.with(|a| {
        let mut a = a.borrow_mut();
        if !a.active {
            return;
        }
        a.texts.push((
            seq,
            DrawTextBox {
                text: text.to_string(),
                left,
                top,
                right,
                bottom,
                color,
                background,
                size,
                container,
                clipped_by_fill: false,
            },
        ));
    });
}

#[cfg(debug_assertions)]
fn audit_pixel(data: &[u8], pw: i32, ph: i32, x: f32, y: f32) -> Option<[u8; 3]> {
    let px = x.round() as i32;
    let py = y.round() as i32;
    if px < 0 || py < 0 || px >= pw || py >= ph {
        return None;
    }
    let idx = ((py * pw + px) * 4) as usize;
    if idx + 2 >= data.len() {
        return None;
    }
    Some([data[idx], data[idx + 1], data[idx + 2]])
}

/// Sample the background around a text run, taking the candidate furthest in
/// RGB from the foreground so glyph pixels from an earlier synthetic-bold
/// pass do not count as background.
#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
fn audit_sample_background(
    data: &[u8],
    pw: i32,
    ph: i32,
    x: f32,
    baseline: f32,
    width: f32,
    size: f32,
    fg: [u8; 3],
) -> [u8; 3] {
    let pts = [
        (x + width * 0.5, baseline - size * 0.78),
        (x + width * 0.5, baseline + size * 0.26),
        (x + width * 0.25, baseline - size * 0.25),
        (x + width * 0.75, baseline - size * 0.25),
        (x - 2.0, baseline - size * 0.25),
        (x + width + 2.0, baseline - size * 0.25),
    ];
    let mut best = None;
    let mut best_d = -1.0f32;
    for (px, py) in pts {
        if let Some(bg) = audit_pixel(data, pw, ph, px, py) {
            let d = (bg[0] as f32 - fg[0] as f32).powi(2)
                + (bg[1] as f32 - fg[1] as f32).powi(2)
                + (bg[2] as f32 - fg[2] as f32).powi(2);
            if d > best_d {
                best_d = d;
                best = Some(bg);
            }
        }
    }
    best.unwrap_or([255, 255, 255])
}

/// Stop recording and return the visible text runs in draw order. Text fully
/// covered by a later opaque fill (for example page text under a sheet) is
/// dropped; text only partly covered is kept and flagged.
#[cfg(debug_assertions)]
pub fn take_text_audit() -> Vec<DrawTextBox> {
    TEXT_AUDIT.with(|a| {
        let mut a = a.borrow_mut();
        a.active = false;
        let fills = std::mem::take(&mut a.fills);
        let texts = std::mem::take(&mut a.texts);
        let mut out = Vec::with_capacity(texts.len());
        for (seq, mut tb) in texts {
            let later: Vec<&AuditFill> = fills.iter().filter(|f| f.seq > seq).collect();
            if later.is_empty() {
                out.push(tb);
                continue;
            }
            // Sample the box on a 6x6 grid: all covered means hidden, some
            // covered means a later fill cuts the text.
            let w = tb.right as f32 - tb.left as f32;
            let h = tb.bottom as f32 - tb.top as f32;
            let mut covered = 0usize;
            let mut total = 0usize;
            for gy in 0..6 {
                for gx in 0..6 {
                    let x = tb.left as f32 + (gx as f32 + 0.5) / 6.0 * w;
                    let y = tb.top as f32 + (gy as f32 + 0.5) / 6.0 * h;
                    total += 1;
                    if later
                        .iter()
                        .any(|f| x >= f.x0 && x <= f.x1 && y >= f.y0 && y <= f.y1)
                    {
                        covered += 1;
                    }
                }
            }
            if covered == total {
                continue;
            }
            tb.clipped_by_fill = covered > 0;
            out.push(tb);
        }
        out
    })
}

/// Set the colour palette used by every `ink::*` token on this thread.
pub fn set_dark_mode(dark: bool) {
    DARK_THEME.with(|theme| theme.set(dark));
}

pub fn dark_mode() -> bool {
    DARK_THEME.with(|theme| theme.get())
}

/// Restores the previous palette when dropped. Used to draw real covers,
/// typographic covers and the sleep screen with the light palette even in
/// dark mode.
pub struct LightPaletteGuard {
    previous: bool,
}

pub fn force_light_palette() -> LightPaletteGuard {
    let previous = dark_mode();
    set_dark_mode(false);
    LightPaletteGuard { previous }
}

impl Drop for LightPaletteGuard {
    fn drop(&mut self) {
        set_dark_mode(self.previous);
    }
}

/// Bundled typefaces (SIL Open Font License, see `shell/fonts/`):
/// Libron for default book text; Newsreader for page titles, UI text and the
/// original reading face; Hanken Grotesk for running heads, labels, numbers
/// and buttons; JetBrains Mono for code.
pub struct FontPack {
    /// Newsreader Regular (text optical size): UI text and alternative book face.
    pub serif: FontArc,
    /// Newsreader Italic: authors, notes, quiet secondary lines.
    pub serif_italic: FontArc,
    /// Newsreader Medium (display optical size): page titles.
    pub display: FontArc,
    /// Hanken Grotesk Regular: small UI text and numbers.
    pub sans: FontArc,
    /// Hanken Grotesk SemiBold: running heads, labels and buttons.
    pub sans_bold: FontArc,
    /// JetBrains Mono Regular: code blocks and inline code.
    pub mono: FontArc,
    /// Libron Regular: default book text (Nostos's reading face).
    pub libron: FontArc,
    /// Libron Italic: italic book text.
    pub libron_italic: FontArc,
    /// Libron Bold: bold book text.
    pub libron_bold: FontArc,
    /// Libron Bold Italic: bold italic book text.
    pub libron_bold_italic: FontArc,
}

const NEWSREADER_REGULAR: &[u8] = include_bytes!("../fonts/Newsreader-Regular.ttf");
const NEWSREADER_ITALIC: &[u8] = include_bytes!("../fonts/Newsreader-Italic.ttf");
const NEWSREADER_DISPLAY: &[u8] = include_bytes!("../fonts/Newsreader-DisplayMedium.ttf");
const HANKEN_REGULAR: &[u8] = include_bytes!("../fonts/HankenGrotesk-Regular.ttf");
const HANKEN_SEMIBOLD: &[u8] = include_bytes!("../fonts/HankenGrotesk-SemiBold.ttf");
const CODE_MONO: &[u8] = include_bytes!("../fonts/CodeMono-Regular.ttf");
const LIBRON_REGULAR: &[u8] = include_bytes!("../fonts/Libron-Regular.ttf");
const LIBRON_ITALIC: &[u8] = include_bytes!("../fonts/Libron-Italic.ttf");
const LIBRON_BOLD: &[u8] = include_bytes!("../fonts/Libron-Bold.ttf");
const LIBRON_BOLD_ITALIC: &[u8] = include_bytes!("../fonts/Libron-BoldItalic.ttf");

/// Fallbacks used only for glyphs the bundled Latin subsets do not cover. EB
/// Garamond (OFL) gives the serif book faces Greek; DejaVu Sans (Bitstream
/// Vera licence) covers the sans labels, and arrows, mathematics, check marks
/// and Cyrillic for every face. The primary typefaces are
/// unchanged for every glyph they contain.
const GREEK_SERIF: &[u8] = include_bytes!("../fonts/GreekFallback-Serif.otf");
const GREEK_SERIF_ITALIC: &[u8] = include_bytes!("../fonts/GreekFallback-SerifItalic.otf");
const WIDE_SANS: &[u8] = include_bytes!("../fonts/Fallback-Sans.ttf");

static GREEK_SERIF_FONT: OnceLock<FontArc> = OnceLock::new();
static GREEK_SERIF_ITALIC_FONT: OnceLock<FontArc> = OnceLock::new();
static WIDE_SANS_FONT: OnceLock<FontArc> = OnceLock::new();
/// Fallback faces of a primary face, in the order they are tried.
type FallbackFaces = [Option<&'static FontArc>; 2];
static FALLBACKS: OnceLock<Mutex<HashMap<usize, FallbackFaces>>> = OnceLock::new();

fn static_font(
    slot: &'static OnceLock<FontArc>,
    bytes: &'static [u8],
    name: &str,
) -> &'static FontArc {
    slot.get_or_init(|| embedded(bytes, name).expect("bundled fallback font is valid"))
}

fn fallback_for(font: &FontArc) -> FallbackFaces {
    let key = font.font_data().as_ptr() as usize;
    FALLBACKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|guard| guard.get(&key).copied())
        .unwrap_or_default()
}

fn register_fallback(primary: &FontArc, fallback: FallbackFaces) {
    let key = primary.font_data().as_ptr() as usize;
    if let Ok(mut guard) = FALLBACKS.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        guard.insert(key, fallback);
    }
}

impl FontPack {
    /// Load the bundled Ruelle typefaces. `RUELLE_SERIF_FONT` and
    /// `RUELLE_SANS_FONT` may point at other font files to override the book
    /// serif and the UI sans.
    pub fn load_default() -> Result<Self, String> {
        let serif = match std::env::var("RUELLE_SERIF_FONT") {
            Ok(path) if !path.is_empty() => load_font_file(&path, "serif")?,
            _ => embedded(NEWSREADER_REGULAR, "Newsreader Regular")?,
        };
        let sans = match std::env::var("RUELLE_SANS_FONT") {
            Ok(path) if !path.is_empty() => load_font_file(&path, "sans")?,
            _ => embedded(HANKEN_REGULAR, "Hanken Grotesk Regular")?,
        };
        let pack = Self {
            serif,
            serif_italic: embedded(NEWSREADER_ITALIC, "Newsreader Italic")?,
            display: embedded(NEWSREADER_DISPLAY, "Newsreader Display Medium")?,
            sans,
            sans_bold: embedded(HANKEN_SEMIBOLD, "Hanken Grotesk SemiBold")?,
            mono: embedded(CODE_MONO, "JetBrains Mono Regular")?,
            libron: embedded(LIBRON_REGULAR, "Libron Regular")?,
            libron_italic: embedded(LIBRON_ITALIC, "Libron Italic")?,
            libron_bold: embedded(LIBRON_BOLD, "Libron Bold")?,
            libron_bold_italic: embedded(LIBRON_BOLD_ITALIC, "Libron Bold Italic")?,
        };
        let greek_serif = static_font(&GREEK_SERIF_FONT, GREEK_SERIF, "Greek serif fallback");
        let greek_italic = static_font(
            &GREEK_SERIF_ITALIC_FONT,
            GREEK_SERIF_ITALIC,
            "Greek italic fallback",
        );
        let wide_sans = static_font(&WIDE_SANS_FONT, WIDE_SANS, "Wide sans fallback");
        register_fallback(&pack.serif, [Some(greek_serif), Some(wide_sans)]);
        register_fallback(&pack.serif_italic, [Some(greek_italic), Some(wide_sans)]);
        register_fallback(&pack.display, [Some(greek_serif), Some(wide_sans)]);
        register_fallback(&pack.sans, [Some(wide_sans), None]);
        // DejaVu Sans Regular is already as dark as Hanken Grotesk SemiBold.
        register_fallback(&pack.sans_bold, [Some(wide_sans), None]);
        register_fallback(&pack.mono, [Some(wide_sans), None]);
        register_fallback(&pack.libron, [Some(greek_serif), Some(wide_sans)]);
        register_fallback(&pack.libron_italic, [Some(greek_italic), Some(wide_sans)]);
        register_fallback(&pack.libron_bold, [Some(greek_serif), Some(wide_sans)]);
        register_fallback(
            &pack.libron_bold_italic,
            [Some(greek_italic), Some(wide_sans)],
        );
        Ok(pack)
    }
}

fn embedded(bytes: &'static [u8], name: &str) -> Result<FontArc, String> {
    FontArc::try_from_slice(bytes).map_err(|_| format!("bundled font {name} is invalid"))
}

fn load_font_file(path: &str, role: &str) -> Result<FontArc, String> {
    let pb = PathBuf::from(path);
    let bytes =
        fs::read(&pb).map_err(|e| format!("failed reading {role} font {}: {e}", pb.display()))?;
    FontArc::try_from_vec(bytes)
        .map_err(|_| format!("invalid {role} font data at {}", pb.display()))
}

/// Ruelle's ink-on-paper tokens. Every neutral uses equal RGB channels so
/// Kaleido 3 colour panels never quantize grays into pink or lavender casts.
/// The palette follows the thread-local theme set by the shell at the start
/// of each render: light paper `#FFF` or dark e-ink paper `#000`.
pub mod ink {
    use super::dark_mode;
    use tiny_skia::Color;

    fn gray(v: u8) -> Color {
        Color::from_rgba8(v, v, v, 255)
    }

    /// Text, rules and the full stop. Pure white on dark pages keeps the
    /// 4-bit e-ink panel at its top white level instead of one level below.
    pub fn ink() -> Color {
        gray(if dark_mode() { 255 } else { 17 })
    }
    /// Bookcloth: dark covers and the sleep screen.
    pub fn cloth() -> Color {
        gray(if dark_mode() { 30 } else { 43 })
    }
    /// Secondary text (13.9:1 on dark paper, 7.5:1 on light paper).
    pub fn muted() -> Color {
        gray(if dark_mode() { 216 } else { 68 })
    }
    /// Tertiary text: inactive tabs, numerals (9.6:1 on dark paper).
    pub fn faint() -> Color {
        gray(if dark_mode() { 184 } else { 107 })
    }
    /// Linen: mid-gray covers and pending timeline rules.
    pub fn linen() -> Color {
        gray(if dark_mode() { 152 } else { 138 })
    }
    /// Hairline rules between rows.
    pub fn rule() -> Color {
        gray(if dark_mode() { 128 } else { 153 })
    }
    /// Light hairlines and the Amber pen wash.
    pub fn wash() -> Color {
        gray(if dark_mode() { 64 } else { 217 })
    }
    /// Quiet fills: keyboard bed, note preview.
    pub fn quiet() -> Color {
        gray(if dark_mode() { 24 } else { 242 })
    }
    pub fn paper() -> Color {
        gray(if dark_mode() { 0 } else { 255 })
    }
}

/// Draw the locked Ruelle `r.` vector mark (1024-unit coordinate space from
/// `brand/README.md`). `size` is the width of the mark's 1024 tile; the glyph
/// itself occupies x 290..734, y 276..764 of that tile. With `tile`, the
/// rounded bookcloth tile is filled behind the glyph.
pub fn draw_ruelle_mark(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    size: f32,
    glyph: Color,
    dot: Color,
    tile: Option<Color>,
) {
    let scale = size / 1024.0;
    let tf = Transform::from_scale(scale, scale).post_translate(x, y);

    if let Some(tile_color) = tile {
        let mut tile_paint = Paint::default();
        tile_paint.set_color(tile_color);
        tile_paint.anti_alias = true;
        if let Some(tile_path) = rounded_rect_path(0.0, 0.0, 1024.0, 1024.0, 205.0) {
            pixmap.fill_path(&tile_path, &tile_paint, FillRule::Winding, tf, None);
        }
    }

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
        paint.set_color(glyph);
        paint.anti_alias = true;
        pixmap.fill_path(&arch, &paint, FillRule::Winding, tf, None);
    }

    // Period circle centered at (646, 676), r=88
    if let Some(dot_path) = PathBuilder::from_circle(646.0, 676.0, 88.0) {
        let mut paint = Paint::default();
        paint.set_color(dot);
        paint.anti_alias = true;
        pixmap.fill_path(&dot_path, &paint, FillRule::Winding, tf, None);
    }
}

/// Draw the glyph-only `r.` mark so that its visible bounds start at
/// (`x`, `y`) and are `height` tall (width is `height * 444 / 488`).
pub fn draw_ruelle_glyph(pixmap: &mut Pixmap, x: f32, y: f32, height: f32, color: Color) {
    let tile = height * 1024.0 / 488.0;
    let scale = tile / 1024.0;
    draw_ruelle_mark(
        pixmap,
        x - 290.0 * scale,
        y - 276.0 * scale,
        tile,
        color,
        color,
        None,
    );
}

/// Soft paper-friendly pen tint used on Kaleido 3 colour panels. In dark
/// mode the tints are deep and muted so the light ink stays readable over
/// each pen and the four pens stay distinct.
pub fn pen_tint(pen: HighlightColour) -> Color {
    if dark_mode() {
        match pen {
            HighlightColour::Amber => Color::from_rgba8(78, 62, 24, 255),
            HighlightColour::Sage => Color::from_rgba8(34, 60, 42, 255),
            HighlightColour::Blue => Color::from_rgba8(28, 50, 78, 255),
            HighlightColour::Rose => Color::from_rgba8(74, 36, 46, 255),
        }
    } else {
        match pen {
            HighlightColour::Amber => Color::from_rgba8(245, 224, 174, 255),
            HighlightColour::Sage => Color::from_rgba8(206, 229, 209, 255),
            HighlightColour::Blue => Color::from_rgba8(204, 223, 244, 255),
            HighlightColour::Rose => Color::from_rgba8(242, 210, 216, 255),
        }
    }
}

/// Anti-aliased filled dot using a small coverage mask instead of building
/// and rasterizing one vector path per dot (many dots per page on e-ink).
fn fill_dot_fast(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let x0 = (cx - r).floor() as i32;
    let x1 = (cx + r).ceil() as i32;
    let y0 = (cy - r).floor() as i32;
    let y1 = (cy + r).ceil() as i32;
    let r2 = r * r;
    let sr = (color.red() * 255.0).round();
    let sg = (color.green() * 255.0).round();
    let sb = (color.blue() * 255.0).round();
    let sa = color.alpha();
    let data = pixmap.data_mut();
    for py in y0..=y1 {
        if py < 0 || py >= ph {
            continue;
        }
        for px in x0..=x1 {
            if px < 0 || px >= pw {
                continue;
            }
            let mut hits = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let fx = px as f32 + (sx as f32 + 0.5) / 4.0;
                    let fy = py as f32 + (sy as f32 + 0.5) / 4.0;
                    let dx = fx - cx;
                    let dy = fy - cy;
                    if dx * dx + dy * dy <= r2 {
                        hits += 1;
                    }
                }
            }
            if hits == 0 {
                continue;
            }
            let alpha = (hits as f32 / 16.0 * sa).clamp(0.0, 1.0);
            let idx = ((py as u32 * pw as u32 + px as u32) * 4) as usize;
            let inv = 1.0 - alpha;
            data[idx] = (sr * alpha + data[idx] as f32 * inv).round() as u8;
            data[idx + 1] = (sg * alpha + data[idx + 1] as f32 * inv).round() as u8;
            data[idx + 2] = (sb * alpha + data[idx + 2] as f32 * inv).round() as u8;
            data[idx + 3] = 255;
        }
    }
}

/// Mark one line of highlighted text spanning `x..x+w` with its baseline at
/// `baseline` for a font of `size` px.
///
/// Monochrome panels tell the four pens apart by shape alone (spec §1):
/// Amber = gray wash, Sage = dotted underline, Blue = solid underline,
/// Rose = double underline. Colour panels use the pen's soft tint.
#[allow(clippy::too_many_arguments)]
pub fn draw_pen_mark(
    pixmap: &mut Pixmap,
    x: f32,
    baseline: f32,
    w: f32,
    size: f32,
    pen: HighlightColour,
    is_color: bool,
    stroke: f32,
) {
    if is_color {
        fill_rect(
            pixmap,
            x - stroke * 2.0,
            baseline - size * 0.80,
            w + stroke * 4.0,
            size * 1.06,
            pen_tint(pen),
        );
        return;
    }
    let under = baseline + size * 0.16;
    match pen {
        HighlightColour::Amber => fill_rect(
            pixmap,
            x - stroke * 2.0,
            baseline - size * 0.80,
            w + stroke * 4.0,
            size * 1.06,
            ink::wash(),
        ),
        HighlightColour::Sage => {
            let dot = stroke * 1.1;
            let step = dot * 3.2;
            let color = ink::ink();
            let mut cx = x + dot;
            while cx < x + w {
                fill_dot_fast(pixmap, cx, under, dot, color);
                cx += step;
            }
        }
        HighlightColour::Blue => fill_rect(pixmap, x, under - stroke, w, stroke * 2.0, ink::ink()),
        HighlightColour::Rose => {
            fill_rect(pixmap, x, under - stroke * 1.5, w, stroke, ink::ink());
            fill_rect(pixmap, x, under + stroke * 1.5, w, stroke, ink::ink());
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

pub fn stroke_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color, width: f32) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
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

/// Pixel-snapped filled rectangle. Snapping keeps rules crisp on e-ink and
/// avoids tiny-skia's anti-aliased hairline path for sub-pixel slivers.
pub fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color) {
    let (x0, y0) = (x.round(), y.round());
    let (x1, y1) = ((x + w).round(), (y + h).round());
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 || !(x0.is_finite() && y0.is_finite()) {
        return;
    }
    if let Some(rect) = tiny_skia::Rect::from_ltrb(x0, y0, x1, y1) {
        #[cfg(debug_assertions)]
        audit_record_fill(x0, y0, x1, y1, color);
        let mut paint = Paint {
            anti_alias: false,
            ..Default::default()
        };
        paint.set_color(color);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

/// Square-cornered outline drawn fully inside `x, y, w, h`.
pub fn stroke_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color, width: f32) {
    fill_rect(pixmap, x, y, w, width, color);
    fill_rect(pixmap, x, y + h - width, w, width, color);
    fill_rect(pixmap, x, y, width, h, color);
    fill_rect(pixmap, x + w - width, y, width, h, color);
}

/// Dashed outline used for suggestions that are not attached yet.
#[allow(clippy::too_many_arguments)]
pub fn stroke_rect_dashed(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: Color,
    width: f32,
    dash: f32,
) {
    let mut cx = x;
    while cx < x + w {
        let seg = dash.min(x + w - cx);
        fill_rect(pixmap, cx, y, seg, width, color);
        fill_rect(pixmap, cx, y + h - width, seg, width, color);
        cx += dash * 2.0;
    }
    let mut cy = y;
    while cy < y + h {
        let seg = dash.min(y + h - cy);
        fill_rect(pixmap, x, cy, width, seg, color);
        fill_rect(pixmap, x + w - width, cy, width, seg, color);
        cy += dash * 2.0;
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
        #[cfg(debug_assertions)]
        audit_record_fill(x, y, x + w, y + h, color);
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

/// Crisp horizontal rule `width` px thick whose top edge sits at `y`.
pub fn draw_hline(pixmap: &mut Pixmap, x0: f32, y: f32, x1: f32, color: Color, width: f32) {
    fill_rect(pixmap, x0, y, (x1 - x0).max(0.0), width.max(1.0), color);
}

/// Dotted leader (as in a book's table of contents) along `y`.
pub fn draw_dotted_hline(pixmap: &mut Pixmap, x0: f32, y: f32, x1: f32, color: Color, dot: f32) {
    let step = dot * 3.0;
    let mut cx = x0;
    while cx + dot <= x1 {
        fill_rect(pixmap, cx, y, dot, dot, color);
        cx += step;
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

/// Simple chevron (`<` when `left`, `>` otherwise) centred on `cx, cy`.
pub fn draw_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    left: bool,
    color: Color,
    width: f32,
) {
    let dx = if left { size * 0.3 } else { -size * 0.3 };
    let mut pb = PathBuilder::new();
    pb.move_to(cx + dx, cy - size * 0.5);
    pb.line_to(cx - dx, cy);
    pb.line_to(cx + dx, cy + size * 0.5);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: tiny_skia::LineCap::Square,
            line_join: tiny_skia::LineJoin::Miter,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// Crisp magnifying glass icon centred near `(cx, cy)` with lens radius `r`.
pub fn draw_search_icon(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color, width: f32) {
    let lx = cx - r * 0.22;
    let ly = cy - r * 0.22;
    stroke_circle(pixmap, lx, ly, r, color, width);
    let diag = std::f32::consts::FRAC_1_SQRT_2;
    let mut pb = PathBuilder::new();
    pb.move_to(lx + r * diag, ly + r * diag);
    pb.line_to(lx + r * 1.85 * diag, ly + r * 1.85 * diag);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: tiny_skia::LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

const MAX_METRIC_ENTRIES: usize = 16;
const KERN_SLOTS: usize = 2048;
/// Mark a glyph id that came from a fallback face rather than the primary.
const FALLBACK_GLYPH_BITS: [u16; 2] = [0x8000, 0x4000];

/// The fallback face (if any) a marked glyph id belongs to, and its plain id.
#[inline]
fn split_glyph(id: GlyphId) -> (Option<usize>, GlyphId) {
    let face = FALLBACK_GLYPH_BITS.iter().position(|bit| id.0 & bit != 0);
    let raw = face.map_or(id.0, |i| id.0 & !FALLBACK_GLYPH_BITS[i]);
    (face, GlyphId(raw))
}

struct SizeMetrics {
    advances: Vec<f32>,
    ascii_glyphs: [GlyphId; 128],
    ascii_advances: [f32; 128],
    ascii_kern: Vec<f32>,
    other_glyphs: HashMap<char, GlyphId>,
    kern: Vec<(u32, f32)>,
}

impl SizeMetrics {
    fn new(font: &FontArc, size: f32) -> Self {
        let scaled = font.as_scaled(PxScale::from(size));
        let mut ascii_glyphs = [GlyphId(0); 128];
        let mut ascii_advances = [0.0f32; 128];
        for byte in 0..128u8 {
            let id = font.glyph_id(byte as char);
            ascii_glyphs[byte as usize] = id;
            ascii_advances[byte as usize] = scaled.h_advance(id);
        }
        Self {
            advances: vec![f32::NAN; font.glyph_count()],
            ascii_glyphs,
            ascii_advances,
            ascii_kern: Vec::new(),
            other_glyphs: HashMap::new(),
            kern: vec![(u32::MAX, 0.0); KERN_SLOTS],
        }
    }
}

struct FontMetricsCache {
    entries: Vec<((usize, u32), SizeMetrics)>,
}

impl FontMetricsCache {
    fn get(&mut self, font: &FontArc, size: f32) -> &mut SizeMetrics {
        let key = (font.font_data().as_ptr() as usize, size.to_bits());
        if let Some(index) = self.entries.iter().position(|(k, _)| *k == key) {
            return &mut self.entries[index].1;
        }
        if self.entries.len() >= MAX_METRIC_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push((key, SizeMetrics::new(font, size)));
        &mut self.entries.last_mut().expect("just pushed").1
    }
}

thread_local! {
    static FONT_METRICS: RefCell<FontMetricsCache> =
        const { RefCell::new(FontMetricsCache { entries: Vec::new() }) };
}

type ScaledFallback = (&'static FontArc, ab_glyph::PxScaleFont<&'static FontArc>);

type ScaledFallbacks = [Option<ScaledFallback>; 2];

fn scaled_fallback(font: &FontArc, size: f32) -> ScaledFallbacks {
    fallback_for(font).map(|face| face.map(|f| (f, f.as_scaled(PxScale::from(size)))))
}

fn with_measurer<R>(
    font: &FontArc,
    size: f32,
    f: impl FnOnce(&mut TextMeasurer<'_, '_>) -> R,
) -> R {
    FONT_METRICS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let metrics = cache.get(font, size);
        let fallback = scaled_fallback(font, size);
        let mut measurer = TextMeasurer {
            font,
            scaled: font.as_scaled(PxScale::from(size)),
            metrics,
            fallback,
        };
        f(&mut measurer)
    })
}

/// One scaled font reused across a whole paragraph, so wrapping adds word
/// widths incrementally instead of re-measuring the line from its start for
/// every word. The floating-point operations happen in the same order as
/// before, so line breaks and pixels stay identical. Glyph lookups, advances
/// and kerning pairs are cached in a small bounded per-thread cache.
struct TextMeasurer<'a, 'b> {
    font: &'a FontArc,
    scaled: ab_glyph::PxScaleFont<&'a FontArc>,
    metrics: &'b mut SizeMetrics,
    fallback: ScaledFallbacks,
}

impl<'a, 'b> TextMeasurer<'a, 'b> {
    /// The face that holds glyph `id`, and its id in that face.
    fn face_for(&self, id: GlyphId) -> (&'a FontArc, GlyphId) {
        let (face, raw) = split_glyph(id);
        match face.and_then(|i| self.fallback[i].as_ref()) {
            Some((font, _)) => (font, raw),
            None => (self.font, raw),
        }
    }

    #[inline]
    fn glyph_id_ascii(&self, byte: u8) -> GlyphId {
        self.metrics.ascii_glyphs[byte as usize]
    }

    #[inline]
    fn ascii_glyph_and_advance(&self, byte: u8) -> (GlyphId, f32) {
        let idx = byte as usize;
        (
            self.metrics.ascii_glyphs[idx],
            self.metrics.ascii_advances[idx],
        )
    }

    #[inline]
    fn ascii_kern(&mut self, prev_byte: u8, byte: u8) -> f32 {
        if self.metrics.ascii_kern.is_empty() {
            self.metrics.ascii_kern = vec![f32::NAN; 128 * 128];
        }
        let idx = ((prev_byte as usize) << 7) | byte as usize;
        let kern = self.metrics.ascii_kern[idx];
        if kern.is_nan() {
            let first = self.metrics.ascii_glyphs[prev_byte as usize];
            let second = self.metrics.ascii_glyphs[byte as usize];
            let kern = self.scaled.kern(first, second);
            self.metrics.ascii_kern[idx] = kern;
            kern
        } else {
            kern
        }
    }

    #[inline]
    fn glyph_id(&mut self, ch: char) -> GlyphId {
        if ch.is_ascii() {
            return self.metrics.ascii_glyphs[ch as usize];
        }
        if let Some(&id) = self.metrics.other_glyphs.get(&ch) {
            return id;
        }
        let primary = self.font.glyph_id(ch);
        let id = if primary.0 == 0 && ch != '\0' {
            self.fallback
                .iter()
                .zip(FALLBACK_GLYPH_BITS)
                .find_map(|(face, bit)| {
                    let id = face.as_ref()?.0.glyph_id(ch);
                    (id.0 != 0).then_some(GlyphId(id.0 | bit))
                })
                .unwrap_or(primary)
        } else {
            primary
        };
        if self.metrics.other_glyphs.len() < 512 {
            self.metrics.other_glyphs.insert(ch, id);
        }
        id
    }

    fn h_advance(&mut self, id: GlyphId) -> f32 {
        if let (Some(face), raw) = split_glyph(id) {
            return self.fallback[face]
                .as_ref()
                .map_or(0.0, |(_, scaled)| scaled.h_advance(raw));
        }
        if let Some(slot) = self.metrics.advances.get_mut(id.0 as usize) {
            if !slot.is_nan() {
                return *slot;
            }
            let advance = self.scaled.h_advance(id);
            *slot = advance;
            advance
        } else {
            self.scaled.h_advance(id)
        }
    }

    fn kern(&mut self, first: GlyphId, second: GlyphId) -> f32 {
        let (first_face, first_raw) = split_glyph(first);
        let (second_face, second_raw) = split_glyph(second);
        if first_face.is_some() || second_face.is_some() {
            let shared = first_face.filter(|_| first_face == second_face);
            return shared
                .and_then(|i| self.fallback[i].as_ref())
                .map_or(0.0, |(_, scaled)| scaled.kern(first_raw, second_raw));
        }
        let key = ((first.0 as u32) << 16) | second.0 as u32;
        if key == u32::MAX {
            return self.scaled.kern(first, second);
        }
        let slot = ((key.wrapping_mul(0x9E37_79B1) >> 21) as usize) & (KERN_SLOTS - 1);
        let (cached_key, cached) = self.metrics.kern[slot];
        if cached_key == key {
            return cached;
        }
        let kern = self.scaled.kern(first, second);
        self.metrics.kern[slot] = (key, kern);
        kern
    }

    fn width(&mut self, text: &str) -> f32 {
        let mut width = 0.0f32;
        let mut prev = None;
        for ch in text.chars() {
            let (next, id) = self.extend(width, prev, ch);
            width = next;
            prev = Some(id);
        }
        width
    }

    #[inline]
    fn extend(&mut self, mut width: f32, prev: Option<GlyphId>, ch: char) -> (f32, GlyphId) {
        let id = self.glyph_id(ch);
        if let Some(p) = prev {
            width += self.kern(p, id);
        }
        width += self.h_advance(id);
        (width, id)
    }

    fn append_width(
        &mut self,
        mut width: f32,
        mut prev: Option<GlyphId>,
        extra: &str,
    ) -> (f32, Option<GlyphId>) {
        for ch in extra.chars() {
            let (next, id) = self.extend(width, prev, ch);
            width = next;
            prev = Some(id);
        }
        (width, prev)
    }

    fn last_glyph(&mut self, text: &str) -> Option<GlyphId> {
        text.chars().last().map(|ch| self.glyph_id(ch))
    }
}

fn measure_word(measurer: &mut TextMeasurer<'_, '_>, word: &str) -> (f32, Option<GlyphId>) {
    if word.is_ascii() {
        let bytes = word.as_bytes();
        let Some(&first) = bytes.first() else {
            return (0.0, None);
        };
        let (mut prev_id, advance) = measurer.ascii_glyph_and_advance(first);
        let mut width = 0.0f32;
        width += advance;
        let mut prev_byte = first;
        for &byte in &bytes[1..] {
            let (id, advance) = measurer.ascii_glyph_and_advance(byte);
            let kern = measurer.ascii_kern(prev_byte, byte);
            width += kern;
            width += advance;
            prev_byte = byte;
            prev_id = id;
        }
        return (width, Some(prev_id));
    }
    let mut width = 0.0f32;
    let mut prev = None;
    for ch in word.chars() {
        let id = measurer.glyph_id(ch);
        let advance = measurer.h_advance(id);
        if let Some(p) = prev {
            width += measurer.kern(p, id);
        }
        width += advance;
        prev = Some(id);
    }
    (width, prev)
}

fn measure_word_after_space(
    measurer: &mut TextMeasurer<'_, '_>,
    word: &str,
    current_width: f32,
    current_prev: Option<GlyphId>,
) -> (f32, Option<GlyphId>, f32, Option<GlyphId>) {
    let space = measurer.glyph_id_ascii(b' ');
    let space_advance = measurer.h_advance(space);
    let mut candidate_width = current_width;
    if let Some(p) = current_prev {
        candidate_width += measurer.kern(p, space);
    }
    candidate_width += space_advance;
    if word.is_ascii() {
        let bytes = word.as_bytes();
        let Some(&first) = bytes.first() else {
            return (0.0, None, candidate_width, Some(space));
        };
        let (mut prev_id, advance) = measurer.ascii_glyph_and_advance(first);
        let mut word_width = 0.0f32;
        word_width += advance;
        candidate_width += measurer.ascii_kern(b' ', first);
        candidate_width += advance;
        let mut prev_byte = first;
        for &byte in &bytes[1..] {
            let (id, advance) = measurer.ascii_glyph_and_advance(byte);
            let kern = measurer.ascii_kern(prev_byte, byte);
            word_width += kern;
            word_width += advance;
            candidate_width += kern;
            candidate_width += advance;
            prev_byte = byte;
            prev_id = id;
        }
        return (word_width, Some(prev_id), candidate_width, Some(prev_id));
    }
    let mut word_width = 0.0f32;
    let mut candidate_prev = space;
    let mut last = space;
    let mut first = true;
    for ch in word.chars() {
        let id = measurer.glyph_id(ch);
        let advance = measurer.h_advance(id);
        if first {
            word_width += advance;
            candidate_width += measurer.kern(space, id);
            candidate_width += advance;
            first = false;
        } else {
            let kern = measurer.kern(candidate_prev, id);
            word_width += kern;
            word_width += advance;
            candidate_width += kern;
            candidate_width += advance;
        }
        candidate_prev = id;
        last = id;
    }
    if word.is_empty() {
        return (0.0, None, candidate_width, Some(space));
    }
    (word_width, Some(last), candidate_width, Some(last))
}

pub fn measure_text(font: &FontArc, text: &str, size: f32) -> f32 {
    measure_tracked(font, text, size, 0.0)
}

/// Text width with `tracking` extra px after every character but the last.
pub fn measure_tracked(font: &FontArc, text: &str, size: f32, tracking: f32) -> f32 {
    with_measurer(font, size, |measurer| {
        let mut width = 0.0f32;
        let mut prev = None;
        let mut count = 0usize;
        for ch in text.chars() {
            let (next, id) = measurer.extend(width, prev, ch);
            width = next;
            prev = Some(id);
            count += 1;
        }
        width + tracking * count.saturating_sub(1) as f32
    })
}

/// Truncate `text` with a trailing ellipsis (`…`) if its measured pixel width
/// exceeds `max_width`.
pub fn truncate_to_width(font: &FontArc, text: &str, size: f32, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    with_measurer(font, size, |measurer| {
        if measurer.width(text) <= max_width {
            return text.to_string();
        }
        let ellipsis = "…";
        let ellipsis_w = measurer.width(ellipsis);
        let budget = (max_width - ellipsis_w).max(0.0);
        let mut out = String::new();
        let mut width = 0.0f32;
        let mut prev = None;
        for ch in text.chars() {
            let (next, id) = measurer.extend(width, prev, ch);
            out.push(ch);
            if next > budget {
                out.pop();
                break;
            }
            width = next;
            prev = Some(id);
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
        debug_assert!(
            out.ends_with('…'),
            "shortened text must end with an ellipsis"
        );
        out
    })
}

/// Truncate letter-spaced uppercase text with a trailing ellipsis so its
/// tracked drawn width stays inside `max_width`.
pub fn truncate_tracked_to_width(
    font: &FontArc,
    text: &str,
    size: f32,
    max_width: f32,
    tracking_em: f32,
) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let tracking = size * tracking_em;
    with_measurer(font, size, |measurer| {
        let tracked = |measurer: &mut TextMeasurer<'_, '_>, s: &str| -> f32 {
            let mut width = 0.0f32;
            let mut prev = None;
            let count = s.chars().count();
            for ch in s.chars() {
                let (next, id) = measurer.extend(width, prev, ch);
                width = next;
                prev = Some(id);
            }
            width + tracking * count.saturating_sub(1) as f32
        };
        if tracked(measurer, text) <= max_width {
            return text.to_string();
        }
        let ellipsis_w = tracked(measurer, "…");
        let budget = (max_width - ellipsis_w).max(0.0);
        let mut out = String::new();
        let mut width = 0.0f32;
        let mut prev = None;
        for (count, ch) in text.chars().enumerate() {
            let (next, id) = measurer.extend(width, prev, ch);
            out.push(ch);
            if next + tracking * count as f32 > budget {
                out.pop();
                break;
            }
            width = next;
            prev = Some(id);
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
        debug_assert!(
            out.ends_with('…'),
            "shortened tracked text must end with an ellipsis"
        );
        out
    })
}

pub fn wrap_text(font: &FontArc, text: &str, size: f32, max_width: f32) -> Vec<String> {
    with_measurer(font, size, |measurer| {
        let mut lines = Vec::new();
        let mut current = String::new();
        let mut current_width = 0.0f32;
        let mut current_prev = None;
        for word in text.split_whitespace() {
            if current.is_empty() {
                // Measure the word once; it becomes the current line.
                let (width, prev) = measure_word(measurer, word);
                if width <= max_width {
                    current.push_str(word);
                    current_width = width;
                    current_prev = prev;
                } else {
                    // A word wider than the whole line (a URL, a long identifier)
                    // is broken into pieces instead of running off the edge.
                    for piece in break_long_word(measurer, word, max_width) {
                        let piece_width = if piece == word {
                            width
                        } else {
                            measurer.width(&piece)
                        };
                        place_piece(
                            measurer,
                            &piece,
                            piece_width,
                            max_width,
                            &mut lines,
                            &mut current,
                            &mut current_width,
                            &mut current_prev,
                        );
                    }
                }
                continue;
            }
            // Measure both the word alone (for an overlong-word check and a
            // new line) and the word after the space in one pass, adding in
            // the same order as measure_text so breaks stay identical.
            let (word_width, word_prev, candidate_width, candidate_prev) =
                measure_word_after_space(measurer, word, current_width, current_prev);
            if word_width > max_width {
                for piece in break_long_word(measurer, word, max_width) {
                    let piece_width = if piece == word {
                        word_width
                    } else {
                        measurer.width(&piece)
                    };
                    place_piece(
                        measurer,
                        &piece,
                        piece_width,
                        max_width,
                        &mut lines,
                        &mut current,
                        &mut current_width,
                        &mut current_prev,
                    );
                }
            } else if candidate_width > max_width {
                lines.push(std::mem::take(&mut current));
                current.push_str(word);
                current_width = word_width;
                current_prev = word_prev;
            } else {
                current.push(' ');
                current.push_str(word);
                current_width = candidate_width;
                current_prev = candidate_prev;
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
        lines
    })
}

#[allow(clippy::too_many_arguments)]
fn place_piece(
    measurer: &mut TextMeasurer<'_, '_>,
    piece: &str,
    piece_width: f32,
    max_width: f32,
    lines: &mut Vec<String>,
    current: &mut String,
    current_width: &mut f32,
    current_prev: &mut Option<GlyphId>,
) {
    let piece_prev = measurer.last_glyph(piece);
    if current.is_empty() {
        current.push_str(piece);
        *current_width = piece_width;
        *current_prev = piece_prev;
        return;
    }
    let (candidate_width, candidate_prev) =
        measurer.append_width(*current_width, *current_prev, " ");
    let (candidate_width, candidate_prev) =
        measurer.append_width(candidate_width, candidate_prev, piece);
    if candidate_width > max_width {
        lines.push(std::mem::take(current));
        current.push_str(piece);
        *current_width = piece_width;
        *current_prev = piece_prev;
    } else {
        current.push(' ');
        current.push_str(piece);
        *current_width = candidate_width;
        *current_prev = candidate_prev;
    }
}

/// Number of lines `wrap_clamped` would return, without building the line
/// strings. Used when only a passage's height is needed.
pub fn wrap_clamped_len(
    font: &FontArc,
    text: &str,
    size: f32,
    max_width: f32,
    max_lines: usize,
) -> usize {
    with_measurer(font, size, |measurer| {
        let mut lines = 0usize;
        let mut has_current = false;
        let mut current_width = 0.0f32;
        let mut current_prev = None;
        for word in text.split_whitespace() {
            if !has_current {
                let (width, prev) = measure_word(measurer, word);
                if width <= max_width {
                    has_current = true;
                    lines += 1;
                    if max_lines > 0 && lines >= max_lines {
                        return max_lines;
                    }
                    current_width = width;
                    current_prev = prev;
                } else {
                    for piece in break_long_word(measurer, word, max_width) {
                        let piece_width = if piece == word {
                            width
                        } else {
                            measurer.width(&piece)
                        };
                        if place_piece_len(
                            measurer,
                            &piece,
                            piece_width,
                            max_width,
                            &mut has_current,
                            &mut current_width,
                            &mut current_prev,
                            &mut lines,
                            max_lines,
                        ) {
                            return max_lines;
                        }
                    }
                }
                continue;
            }
            let (word_width, word_prev, candidate_width, candidate_prev) =
                measure_word_after_space(measurer, word, current_width, current_prev);
            if word_width > max_width {
                for piece in break_long_word(measurer, word, max_width) {
                    let piece_width = if piece == word {
                        word_width
                    } else {
                        measurer.width(&piece)
                    };
                    if place_piece_len(
                        measurer,
                        &piece,
                        piece_width,
                        max_width,
                        &mut has_current,
                        &mut current_width,
                        &mut current_prev,
                        &mut lines,
                        max_lines,
                    ) {
                        return max_lines;
                    }
                }
            } else if candidate_width > max_width {
                lines += 1;
                if max_lines > 0 && lines >= max_lines {
                    return max_lines;
                }
                current_width = word_width;
                current_prev = word_prev;
            } else {
                current_width = candidate_width;
                current_prev = candidate_prev;
            }
        }
        if max_lines > 0 {
            lines.min(max_lines)
        } else {
            lines
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn place_piece_len(
    measurer: &mut TextMeasurer<'_, '_>,
    piece: &str,
    piece_width: f32,
    max_width: f32,
    has_current: &mut bool,
    current_width: &mut f32,
    current_prev: &mut Option<GlyphId>,
    lines: &mut usize,
    max_lines: usize,
) -> bool {
    let piece_prev = measurer.last_glyph(piece);
    if !*has_current {
        *has_current = true;
        *lines += 1;
        if max_lines > 0 && *lines >= max_lines {
            return true;
        }
        *current_width = piece_width;
        *current_prev = piece_prev;
        return false;
    }
    let (candidate_width, candidate_prev) =
        measurer.append_width(*current_width, *current_prev, " ");
    let (candidate_width, candidate_prev) =
        measurer.append_width(candidate_width, candidate_prev, piece);
    if candidate_width > max_width {
        *lines += 1;
        if max_lines > 0 && *lines >= max_lines {
            return true;
        }
        *current_width = piece_width;
        *current_prev = piece_prev;
    } else {
        *current_width = candidate_width;
        *current_prev = candidate_prev;
    }
    false
}

/// Split one overlong word into pieces that each fit `max_width`, preferring
/// to break after `/ - . _ ? & =` so URLs stay readable.
/// One line of an editable text, with every place the caret can stand.
pub(crate) struct EditLine {
    /// Byte range in the text, without the line break.
    pub start: usize,
    pub end: usize,
    /// Byte index and x offset of each caret position. A soft-wrapped line
    /// leaves out its end, which is the start of the next line.
    pub stops: Vec<(usize, f32)>,
}

impl EditLine {
    pub fn x_of(&self, index: usize) -> f32 {
        self.stops
            .iter()
            .take_while(|(i, _)| *i <= index)
            .last()
            .map_or(0.0, |(_, x)| *x)
    }
}

/// Wrap text that is being edited. Unlike `wrap_text` it keeps every space
/// and line break, so each character maps to one place on the screen.
pub(crate) fn wrap_edit_text(
    font: &FontArc,
    text: &str,
    size: f32,
    max_width: f32,
) -> Vec<EditLine> {
    with_measurer(font, size, |measurer| {
        let mut lines = Vec::new();
        let mut start = 0;
        let mut stops = vec![(0, 0.0f32)];
        let mut width = 0.0f32;
        let mut prev = None;
        // Place after the last space of the line.
        let mut soft = None;
        let mut i = 0;
        while let Some(ch) = text[i..].chars().next() {
            let next_i = i + ch.len_utf8();
            if ch == '\n' {
                lines.push(EditLine {
                    start,
                    end: i,
                    stops: std::mem::replace(&mut stops, vec![(next_i, 0.0)]),
                });
                (start, width, prev, soft) = (next_i, 0.0, None, None);
                i = next_i;
                continue;
            }
            let shown = if ch.is_whitespace() { ' ' } else { ch };
            let (next, id) = measurer.extend(width, prev, shown);
            if next > max_width && shown != ' ' && i > start {
                let cut = soft.unwrap_or(i);
                stops.retain(|(at, _)| *at < cut);
                lines.push(EditLine {
                    start,
                    end: cut,
                    stops: std::mem::replace(&mut stops, vec![(cut, 0.0)]),
                });
                (start, width, prev, soft) = (cut, 0.0, None, None);
                i = cut;
                continue;
            }
            width = next;
            prev = Some(id);
            if shown == ' ' {
                soft = Some(next_i);
            }
            stops.push((next_i, width));
            i = next_i;
        }
        lines.push(EditLine {
            start,
            end: text.len(),
            stops,
        });
        lines
    })
}

fn break_long_word(measurer: &mut TextMeasurer<'_, '_>, word: &str, max_width: f32) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut rest: Vec<char> = word.chars().collect();
    while !rest.is_empty() {
        let mut fit = 0;
        let mut width = 0.0f32;
        let mut prev = None;
        for (i, c) in rest.iter().enumerate() {
            let (next, id) = measurer.extend(width, prev, *c);
            if next > max_width {
                break;
            }
            width = next;
            prev = Some(id);
            fit = i + 1;
        }
        if fit == rest.len() {
            pieces.push(rest.iter().collect());
            break;
        }
        let fit = fit.max(1); // a single glyph wider than the line still advances
        let soft = rest[..fit]
            .iter()
            .rposition(|c| matches!(c, '/' | '-' | '.' | '_' | '?' | '&' | '='))
            .map(|p| p + 1)
            .filter(|&p| p * 2 >= fit);
        let cut = soft.unwrap_or(fit);
        pieces.push(rest[..cut].iter().collect());
        rest.drain(..cut);
    }
    pieces
}

/// Wrap and keep at most `max_lines`, ending the last kept line with `…` when
/// text was cut.
pub fn wrap_clamped(
    font: &FontArc,
    text: &str,
    size: f32,
    max_width: f32,
    max_lines: usize,
) -> Vec<String> {
    let mut lines = wrap_text(font, text, size, max_width);
    if lines.len() > max_lines && max_lines > 0 {
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            let with_ellipsis = format!("{last}…");
            *last = truncate_to_width(font, &with_ellipsis, size, max_width);
            if !last.ends_with('…') {
                last.push('…');
            }
        }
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
    draw_tracked(pixmap, font, text, size, start_x, baseline_y, color, 0.0);
}

/// Draw `text` with `tracking` extra px between characters (letter-spaced
/// small caps for running heads and labels).
#[allow(clippy::too_many_arguments)]
pub fn draw_tracked(
    pixmap: &mut Pixmap,
    font: &FontArc,
    text: &str,
    size: f32,
    start_x: f32,
    baseline_y: f32,
    color: Color,
    tracking: f32,
) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let sr = (color.red() * 255.0).round();
    let sg = (color.green() * 255.0).round();
    let sb = (color.blue() * 255.0).round();
    let sa = color.alpha();
    let scale = PxScale::from(size);
    let data = pixmap.data_mut();

    with_measurer(font, size, |measurer| {
        #[cfg(debug_assertions)]
        let audit_seq = audit_next_seq();
        #[cfg(debug_assertions)]
        let mut ink_bounds: Option<(i32, i32, i32, i32)> = None;
        #[cfg(debug_assertions)]
        let background = if audit_seq.is_some() {
            let approx =
                measurer.width(text) + tracking * text.chars().count().saturating_sub(1) as f32;
            audit_sample_background(
                data,
                pw,
                ph,
                start_x,
                baseline_y,
                approx,
                size,
                [sr as u8, sg as u8, sb as u8],
            )
        } else {
            [255, 255, 255]
        };
        let mut cursor_x = start_x;
        let mut prev = None;
        for ch in text.chars() {
            let gid = measurer.glyph_id(ch);
            if let Some(p) = prev {
                cursor_x += measurer.kern(p, gid) + tracking;
            }
            let (face, raw_gid) = measurer.face_for(gid);
            let glyph =
                raw_gid.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline_y));
            if let Some(outlined) = face.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                let min_x = bounds.min.x as i32;
                let min_y = bounds.min.y as i32;
                #[cfg(debug_assertions)]
                {
                    let l = bounds.min.x.floor() as i32;
                    let t = bounds.min.y.floor() as i32;
                    let r = bounds.max.x.ceil() as i32;
                    let b = bounds.max.y.ceil() as i32;
                    if r > l && b > t {
                        ink_bounds = Some(match ink_bounds {
                            Some((il, it, ir, ib)) => (il.min(l), it.min(t), ir.max(r), ib.max(b)),
                            None => (l, t, r, b),
                        });
                    }
                }
                outlined.draw(|gx, gy, cov| {
                    let alpha = if sa == 1.0 {
                        cov.clamp(0.0, 1.0)
                    } else {
                        (cov * sa).clamp(0.0, 1.0)
                    };
                    if alpha <= 0.004 {
                        return;
                    }
                    let px = min_x + gx as i32;
                    let py = min_y + gy as i32;
                    if px < 0 || py < 0 || px >= pw || py >= ph {
                        return;
                    }
                    let idx = ((py * pw + px) * 4) as usize;
                    let inv = 1.0 - alpha;
                    data[idx] = (sr * alpha + data[idx] as f32 * inv).round() as u8;
                    data[idx + 1] = (sg * alpha + data[idx + 1] as f32 * inv).round() as u8;
                    data[idx + 2] = (sb * alpha + data[idx + 2] as f32 * inv).round() as u8;
                    data[idx + 3] = 255;
                });
            }
            cursor_x += measurer.h_advance(gid);
            prev = Some(gid);
        }
        #[cfg(debug_assertions)]
        if let (Some(seq), Some((l, t, r, b))) = (audit_seq, ink_bounds) {
            audit_record_text(
                seq,
                text,
                l,
                t,
                r,
                b,
                [sr as u8, sg as u8, sb as u8],
                background,
                size,
            );
        }
    });
}

/// Decode raw PNG or JPEG image bytes (e.g. an EPUB cover) into an opaque
/// paper-composited `tiny_skia::Pixmap`. Returns `None` on unsupported or
/// malformed inputs or absurd dimensions.
pub fn decode_image_to_pixmap(bytes: &[u8]) -> Option<Pixmap> {
    decode_image_to_pixmap_with_fonts(bytes, None)
}

/// Largest image payload handed to the decoder.
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Largest image side the decoder will accept.
const MAX_IMAGE_DIM: u32 = 8000;
/// Largest source image. Its pixels are never all held at once, except for
/// the coefficients of a progressive JPEG.
const MAX_SOURCE_PIXELS: u64 = 24_000_000;
/// Largest decoded image (16 MB). More pixels than this are reduced while
/// decoding; a Kobo screen has at most 2.7 million.
const MAX_IMAGE_PIXELS: u64 = 4_000_000;

fn image_size_ok(w: u64, h: u64) -> bool {
    w > 0
        && h > 0
        && w <= u64::from(MAX_IMAGE_DIM)
        && h <= u64::from(MAX_IMAGE_DIM)
        && w * h <= MAX_SOURCE_PIXELS
}

/// Decode PNG, JPEG or simple SVG bytes. SVG text uses the bundled fonts when
/// a `FontPack` is supplied. Very large images come back at a reduced size.
pub fn decode_image_to_pixmap_with_fonts(bytes: &[u8], fonts: Option<&FontPack>) -> Option<Pixmap> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    if let Some(pm) = try_decode_svg(bytes, fonts) {
        return Some(pm);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return decode_png(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return decode_jpeg(bytes);
    }
    None
}

fn decode_png(bytes: &[u8]) -> Option<Pixmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (w, h, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    if !image_size_ok(u64::from(w), u64::from(h)) {
        return None;
    }
    let (color, _) = reader.output_color_type();
    let channels = match color {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None,
    };
    let mut out = ReducingPixmap::new(w, h)?;
    if interlaced {
        // Interlaced rows arrive out of order, so the whole frame is needed.
        if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
            return None;
        }
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).ok()?;
        for row in buf[..info.buffer_size()].chunks_exact(info.line_size) {
            out.push_row(row, channels);
        }
    } else {
        while let Some(row) = reader.next_row().ok()? {
            out.push_row(row.data(), channels);
        }
    }
    Some(out.pixmap)
}

fn decode_jpeg(bytes: &[u8]) -> Option<Pixmap> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::{JpegDecoder, JpegScale};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let (w, h) = decoder.dimensions()?;
    let pixels = w as u64 * h as u64;
    if !image_size_ok(w as u64, h as u64) {
        return None;
    }
    if pixels > MAX_IMAGE_PIXELS {
        let scale = if pixels > MAX_IMAGE_PIXELS * 4 {
            JpegScale::Quarter
        } else {
            JpegScale::Half
        };
        let options = options.jpeg_set_scale(Some(scale));
        decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
        decoder.decode_headers().ok()?;
    }
    let (w, h) = decoder.output_dimensions()?;
    let mut rgba = decoder.decode().ok()?;
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Pixmap::from_vec(rgba, tiny_skia::IntSize::from_wh(w as u32, h as u32)?)
}

/// Takes image rows from the top and keeps the mean of each `step` x `step`
/// block, so a large image never needs its full size in memory.
struct ReducingPixmap {
    pixmap: Pixmap,
    step: usize,
    src_w: usize,
    src_h: usize,
    row: usize,
    sums: Vec<[u32; 3]>,
}

impl ReducingPixmap {
    fn new(w: u32, h: u32) -> Option<Self> {
        let mut step = 1u32;
        while u64::from(w.div_ceil(step)) * u64::from(h.div_ceil(step)) > MAX_IMAGE_PIXELS {
            step += 1;
        }
        let pixmap = Pixmap::new(w.div_ceil(step), h.div_ceil(step))?;
        Some(Self {
            sums: vec![[0; 3]; pixmap.width() as usize],
            pixmap,
            step: step as usize,
            src_w: w as usize,
            src_h: h as usize,
            row: 0,
        })
    }

    fn push_row(&mut self, row: &[u8], channels: usize) {
        if self.row >= self.src_h {
            return;
        }
        let width = self.pixmap.width() as usize;
        let out_y = self.row / self.step;
        let dst = &mut self.pixmap.data_mut()[out_y * width * 4..][..width * 4];
        let dst = dst.as_chunks_mut::<4>().0;
        let opaque = |px: &[u8]| {
            let mut out = [0u8; 4];
            match *px {
                [g] => out = [g, g, g, 255],
                [g, a] => composite_over_paper(g, g, g, a, &mut out),
                [r, g, b] => out = [r, g, b, 255],
                [r, g, b, a] => composite_over_paper(r, g, b, a, &mut out),
                _ => {}
            }
            out
        };
        let pixels = row.chunks_exact(channels).take(self.src_w).map(opaque);
        self.row += 1;
        if self.step == 1 {
            for (dst, px) in dst.iter_mut().zip(pixels) {
                *dst = px;
            }
            return;
        }
        for (x, px) in pixels.enumerate() {
            let sum = &mut self.sums[x / self.step];
            for (sum, value) in sum.iter_mut().zip(px) {
                *sum += u32::from(value);
            }
        }
        let block_h = self.row - out_y * self.step;
        if block_h == self.step || self.row == self.src_h {
            for (x, (dst, sum)) in dst.iter_mut().zip(&mut self.sums).enumerate() {
                let block_w = self.step.min(self.src_w - x * self.step);
                let count = (block_w * block_h) as u32;
                let mean = |v: u32| ((v + count / 2) / count) as u8;
                *dst = [mean(sum[0]), mean(sum[1]), mean(sum[2]), 255];
                *sum = [0; 3];
            }
        }
    }
}

fn composite_over_paper(r: u8, g: u8, b: u8, a: u8, dst: &mut [u8; 4]) {
    if a == 255 {
        dst[0] = r;
        dst[1] = g;
        dst[2] = b;
        dst[3] = 255;
    } else {
        let af = a as u16;
        let inv = 255 - af;
        dst[0] = ((r as u16 * af + 255 * inv) / 255) as u8;
        dst[1] = ((g as u16 * af + 255 * inv) / 255) as u8;
        dst[2] = ((b as u16 * af + 255 * inv) / 255) as u8;
        dst[3] = 255;
    }
}

/// Draw `src` centered and aspect-fit inside `(x, y, max_w, max_h)`.
/// When `grayscale` is true (BW e-ink panels), converts pixels to Rec. 709 luminance.
/// Returns the actual drawn rectangle `(dx, dy, dw, dh)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_pixmap_fit(
    dst: &mut Pixmap,
    src: &Pixmap,
    x: f32,
    y: f32,
    max_w: f32,
    max_h: f32,
    grayscale: bool,
) -> (f32, f32, f32, f32) {
    let sw = src.width() as f32;
    let sh = src.height() as f32;
    let scale = (max_w / sw).min(max_h / sh);
    let dw = (sw * scale).round().max(1.0);
    let dh = (sh * scale).round().max(1.0);
    let dx = (x + (max_w - dw) / 2.0).round();
    let dy = (y + (max_h - dh) / 2.0).round();

    let gray_buf;
    let to_draw = if grayscale {
        let mut copy = src.clone();
        for px in copy.data_mut().as_chunks_mut::<4>().0 {
            let luma = (0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32)
                .round()
                .clamp(0.0, 255.0) as u8;
            px[0] = luma;
            px[1] = luma;
            px[2] = luma;
            px[3] = 255;
        }
        gray_buf = copy;
        &gray_buf
    } else {
        src
    };

    let paint = tiny_skia::PixmapPaint {
        opacity: 1.0,
        blend_mode: tiny_skia::BlendMode::SourceOver,
        quality: tiny_skia::FilterQuality::Bilinear,
    };
    let tf = Transform::from_scale(dw / sw, dh / sh).post_translate(dx, dy);
    dst.draw_pixmap(0, 0, to_draw.as_ref(), &paint, tf, None);
    (dx, dy, dw, dh)
}

// ---------------------------------------------------------------------------
// Rich reader layout and line drawing
// ---------------------------------------------------------------------------

struct RichMeasurer<'a> {
    cache: &'a mut FontMetricsCache,
    serif: &'a FontArc,
    serif_italic: &'a FontArc,
    serif_bold: &'a FontArc,
    sans: &'a FontArc,
    sans_bold: &'a FontArc,
    mono: &'a FontArc,
    libron: &'a FontArc,
    libron_italic: &'a FontArc,
    libron_bold: &'a FontArc,
    libron_bold_italic: &'a FontArc,
}

impl GlyphMeasure for RichMeasurer<'_> {
    fn measure(&mut self, text: &str, face: FontFace, size_px: f32) -> f32 {
        let font = match face {
            FontFace::Serif => self.serif,
            FontFace::SerifItalic => self.serif_italic,
            FontFace::SerifBold => self.serif_bold,
            FontFace::Sans => self.sans,
            FontFace::SansBold => self.sans_bold,
            FontFace::Mono => self.mono,
            FontFace::Libron => self.libron,
            FontFace::LibronItalic => self.libron_italic,
            FontFace::LibronBold => self.libron_bold,
            FontFace::LibronBoldItalic => self.libron_bold_italic,
        };
        let metrics = self.cache.get(font, size_px);
        if text.is_ascii() {
            let bytes = text.as_bytes();
            if bytes.is_empty() {
                return 0.0;
            }
            if metrics.ascii_kern.is_empty() {
                metrics.ascii_kern = vec![f32::NAN; 128 * 128];
            }
            let first = bytes[0] as usize;
            let mut width = metrics.ascii_advances[first];
            let mut prev = first;
            for &b in &bytes[1..] {
                let bi = b as usize;
                let idx = (prev << 7) | bi;
                let kern = metrics.ascii_kern[idx];
                let kern = if kern.is_nan() {
                    let scaled = font.as_scaled(PxScale::from(size_px));
                    let k = scaled.kern(metrics.ascii_glyphs[prev], metrics.ascii_glyphs[bi]);
                    metrics.ascii_kern[idx] = k;
                    k
                } else {
                    kern
                };
                width += kern + metrics.ascii_advances[bi];
                prev = bi;
            }
            return width;
        }
        let mut measurer = TextMeasurer {
            font,
            scaled: font.as_scaled(PxScale::from(size_px)),
            metrics,
            fallback: scaled_fallback(font, size_px),
        };
        let mut width = 0.0f32;
        let mut prev = None;
        for ch in text.chars() {
            let id = measurer.glyph_id(ch);
            if let Some(p) = prev {
                width += measurer.kern(p, id);
            }
            width += measurer.h_advance(id);
            prev = Some(id);
        }
        width
    }

    fn space_and_hyphen(&mut self, face: FontFace, size_px: f32) -> (f32, f32) {
        let font = match face {
            FontFace::Serif => self.serif,
            FontFace::SerifItalic => self.serif_italic,
            FontFace::SerifBold => self.serif_bold,
            FontFace::Sans => self.sans,
            FontFace::SansBold => self.sans_bold,
            FontFace::Mono => self.mono,
            FontFace::Libron => self.libron,
            FontFace::LibronItalic => self.libron_italic,
            FontFace::LibronBold => self.libron_bold,
            FontFace::LibronBoldItalic => self.libron_bold_italic,
        };
        let metrics = self.cache.get(font, size_px);
        (
            metrics.ascii_advances[b' ' as usize],
            metrics.ascii_advances[b'-' as usize],
        )
    }

    fn measure_batch(
        &mut self,
        text: &str,
        ranges: &[(usize, usize)],
        face: FontFace,
        size_px: f32,
        out: &mut [f32],
    ) {
        let font = match face {
            FontFace::Serif => self.serif,
            FontFace::SerifItalic => self.serif_italic,
            FontFace::SerifBold => self.serif_bold,
            FontFace::Sans => self.sans,
            FontFace::SansBold => self.sans_bold,
            FontFace::Mono => self.mono,
            FontFace::Libron => self.libron,
            FontFace::LibronItalic => self.libron_italic,
            FontFace::LibronBold => self.libron_bold,
            FontFace::LibronBoldItalic => self.libron_bold_italic,
        };
        let metrics = self.cache.get(font, size_px);
        if metrics.ascii_kern.is_empty() {
            metrics.ascii_kern = vec![f32::NAN; 128 * 128];
        }
        let bytes = text.as_bytes();
        let advances = metrics.ascii_advances;
        for (i, &(start, end)) in ranges.iter().enumerate() {
            let Some(slot) = out.get_mut(i) else {
                break;
            };
            let word = &bytes[start..end];
            if word.is_empty() {
                *slot = 0.0;
                continue;
            }
            let first = word[0] as usize;
            let mut width = advances[first];
            let mut prev = first;
            for &b in &word[1..] {
                let bi = b as usize;
                let idx = (prev << 7) | bi;
                let mut k = metrics.ascii_kern[idx];
                if k.is_nan() {
                    let scaled = font.as_scaled(PxScale::from(size_px));
                    k = scaled.kern(metrics.ascii_glyphs[prev], metrics.ascii_glyphs[bi]);
                    metrics.ascii_kern[idx] = k;
                }
                width += k + advances[bi];
                prev = bi;
            }
            *slot = width;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn measure_rich_range(
    request: &RichLayoutRequest<'_>,
    byte_start: usize,
    byte_end: usize,
    char_start: u32,
    serif: &FontArc,
    serif_italic: &FontArc,
    serif_bold: &FontArc,
    sans: &FontArc,
    sans_bold: &FontArc,
    mono: &FontArc,
    libron: &FontArc,
    libron_italic: &FontArc,
    libron_bold: &FontArc,
    libron_bold_italic: &FontArc,
) -> f32 {
    FONT_METRICS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut measurer = RichMeasurer {
            cache: &mut cache,
            serif,
            serif_italic,
            serif_bold,
            sans,
            sans_bold,
            mono,
            libron,
            libron_italic,
            libron_bold,
            libron_bold_italic,
        };
        ruelle_core::layout::measure_rich_range(
            request,
            byte_start,
            byte_end,
            char_start,
            &mut measurer,
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn layout_rich(
    request: &RichLayoutRequest<'_>,
    serif: &FontArc,
    serif_italic: &FontArc,
    serif_bold: &FontArc,
    sans: &FontArc,
    sans_bold: &FontArc,
    mono: &FontArc,
    libron: &FontArc,
    libron_italic: &FontArc,
    libron_bold: &FontArc,
    libron_bold_italic: &FontArc,
) -> Vec<LaidItem> {
    FONT_METRICS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut measurer = RichMeasurer {
            cache: &mut cache,
            serif,
            serif_italic,
            serif_bold,
            sans,
            sans_bold,
            mono,
            libron,
            libron_italic,
            libron_bold,
            libron_bold_italic,
        };
        ruelle_core::layout::layout_paragraph(request, &mut measurer)
    })
}

pub struct RichLineMetrics {
    /// Absolute x position for each character boundary in the line, from the
    /// line's start character through one past its end.
    pub char_x: Vec<f32>,
}

fn font_for_face(fonts: &FontPack, face: FontFace) -> &FontArc {
    match face {
        FontFace::Serif => &fonts.serif,
        FontFace::SerifItalic => &fonts.serif_italic,
        FontFace::SerifBold => &fonts.display,
        FontFace::Sans => &fonts.sans,
        FontFace::SansBold => &fonts.sans_bold,
        FontFace::Mono => &fonts.mono,
        FontFace::Libron => &fonts.libron,
        FontFace::LibronItalic => &fonts.libron_italic,
        FontFace::LibronBold => &fonts.libron_bold,
        FontFace::LibronBoldItalic => &fonts.libron_bold_italic,
    }
}

#[inline(always)]
fn for_each_display_char(ch: char, style: InlineStyle, mut f: impl FnMut(char)) {
    let needs_transform = style.contains(ruelle_core::layout::InlineStyle::SMALL_CAPS)
        || style.contains(ruelle_core::layout::InlineStyle::UPPERCASE)
        || style.contains(ruelle_core::layout::InlineStyle::LOWERCASE);
    let transform_ascii = |c: char| -> char {
        if style.contains(ruelle_core::layout::InlineStyle::SMALL_CAPS)
            || style.contains(ruelle_core::layout::InlineStyle::UPPERCASE)
        {
            c.to_ascii_uppercase()
        } else if style.contains(ruelle_core::layout::InlineStyle::LOWERCASE) {
            c.to_ascii_lowercase()
        } else {
            c
        }
    };
    if let Some(exp) = ruelle_core::layout::ligature_expansion(ch) {
        for oc in exp.chars() {
            f(if needs_transform && oc.is_ascii() {
                transform_ascii(oc)
            } else {
                oc
            });
        }
        return;
    }
    if !needs_transform {
        f(ch);
        return;
    }
    if ch.is_ascii() {
        f(transform_ascii(ch));
        return;
    }
    let single = ch.to_string();
    let transformed = transform_text(&single, style);
    for oc in transformed.chars() {
        f(oc);
    }
}

struct CachedGlyph {
    min_x: i32,
    min_y: i32,
    width: usize,
    height: usize,
    cov: Vec<f32>,
}

thread_local! {
    static GLYPH_CACHE: RefCell<HashMap<(usize, u32, u16), std::rc::Rc<CachedGlyph>>> =
        RefCell::new(HashMap::new());
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn draw_glyph_outline(
    font: &FontArc,
    gid: GlyphId,
    size: f32,
    x: f32,
    baseline: f32,
    data: &mut [u8],
    pw: i32,
    ph: i32,
    sr: f32,
    sg: f32,
    sb: f32,
    sa: f32,
) {
    let key = (font.font_data().as_ptr() as usize, size.to_bits(), gid.0);
    let cached = GLYPH_CACHE.with(|cell| cell.borrow().get(&key).cloned());
    let glyph = match cached {
        Some(g) => g,
        None => {
            let pos_glyph =
                gid.with_scale_and_position(PxScale::from(size), ab_glyph::point(0.0, 0.0));
            let Some(outlined) = font.outline_glyph(pos_glyph) else {
                return;
            };
            let bounds = outlined.px_bounds();
            let min_x = bounds.min.x as i32;
            let min_y = bounds.min.y as i32;
            let width = (bounds.max.x - bounds.min.x).round().max(0.0) as usize;
            let height = (bounds.max.y - bounds.min.y).round().max(0.0) as usize;
            if width == 0 || height == 0 {
                return;
            }
            let mut cov = vec![0.0f32; width * height];
            outlined.draw(|gx, gy, c| {
                let idx = gy as usize * width + gx as usize;
                if idx < cov.len() && c > cov[idx] {
                    cov[idx] = c;
                }
            });
            let entry = std::rc::Rc::new(CachedGlyph {
                min_x,
                min_y,
                width,
                height,
                cov,
            });
            GLYPH_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                if cache.len() >= 4096 {
                    cache.clear();
                }
                cache.insert(key, entry.clone());
            });
            entry
        }
    };
    let origin_x = x.round() as i32 + glyph.min_x;
    let origin_y = baseline.round() as i32 + glyph.min_y;
    let cov = &glyph.cov;
    for gy in 0..glyph.height {
        let py = origin_y + gy as i32;
        if py < 0 || py >= ph {
            continue;
        }
        let row = gy * glyph.width;
        for gx in 0..glyph.width {
            let c = cov[row + gx];
            if c <= 0.004 {
                continue;
            }
            let px = origin_x + gx as i32;
            if px < 0 || px >= pw {
                continue;
            }
            let alpha = if sa == 1.0 {
                c.clamp(0.0, 1.0)
            } else {
                (c * sa).clamp(0.0, 1.0)
            };
            let idx = ((py * pw + px) * 4) as usize;
            let inv = 1.0 - alpha;
            data[idx] = (sr * alpha + data[idx] as f32 * inv).round() as u8;
            data[idx + 1] = (sg * alpha + data[idx + 1] as f32 * inv).round() as u8;
            data[idx + 2] = (sb * alpha + data[idx + 2] as f32 * inv).round() as u8;
            data[idx + 3] = 255;
        }
    }
}

#[allow(clippy::too_many_lines)]
pub fn draw_rich_line(
    pixmap: &mut Pixmap,
    fonts: &FontPack,
    typeface: Typeface,
    paragraph: &RichParagraph,
    text: &str,
    line: &RichLineBox,
) -> RichLineMetrics {
    draw_rich_line_with_images(pixmap, fonts, typeface, paragraph, text, line, &[])
}

#[allow(clippy::too_many_lines)]
pub fn draw_rich_line_with_images(
    pixmap: &mut Pixmap,
    fonts: &FontPack,
    typeface: Typeface,
    paragraph: &RichParagraph,
    text: &str,
    line: &RichLineBox,
    inline_images: &[RichInlineImageBox],
) -> RichLineMetrics {
    let start_byte = (line.start_byte as usize).min(text.len());
    let end_byte = (line.end_byte as usize).min(text.len()).max(start_byte);
    let slice = &text[start_byte..end_byte];
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let color = ink::ink();
    let sr = (color.red() * 255.0).round();
    let sg = (color.green() * 255.0).round();
    let sb = (color.blue() * 255.0).round();
    let sa = color.alpha();
    #[cfg(debug_assertions)]
    let audit_seq = audit_next_seq();
    #[cfg(debug_assertions)]
    let background = if audit_seq.is_some() {
        let d = pixmap.data();
        let approx_w = slice.chars().count() as f32 * line.font_size * 0.5;
        audit_sample_background(
            d,
            pw,
            ph,
            line.x,
            line.baseline,
            approx_w,
            line.font_size,
            [sr as u8, sg as u8, sb as u8],
        )
    } else {
        [255, 255, 255]
    };
    let base_style = block_base_style(&paragraph.block);
    let total_chars = line.end_char.saturating_sub(line.start_char) as usize;
    let mut char_x: Vec<f32> = Vec::with_capacity(total_chars + 1);
    let mut cursor_x = line.x;
    let mut image_cursor = 0usize;
    let data = pixmap.data_mut();

    FONT_METRICS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut rel_char = line.start_char;
        let mut rest = slice;
        let mut byte_in_slice = 0usize;
        while !rest.is_empty() {
            let style = base_style.merge(inline_style_at(paragraph, rel_char));
            // Determine the contiguous run with the same inline style.
            let mut run_len = 0usize;
            let mut run_bytes = 0usize;
            for (b, ch) in rest.char_indices() {
                let ch_style =
                    base_style.merge(inline_style_at(paragraph, rel_char + run_len as u32));
                if ch_style != style {
                    break;
                }
                run_len += 1;
                run_bytes = b + ch.len_utf8();
            }
            let group = &rest[..run_bytes];
            let face = font_face(typeface, style);
            let font = font_for_face(fonts, face);
            let factor = ruelle_core::layout::style_size_factor(style);
            let size = (line.font_size * factor).max(1.0);
            let baseline = line.baseline
                + if style.contains(ruelle_core::layout::InlineStyle::SUPERSCRIPT) {
                    -line.font_size * 0.30
                } else if style.contains(ruelle_core::layout::InlineStyle::SUBSCRIPT) {
                    line.font_size * 0.16
                } else {
                    0.0
                };
            let synthetic_bold = style.contains(ruelle_core::layout::InlineStyle::BOLD)
                && matches!(face, FontFace::SerifItalic);
            let bold_dx = if synthetic_bold { size * 0.026 } else { 0.0 };
            let needs_transform = style.contains(ruelle_core::layout::InlineStyle::SMALL_CAPS)
                || style.contains(ruelle_core::layout::InlineStyle::UPPERCASE)
                || style.contains(ruelle_core::layout::InlineStyle::LOWERCASE);
            let metrics = cache.get(font, size);
            let scaled = font.as_scaled(PxScale::from(size));
            let mut measurer = TextMeasurer {
                font,
                scaled,
                metrics,
                fallback: scaled_fallback(font, size),
            };
            let mut prev: Option<GlyphId> = None;
            for (char_in_group, ch) in group.chars().enumerate() {
                let abs_char = rel_char + char_in_group as u32;
                while image_cursor < inline_images.len()
                    && inline_images[image_cursor].at_char <= abs_char
                {
                    let im = &inline_images[image_cursor];
                    if im.x > cursor_x {
                        cursor_x = im.x;
                    }
                    cursor_x += im.advance;
                    prev = None;
                    image_cursor += 1;
                }
                char_x.push(cursor_x);
                if ch == '\u{ad}' || ch == '\u{200b}' {
                    continue;
                }
                let extra_space_after =
                    ch == ' ' && line.extra_space > 0.0 && !is_nbsp(paragraph, abs_char);
                for_each_display_char(ch, style, |oc| {
                    let gid = measurer.glyph_id(oc);
                    if let Some(p) = prev {
                        cursor_x += measurer.kern(p, gid);
                    }
                    let (face, raw_gid) = measurer.face_for(gid);
                    draw_glyph_outline(
                        face,
                        raw_gid,
                        size,
                        cursor_x + bold_dx,
                        baseline,
                        data,
                        pw,
                        ph,
                        sr,
                        sg,
                        sb,
                        sa,
                    );
                    if synthetic_bold {
                        draw_glyph_outline(
                            face, raw_gid, size, cursor_x, baseline, data, pw, ph, sr, sg, sb, sa,
                        );
                    }
                    cursor_x += measurer.h_advance(gid);
                    if extra_space_after && oc == ' ' {
                        cursor_x += line.extra_space;
                    }
                    prev = Some(gid);
                });
            }
            let _ = needs_transform;
            rel_char += run_len as u32;
            byte_in_slice += run_bytes;
            rest = &rest[run_bytes..];
        }
        while image_cursor < inline_images.len() {
            let im = &inline_images[image_cursor];
            if im.x > cursor_x {
                cursor_x = im.x;
            }
            cursor_x += im.advance;
            image_cursor += 1;
        }
        // Synthetic hyphen at the end of a hyphenated line (not part of the
        // highlighted text or word boxes).
        char_x.push(cursor_x);
        if line.flags & ruelle_core::layout::LINE_HYPHEN != 0 {
            let face = font_face(typeface, base_style);
            let font = font_for_face(fonts, face);
            let size =
                (line.font_size * ruelle_core::layout::style_size_factor(base_style)).max(1.0);
            let metrics = cache.get(font, size);
            let mut measurer = TextMeasurer {
                font,
                scaled: font.as_scaled(PxScale::from(size)),
                metrics,
                fallback: [None, None],
            };
            let gid = measurer.glyph_id('-');
            let glyph = gid.with_scale_and_position(
                PxScale::from(size),
                ab_glyph::point(cursor_x, line.baseline),
            );
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                let min_x = bounds.min.x as i32;
                let min_y = bounds.min.y as i32;
                outlined.draw(|gx, gy, cov| {
                    let alpha = cov.clamp(0.0, 1.0);
                    if alpha <= 0.004 {
                        return;
                    }
                    let px = min_x + gx as i32;
                    let py = min_y + gy as i32;
                    if px < 0 || py < 0 || px >= pw || py >= ph {
                        return;
                    }
                    let idx = ((py * pw + px) * 4) as usize;
                    let inv = 1.0 - alpha;
                    data[idx] = (sr * alpha + data[idx] as f32 * inv).round() as u8;
                    data[idx + 1] = (sg * alpha + data[idx + 1] as f32 * inv).round() as u8;
                    data[idx + 2] = (sb * alpha + data[idx + 2] as f32 * inv).round() as u8;
                    data[idx + 3] = 255;
                });
            }
        }
        let _ = byte_in_slice;
    });
    #[cfg(debug_assertions)]
    if let Some(seq) = audit_seq {
        let x1 = char_x.last().copied().unwrap_or(line.x);
        let top = (line.baseline - line.font_size * 0.72).floor() as i32;
        let bottom = (line.baseline + line.font_size * 0.24).ceil() as i32;
        audit_record_text(
            seq,
            slice,
            line.x.floor() as i32,
            top,
            x1.ceil() as i32,
            bottom,
            [sr as u8, sg as u8, sb as u8],
            background,
            line.font_size,
        );
    }
    RichLineMetrics { char_x }
}

/// Character x positions for a rich line, used to place highlight marks
/// under the glyphs before drawing the text itself.
pub fn rich_line_positions(
    fonts: &FontPack,
    typeface: Typeface,
    paragraph: &RichParagraph,
    text: &str,
    line: &RichLineBox,
) -> RichLineMetrics {
    rich_line_positions_with_images(fonts, typeface, paragraph, text, line, &[])
}

pub fn rich_line_positions_with_images(
    fonts: &FontPack,
    typeface: Typeface,
    paragraph: &RichParagraph,
    text: &str,
    line: &RichLineBox,
    inline_images: &[RichInlineImageBox],
) -> RichLineMetrics {
    let start_byte = (line.start_byte as usize).min(text.len());
    let end_byte = (line.end_byte as usize).min(text.len()).max(start_byte);
    let slice = &text[start_byte..end_byte];
    let base_style = block_base_style(&paragraph.block);
    let total_chars = line.end_char.saturating_sub(line.start_char) as usize;
    let mut char_x: Vec<f32> = Vec::with_capacity(total_chars + 1);
    let mut cursor_x = line.x;
    let mut image_cursor = 0usize;
    FONT_METRICS.with(|cell| {
        let mut cache = cell.borrow_mut();
        let mut rel_char = line.start_char;
        let mut rest = slice;
        while !rest.is_empty() {
            let style = base_style.merge(inline_style_at(paragraph, rel_char));
            let mut run_len = 0usize;
            let mut run_bytes = 0usize;
            for (b, ch) in rest.char_indices() {
                let ch_style =
                    base_style.merge(inline_style_at(paragraph, rel_char + run_len as u32));
                if ch_style != style {
                    break;
                }
                run_len += 1;
                run_bytes = b + ch.len_utf8();
            }
            let group = &rest[..run_bytes];
            let face = font_face(typeface, style);
            let font = font_for_face(fonts, face);
            let factor = ruelle_core::layout::style_size_factor(style);
            let size = (line.font_size * factor).max(1.0);
            let needs_transform = style.contains(ruelle_core::layout::InlineStyle::SMALL_CAPS)
                || style.contains(ruelle_core::layout::InlineStyle::UPPERCASE)
                || style.contains(ruelle_core::layout::InlineStyle::LOWERCASE);
            let metrics = cache.get(font, size);
            let scaled = font.as_scaled(PxScale::from(size));
            let mut measurer = TextMeasurer {
                font,
                scaled,
                metrics,
                fallback: scaled_fallback(font, size),
            };
            let mut prev: Option<GlyphId> = None;
            for (char_in_group, ch) in group.chars().enumerate() {
                let abs_char = rel_char + char_in_group as u32;
                while image_cursor < inline_images.len()
                    && inline_images[image_cursor].at_char <= abs_char
                {
                    let im = &inline_images[image_cursor];
                    if im.x > cursor_x {
                        cursor_x = im.x;
                    }
                    cursor_x += im.advance;
                    prev = None;
                    image_cursor += 1;
                }
                char_x.push(cursor_x);
                if ch == '\u{ad}' || ch == '\u{200b}' {
                    continue;
                }
                let extra_space_after =
                    ch == ' ' && line.extra_space > 0.0 && !is_nbsp(paragraph, abs_char);
                for_each_display_char(ch, style, |oc| {
                    let gid = measurer.glyph_id(oc);
                    if let Some(p) = prev {
                        cursor_x += measurer.kern(p, gid);
                    }
                    cursor_x += measurer.h_advance(gid);
                    if extra_space_after && oc == ' ' {
                        cursor_x += line.extra_space;
                    }
                    prev = Some(gid);
                });
            }
            let _ = needs_transform;
            rel_char += run_len as u32;
            rest = &rest[run_bytes..];
        }
        while image_cursor < inline_images.len() {
            let im = &inline_images[image_cursor];
            if im.x > cursor_x {
                cursor_x = im.x;
            }
            cursor_x += im.advance;
            image_cursor += 1;
        }
    });
    char_x.push(cursor_x);
    RichLineMetrics { char_x }
}

// ---------------------------------------------------------------------------
// EPUB images (PNG/JPEG/SVG) with a small decoded-page cache
// ---------------------------------------------------------------------------

thread_local! {
    static RICH_IMAGE_CACHE: RefCell<Vec<(String, std::rc::Rc<Pixmap>)>> =
        const { RefCell::new(Vec::new()) };
}

pub fn draw_epub_image(
    pixmap: &mut Pixmap,
    doc: &ruelle_core::reader::BookDocument,
    img: &RichImageBox,
    fonts: &FontPack,
    dark: bool,
    is_color: bool,
) {
    draw_epub_image_at(
        pixmap, doc, &img.href, img.x, img.y, img.width, img.height, fonts, dark, is_color,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn draw_epub_image_at(
    pixmap: &mut Pixmap,
    doc: &ruelle_core::reader::BookDocument,
    href: &str,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    fonts: &FontPack,
    dark: bool,
    is_color: bool,
) {
    let key = format!("{}\0{}\0{}", doc.file_key, href, dark);
    let cached = RICH_IMAGE_CACHE.with(|cell| {
        let cache = cell.borrow();
        cache
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, pm)| pm.clone())
    });
    let source = match cached {
        Some(pm) => pm,
        None => {
            let Some(bytes) = ruelle_core::layout::load_image_bytes(doc, href) else {
                return;
            };
            let Some(mut pm) = decode_image_to_pixmap_with_fonts(&bytes, Some(fonts)) else {
                return;
            };
            if dark {
                for px in pm.data_mut().as_chunks_mut::<4>().0 {
                    px[0] = 255u8.saturating_sub(px[0]);
                    px[1] = 255u8.saturating_sub(px[1]);
                    px[2] = 255u8.saturating_sub(px[2]);
                }
            }
            let pm = std::rc::Rc::new(pm);
            RICH_IMAGE_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                cache.push((key, pm.clone()));
                while cache.len() > 4 {
                    cache.remove(0);
                }
            });
            pm
        }
    };
    draw_pixmap_fit(pixmap, &source, x, y, width, height, !is_color);
}

// ---------------------------------------------------------------------------
// Minimal SVG rasteriser for EPUB SVG covers / illustrations
// ---------------------------------------------------------------------------

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let n = name.as_bytes();
    let mut i = 0usize;
    while i + n.len() < bytes.len() {
        if &bytes[i..i + n.len()] == n {
            let prev_ok = i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'<');
            if prev_ok {
                let mut j = i + n.len();
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        let start = j + 1;
                        if let Some(end_rel) = tag[start..].find(quote as char) {
                            return Some(tag[start..start + end_rel].to_string());
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// Largest SVG coordinate or length accepted.
const MAX_SVG_NUMBER: f32 = 1_000_000.0;
/// Largest SVG output side (pixels).
const MAX_SVG_SIDE: f32 = 1600.0;
/// Largest SVG transform ratio accepted from viewBox units to pixels.
const MAX_SVG_SCALE: f32 = 10_000.0;
/// Most SVG elements rasterised from one file.
const MAX_SVG_ELEMENTS: usize = 20_000;
/// Most tokens accepted in one path `d` attribute.
const MAX_SVG_PATH_TOKENS: usize = 100_000;
/// Longest text label drawn from one SVG `<text>` element (bytes).
const MAX_SVG_TEXT_BYTES: usize = 4096;

fn parse_svg_num(raw: &str) -> Option<f32> {
    let t = raw.trim().trim_end_matches("px").trim();
    t.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && v.abs() <= MAX_SVG_NUMBER)
}

fn parse_svg_color(raw: &str) -> Option<Color> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "none" || s == "transparent" {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        let parse = |a: &str| u8::from_str_radix(a, 16).ok();
        return match hex.len() {
            3 => {
                let r = parse(&hex[0..1])?;
                let g = parse(&hex[1..2])?;
                let b = parse(&hex[2..3])?;
                Some(Color::from_rgba8(r * 17, g * 17, b * 17, 255))
            }
            6 => {
                let r = parse(&hex[0..2])?;
                let g = parse(&hex[2..4])?;
                let b = parse(&hex[4..6])?;
                Some(Color::from_rgba8(r, g, b, 255))
            }
            _ => None,
        };
    }
    if let Some(inner) = s.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')')) {
        let nums: Vec<u8> = inner
            .split(',')
            .filter_map(|p| p.trim().parse::<u8>().ok())
            .collect();
        if nums.len() == 3 {
            return Some(Color::from_rgba8(nums[0], nums[1], nums[2], 255));
        }
    }
    match s.as_str() {
        "black" => Some(Color::BLACK),
        "white" => Some(Color::WHITE),
        "gray" | "grey" => Some(Color::from_rgba8(128, 128, 128, 255)),
        _ => None,
    }
}

fn svg_circle_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<tiny_skia::Path> {
    if rx <= 0.0 || ry <= 0.0 {
        return None;
    }
    let mut pb = PathBuilder::new();
    let steps = 40;
    for i in 0..=steps {
        let t = std::f32::consts::TAU * i as f32 / steps as f32;
        let x = cx + rx * t.cos();
        let y = cy + ry * t.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish()
}

fn svg_rect_path(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(x, y);
    pb.line_to(x + w, y);
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
    pb.close();
    pb.finish()
}

fn svg_path_data(d: &str) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    let mut tokens = d
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .peekable();
    let mut cmd = ' ';
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut started = false;
    let mut seen = 0usize;
    while let Some(tok) = tokens.next() {
        seen += 1;
        if seen > MAX_SVG_PATH_TOKENS {
            return None;
        }
        if tok.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            cmd = tok.chars().next().unwrap();
            if cmd == 'Z' || cmd == 'z' {
                pb.close();
                continue;
            }
        }
        let num = |t: Option<&str>| t.and_then(parse_svg_num);
        match cmd {
            'M' | 'm' => {
                let x = num(Some(tok))?;
                let y = num(tokens.next())?;
                let (nx, ny) = if cmd == 'm' && started {
                    (cx + x, cy + y)
                } else {
                    (x, y)
                };
                pb.move_to(nx, ny);
                cx = nx;
                cy = ny;
                started = true;
                cmd = if cmd == 'm' { 'l' } else { 'L' };
            }
            'L' | 'l' => {
                let x = num(Some(tok))?;
                let y = num(tokens.next())?;
                let (nx, ny) = if cmd == 'l' { (cx + x, cy + y) } else { (x, y) };
                pb.line_to(nx, ny);
                cx = nx;
                cy = ny;
            }
            'H' | 'h' => {
                let x = num(Some(tok))?;
                let nx = if cmd == 'h' { cx + x } else { x };
                pb.line_to(nx, cy);
                cx = nx;
            }
            'V' | 'v' => {
                let y = num(Some(tok))?;
                let ny = if cmd == 'v' { cy + y } else { y };
                pb.line_to(cx, ny);
                cy = ny;
            }
            _ => return None,
        }
    }
    pb.finish()
}

fn draw_svg_paint(
    pm: &mut Pixmap,
    path: &tiny_skia::Path,
    fill: Option<Color>,
    stroke: Option<Color>,
    stroke_width: f32,
) {
    if let Some(color) = fill {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pm.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    if let Some(color) = stroke {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: stroke_width.max(0.5),
            ..Stroke::default()
        };
        pm.stroke_path(path, &paint, &stroke, Transform::identity(), None);
    }
}

fn try_decode_svg(bytes: &[u8], fonts: Option<&FontPack>) -> Option<Pixmap> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    if !head.contains("<svg") && !head.contains("<?xml") {
        return None;
    }
    let text = String::from_utf8_lossy(bytes);
    if !text.to_ascii_lowercase().contains("<svg") {
        return None;
    }
    let svg_tag_start = text.find("<svg")?;
    let svg_tag_end = text[svg_tag_start..].find('>').map(|i| svg_tag_start + i)?;
    let root_tag = &text[svg_tag_start..=svg_tag_end];
    let vb: Option<(f32, f32, f32, f32)> = xml_attr(root_tag, "viewBox")
        .or_else(|| xml_attr(root_tag, "viewbox"))
        .and_then(|v| {
            let nums: Vec<f32> = v
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter_map(|n| n.parse().ok())
                .filter(|v: &f32| v.is_finite() && v.abs() <= MAX_SVG_NUMBER)
                .collect();
            if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                Some((nums[0], nums[1], nums[2], nums[3]))
            } else {
                None
            }
        });
    let (vbx, vby, vbw, vbh) = vb.unwrap_or((0.0, 0.0, 600.0, 900.0));
    let w = xml_attr(root_tag, "width")
        .and_then(|s| parse_svg_num(&s))
        .filter(|v| *v > 0.0)
        .unwrap_or(vbw);
    let h = xml_attr(root_tag, "height")
        .and_then(|s| parse_svg_num(&s))
        .filter(|v| *v > 0.0)
        .unwrap_or(vbh);
    let max_dim = w.max(h);
    let scale = if max_dim > MAX_SVG_SIDE {
        MAX_SVG_SIDE / max_dim
    } else {
        1.0
    };
    let out_w = (w * scale).round().clamp(1.0, MAX_SVG_SIDE) as u32;
    let out_h = (h * scale).round().clamp(1.0, MAX_SVG_SIDE) as u32;
    let mut pm = Pixmap::new(out_w, out_h)?;
    pm.fill(Color::WHITE);
    let sx = out_w as f32 / vbw;
    let sy = out_h as f32 / vbh;
    if !sx.is_finite()
        || !sy.is_finite()
        || sx <= 0.0
        || sy <= 0.0
        || sx > MAX_SVG_SCALE
        || sy > MAX_SVG_SCALE
    {
        return None;
    }
    let tx = |x: f32| (x - vbx) * sx;
    let ty = |y: f32| (y - vby) * sy;

    let mut i = svg_tag_end + 1;
    let lower = text.to_ascii_lowercase();
    let mut elements = 0usize;
    let mut has_text_close = true;
    while let Some(rel_start) = lower[i..].find('<') {
        let start = i + rel_start;
        let Some(rel_end) = text[start..].find('>') else {
            break;
        };
        let end = start + rel_end;
        let tag_content = text[start + 1..end].trim();
        i = end + 1;
        elements += 1;
        if elements > MAX_SVG_ELEMENTS {
            break;
        }
        if tag_content.is_empty() || tag_content.starts_with('!') || tag_content.starts_with('?') {
            continue;
        }
        if let Some(rest) = tag_content.strip_prefix('/') {
            let _ = rest;
            continue;
        }
        let self_close = tag_content.ends_with('/');
        let tag = tag_content.trim_end_matches('/').trim();
        let name_end = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
        let name = tag[..name_end].to_ascii_lowercase();
        let attrs = &tag[name_end..];
        let style_attrs = xml_attr(attrs, "style").unwrap_or_default();
        let get_attr = |key: &str| -> Option<String> {
            xml_attr(attrs, key).or_else(|| xml_attr(&style_attrs, key))
        };
        let fill = get_attr("fill").and_then(|v| parse_svg_color(&v));
        let stroke = get_attr("stroke").and_then(|v| parse_svg_color(&v));
        let stroke_width = get_attr("stroke-width")
            .and_then(|v| parse_svg_num(&v))
            .unwrap_or(1.0)
            * sx;
        let path = match name.as_str() {
            "rect" => {
                let x = get_attr("x").and_then(|v| parse_svg_num(&v)).unwrap_or(0.0);
                let y = get_attr("y").and_then(|v| parse_svg_num(&v)).unwrap_or(0.0);
                let rw = get_attr("width")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let rh = get_attr("height")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                svg_rect_path(tx(x), ty(y), rw * sx, rh * sy)
            }
            "circle" => {
                let cx = get_attr("cx")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let cy = get_attr("cy")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let r = get_attr("r").and_then(|v| parse_svg_num(&v)).unwrap_or(0.0);
                svg_circle_path(tx(cx), ty(cy), r * sx, r * sy)
            }
            "ellipse" => {
                let cx = get_attr("cx")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let cy = get_attr("cy")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let rx = get_attr("rx")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let ry = get_attr("ry")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                svg_circle_path(tx(cx), ty(cy), rx * sx, ry * sy)
            }
            "line" => {
                let x1 = get_attr("x1")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let y1 = get_attr("y1")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let x2 = get_attr("x2")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let y2 = get_attr("y2")
                    .and_then(|v| parse_svg_num(&v))
                    .unwrap_or(0.0);
                let mut pb = PathBuilder::new();
                pb.move_to(tx(x1), ty(y1));
                pb.line_to(tx(x2), ty(y2));
                pb.finish()
            }
            "polygon" | "polyline" => get_attr("points").and_then(|pts| {
                let nums: Vec<f32> = pts
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter_map(|n| n.parse().ok())
                    .collect();
                let mut pb = PathBuilder::new();
                let mut k = 0;
                let len = nums.len().min(200);
                while k + 1 < len {
                    let x = tx(nums[k]);
                    let y = ty(nums[k + 1]);
                    if k == 0 {
                        pb.move_to(x, y);
                    } else {
                        pb.line_to(x, y);
                    }
                    k += 2;
                }
                if name == "polygon" {
                    pb.close();
                }
                pb.finish()
            }),
            "path" => get_attr("d").and_then(|d| svg_path_data(&d)),
            "text" => {
                if !self_close && has_text_close {
                    if let Some(close_rel) = lower[i..].find("</text>") {
                        let content_start = i;
                        let content_end = i + close_rel;
                        let content = text[content_start..content_end].trim();
                        if let Some(fonts) = fonts {
                            if !content.is_empty() && content.len() <= MAX_SVG_TEXT_BYTES {
                                let x =
                                    get_attr("x").and_then(|v| parse_svg_num(&v)).unwrap_or(0.0);
                                let y =
                                    get_attr("y").and_then(|v| parse_svg_num(&v)).unwrap_or(0.0);
                                let fs = get_attr("font-size")
                                    .and_then(|v| parse_svg_num(&v))
                                    .unwrap_or(16.0)
                                    * sy;
                                let family = get_attr("font-family").unwrap_or_default();
                                let font = if family.to_ascii_lowercase().contains("sans") {
                                    &fonts.sans
                                } else {
                                    &fonts.serif
                                };
                                let color = fill.unwrap_or(Color::BLACK);
                                let anchor = get_attr("text-anchor").unwrap_or_default();
                                let px = tx(x);
                                let py = ty(y);
                                if anchor == "middle" {
                                    draw_text_centered(&mut pm, font, content, fs, px, py, color);
                                } else {
                                    draw_text(&mut pm, font, content, fs, px, py, color);
                                }
                            }
                        }
                        i = content_end + "</text>".len();
                    } else {
                        has_text_close = false;
                    }
                }
                continue;
            }
            _ => None,
        };
        if let Some(path) = path {
            draw_svg_paint(&mut pm, &path, fill, stroke, stroke_width);
        }
    }
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_svg_cover_rasterizes_shapes_and_text() {
        let fonts = FontPack::load_default().unwrap();
        let svg = br##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="120" height="180" viewBox="0 0 120 180"><rect x="0" y="0" width="120" height="180" fill="#2f4858"/><circle cx="60" cy="60" r="30" fill="#f6f1e7"/><text x="60" y="130" font-size="20" text-anchor="middle" fill="#ffffff">Reading</text></svg>"##;
        let pm = decode_image_to_pixmap_with_fonts(svg, Some(&fonts)).expect("svg decodes");
        assert_eq!(pm.width(), 120);
        assert_eq!(pm.height(), 180);
        let data = pm.data();
        let pixel = |x: u32, y: u32| {
            let i = ((y * 120 + x) * 4) as usize;
            (data[i], data[i + 1], data[i + 2])
        };
        assert_eq!(pixel(2, 2), (0x2f, 0x48, 0x58));
        assert_eq!(pixel(60, 60), (0xf6, 0xf1, 0xe7));
        assert!(data
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 200 && px[1] > 200 && px[2] > 200));
    }

    fn channel(color: Color) -> u8 {
        let r = (color.red() * 255.0).round() as u8;
        let g = (color.green() * 255.0).round() as u8;
        let b = (color.blue() * 255.0).round() as u8;
        assert_eq!((r, g, b), (r, r, r), "mono tokens must have equal RGB");
        r
    }

    fn luminance(c: u8) -> f32 {
        let s = c as f32 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }

    fn contrast(a: u8, b: u8) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn dark_palette_is_neutral_and_readable() {
        let previous = dark_mode();
        set_dark_mode(false);
        assert_eq!(channel(ink::paper()), 255);
        set_dark_mode(true);
        assert_eq!(channel(ink::paper()), 0);
        assert_eq!(channel(ink::ink()), 255);
        assert_eq!(channel(ink::muted()), 216);
        assert_eq!(channel(ink::faint()), 184);
        assert_eq!(channel(ink::linen()), 152);
        assert_eq!(channel(ink::rule()), 128);
        assert_eq!(channel(ink::wash()), 64);
        assert_eq!(channel(ink::quiet()), 24);
        set_dark_mode(previous);
    }

    #[test]
    fn dark_primary_text_is_full_white_on_black() {
        let previous = dark_mode();
        set_dark_mode(true);
        let paper = channel(ink::paper());
        let ink_channel = channel(ink::ink());
        let ratio = contrast(ink_channel, paper);
        set_dark_mode(previous);
        assert_eq!(ink_channel, 255);
        assert!(ratio >= 20.0, "dark ink contrast {ratio}");
    }

    #[test]
    fn dark_muted_text_contrast_is_at_least_seven_to_one() {
        let previous = dark_mode();
        set_dark_mode(true);
        let paper = channel(ink::paper());
        let muted = channel(ink::muted());
        let ratio = contrast(muted, paper);
        set_dark_mode(previous);
        assert!(ratio >= 7.0, "contrast {ratio}");
    }

    #[test]
    fn dark_kaleido_pen_tints_stay_distinct_and_readable() {
        let previous = dark_mode();
        set_dark_mode(true);
        let mut tints = Vec::new();
        for pen in HighlightColour::ALL {
            let tint = pen_tint(pen);
            let luma = (0.2126 * tint.red() + 0.7152 * tint.green() + 0.0722 * tint.blue()) * 255.0;
            assert!(luma < 90.0, "dark tint too bright: {luma}");
            tints.push((tint.red(), tint.green(), tint.blue()));
        }
        set_dark_mode(previous);
        for i in 0..tints.len() {
            for j in (i + 1)..tints.len() {
                assert_ne!(tints[i], tints[j], "pens {i} and {j} share a tint");
            }
        }
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    #[test]
    fn greek_text_uses_the_fallback_and_draws_ink() {
        let fonts = FontPack::load_default().expect("fonts");
        for font in [
            &fonts.serif,
            &fonts.serif_italic,
            &fonts.display,
            &fonts.sans,
            &fonts.sans_bold,
            &fonts.libron,
            &fonts.libron_italic,
            &fonts.libron_bold,
            &fonts.libron_bold_italic,
        ] {
            assert!(fallback_for(font)[0].is_some(), "missing fallback face");
        }
        let mut pixmap = Pixmap::new(400, 100).expect("pixmap");
        pixmap.fill(Color::WHITE);
        draw_text(
            &mut pixmap,
            &fonts.serif,
            "Η Νέμεση — Ångström — Größe",
            36.0,
            12.0,
            64.0,
            Color::BLACK,
        );
        let ink_pixels = pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 160)
            .count();
        assert!(ink_pixels > 500, "greek text drew {ink_pixels} ink pixels");
        assert!(measure_text(&fonts.serif, "Ελληνικά", 36.0) > 120.0);
    }

    #[test]
    fn symbols_and_cyrillic_have_glyphs_in_every_face() {
        let fonts = FontPack::load_default().expect("fonts");
        for font in [
            &fonts.serif,
            &fonts.serif_italic,
            &fonts.display,
            &fonts.sans,
            &fonts.sans_bold,
            &fonts.mono,
            &fonts.libron,
            &fonts.libron_italic,
            &fonts.libron_bold,
            &fonts.libron_bold_italic,
        ] {
            with_measurer(font, 36.0, |m| {
                for ch in "←↩→⇒✓✗∑≈∞⅓⅔☐■Жюṣ".chars() {
                    assert_ne!(m.glyph_id(ch).0, 0, "no glyph for {ch}");
                }
            });
        }
    }
}
