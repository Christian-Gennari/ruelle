//! Rich EPUB layout: block and inline styles, image placement, language-aware
//! hyphenation, justified line breaking, and a versioned pagination cache.
//!
//! The public structures here are deliberately independent from the renderer.
//! `core` decides line breaks and page positions with a `GlyphMeasure` supplied
//! by the shell; the shell draws the cached line boxes without re-measuring
//! each glyph. Paragraph character offsets always refer to
//! `Chapter::paragraphs`, so saved highlights and reading positions stay valid.

pub mod parse;

use crate::hyphenation::{self, Language};
use crate::reader::{
    epub_page_locator_offset, BookDocument, LineMeasure, PageFrame, PageParagraph, RenderedPage,
    Typeface, TypographySettings,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Bumped whenever pagination or the cached line layout changes its meaning.
/// Saved reading positions written with an older layout are migrated by
/// re-paginating the old layout and matching the same words in the new pages.
pub const PAGINATION_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    Left,
    Center,
    Right,
    #[default]
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlockKind {
    #[default]
    Body,
    Heading(u8),
    Quote,
    ListItem {
        ordered: bool,
        depth: u8,
        number: u16,
        marker: bool,
    },
    Verse,
    Pre,
    TableRow {
        header: bool,
    },
    Footnote,
    Caption,
    DefTerm,
    DefDesc,
}

pub const BLOCK_BOLD: u16 = 1 << 0;
pub const BLOCK_ITALIC: u16 = 1 << 1;
pub const BLOCK_CODE: u16 = 1 << 2;
pub const BLOCK_KEEP_WITH_NEXT: u16 = 1 << 3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockStyle {
    pub kind: BlockKind,
    pub align: Align,
    pub flags: u16,
    pub font_scale: f32,
    pub indent_left_em: f32,
    pub indent_right_em: f32,
    pub indent_first_em: f32,
    pub space_before_em: f32,
    pub space_after_em: f32,
}

impl Default for BlockStyle {
    fn default() -> Self {
        Self {
            kind: BlockKind::Body,
            align: Align::Justify,
            flags: 0,
            font_scale: 1.0,
            indent_left_em: 0.0,
            indent_right_em: 0.0,
            indent_first_em: 0.0,
            space_before_em: 0.0,
            space_after_em: 0.52,
        }
    }
}

impl BlockStyle {
    pub fn bold(&self) -> bool {
        self.flags & BLOCK_BOLD != 0
    }
    pub fn italic(&self) -> bool {
        self.flags & BLOCK_ITALIC != 0
    }
    pub fn code(&self) -> bool {
        self.flags & BLOCK_CODE != 0
    }
    pub fn keep_with_next(&self) -> bool {
        self.flags & BLOCK_KEEP_WITH_NEXT != 0
    }
    /// Text of the list marker, when this paragraph starts a list item.
    pub fn marker_text(&self) -> Option<String> {
        match self.kind {
            BlockKind::ListItem {
                ordered,
                number,
                marker: true,
                ..
            } => Some(if ordered {
                format!("{number}.")
            } else {
                "•".to_string()
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InlineStyle(pub u16);

impl InlineStyle {
    pub const NONE: Self = Self(0);
    pub const BOLD: Self = Self(1 << 0);
    pub const ITALIC: Self = Self(1 << 1);
    pub const SMALL_CAPS: Self = Self(1 << 2);
    pub const SUPERSCRIPT: Self = Self(1 << 3);
    pub const SUBSCRIPT: Self = Self(1 << 4);
    pub const CODE: Self = Self(1 << 5);
    pub const UPPERCASE: Self = Self(1 << 6);
    pub const LOWERCASE: Self = Self(1 << 7);

    pub fn bits(self) -> u16 {
        self.0
    }
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub fn merge(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub fn is_none(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for InlineStyle {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineSpan {
    pub start: u32,
    pub end: u32,
    pub style: InlineStyle,
}

#[derive(Debug, Clone)]
pub struct InlineImage {
    pub at_char: u32,
    pub href: Box<str>,
    pub alt: Box<str>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub enum Decoration {
    Image {
        href: Box<str>,
        alt: Box<str>,
        width: u32,
        height: u32,
    },
    SectionBreak,
}

#[derive(Debug, Clone, Default)]
pub struct ParaExtra {
    pub spans: Box<[InlineSpan]>,
    pub nbsp: Box<[u32]>,
    pub soft_breaks: Box<[u32]>,
    pub inline_images: Box<[InlineImage]>,
    pub before: Box<[Decoration]>,
    pub forced_breaks: Box<[u32]>,
}

#[derive(Debug, Clone, Default)]
pub struct RichParagraph {
    pub block: BlockStyle,
    pub extra: Option<Box<ParaExtra>>,
}

impl RichParagraph {
    pub fn spans(&self) -> &[InlineSpan] {
        self.extra.as_deref().map(|e| &e.spans[..]).unwrap_or(&[])
    }
    pub fn nbsp(&self) -> &[u32] {
        self.extra.as_deref().map(|e| &e.nbsp[..]).unwrap_or(&[])
    }
    pub fn soft_breaks(&self) -> &[u32] {
        self.extra
            .as_deref()
            .map(|e| &e.soft_breaks[..])
            .unwrap_or(&[])
    }
    pub fn inline_images(&self) -> &[InlineImage] {
        self.extra
            .as_deref()
            .map(|e| &e.inline_images[..])
            .unwrap_or(&[])
    }
    pub fn before(&self) -> &[Decoration] {
        self.extra.as_deref().map(|e| &e.before[..]).unwrap_or(&[])
    }
    pub fn forced_breaks(&self) -> &[u32] {
        self.extra
            .as_deref()
            .map(|e| &e.forced_breaks[..])
            .unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Default)]
pub struct RichChapter {
    pub paragraphs: Vec<RichParagraph>,
    pub trailing: Box<[Decoration]>,
    pub language: Option<Language>,
}

#[derive(Debug, Clone, Default)]
pub struct RichDocument {
    pub chapters: Vec<RichChapter>,
    pub images: HashMap<String, (u32, u32)>,
    pub source_path: Option<PathBuf>,
    pub language: Option<Language>,
    pub cover_href: Option<String>,
}

impl RichDocument {
    pub fn chapter_language(&self, chapter: usize) -> Option<Language> {
        self.chapters
            .get(chapter)
            .and_then(|c| c.language)
            .or(self.language)
    }
}

// ---------------------------------------------------------------------------
// Versioned pagination cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutKey {
    version: u32,
    width: u32,
    height: u32,
    font_px: u32,
    line_height: u32,
    margin: u32,
    typeface: u8,
    first_baseline: u32,
    last_baseline: u32,
    paragraph_gap: u32,
}

impl LayoutKey {
    fn new(width: u32, height: u32, typo: &TypographySettings, frame: PageFrame) -> Self {
        Self {
            version: PAGINATION_VERSION,
            width,
            height,
            font_px: typo.font_size_px.to_bits(),
            line_height: typo.line_height.to_bits(),
            margin: typo.margin_px,
            typeface: match typo.typeface {
                Typeface::Serif => 0,
                Typeface::Sans => 1,
            },
            first_baseline: frame.first_baseline.to_bits(),
            last_baseline: frame.last_baseline.to_bits(),
            paragraph_gap: frame.paragraph_gap.to_bits(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RichPageLayout {
    pub units: Vec<RichUnit>,
}

#[derive(Debug, Clone)]
pub enum RichUnit {
    Line(RichLineBox),
    Image(RichImageBox),
    Rule(RichRuleBox),
}

#[derive(Debug, Clone)]
pub struct RichLineBox {
    pub paragraph_index: u32,
    pub start_char: u32,
    pub end_char: u32,
    pub start_byte: u32,
    pub end_byte: u32,
    pub x: f32,
    pub baseline: f32,
    pub width: f32,
    pub extra_space: f32,
    pub font_size: f32,
    pub flags: u8,
}

pub const LINE_HYPHEN: u8 = 1 << 0;
pub const LINE_PARAGRAPH_END: u8 = 1 << 1;
pub const LINE_FIRST: u8 = 1 << 2;

#[derive(Debug, Clone)]
pub struct RichImageBox {
    pub href: Box<str>,
    pub alt: Box<str>,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone)]
pub struct RichRuleBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

struct RichEntry {
    doc: Arc<RichDocument>,
    layout: Option<(LayoutKey, Arc<Vec<RichPageLayout>>)>,
}

#[derive(Default)]
struct Registry {
    entries: HashMap<String, RichEntry>,
    order: Vec<String>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

/// Attach rich parse metadata to the document whose SHA-256 is `hash`.
pub fn register_rich_document(hash: &str, doc: RichDocument) {
    if hash.is_empty() {
        return;
    }
    let Ok(mut reg) = registry().lock() else {
        return;
    };
    if !reg.entries.contains_key(hash) {
        reg.order.push(hash.to_string());
    }
    reg.entries.insert(
        hash.to_string(),
        RichEntry {
            doc: Arc::new(doc),
            layout: None,
        },
    );
    while reg.order.len() > 6 {
        let old = reg.order.remove(0);
        reg.entries.remove(&old);
    }
}

/// Rich metadata for a parsed EPUB, if it has one.
pub fn rich_document(doc: &BookDocument) -> Option<Arc<RichDocument>> {
    if doc.file_sha256.is_empty() {
        return None;
    }
    let reg = registry().lock().ok()?;
    reg.entries.get(&doc.file_sha256).map(|e| e.doc.clone())
}

fn store_layout(doc: &BookDocument, key: LayoutKey, pages: Arc<Vec<RichPageLayout>>) {
    if doc.file_sha256.is_empty() || pages.is_empty() {
        return;
    }
    let Ok(mut reg) = registry().lock() else {
        return;
    };
    if let Some(entry) = reg.entries.get_mut(&doc.file_sha256) {
        entry.layout = Some((key, pages));
    }
}

/// Cached rich page layouts matching the current viewport and typography.
pub fn rich_pages_for(
    doc: &BookDocument,
    width: u32,
    height: u32,
    typo: &TypographySettings,
    frame: PageFrame,
) -> Option<(Arc<RichDocument>, Arc<Vec<RichPageLayout>>)> {
    if doc.file_sha256.is_empty() {
        return None;
    }
    let key = LayoutKey::new(width, height, typo, frame);
    let reg = registry().lock().ok()?;
    let entry = reg.entries.get(&doc.file_sha256)?;
    let (stored_key, pages) = entry.layout.as_ref()?;
    if *stored_key != key {
        return None;
    }
    Some((entry.doc.clone(), pages.clone()))
}

/// Drop any cached layout for a document without dropping its rich parse data.
pub fn invalidate_layout(doc: &BookDocument) {
    if doc.file_sha256.is_empty() {
        return;
    }
    if let Ok(mut reg) = registry().lock() {
        if let Some(entry) = reg.entries.get_mut(&doc.file_sha256) {
            entry.layout = None;
        }
    }
}

/// Image bytes for a resource href stored inside the rich document's EPUB.
pub fn load_image_bytes(doc: &BookDocument, href: &str) -> Option<Vec<u8>> {
    let rich = rich_document(doc)?;
    let path = rich.source_path.as_ref()?;
    let file = std::fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let name = href.trim_start_matches('/');
    let mut entry = archive.by_name(name).ok()?;
    if entry.size() == 0 || entry.size() > 16 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

use std::io::Read as _;

// ---------------------------------------------------------------------------
// Line breaking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFace {
    Serif,
    SerifItalic,
    SerifBold,
    Sans,
    SansBold,
}

pub trait GlyphMeasure {
    fn measure(&mut self, text: &str, face: FontFace, size_px: f32) -> f32;
    /// Measure several ASCII ranges of `text` with one font lookup. The
    /// default keeps simple test measurers working; the shell batches words.
    /// Space and hyphen advances in one lookup (same face and size).
    fn space_and_hyphen(&mut self, face: FontFace, size_px: f32) -> (f32, f32) {
        (
            self.measure(" ", face, size_px),
            self.measure("-", face, size_px),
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
        for (i, &(s, e)) in ranges.iter().enumerate() {
            if let Some(slot) = out.get_mut(i) {
                *slot = self.measure(&text[s..e], face, size_px);
            }
        }
    }
}

#[derive(Clone)]
pub struct RichLayoutRequest<'a> {
    pub text: &'a str,
    pub paragraph: &'a RichParagraph,
    pub max_w: f32,
    pub font_size: f32,
    pub typeface: Typeface,
    pub language: Option<Language>,
}

#[derive(Debug, Clone)]
pub struct LaidLine {
    pub start_char: u32,
    pub end_char: u32,
    pub start_byte: usize,
    pub end_byte: usize,
    pub x_offset: f32,
    pub width: f32,
    pub extra_space: f32,
    pub hyphenated: bool,
    pub first_line: bool,
}

#[derive(Debug, Clone)]
pub enum LaidItem {
    Line(LaidLine),
    Image { index: u32, at_char: u32 },
}

pub fn block_base_style(block: &BlockStyle) -> InlineStyle {
    let mut s = InlineStyle::NONE;
    if block.bold() {
        s = s | InlineStyle::BOLD;
    }
    if block.italic() {
        s = s | InlineStyle::ITALIC;
    }
    if block.code() {
        s = s | InlineStyle::CODE;
    }
    s
}

pub fn font_face(typeface: Typeface, style: InlineStyle) -> FontFace {
    if style.contains(InlineStyle::CODE) {
        return if style.contains(InlineStyle::BOLD) {
            FontFace::SansBold
        } else {
            FontFace::Sans
        };
    }
    match (
        typeface,
        style.contains(InlineStyle::ITALIC),
        style.contains(InlineStyle::BOLD),
    ) {
        (Typeface::Serif, true, _) => FontFace::SerifItalic,
        (Typeface::Serif, false, true) => FontFace::SerifBold,
        (Typeface::Serif, false, false) => FontFace::Serif,
        (Typeface::Sans, _, true) => FontFace::SansBold,
        (Typeface::Sans, _, false) => FontFace::Sans,
    }
}

pub fn style_size_factor(style: InlineStyle) -> f32 {
    if style.contains(InlineStyle::SUPERSCRIPT) || style.contains(InlineStyle::SUBSCRIPT) {
        0.72
    } else if style.contains(InlineStyle::SMALL_CAPS) {
        0.84
    } else if style.contains(InlineStyle::CODE) {
        0.95
    } else {
        1.0
    }
}

pub fn transform_text<'a>(text: &'a str, style: InlineStyle) -> Cow<'a, str> {
    if style.contains(InlineStyle::SMALL_CAPS) || style.contains(InlineStyle::UPPERCASE) {
        Cow::Owned(text.to_uppercase())
    } else if style.contains(InlineStyle::LOWERCASE) {
        Cow::Owned(text.to_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

/// Expand a Unicode presentation ligature to its ASCII letters for fonts
/// that only cover the base alphabet. Paragraph text keeps the original char
/// so anchors and search offsets stay stable.
pub fn ligature_expansion(ch: char) -> Option<&'static str> {
    Some(match ch {
        '\u{fb00}' => "ff",
        '\u{fb01}' => "fi",
        '\u{fb02}' => "fl",
        '\u{fb03}' => "ffi",
        '\u{fb04}' => "ffl",
        '\u{fb05}' | '\u{fb06}' => "st",
        '\u{0132}' => "IJ",
        '\u{0133}' => "ij",
        _ => return None,
    })
}

pub fn has_ligature(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(|c| ligature_expansion(c).is_some())
}

pub fn expand_ligatures(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| ligature_expansion(c).is_some()) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if let Some(exp) = ligature_expansion(ch) {
            out.push_str(exp);
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

pub fn inline_style_at(para: &RichParagraph, char_index: u32) -> InlineStyle {
    let spans = para.spans();
    if spans.is_empty() {
        return InlineStyle::NONE;
    }
    let mut style = InlineStyle::NONE;
    for span in spans {
        if span.start <= char_index && char_index < span.end {
            style = style.merge(span.style);
        }
    }
    style
}

fn spans_overlap(spans: &[InlineSpan], start: u32, end: u32) -> bool {
    if spans.is_empty() || start >= end {
        return false;
    }
    spans.iter().any(|s| s.start < end && s.end > start)
}

pub fn is_nbsp(para: &RichParagraph, char_index: u32) -> bool {
    para.nbsp().binary_search(&char_index).is_ok()
}

#[allow(clippy::too_many_arguments)]
fn measure_styled_range(
    measure: &mut dyn GlyphMeasure,
    text: &str,
    byte_start: usize,
    byte_end: usize,
    char_start: u32,
    para: &RichParagraph,
    base_style: InlineStyle,
    typeface: Typeface,
    base_size: f32,
) -> f32 {
    if byte_start >= byte_end {
        return 0.0;
    }
    let slice = &text[byte_start..byte_end];
    let char_end = char_start + slice.chars().count() as u32;
    let no_transform = !base_style.contains(InlineStyle::SMALL_CAPS)
        && !base_style.contains(InlineStyle::UPPERCASE)
        && !base_style.contains(InlineStyle::LOWERCASE);
    let spans = para.spans();
    if no_transform
        && !spans_overlap(spans, char_start, char_end)
        && !slice.contains('\u{ad}')
        && !has_ligature(slice)
    {
        let face = font_face(typeface, base_style);
        return measure.measure(slice, face, base_size * style_size_factor(base_style));
    }
    let mut width = 0.0f32;
    let mut group_start = byte_start;
    let mut group_chars = char_start;
    let mut group_style = base_style.merge(inline_style_at(para, char_start));
    let mut group_has_visible = false;
    let mut char_pos = char_start;
    for (rel_byte, ch) in slice.char_indices() {
        let abs_byte = byte_start + rel_byte;
        if ch == '\u{ad}' || ch == '\u{200b}' {
            if group_has_visible {
                let w = measure_group(
                    measure,
                    &text[group_start..abs_byte],
                    group_style,
                    typeface,
                    base_size,
                );
                width += w;
                group_has_visible = false;
            }
            char_pos += 1;
            group_start = abs_byte + ch.len_utf8();
            group_chars = char_pos;
            continue;
        }
        let style = base_style.merge(inline_style_at(para, char_pos));
        if style != group_style || !group_has_visible {
            if group_has_visible {
                let w = measure_group(
                    measure,
                    &text[group_start..abs_byte],
                    group_style,
                    typeface,
                    base_size,
                );
                width += w;
            }
            group_start = abs_byte;
            group_chars = char_pos;
            group_style = style;
            group_has_visible = true;
        }
        let _ = group_chars;
        char_pos += 1;
    }
    if group_has_visible && group_start < byte_end {
        width += measure_group(
            measure,
            &text[group_start..byte_end],
            group_style,
            typeface,
            base_size,
        );
    }
    width
}

fn measure_group(
    measure: &mut dyn GlyphMeasure,
    text: &str,
    style: InlineStyle,
    typeface: Typeface,
    base_size: f32,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let face = font_face(typeface, style);
    let size = base_size * style_size_factor(style);
    let expanded = expand_ligatures(text);
    let transformed = transform_text(expanded.as_ref(), style);
    measure.measure(transformed.as_ref(), face, size)
}

fn byte_of_char_in_slice(text: &str, base_byte: usize, base_char: u32, target_char: u32) -> usize {
    if target_char <= base_char {
        return base_byte;
    }
    let slice = &text[base_byte..];
    if slice.is_ascii() {
        let delta = (target_char - base_char) as usize;
        return base_byte + delta.min(slice.len());
    }
    for (count, (b, _)) in slice.char_indices().enumerate() {
        if base_char + count as u32 >= target_char {
            return base_byte + b;
        }
    }
    text.len()
}

fn is_breakable_space(ch: char, char_index: u32, para: &RichParagraph) -> bool {
    if ch == ' ' {
        return !is_nbsp(para, char_index);
    }
    ch.is_whitespace()
}

#[derive(Clone, Copy)]
struct BreakCand {
    at: u32,
    resume: u32,
    synthetic: bool,
}

fn push_cand(cands: &mut [BreakCand; 16], n: &mut usize, at: u32, resume: u32, synthetic: bool) {
    if *n < cands.len() {
        cands[*n] = BreakCand {
            at,
            resume,
            synthetic,
        };
        *n += 1;
    }
}

#[derive(Clone, Copy)]
struct Word {
    byte_start: usize,
    byte_end: usize,
    char_start: u32,
    char_end: u32,
    width: f32,
    width_known: bool,
}

impl Word {
    fn char_len(&self) -> u32 {
        self.char_end - self.char_start
    }
    fn slice<'a>(&self, text: &'a str) -> &'a str {
        &text[self.byte_start..self.byte_end]
    }
}

struct LineState {
    has_content: bool,
    start_char: u32,
    end_char: u32,
    start_byte: usize,
    end_byte: usize,
    width: f32,
    spaces: u32,
    hyphenated: bool,
    first_line: bool,
}

impl LineState {
    fn new(first_line: bool) -> Self {
        Self {
            has_content: false,
            start_char: 0,
            end_char: 0,
            start_byte: 0,
            end_byte: 0,
            width: 0.0,
            spaces: 0,
            hyphenated: false,
            first_line,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_line(
    line: LineState,
    align: Align,
    full_avail: f32,
    left_indent: f32,
    first_indent: f32,
    justifiable: bool,
    space_w: f32,
    space_count_limit: f32,
    items: &mut Vec<LaidItem>,
) -> bool {
    let line_offset = left_indent + if line.first_line { first_indent } else { 0.0 };
    let avail = (full_avail - if line.first_line { first_indent } else { 0.0 }).max(1.0);
    let mut extra_space = 0.0f32;
    if align == Align::Justify && justifiable && line.spaces > 0 && line.has_content {
        let extra_total = avail - line.width;
        if extra_total > 0.01 && extra_total <= line.spaces as f32 * space_w * space_count_limit {
            extra_space = extra_total / line.spaces as f32;
        }
    }
    let align_shift = match align {
        Align::Center => ((avail - line.width) / 2.0).max(0.0),
        Align::Right => (avail - line.width).max(0.0),
        _ => 0.0,
    };
    let x_offset = (line_offset + align_shift).max(0.0);
    items.push(LaidItem::Line(LaidLine {
        start_char: line.start_char,
        end_char: line.end_char,
        start_byte: line.start_byte,
        end_byte: line.end_byte,
        x_offset,
        width: line.width,
        extra_space,
        hyphenated: line.hyphenated,
        first_line: line.first_line,
    }));
    true
}

#[derive(Clone, Copy, Default)]
struct HyphenCand {
    at: u16,
    width: f32,
}

#[derive(Clone, Copy)]
struct HyphenCandList {
    cands: [HyphenCand; 12],
    n: u8,
}

impl HyphenCandList {
    const EMPTY: Self = Self {
        cands: [HyphenCand { at: 0, width: 0.0 }; 12],
        n: 0,
    };
}

struct HyphenEntry {
    word: Box<str>,
    face: u8,
    size: u32,
    lang: u8,
    list: HyphenCandList,
}

#[derive(Default)]
struct HyphenCache {
    map: HashMap<u64, Vec<HyphenEntry>>,
}

thread_local! {
    static HYPHEN_CACHE: std::cell::RefCell<HyphenCache> =
        std::cell::RefCell::new(HyphenCache::default());
}

fn face_key(face: FontFace) -> u8 {
    match face {
        FontFace::Serif => 0,
        FontFace::SerifItalic => 1,
        FontFace::SerifBold => 2,
        FontFace::Sans => 3,
        FontFace::SansBold => 4,
    }
}

fn lang_key(lang: Language) -> u8 {
    match lang {
        Language::English => 0,
        Language::German => 1,
        Language::French => 2,
        Language::Swedish => 3,
        Language::Greek => 4,
    }
}

#[allow(clippy::too_many_arguments)]
fn cached_pattern_candidates(
    measure: &mut dyn GlyphMeasure,
    text: &str,
    word_start: usize,
    word_end: usize,
    base_face: FontFace,
    base_styled_size: f32,
    hyphen_w: f32,
    lang: Language,
) -> HyphenCandList {
    let wslice = &text[word_start..word_end];
    let face = face_key(base_face);
    let size = base_styled_size.to_bits();
    let lk = lang_key(lang);
    let mut hash = 14695981039346656037u64;
    for &b in wslice.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    hash ^= (face as u64) << 40;
    hash ^= (lk as u64) << 48;
    hash ^= size as u64;
    let hash = hash.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let cached = HYPHEN_CACHE.with(|cell| {
        let cache = cell.borrow();
        cache.map.get(&hash).and_then(|bucket| {
            bucket
                .iter()
                .find(|e| {
                    e.face == face
                        && e.size == size
                        && e.lang == lk
                        && e.word.as_bytes() == wslice.as_bytes()
                })
                .map(|e| e.list)
        })
    });
    if let Some(list) = cached {
        return list;
    }
    let mut list = HyphenCandList::EMPTY;
    let wb = wslice.as_bytes();
    let core_start = wb.iter().position(|b| b.is_ascii_alphabetic());
    let core_end = wb.iter().rposition(|b| b.is_ascii_alphabetic());
    if let (Some(cs), Some(ce)) = (core_start, core_end) {
        if ce >= cs + 4 {
            let core = &wslice[cs..=ce];
            if core.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\'') {
                for rel in hyphenation::break_offsets(core, lang) {
                    let prefix_chars = cs + rel;
                    if prefix_chars >= 2
                        && prefix_chars + 2 <= wslice.len()
                        && (list.n as usize) < list.cands.len()
                    {
                        let prefix_w = measure.measure(
                            &text[word_start..word_start + prefix_chars],
                            base_face,
                            base_styled_size,
                        );
                        list.cands[list.n as usize] = HyphenCand {
                            at: prefix_chars as u16,
                            width: prefix_w + hyphen_w,
                        };
                        list.n += 1;
                    }
                }
            }
        }
    }
    HYPHEN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.map.len() >= 4096 {
            cache.map.clear();
        }
        let bucket = cache.map.entry(hash).or_default();
        if bucket.len() < 8 {
            bucket.push(HyphenEntry {
                word: wslice.into(),
                face,
                size,
                lang: lk,
                list,
            });
        }
    });
    list
}

#[derive(Clone, Copy)]
struct PlainWord {
    start: usize,
    end: usize,
    width: f32,
}

#[derive(Default)]
struct PlainScratch {
    words: Vec<PlainWord>,
    ranges: Vec<(usize, usize)>,
    widths: Vec<f32>,
}

thread_local! {
    static PLAIN_SCRATCH: std::cell::RefCell<PlainScratch> =
        const { std::cell::RefCell::new(PlainScratch { words: Vec::new(), ranges: Vec::new(), widths: Vec::new() }) };
}

#[allow(clippy::too_many_arguments)]
fn layout_plain_ascii(
    text: &str,
    block: &BlockStyle,
    base_style: InlineStyle,
    base_face: FontFace,
    base_size: f32,
    base_styled_size: f32,
    space_w: f32,
    hyphen_w: f32,
    max_w: f32,
    align: Align,
    justify: bool,
    lang: Option<Language>,
    measure: &mut dyn GlyphMeasure,
) -> Vec<LaidItem> {
    let left_indent = block.indent_left_em * base_size;
    let right_indent = block.indent_right_em * base_size;
    let first_indent = block.indent_first_em * base_size;
    let full_avail = (max_w - left_indent - right_indent).max(20.0);
    let space_stretch_limit = 0.85f32;
    let bytes = text.as_bytes();

    PLAIN_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let scratch = &mut *scratch;
        scratch.words.clear();
        scratch.ranges.clear();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i].is_ascii_whitespace() {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            scratch.words.push(PlainWord {
                start,
                end: i,
                width: 0.0,
            });
            scratch.ranges.push((start, i));
        }
        let total = scratch.words.len();
        scratch.widths.clear();
        scratch.widths.resize(total, 0.0);
        if total == 0 {
            return vec![LaidItem::Line(LaidLine {
                start_char: 0,
                end_char: 0,
                start_byte: 0,
                end_byte: 0,
                x_offset: left_indent,
                width: 0.0,
                extra_space: 0.0,
                hyphenated: false,
                first_line: true,
            })];
        }
        measure.measure_batch(
            text,
            &scratch.ranges,
            base_face,
            base_styled_size,
            &mut scratch.widths,
        );
        for (word, width) in scratch.words.iter_mut().zip(scratch.widths.iter()) {
            word.width = *width;
        }
        let mut items: Vec<LaidItem> = Vec::with_capacity(total / 7 + 2);
        let mut line = LineState::new(true);
        let mut first_line_pending = true;

        for &word0 in scratch.words.iter().take(total) {
            let mut word = word0;
            loop {
                let avail_line =
                    (full_avail - if line.first_line { first_indent } else { 0.0 }).max(1.0);
                let space_before = if line.has_content { space_w } else { 0.0 };
                let available = (avail_line - line.width - space_before).max(0.0);
                if word.width <= available + 0.01 {
                    if !line.has_content {
                        line.start_char = word.start as u32;
                        line.start_byte = word.start;
                        line.has_content = true;
                    }
                    if space_before > 0.0 {
                        line.width += space_before;
                        line.spaces += 1;
                    }
                    line.width += word.width;
                    line.end_char = word.end as u32;
                    line.end_byte = word.end;
                    break;
                }
                let wslice = &text[word.start..word.end];
                let mut cands = [BreakCand {
                    at: 0,
                    resume: 0,
                    synthetic: false,
                }; 16];
                let mut n_cands = 0usize;
                for (rel_b, &b) in wslice.as_bytes().iter().enumerate() {
                    if b == b'-' && rel_b > 0 && rel_b + 1 < wslice.len() {
                        let prev_ok = wslice.as_bytes()[rel_b - 1].is_ascii_alphanumeric();
                        let next_ok = wslice.as_bytes()[rel_b + 1].is_ascii_alphanumeric();
                        if prev_ok && next_ok {
                            let at = (word.start + rel_b + 1) as u32;
                            push_cand(&mut cands, &mut n_cands, at, at, false);
                        }
                    }
                }
                if justify && n_cands == 0 && (5..=48).contains(&wslice.len()) {
                    if let Some(l) = lang {
                        let list = cached_pattern_candidates(
                            measure,
                            text,
                            word.start,
                            word.end,
                            base_face,
                            base_styled_size,
                            hyphen_w,
                            l,
                        );
                        let mut fit_break: Option<(usize, f32, usize)> = None;
                        for ci in (0..list.n as usize).rev() {
                            let cand = list.cands[ci];
                            let break_chars = cand.at as usize;
                            if break_chars < 2 || break_chars + 2 > wslice.len() {
                                continue;
                            }
                            if cand.width <= available + 0.01 {
                                fit_break = Some((break_chars, cand.width, break_chars));
                                break;
                            }
                        }
                        if let Some((break_chars, total_w, resume_chars)) = fit_break {
                            if !line.has_content {
                                line.start_char = word.start as u32;
                                line.start_byte = word.start;
                                line.has_content = true;
                            }
                            if space_before > 0.0 {
                                line.width += space_before;
                                line.spaces += 1;
                            }
                            line.width += total_w;
                            line.end_char = (word.start + break_chars) as u32;
                            line.end_byte = word.start + break_chars;
                            line.hyphenated = true;
                            finalize_line(
                                std::mem::replace(&mut line, LineState::new(first_line_pending)),
                                align,
                                full_avail,
                                left_indent,
                                first_indent,
                                true,
                                space_w,
                                space_stretch_limit,
                                &mut items,
                            );
                            first_line_pending = false;
                            let rest_start = word.start + resume_chars;
                            let rest_w = measure.measure(
                                &text[rest_start..word.end],
                                base_face,
                                base_styled_size,
                            );
                            word = PlainWord {
                                start: rest_start,
                                end: word.end,
                                width: rest_w,
                            };
                            continue;
                        }
                    }
                }
                cands[..n_cands].sort_by_key(|c| c.at);
                let mut dedup_len = 0usize;
                for k in 0..n_cands {
                    if dedup_len == 0 || cands[k].at != cands[dedup_len - 1].at {
                        cands[dedup_len] = cands[k];
                        dedup_len += 1;
                    }
                }
                n_cands = dedup_len;
                let mut broke = false;
                for cand in cands[..n_cands].iter().rev() {
                    let prefix_chars = cand.at as usize - word.start;
                    let suffix_chars = word.end - cand.resume as usize;
                    if prefix_chars < 2 || suffix_chars < 2 {
                        continue;
                    }
                    let prefix_slice = &text[word.start..word.start + prefix_chars];
                    let prefix_w = measure.measure(prefix_slice, base_face, base_styled_size);
                    let extra_w = if cand.synthetic { hyphen_w } else { 0.0 };
                    if prefix_w + extra_w <= available + 0.01 {
                        if !line.has_content {
                            line.start_char = word.start as u32;
                            line.start_byte = word.start;
                            line.has_content = true;
                        }
                        if space_before > 0.0 {
                            line.width += space_before;
                            line.spaces += 1;
                        }
                        line.width += prefix_w + extra_w;
                        line.end_char = cand.at;
                        line.end_byte = word.start + prefix_chars;
                        line.hyphenated = cand.synthetic;
                        finalize_line(
                            std::mem::replace(&mut line, LineState::new(first_line_pending)),
                            align,
                            full_avail,
                            left_indent,
                            first_indent,
                            true,
                            space_w,
                            space_stretch_limit,
                            &mut items,
                        );
                        first_line_pending = false;
                        let rest_start = cand.resume as usize;
                        let rest_w = measure.measure(
                            &text[rest_start..word.end],
                            base_face,
                            base_styled_size,
                        );
                        word = PlainWord {
                            start: rest_start,
                            end: word.end,
                            width: rest_w,
                        };
                        broke = true;
                        break;
                    }
                }
                if broke {
                    continue;
                }
                if line.has_content {
                    finalize_line(
                        std::mem::replace(&mut line, LineState::new(first_line_pending)),
                        align,
                        full_avail,
                        left_indent,
                        first_indent,
                        true,
                        space_w,
                        space_stretch_limit,
                        &mut items,
                    );
                    first_line_pending = false;
                    continue;
                }
                // A single word wider than the whole line: split at chars.
                let word_len = word.end - word.start;
                let mut lo = 1usize;
                let mut hi = word_len - 1;
                let mut best_w = measure.measure(
                    &text[word.start..word.start + 1],
                    base_face,
                    base_styled_size,
                );
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    let w = measure.measure(
                        &text[word.start..word.start + mid],
                        base_face,
                        base_styled_size,
                    );
                    if w <= avail_line {
                        lo = mid;
                        best_w = w;
                    } else {
                        hi = mid - 1;
                    }
                }
                let split = lo;
                line.start_char = word.start as u32;
                line.end_char = (word.start + split) as u32;
                line.start_byte = word.start;
                line.end_byte = word.start + split;
                line.width = best_w;
                line.has_content = true;
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(first_line_pending)),
                    align,
                    full_avail,
                    left_indent,
                    first_indent,
                    true,
                    space_w,
                    space_stretch_limit,
                    &mut items,
                );
                first_line_pending = false;
                let rest_start = word.start + split;
                let rest_w = if word.end - rest_start <= 512 {
                    measure.measure(&text[rest_start..word.end], base_face, base_styled_size)
                } else {
                    f32::INFINITY
                };
                word = PlainWord {
                    start: rest_start,
                    end: word.end,
                    width: rest_w,
                };
            }
        }
        if line.has_content {
            finalize_line(
                line,
                align,
                full_avail,
                left_indent,
                first_indent,
                false,
                space_w,
                space_stretch_limit,
                &mut items,
            );
        }
        let _ = (base_style, space_stretch_limit);
        items
    })
}

/// Break one rich paragraph into positioned lines (and inline image events).
#[allow(unused_assignments)]
pub fn layout_paragraph(req: &RichLayoutRequest, measure: &mut dyn GlyphMeasure) -> Vec<LaidItem> {
    let para = req.paragraph;
    let block = &para.block;
    let base_style = block_base_style(block);
    let base_size = req.font_size * block.font_scale.clamp(0.4, 4.0);
    let base_face = font_face(req.typeface, base_style);
    let base_factor = style_size_factor(base_style);
    let base_styled_size = base_size * base_factor;
    let (space_w, hyphen_w) = measure.space_and_hyphen(base_face, base_styled_size);
    let left_indent = block.indent_left_em * base_size;
    let right_indent = block.indent_right_em * base_size;
    let first_indent = block.indent_first_em * base_size;
    let full_avail = (req.max_w - left_indent - right_indent).max(20.0);
    let align = block.align;
    let justify = align == Align::Justify;
    let lang = req.language;
    let text = req.text;
    let soft_breaks = para.soft_breaks();
    let forced_breaks = para.forced_breaks();
    let images = para.inline_images();
    let space_stretch_limit = 0.85f32;
    let plain_para = para.extra.is_none();
    let has_forced = !forced_breaks.is_empty();
    let has_images = !images.is_empty();
    if plain_para && text.is_ascii() {
        return layout_plain_ascii(
            text,
            block,
            base_style,
            base_face,
            base_size,
            base_styled_size,
            space_w,
            hyphen_w,
            req.max_w,
            align,
            justify,
            lang,
            measure,
        );
    }

    let measure_word_width =
        |measure: &mut dyn GlyphMeasure, bytes: (usize, usize), chars: (u32, u32)| -> (f32, bool) {
            let slice = &text[bytes.0..bytes.1];
            let has_shy = slice.contains('\u{ad}');
            let spans = para.spans();
            let plain_style = base_style;
            let no_transform = !plain_style.contains(InlineStyle::SMALL_CAPS)
                && !plain_style.contains(InlineStyle::UPPERCASE)
                && !plain_style.contains(InlineStyle::LOWERCASE);
            if no_transform
                && !has_shy
                && !has_ligature(slice)
                && (plain_para || !spans_overlap(spans, chars.0, chars.1))
            {
                let face = font_face(req.typeface, plain_style);
                let size = base_size * style_size_factor(plain_style);
                (measure.measure(slice, face, size), true)
            } else {
                (
                    measure_styled_range(
                        measure,
                        text,
                        bytes.0,
                        bytes.1,
                        chars.0,
                        para,
                        plain_style,
                        req.typeface,
                        base_size,
                    ),
                    true,
                )
            }
        };

    let measure_prefix =
        |measure: &mut dyn GlyphMeasure, bytes: (usize, usize), chars: (u32, u32)| -> f32 {
            let slice = &text[bytes.0..bytes.1];
            if plain_para && slice.is_ascii() {
                measure.measure(slice, base_face, base_styled_size)
            } else {
                measure_styled_range(
                    measure,
                    text,
                    bytes.0,
                    bytes.1,
                    chars.0,
                    para,
                    base_style,
                    req.typeface,
                    base_size,
                )
            }
        };

    let mut items: Vec<LaidItem> = Vec::new();
    let mut line = LineState::new(true);
    let mut first_line_pending = true;
    let mut pending_space = false;
    let mut pending_word: Option<Word> = None;
    let mut byte_pos = 0usize;
    let mut char_pos = 0u32;
    let mut forced_cursor = 0usize;
    let mut image_cursor = 0usize;
    let mut pending_images: Vec<(u32, u32)> = Vec::new(); // (image index, at_char)

    let text_len = text.len();

    // Queue trailing inline images whose at_char is at/after the final char.
    let queue_images_at = |char_at: u32, cursor: &mut usize, pending: &mut Vec<(u32, u32)>| {
        while *cursor < images.len() && images[*cursor].at_char <= char_at {
            pending.push((*cursor as u32, images[*cursor].at_char));
            *cursor += 1;
        }
    };

    'outer: while byte_pos < text_len
        || pending_word.is_some()
        || !pending_images.is_empty()
        || forced_cursor < forced_breaks.len()
        || image_cursor < images.len()
    {
        if let Some(mut word) = pending_word.take() {
            let avail_line =
                (full_avail - if line.first_line { first_indent } else { 0.0 }).max(1.0);
            let space_before = if pending_space && line.has_content {
                space_w
            } else {
                0.0
            };
            let available = (avail_line - line.width - space_before).max(0.0);
            let word_width = if word.width_known {
                word.width
            } else {
                let (w, known) = measure_word_width(
                    measure,
                    (word.byte_start, word.byte_end),
                    (word.char_start, word.char_end),
                );
                word.width = w;
                word.width_known = known;
                w
            };
            if word_width <= available + 0.01 {
                if !line.has_content {
                    line.start_char = word.char_start;
                    line.start_byte = word.byte_start;
                    line.has_content = true;
                }
                if space_before > 0.0 {
                    line.width += space_before;
                    line.spaces += 1;
                }
                line.width += word_width;
                line.end_char = word.char_end;
                line.end_byte = word.byte_end;
                pending_space = false;
                continue;
            }
            // Try hyphen/soft-hyphen/pattern breaks inside the word.
            let mut broke = false;
            if word.char_len() >= 3 {
                let mut cands = [BreakCand {
                    at: 0,
                    resume: 0,
                    synthetic: false,
                }; 16];
                let mut n_cands = 0usize;
                let wslice = word.slice(text);
                let word_is_ascii = wslice.is_ascii();
                let mut prev_char: Option<char> = None;
                let mut core_start: Option<(u32, usize)> = None;
                let mut core_end: Option<(u32, usize)> = None;
                for (char_acc, (rel_b, ch)) in (word.char_start..).zip(wslice.char_indices()) {
                    let abs_char = char_acc;
                    if ch == '\u{ad}' {
                        push_cand(&mut cands, &mut n_cands, abs_char, abs_char + 1, true);
                    } else if ch == '-'
                        && abs_char > word.char_start
                        && abs_char + 1 < word.char_end
                    {
                        let prev_ok = prev_char.is_some_and(|c| c.is_alphanumeric());
                        let next_ok = wslice[rel_b + 1..]
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_alphanumeric());
                        if prev_ok && next_ok {
                            push_cand(&mut cands, &mut n_cands, abs_char + 1, abs_char + 1, false);
                        }
                    }
                    if ch.is_alphabetic() {
                        if core_start.is_none() {
                            core_start = Some((abs_char, rel_b));
                        }
                        core_end = Some((abs_char, rel_b + ch.len_utf8()));
                    }
                    prev_char = Some(ch);
                }
                if !soft_breaks.is_empty() {
                    for &off in soft_breaks {
                        if off > word.char_start && off < word.char_end {
                            push_cand(&mut cands, &mut n_cands, off, off, true);
                        }
                    }
                }
                if justify && n_cands == 0 && lang.is_some() && (5..=48).contains(&word.char_len())
                {
                    if let Some(l) = lang {
                        if let (Some((cs, cb)), Some((ce, eb))) = (core_start, core_end) {
                            let core = &wslice[cb..eb];
                            let core_ok = core
                                .chars()
                                .all(|c| c.is_alphabetic() || c == '\'' || c == '\u{2019}');
                            if core_ok && ce > cs + 4 {
                                for rel in hyphenation::break_offsets(core, l) {
                                    let at = cs + rel as u32;
                                    if at > word.char_start && at < word.char_end {
                                        push_cand(&mut cands, &mut n_cands, at, at, true);
                                    }
                                }
                            }
                        }
                    }
                }
                cands[..n_cands].sort_by_key(|c| c.at);
                let mut dedup_len = 0usize;
                for i in 0..n_cands {
                    if dedup_len == 0 || cands[i].at != cands[dedup_len - 1].at {
                        cands[dedup_len] = cands[i];
                        dedup_len += 1;
                    }
                }
                n_cands = dedup_len;
                // Choose the rightmost break whose prefix fits on this line.
                for cand in cands[..n_cands].iter().rev() {
                    let break_char = cand.at;
                    let resume_char = cand.resume;
                    let synthetic = cand.synthetic;
                    let prefix_chars = break_char - word.char_start;
                    let suffix_chars = word.char_end - resume_char;
                    if prefix_chars < 2 || suffix_chars < 2 {
                        continue;
                    }
                    let prefix_byte_end = if word_is_ascii {
                        word.byte_start + prefix_chars as usize
                    } else {
                        byte_of_char_in_slice(text, word.byte_start, word.char_start, break_char)
                    };
                    let prefix_w = measure_prefix(
                        measure,
                        (word.byte_start, prefix_byte_end),
                        (word.char_start, break_char),
                    );
                    let extra_w = if synthetic { hyphen_w } else { 0.0 };
                    if prefix_w + extra_w <= available + 0.01 {
                        // Place prefix on the line and queue the rest.
                        if !line.has_content {
                            line.start_char = word.char_start;
                            line.start_byte = word.byte_start;
                            line.has_content = true;
                        }
                        if space_before > 0.0 {
                            line.width += space_before;
                            line.spaces += 1;
                        }
                        line.width += prefix_w + extra_w;
                        line.end_char = break_char;
                        line.end_byte = prefix_byte_end;
                        line.hyphenated = synthetic;
                        pending_space = false;
                        finalize_line(
                            std::mem::replace(&mut line, LineState::new(first_line_pending)),
                            align,
                            full_avail,
                            left_indent,
                            first_indent,
                            true,
                            space_w,
                            space_stretch_limit,
                            &mut items,
                        );
                        first_line_pending = false;
                        let resume_byte = if word_is_ascii {
                            word.byte_start + (resume_char - word.char_start) as usize
                        } else {
                            byte_of_char_in_slice(
                                text,
                                word.byte_start,
                                word.char_start,
                                resume_char,
                            )
                        };
                        let mut rest = Word {
                            byte_start: resume_byte,
                            byte_end: word.byte_end,
                            char_start: resume_char,
                            char_end: word.char_end,
                            width: 0.0,
                            width_known: false,
                        };
                        if rest.char_len() <= 1024 {
                            let (w, known) = measure_word_width(
                                measure,
                                (rest.byte_start, rest.byte_end),
                                (rest.char_start, rest.char_end),
                            );
                            rest.width = w;
                            rest.width_known = known;
                        }
                        pending_word = Some(rest);
                        broke = true;
                        break;
                    }
                }
            }
            if broke {
                continue 'outer;
            }
            if line.has_content {
                // Move the whole word to the next line.
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(first_line_pending)),
                    align,
                    full_avail,
                    left_indent,
                    first_indent,
                    true,
                    space_w,
                    space_stretch_limit,
                    &mut items,
                );
                first_line_pending = false;
                pending_space = false;
                pending_word = Some(word);
                continue;
            }
            // Empty line and word still wider than the whole line: split it.
            let mut split_chars: u32;
            let prefix_w: f32;
            let word_chars = word.char_len();
            if word_chars > 1024 {
                let sample_chars = 48u32.min(word_chars);
                let sample_end = byte_of_char_in_slice(
                    text,
                    word.byte_start,
                    word.char_start,
                    word.char_start + sample_chars,
                );
                let sample_w = measure_styled_range(
                    measure,
                    text,
                    word.byte_start,
                    sample_end,
                    word.char_start,
                    para,
                    base_style,
                    req.typeface,
                    base_size,
                );
                let per_char = (sample_w / sample_chars as f32).max(0.1);
                let estimate = ((avail_line / per_char).floor() as u32).clamp(1, word_chars - 1);
                let mut sc = estimate;
                let mut pw = 0.0f32;
                let mut guard = 0;
                loop {
                    let end_b = byte_of_char_in_slice(
                        text,
                        word.byte_start,
                        word.char_start,
                        word.char_start + sc,
                    );
                    pw = measure_styled_range(
                        measure,
                        text,
                        word.byte_start,
                        end_b,
                        word.char_start,
                        para,
                        base_style,
                        req.typeface,
                        base_size,
                    );
                    guard += 1;
                    if pw > avail_line && sc > 1 {
                        sc -= 1;
                    } else if pw <= avail_line && sc + 1 < word_chars && guard < 96 {
                        let next_b = byte_of_char_in_slice(
                            text,
                            word.byte_start,
                            word.char_start,
                            word.char_start + sc + 1,
                        );
                        let next_w = measure_styled_range(
                            measure,
                            text,
                            word.byte_start,
                            next_b,
                            word.char_start,
                            para,
                            base_style,
                            req.typeface,
                            base_size,
                        );
                        if next_w <= avail_line {
                            sc += 1;
                            pw = next_w;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                split_chars = sc;
                prefix_w = pw;
            } else {
                let mut lo = 1u32;
                let mut hi = word_chars - 1;
                let mut best_w = 0.0f32;
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    let end_b = byte_of_char_in_slice(
                        text,
                        word.byte_start,
                        word.char_start,
                        word.char_start + mid,
                    );
                    let w = measure_styled_range(
                        measure,
                        text,
                        word.byte_start,
                        end_b,
                        word.char_start,
                        para,
                        base_style,
                        req.typeface,
                        base_size,
                    );
                    if w <= avail_line {
                        lo = mid;
                        best_w = w;
                    } else {
                        hi = mid - 1;
                    }
                }
                let mut pw = best_w;
                if lo == 1 && pw == 0.0 {
                    let end_b = byte_of_char_in_slice(
                        text,
                        word.byte_start,
                        word.char_start,
                        word.char_start + 1,
                    );
                    pw = measure_styled_range(
                        measure,
                        text,
                        word.byte_start,
                        end_b,
                        word.char_start,
                        para,
                        base_style,
                        req.typeface,
                        base_size,
                    );
                }
                split_chars = lo;
                prefix_w = pw;
            }
            if split_chars == 0 {
                split_chars = 1;
            }
            let split_byte = byte_of_char_in_slice(
                text,
                word.byte_start,
                word.char_start,
                word.char_start + split_chars,
            );
            line.start_char = word.char_start;
            line.end_char = word.char_start + split_chars;
            line.start_byte = word.byte_start;
            line.end_byte = split_byte;
            line.width = prefix_w;
            line.has_content = true;
            pending_space = false;
            finalize_line(
                std::mem::replace(&mut line, LineState::new(first_line_pending)),
                align,
                full_avail,
                left_indent,
                first_indent,
                true,
                space_w,
                space_stretch_limit,
                &mut items,
            );
            first_line_pending = false;
            let mut rest = Word {
                byte_start: split_byte,
                byte_end: word.byte_end,
                char_start: word.char_start + split_chars,
                char_end: word.char_end,
                width: 0.0,
                width_known: false,
            };
            if rest.char_len() <= 1024 {
                let (w, known) = measure_word_width(
                    measure,
                    (rest.byte_start, rest.byte_end),
                    (rest.char_start, rest.char_end),
                );
                rest.width = w;
                rest.width_known = known;
            }
            pending_word = Some(rest);
            continue;
        }

        // Forced hard line breaks (preformatted text).
        while has_forced
            && forced_cursor < forced_breaks.len()
            && forced_breaks[forced_cursor] <= char_pos
        {
            let off = forced_breaks[forced_cursor];
            if forced_cursor > 0 && forced_breaks[forced_cursor - 1] == off && !line.has_content {
                // Consecutive newlines: keep a blank line.
                let blank_byte = byte_of_char_in_slice(text, 0, 0, off);
                items.push(LaidItem::Line(LaidLine {
                    start_char: off,
                    end_char: off,
                    start_byte: blank_byte,
                    end_byte: blank_byte,
                    x_offset: left_indent,
                    width: 0.0,
                    extra_space: 0.0,
                    hyphenated: false,
                    first_line: first_line_pending,
                }));
                first_line_pending = false;
            }
            if line.has_content {
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(first_line_pending)),
                    align,
                    full_avail,
                    left_indent,
                    first_indent,
                    false,
                    space_w,
                    space_stretch_limit,
                    &mut items,
                );
                first_line_pending = false;
                pending_space = false;
            }
            forced_cursor += 1;
        }
        // Inline image events at the current character boundary.
        if has_images {
            queue_images_at(char_pos, &mut image_cursor, &mut pending_images);
        }
        if let Some(&(img_idx, at_char)) = pending_images.first() {
            if line.has_content {
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(first_line_pending)),
                    align,
                    full_avail,
                    left_indent,
                    first_indent,
                    true,
                    space_w,
                    space_stretch_limit,
                    &mut items,
                );
                first_line_pending = false;
            }
            pending_space = false;
            items.push(LaidItem::Image {
                index: img_idx,
                at_char,
            });
            pending_images.remove(0);
            continue;
        }

        if byte_pos >= text_len {
            break;
        }
        let ch = text[byte_pos..].chars().next().expect("non-empty slice");
        if is_breakable_space(ch, char_pos, para) {
            pending_space = true;
            byte_pos += ch.len_utf8();
            char_pos += 1;
            continue;
        }
        // Scan a word (non-breaking spaces and raw soft hyphens stay inside).
        let word_byte_start = byte_pos;
        let word_char_start = char_pos;
        while byte_pos < text_len {
            let ch = text[byte_pos..].chars().next().expect("non-empty slice");
            if is_breakable_space(ch, char_pos, para) {
                break;
            }
            // Forced breaks and inline images interrupt a word.
            if has_forced
                && forced_breaks.get(forced_cursor).copied() == Some(char_pos)
                && char_pos > word_char_start
            {
                break;
            }
            if has_images && image_cursor < images.len() && images[image_cursor].at_char <= char_pos
            {
                if char_pos > word_char_start {
                    break;
                }
                break;
            }
            byte_pos += ch.len_utf8();
            char_pos += 1;
        }
        if byte_pos == word_byte_start && char_pos == word_char_start {
            // No progress: handle the event on the next iteration.
            continue;
        }
        let (width, known) = measure_word_width(
            measure,
            (word_byte_start, byte_pos),
            (word_char_start, char_pos),
        );
        pending_word = Some(Word {
            byte_start: word_byte_start,
            byte_end: byte_pos,
            char_start: word_char_start,
            char_end: char_pos,
            width,
            width_known: known,
        });
    }
    let total_chars = char_pos;

    // Final line of the paragraph (not justified).
    if line.has_content {
        finalize_line(
            line,
            align,
            full_avail,
            left_indent,
            first_indent,
            false,
            space_w,
            space_stretch_limit,
            &mut items,
        );
    }
    // Trailing inline images at the paragraph end.
    queue_images_at(total_chars, &mut image_cursor, &mut pending_images);
    for (img_idx, at_char) in pending_images {
        items.push(LaidItem::Image {
            index: img_idx,
            at_char,
        });
    }
    if items.is_empty() {
        items.push(LaidItem::Line(LaidLine {
            start_char: 0,
            end_char: 0,
            start_byte: 0,
            end_byte: 0,
            x_offset: left_indent,
            width: 0.0,
            extra_space: 0.0,
            hyphenated: false,
            first_line: true,
        }));
    }
    items
}

// ---------------------------------------------------------------------------
// Rich pagination
// ---------------------------------------------------------------------------

struct PageAccum {
    chapter_index: usize,
    chapter_title: String,
    spine_index: usize,
    anchor_para: Option<usize>,
    anchor_char: u32,
    units: Vec<RichUnit>,
    chunks: Vec<(usize, u32, u32, usize, usize)>,
}

impl PageAccum {
    fn new(chapter_index: usize, chapter_title: String, spine_index: usize) -> Self {
        Self {
            chapter_index,
            chapter_title,
            spine_index,
            anchor_para: None,
            anchor_char: 0,
            units: Vec::with_capacity(20),
            chunks: Vec::with_capacity(4),
        }
    }
    fn is_empty(&self) -> bool {
        self.units.is_empty() && self.chunks.is_empty()
    }
    fn note_anchor(&mut self, para: usize, ch: u32) {
        if self.anchor_para.is_none() {
            self.anchor_para = Some(para);
            self.anchor_char = ch;
        }
    }
    fn add_line(&mut self, para: usize, start: u32, end: u32, start_byte: usize, end_byte: usize) {
        self.note_anchor(para, start);
        if let Some(last) = self.chunks.last_mut() {
            if last.0 == para && last.2 <= start {
                last.2 = last.2.max(end);
                last.4 = last.4.max(end_byte);
                return;
            }
        }
        self.chunks.push((para, start, end, start_byte, end_byte));
    }
}

fn fit_image(iw: u32, ih: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    let iw = iw.max(1) as f32;
    let ih = ih.max(1) as f32;
    let scale = (max_w / iw).min(max_h / ih).max(0.01);
    ((iw * scale).max(1.0), (ih * scale).max(1.0))
}

#[allow(clippy::too_many_arguments)]
fn flush_page(
    acc: &mut PageAccum,
    pages: &mut Vec<RenderedPage>,
    layouts: &mut Vec<RichPageLayout>,
    chapter_paragraphs: &[String],
) {
    if acc.is_empty() {
        return;
    }
    let page_idx = pages.len();
    let anchor_para = acc.anchor_para.unwrap_or(0);
    let mut paragraphs = Vec::with_capacity(acc.chunks.len());
    for &(p_idx, start, end, start_byte, end_byte) in &acc.chunks {
        let text = chapter_paragraphs
            .get(p_idx)
            .and_then(|p| p.get(start_byte..end_byte))
            .unwrap_or("")
            .to_string();
        if text.is_empty() && start == end {
            continue;
        }
        paragraphs.push(PageParagraph {
            paragraph_index: p_idx,
            start_char: start as usize,
            text,
        });
    }
    let chapter_index = acc.chapter_index;
    let chapter_title = acc.chapter_title.clone();
    let locator = epub_page_locator_offset(acc.spine_index, anchor_para, acc.anchor_char);
    pages.push(RenderedPage {
        global_page_index: page_idx,
        chapter_index,
        chapter_title,
        locator,
        paragraphs,
    });
    layouts.push(RichPageLayout {
        units: std::mem::take(&mut acc.units),
    });
    acc.units = Vec::with_capacity(20);
    acc.chunks.clear();
    acc.anchor_para = None;
    acc.anchor_char = 0;
}

/// Paginate a rich EPUB and cache the page line boxes for the shell renderer.
pub fn paginate_rich(
    doc: &BookDocument,
    rich: &RichDocument,
    viewport_w: u32,
    viewport_h: u32,
    typo: &TypographySettings,
    frame: PageFrame,
    measure: &dyn LineMeasure,
) -> Option<(Vec<RenderedPage>, Arc<Vec<RichPageLayout>>)> {
    invalidate_layout(doc);
    let max_w = viewport_w
        .saturating_sub(typo.margin_px.saturating_mul(2))
        .max(200) as f32;
    let margin = typo.margin_px as f32;
    let base_font = typo.font_size_px;
    let base_line_h = (base_font * typo.line_height).max(1.0);
    let body_top = frame.first_baseline - base_font;
    let body_bottom = frame.last_baseline + base_font * 0.3;
    let body_h = (body_bottom - body_top).max(base_line_h * 2.0);
    let total_text_bytes: usize = doc
        .chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .map(String::len)
        .sum();
    let est_pages = (total_text_bytes / 450).max(doc.chapters.len()).max(1);
    let mut pages: Vec<RenderedPage> = Vec::with_capacity(est_pages.min(200_000));
    let mut layouts: Vec<RichPageLayout> = Vec::with_capacity(est_pages.min(200_000));

    for (ch_idx, chapter) in doc.chapters.iter().enumerate() {
        let empty_chapter = RichChapter::default();
        let rich_chapter = rich.chapters.get(ch_idx).unwrap_or(&empty_chapter);
        let language = rich_chapter.language.or(rich.language);
        let mut acc = PageAccum::new(ch_idx, chapter.title.clone(), chapter.spine_index);
        let mut y = frame.first_baseline;

        for (p_idx, text) in chapter.paragraphs.iter().enumerate() {
            let default_para = RichParagraph::default();
            let para = rich_chapter.paragraphs.get(p_idx).unwrap_or(&default_para);
            let block = &para.block;
            let block_size = base_font * block.font_scale.clamp(0.4, 4.0);
            let block_line_h = (block_size * typo.line_height).max(1.0);

            // Decorations before this paragraph (images, section breaks).
            for dec in para.before() {
                match dec {
                    Decoration::SectionBreak => {
                        if !acc.is_empty() && y > frame.last_baseline {
                            flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                            y = frame.first_baseline;
                        }
                        acc.note_anchor(p_idx, 0);
                        acc.units.push(RichUnit::Rule(RichRuleBox {
                            x: margin + max_w * 0.34,
                            y: y - base_font * 0.45,
                            width: max_w * 0.32,
                            height: (base_font * 0.06).max(2.0),
                        }));
                        y += base_line_h + frame.paragraph_gap * 0.5;
                    }
                    Decoration::Image {
                        href,
                        alt,
                        width,
                        height,
                    } => {
                        if !flow_block_image(
                            href,
                            alt,
                            *width,
                            *height,
                            p_idx,
                            &mut acc,
                            &mut y,
                            &mut pages,
                            &mut layouts,
                            &chapter.paragraphs,
                            frame,
                            typo,
                            margin,
                            max_w,
                            body_top,
                            body_bottom,
                            body_h,
                        ) {
                            return None;
                        }
                    }
                }
            }

            let req = RichLayoutRequest {
                text,
                paragraph: para,
                max_w,
                font_size: base_font,
                typeface: typo.typeface,
                language,
            };
            let items = measure.layout_rich(&req)?;
            let total_lines = items
                .iter()
                .filter(|i| matches!(i, LaidItem::Line(_)))
                .count();
            if total_lines == 0 && !items.is_empty() {
                // image-only paragraph (normally attached as decoration)
                continue;
            }
            let space_before = block.space_before_em * block_size;
            if !acc.is_empty() && space_before > 0.0 {
                y += space_before;
            }
            // Keep headings with at least two lines of the next text.
            if block.keep_with_next() && !acc.is_empty() {
                let next_min = 2.0 * base_line_h;
                let para_h =
                    total_lines as f32 * block_line_h + block.space_after_em.max(0.0) * base_font;
                if y - block_line_h + para_h + next_min > frame.last_baseline + block_line_h * 0.5 {
                    flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                    y = frame.first_baseline;
                }
            }

            let has_inline_images = items.iter().any(|i| matches!(i, LaidItem::Image { .. }));
            if !has_inline_images {
                let total = items.len();
                if total == 0 {
                    continue;
                }
                let mut idx = 0usize;
                while idx < total {
                    if y > frame.last_baseline + 0.5 {
                        if acc.is_empty() {
                            y = frame.first_baseline;
                        } else {
                            flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                            y = frame.first_baseline;
                            continue;
                        }
                    }
                    let fit = if y > frame.last_baseline + 0.5 {
                        0
                    } else {
                        (((frame.last_baseline - y) / block_line_h).floor() as usize + 1)
                            .min(total - idx)
                    };
                    let mut take = fit;
                    if take == 0 {
                        if acc.is_empty() {
                            take = 1;
                        } else {
                            flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                            y = frame.first_baseline;
                            continue;
                        }
                    }
                    let remaining = total - idx;
                    if take < remaining {
                        if take == 1 && !acc.is_empty() {
                            // Orphan: start the paragraph on a fresh page.
                            flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                            y = frame.first_baseline;
                            continue;
                        }
                        if remaining - take == 1 && take >= 2 {
                            // Widow: leave at least two lines for the next page.
                            take -= 1;
                        }
                    }
                    for k in 0..take {
                        let LaidItem::Line(line) = &items[idx + k] else {
                            continue;
                        };
                        let last = idx + k + 1 == total;
                        place_text_line(line, p_idx, &mut acc, y, margin, block_size, last, &mut y);
                        y += block_line_h;
                    }
                    idx += take;
                    if idx < total {
                        flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                        y = frame.first_baseline;
                    } else {
                        y += block.space_after_em.max(0.0) * base_font;
                    }
                }
            } else {
                // Sequential flow for paragraphs containing inline images.
                let mut remaining_lines = total_lines;
                for (item_idx, item) in items.iter().enumerate() {
                    match item {
                        LaidItem::Line(line) => {
                            if y > frame.last_baseline + 0.5 && !acc.is_empty() {
                                flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                                y = frame.first_baseline;
                            }
                            if remaining_lines == 2
                                && !acc.is_empty()
                                && y + block_line_h > frame.last_baseline + block_line_h * 0.5
                            {
                                flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                                y = frame.first_baseline;
                            }
                            let last = remaining_lines == 1
                                && !items[item_idx + 1..]
                                    .iter()
                                    .any(|i| matches!(i, LaidItem::Line(_)));
                            place_text_line(
                                line, p_idx, &mut acc, y, margin, block_size, last, &mut y,
                            );
                            y += block_line_h;
                            remaining_lines = remaining_lines.saturating_sub(1);
                        }
                        LaidItem::Image { index, .. } => {
                            let Some(img) = para.inline_images().get(*index as usize) else {
                                continue;
                            };
                            if !flow_inline_image(
                                img,
                                p_idx,
                                &mut acc,
                                &mut y,
                                &mut pages,
                                &mut layouts,
                                &chapter.paragraphs,
                                frame,
                                typo,
                                margin,
                                max_w,
                                body_h,
                                block.indent_left_em * base_font,
                                base_line_h,
                            ) {
                                return None;
                            }
                        }
                    }
                }
                y += block.space_after_em.max(0.0) * base_font;
            }
        }

        // Trailing chapter images / breaks.
        for dec in rich_chapter.trailing.iter() {
            match dec {
                Decoration::SectionBreak => {
                    if !acc.is_empty() && y > frame.last_baseline {
                        flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                        y = frame.first_baseline;
                    }
                    acc.note_anchor(chapter.paragraphs.len().saturating_sub(1), 0);
                    acc.units.push(RichUnit::Rule(RichRuleBox {
                        x: margin + max_w * 0.34,
                        y: y - base_font * 0.45,
                        width: max_w * 0.32,
                        height: (base_font * 0.06).max(2.0),
                    }));
                }
                Decoration::Image {
                    href,
                    alt,
                    width,
                    height,
                } => {
                    let _ = flow_block_image(
                        href,
                        alt,
                        *width,
                        *height,
                        chapter.paragraphs.len().saturating_sub(1),
                        &mut acc,
                        &mut y,
                        &mut pages,
                        &mut layouts,
                        &chapter.paragraphs,
                        frame,
                        typo,
                        margin,
                        max_w,
                        body_top,
                        body_bottom,
                        body_h,
                    );
                }
            }
        }
        flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
    }

    if pages.is_empty() {
        pages.push(RenderedPage {
            global_page_index: 0,
            chapter_index: 0,
            chapter_title: doc.title.clone(),
            locator: epub_page_locator_offset(0, 0, 0),
            paragraphs: Vec::new(),
        });
        layouts.push(RichPageLayout::default());
    }
    let layouts = Arc::new(layouts);
    store_layout(
        doc,
        LayoutKey::new(viewport_w, viewport_h, typo, frame),
        layouts.clone(),
    );
    Some((pages, layouts))
}

#[allow(clippy::too_many_arguments)]
fn place_text_line(
    line: &LaidLine,
    para_idx: usize,
    acc: &mut PageAccum,
    baseline: f32,
    margin: f32,
    font_size: f32,
    last_in_para: bool,
    _y: &mut f32,
) {
    let mut flags = 0u8;
    if line.hyphenated {
        flags |= LINE_HYPHEN;
    }
    if last_in_para {
        flags |= LINE_PARAGRAPH_END;
    }
    if line.first_line {
        flags |= LINE_FIRST;
    }
    acc.add_line(
        para_idx,
        line.start_char,
        line.end_char,
        line.start_byte,
        line.end_byte,
    );
    acc.units.push(RichUnit::Line(RichLineBox {
        paragraph_index: para_idx as u32,
        start_char: line.start_char,
        end_char: line.end_char,
        start_byte: line.start_byte as u32,
        end_byte: line.end_byte as u32,
        x: margin + line.x_offset,
        baseline,
        width: line.width,
        extra_space: line.extra_space,
        font_size,
        flags,
    }));
}

#[allow(clippy::too_many_arguments)]
fn place_image_box(
    href: &str,
    alt: &str,
    iw: u32,
    ih: u32,
    full_fit: bool,
    acc: &mut PageAccum,
    y: &mut f32,
    pages: &mut Vec<RenderedPage>,
    layouts: &mut Vec<RichPageLayout>,
    chapter_paragraphs: &[String],
    frame: PageFrame,
    base_font: f32,
    margin: f32,
    max_w: f32,
    _body_top: f32,
    body_bottom: f32,
    body_h: f32,
    anchor_para: usize,
    left_offset: f32,
) -> bool {
    let max_h = body_h;
    let (mut w, mut h) = if full_fit {
        fit_image(iw, ih, max_w, max_h)
    } else {
        let target_h = (ih as f32).min(base_font * 1.25).max(4.0);
        let scale = target_h / ih.max(1) as f32;
        let mut w = iw as f32 * scale;
        let mut h = target_h;
        if w > max_w {
            let s = max_w / w;
            w *= s;
            h *= s;
        }
        (w.max(1.0), h.max(1.0))
    };
    if !full_fit {
        // Inline images stay proportional and capped by the content width.
        let cap = max_w * 0.8;
        if w > cap {
            let s = cap / w;
            w *= s;
            h *= s;
        }
    }
    let mut top = *y - base_font * 0.85;
    if !acc.is_empty() && top + h > body_bottom {
        flush_page(acc, pages, layouts, chapter_paragraphs);
        *y = frame.first_baseline;
        top = frame.first_baseline - base_font * 0.85;
        acc.clear_anchor();
    }
    if top + h > body_bottom {
        let s = (body_bottom - top).max(4.0) / h.max(1.0);
        h *= s;
        w *= s;
    }
    acc.note_anchor(anchor_para, 0);
    let x = if full_fit {
        margin + (max_w - w) / 2.0
    } else {
        (margin + left_offset).min(margin + max_w - w).max(margin)
    };
    acc.units.push(RichUnit::Image(RichImageBox {
        href: href.into(),
        alt: alt.into(),
        x,
        y: top,
        width: w,
        height: h,
    }));
    *y = top + h + base_font * 0.55 + base_font * 0.85;
    true
}

#[allow(clippy::too_many_arguments)]
fn flow_block_image(
    href: &str,
    alt: &str,
    iw: u32,
    ih: u32,
    anchor_para: usize,
    acc: &mut PageAccum,
    y: &mut f32,
    pages: &mut Vec<RenderedPage>,
    layouts: &mut Vec<RichPageLayout>,
    chapter_paragraphs: &[String],
    frame: PageFrame,
    _typo: &TypographySettings,
    margin: f32,
    max_w: f32,
    _body_top: f32,
    body_bottom: f32,
    body_h: f32,
) -> bool {
    let base_font = _typo.font_size_px;
    place_image_box(
        href,
        alt,
        iw,
        ih,
        true,
        acc,
        y,
        pages,
        layouts,
        chapter_paragraphs,
        frame,
        base_font,
        margin,
        max_w,
        _body_top,
        body_bottom,
        body_h,
        anchor_para,
        0.0,
    )
}

#[allow(clippy::too_many_arguments)]
fn flow_inline_image(
    img: &InlineImage,
    anchor_para: usize,
    acc: &mut PageAccum,
    y: &mut f32,
    pages: &mut Vec<RenderedPage>,
    layouts: &mut Vec<RichPageLayout>,
    chapter_paragraphs: &[String],
    frame: PageFrame,
    typo: &TypographySettings,
    margin: f32,
    max_w: f32,
    body_h: f32,
    left_offset: f32,
    _base_line_h: f32,
) -> bool {
    let body_top = frame.first_baseline - typo.font_size_px;
    let body_bottom = frame.last_baseline + typo.font_size_px * 0.3;
    place_image_box(
        &img.href,
        &img.alt,
        img.width,
        img.height,
        false,
        acc,
        y,
        pages,
        layouts,
        chapter_paragraphs,
        frame,
        typo.font_size_px,
        margin,
        max_w,
        body_top,
        body_bottom,
        body_h,
        anchor_para,
        left_offset,
    )
}

impl PageAccum {
    fn clear_anchor(&mut self) {
        self.anchor_para = None;
    }
}
