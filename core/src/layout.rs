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
use std::sync::{Arc, Mutex};

/// Bumped whenever pagination or the cached line layout changes its meaning.
/// Saved reading positions written with an older layout are migrated by
/// re-paginating the old layout and matching the same words in the new pages.
pub const PAGINATION_VERSION: u32 = 3;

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
/// Paragraph inside an aside or callout box (gets a thin left rule).
pub const BLOCK_ASIDE: u16 = 1 << 4;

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
    pub fn aside(&self) -> bool {
        self.flags & BLOCK_ASIDE != 0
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableCell {
    /// Character range inside the row paragraph's plain text.
    pub start_char: u32,
    pub end_char: u32,
    pub colspan: u16,
    pub rowspan: u16,
    pub header: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRowMeta {
    pub table_id: u32,
    pub row_index: u32,
    pub header: bool,
    pub cells: Box<[TableCell]>,
}

/// Destination of an in-book link, resolved to a chapter, paragraph and
/// character offset once every chapter has been parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LinkTarget {
    pub chapter_index: usize,
    pub paragraph_index: usize,
    pub char_offset: usize,
}

/// A run of tappable text that links to another place in the book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineLink {
    pub start: u32,
    pub end: u32,
    /// Raw href as written in the book, resolved after parsing.
    pub href: Box<str>,
    /// In-book destination; `None` for external links or missing chapters.
    pub target: Option<LinkTarget>,
}

/// An `id` or `<a name>` inside a chapter, used to resolve link fragments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterAnchor {
    pub id: Box<str>,
    pub paragraph_index: u32,
    pub char_offset: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ParaExtra {
    pub spans: Box<[InlineSpan]>,
    pub nbsp: Box<[u32]>,
    pub soft_breaks: Box<[u32]>,
    pub inline_images: Box<[InlineImage]>,
    pub before: Box<[Decoration]>,
    pub forced_breaks: Box<[u32]>,
    /// Leading spaces per hard line of preformatted code (tabs count as 4).
    pub pre_line_indents: Box<[u32]>,
    pub table_row: Option<Box<TableRowMeta>>,
    /// Icon from a `<dt>` that contained only an icon.
    pub dd_icon: Option<Box<InlineImage>>,
    pub links: Box<[InlineLink]>,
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
    pub fn pre_line_indents(&self) -> &[u32] {
        self.extra
            .as_deref()
            .map(|e| &e.pre_line_indents[..])
            .unwrap_or(&[])
    }
    pub fn table_row(&self) -> Option<&TableRowMeta> {
        self.extra.as_deref().and_then(|e| e.table_row.as_deref())
    }
    pub fn dd_icon(&self) -> Option<&InlineImage> {
        self.extra.as_deref().and_then(|e| e.dd_icon.as_deref())
    }
    pub fn links(&self) -> &[InlineLink] {
        self.extra.as_deref().map(|e| &e.links[..]).unwrap_or(&[])
    }
}

#[derive(Debug, Clone, Default)]
pub struct RichChapter {
    pub paragraphs: Vec<RichParagraph>,
    pub trailing: Box<[Decoration]>,
    pub language: Option<Language>,
    /// Archive path of this chapter's XHTML file, used to resolve links.
    pub href: Box<str>,
    pub anchors: Box<[ChapterAnchor]>,
}

type CachedLayout = Option<(LayoutKey, Arc<Vec<RichPageLayout>>)>;

#[derive(Debug, Default)]
pub struct RichDocument {
    pub chapters: Vec<RichChapter>,
    pub images: HashMap<String, (u32, u32)>,
    pub source_path: Option<PathBuf>,
    pub language: Option<Language>,
    /// Page layouts of the last pagination; dropped with the document.
    layout: Mutex<CachedLayout>,
}

fn resolve_chapter_links(chapters: &mut [RichChapter]) {
    let by_path: HashMap<String, usize> = chapters
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.href.is_empty())
        .map(|(i, c)| (c.href.to_string(), i))
        .collect();
    let mut anchors: HashMap<usize, HashMap<String, (u32, u32)>> = HashMap::new();
    for (ci, chapter) in chapters.iter().enumerate() {
        for anchor in chapter.anchors.iter() {
            anchors
                .entry(ci)
                .or_default()
                .entry(anchor.id.to_string())
                .or_insert((anchor.paragraph_index, anchor.char_offset));
        }
    }
    for chapter in chapters.iter_mut() {
        let chapter_href = chapter.href.to_string();
        for para in &mut chapter.paragraphs {
            let Some(extra) = para.extra.as_deref_mut() else {
                continue;
            };
            if extra.links.is_empty() {
                continue;
            }
            for link in &mut extra.links {
                link.target = None;
                let Some((path, fragment)) =
                    parse::resolve_link_href(&chapter_href, link.href.as_ref())
                else {
                    continue;
                };
                let Some(&chapter_index) = by_path.get(&path) else {
                    continue;
                };
                let (paragraph_index, char_offset) = if fragment.is_empty() {
                    (0, 0)
                } else {
                    anchors
                        .get(&chapter_index)
                        .and_then(|m| m.get(&fragment))
                        .map(|&(p, c)| (p as usize, c as usize))
                        .unwrap_or((0, 0))
                };
                link.target = Some(LinkTarget {
                    chapter_index,
                    paragraph_index,
                    char_offset,
                });
            }
        }
    }
}

impl RichDocument {
    pub fn new(
        mut chapters: Vec<RichChapter>,
        images: HashMap<String, (u32, u32)>,
        source_path: Option<PathBuf>,
        language: Option<Language>,
    ) -> Self {
        resolve_chapter_links(&mut chapters);
        Self {
            chapters,
            images,
            source_path,
            language,
            layout: Mutex::new(None),
        }
    }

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
                Typeface::Libron => 2,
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
pub struct RichInlineImageBox {
    pub paragraph_index: u32,
    pub image_index: u32,
    pub at_char: u32,
    /// Index of the line unit this image sits in.
    pub line_index: u32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Horizontal distance from the image start to the next text glyph.
    pub advance: f32,
}

#[derive(Debug, Clone)]
pub struct RichTableLabelBox {
    pub x: f32,
    pub baseline: f32,
    pub font_size: f32,
    pub text: Box<str>,
}

#[derive(Debug, Clone)]
pub enum RichUnit {
    Line(RichLineBox),
    Image(RichImageBox),
    Rule(RichRuleBox),
    InlineImage(RichInlineImageBox),
    TableLabel(RichTableLabelBox),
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
pub const LINE_ASIDE: u8 = 1 << 3;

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

/// Rich metadata for a parsed EPUB, if it has one.
pub fn rich_document(doc: &BookDocument) -> Option<Arc<RichDocument>> {
    doc.rich.clone()
}

fn store_layout(doc: &RichDocument, key: LayoutKey, pages: Arc<Vec<RichPageLayout>>) {
    if let Ok(mut layout) = doc.layout.lock() {
        *layout = (!pages.is_empty()).then_some((key, pages));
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
    let rich = doc.rich.as_ref()?;
    let key = LayoutKey::new(width, height, typo, frame);
    let layout = rich.layout.lock().ok()?;
    let (stored_key, pages) = layout.as_ref()?;
    (*stored_key == key).then(|| (rich.clone(), pages.clone()))
}

/// Largest decoded image accepted from an EPUB entry.
const MAX_EPUB_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Image bytes for a resource href stored inside the rich document's EPUB.
pub fn load_image_bytes(doc: &BookDocument, href: &str) -> Option<Vec<u8>> {
    let rich = rich_document(doc)?;
    let path = rich.source_path.as_ref()?;
    let file = std::fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let name = href.trim_start_matches('/');
    let mut entry = archive.by_name(name).ok()?;
    if entry.size() == 0 || entry.size() > MAX_EPUB_IMAGE_BYTES {
        return None;
    }
    let initial = entry.size().clamp(64 * 1024, MAX_EPUB_IMAGE_BYTES) as usize;
    let mut bytes = Vec::with_capacity(initial.min(MAX_EPUB_IMAGE_BYTES as usize));
    let mut buf = [0u8; 64 * 1024];
    // The declared size can lie; stop at the real cap while decompressing.
    loop {
        let n = entry.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if bytes.len() as u64 + n as u64 > MAX_EPUB_IMAGE_BYTES {
            return None;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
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
    Mono,
    Libron,
    LibronItalic,
    LibronBold,
    LibronBoldItalic,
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
    /// Body line height in pixels (font size times the user line height).
    pub line_height: f32,
    pub typeface: Typeface,
    pub language: Option<Language>,
}

#[derive(Debug, Clone)]
pub struct LaidInlineImage {
    pub index: u32,
    pub at_char: u32,
    pub offset_x: f32,
    pub width: f32,
    pub height: f32,
    pub bottom_offset: f32,
    pub advance: f32,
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
    pub inline_images: Vec<LaidInlineImage>,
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
        return FontFace::Mono;
    }
    match (
        typeface,
        style.contains(InlineStyle::ITALIC),
        style.contains(InlineStyle::BOLD),
    ) {
        (Typeface::Libron, true, true) => FontFace::LibronBoldItalic,
        (Typeface::Libron, true, false) => FontFace::LibronItalic,
        (Typeface::Libron, false, true) => FontFace::LibronBold,
        (Typeface::Libron, false, false) => FontFace::Libron,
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
        // Glyph size is set by line height, and the code face has a tall one.
        1.08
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

fn inline_image_gap(text: &str, at_char: u32, space_w: f32) -> f32 {
    let byte = byte_of_char_in_slice(text, 0, 0, at_char);
    match text.get(byte..).and_then(|s| s.chars().next()) {
        Some(ch) if !ch.is_whitespace() => space_w,
        _ => 0.0,
    }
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

#[derive(Clone, Copy)]
struct SmallInlineImage {
    index: u32,
    at_char: u32,
    width: f32,
    height: f32,
    bottom_offset: f32,
}

fn inline_image_small(
    img: &InlineImage,
    index: u32,
    base_font: f32,
    line_height: f32,
    max_w: f32,
) -> Option<SmallInlineImage> {
    let iw = img.width.max(1) as f32;
    let ih = img.height.max(1) as f32;
    let natural_scale = (base_font / 16.0).max(0.01);
    let natural_h = ih * natural_scale;
    if natural_h > 2.0 * line_height.max(1.0) + 0.5 {
        return None;
    }
    let alt = img.alt.to_ascii_lowercase();
    let href = img.href.to_ascii_lowercase();
    let is_formula = alt.contains("formula")
        || alt.contains("equation")
        || alt.contains("math")
        || href.contains("formula")
        || href.contains("equation")
        || href.contains("math");
    // Stay clear of the descenders of the line above. A formula may also sink
    // below the baseline, into the space its own descenders would use.
    let sink = if is_formula { base_font * 0.25 } else { 0.0 };
    let max_h = (line_height - base_font * 0.28 + sink).max(1.0);
    let mut scale = natural_scale.min(max_h / ih);
    if iw * scale > max_w.max(1.0) {
        scale = max_w / iw;
    }
    Some(SmallInlineImage {
        index,
        at_char: img.at_char,
        width: (iw * scale).max(1.0),
        height: (ih * scale).max(1.0),
        bottom_offset: if ih * scale > base_font {
            sink
        } else {
            sink * 0.4
        },
    })
}

struct LineState {
    has_content: bool,
    text_started: bool,
    start_char: u32,
    end_char: u32,
    start_byte: usize,
    end_byte: usize,
    width: f32,
    spaces: u32,
    hyphenated: bool,
    first_line: bool,
    inline_images: Vec<LaidInlineImage>,
}

impl LineState {
    fn new(first_line: bool) -> Self {
        Self {
            has_content: false,
            text_started: false,
            start_char: 0,
            end_char: 0,
            start_byte: 0,
            end_byte: 0,
            width: 0.0,
            spaces: 0,
            hyphenated: false,
            first_line,
            inline_images: Vec::new(),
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
    let (start_char, end_char) = if !line.text_started && line.has_content {
        if let Some(first) = line.inline_images.first() {
            (first.at_char, first.at_char)
        } else {
            (line.start_char, line.end_char)
        }
    } else {
        (line.start_char, line.end_char)
    };
    items.push(LaidItem::Line(LaidLine {
        start_char,
        end_char,
        start_byte: line.start_byte,
        end_byte: line.end_byte,
        x_offset,
        width: line.width,
        extra_space,
        hyphenated: line.hyphenated,
        first_line: line.first_line,
        inline_images: line.inline_images,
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
        FontFace::Mono => 5,
        FontFace::Libron => 6,
        FontFace::LibronItalic => 7,
        FontFace::LibronBold => 8,
        FontFace::LibronBoldItalic => 9,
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
    let space_stretch_limit = 4.0f32;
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
                inline_images: Vec::new(),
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

        for (word_index, &word0) in scratch.words.iter().take(total).enumerate() {
            let last_word = word_index + 1 == total;
            let mut word = word0;
            loop {
                let avail_line =
                    (full_avail - if line.first_line { first_indent } else { 0.0 }).max(1.0);
                let space_before = if line.has_content { space_w } else { 0.0 };
                let available = (avail_line - line.width - space_before).max(0.0);
                if word.width <= available + 0.01 {
                    if !line.text_started {
                        line.start_char = word.start as u32;
                        line.start_byte = word.start;
                        line.text_started = true;
                    }
                    line.has_content = true;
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
                // The last word is not hyphenated: a fragment alone on the last
                // line reads badly.
                if justify
                    && n_cands == 0
                    && !(last_word && line.has_content)
                    && (5..=48).contains(&wslice.len())
                {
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
                            if !line.text_started {
                                line.start_char = word.start as u32;
                                line.start_byte = word.start;
                                line.text_started = true;
                            }
                            line.has_content = true;
                            if space_before > 0.0 {
                                line.width += space_before;
                                line.spaces += 1;
                            }
                            line.width += total_w;
                            line.end_char = (word.start + break_chars) as u32;
                            line.end_byte = word.start + break_chars;
                            line.hyphenated = true;
                            finalize_line(
                                std::mem::replace(&mut line, LineState::new(false)),
                                align,
                                full_avail,
                                left_indent,
                                first_indent,
                                true,
                                space_w,
                                space_stretch_limit,
                                &mut items,
                            );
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
                        if !line.text_started {
                            line.start_char = word.start as u32;
                            line.start_byte = word.start;
                            line.text_started = true;
                        }
                        line.has_content = true;
                        if space_before > 0.0 {
                            line.width += space_before;
                            line.spaces += 1;
                        }
                        line.width += prefix_w + extra_w;
                        line.end_char = cand.at;
                        line.end_byte = word.start + prefix_chars;
                        line.hyphenated = cand.synthetic;
                        finalize_line(
                            std::mem::replace(&mut line, LineState::new(false)),
                            align,
                            full_avail,
                            left_indent,
                            first_indent,
                            true,
                            space_w,
                            space_stretch_limit,
                            &mut items,
                        );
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
                        std::mem::replace(&mut line, LineState::new(false)),
                        align,
                        full_avail,
                        left_indent,
                        first_indent,
                        true,
                        space_w,
                        space_stretch_limit,
                        &mut items,
                    );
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
                line.text_started = true;
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(false)),
                    align,
                    full_avail,
                    left_indent,
                    first_indent,
                    true,
                    space_w,
                    space_stretch_limit,
                    &mut items,
                );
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

/// Measure one styled range of a paragraph with the supplied glyph measurer.
#[allow(clippy::too_many_arguments)]
pub fn measure_rich_range(
    request: &RichLayoutRequest<'_>,
    byte_start: usize,
    byte_end: usize,
    char_start: u32,
    measure: &mut dyn GlyphMeasure,
) -> f32 {
    let para = request.paragraph;
    let base_style = block_base_style(&para.block);
    let base_size = request.font_size * para.block.font_scale.clamp(0.4, 4.0);
    measure_styled_range(
        measure,
        request.text,
        byte_start,
        byte_end,
        char_start,
        para,
        base_style,
        request.typeface,
        base_size,
    )
}

/// Line height inside a block: body text follows the user's line height;
/// code blocks use 1.3 of the code type size.
pub fn block_line_height(block: &BlockStyle, base_font: f32, body_line_height: f32) -> f32 {
    let base_style = block_base_style(block);
    let block_size = base_font * block.font_scale.clamp(0.4, 4.0);
    if matches!(block.kind, BlockKind::Pre) || block.code() {
        (block_size * style_size_factor(base_style) * 1.30).max(1.0)
    } else {
        (body_line_height * block.font_scale.clamp(0.4, 4.0)).max(1.0)
    }
}

fn code_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '(' | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | ','
            | ';'
            | ':'
            | '.'
            | '/'
            | '\\'
            | '='
            | '+'
            | '-'
            | '*'
            | '&'
            | '|'
            | '<'
            | '>'
            | '!'
            | '?'
    )
}

#[allow(clippy::too_many_arguments)]
fn code_range_width(
    measure: &mut dyn GlyphMeasure,
    text: &str,
    byte_start: usize,
    byte_end: usize,
    char_start: u32,
    char_end: u32,
    para: &RichParagraph,
    base_style: InlineStyle,
    typeface: Typeface,
    base_size: f32,
    cell_w: f32,
    ascii_text: bool,
) -> f32 {
    if byte_start >= byte_end {
        return 0.0;
    }
    let slice = &text[byte_start..byte_end];
    let size_changes = para.spans().iter().any(|s| {
        s.start < char_end
            && s.end > char_start
            && (s.style.contains(InlineStyle::SUPERSCRIPT)
                || s.style.contains(InlineStyle::SUBSCRIPT)
                || s.style.contains(InlineStyle::SMALL_CAPS))
    });
    if (ascii_text || slice.is_ascii()) && !size_changes {
        return (byte_end - byte_start) as f32 * cell_w;
    }
    measure_styled_range(
        measure, text, byte_start, byte_end, char_start, para, base_style, typeface, base_size,
    )
}

#[allow(clippy::too_many_arguments)]
fn code_split_chars(
    measure: &mut dyn GlyphMeasure,
    text: &str,
    byte_start: usize,
    char_start: u32,
    remaining_chars: u32,
    avail: f32,
    para: &RichParagraph,
    base_style: InlineStyle,
    typeface: Typeface,
    base_size: f32,
    cell_w: f32,
    ascii_text: bool,
) -> u32 {
    if remaining_chars <= 1 {
        return remaining_chars;
    }
    let size_changes = para.spans().iter().any(|s| {
        s.end > char_start
            && s.start < char_start + remaining_chars
            && (s.style.contains(InlineStyle::SUPERSCRIPT)
                || s.style.contains(InlineStyle::SUBSCRIPT)
                || s.style.contains(InlineStyle::SMALL_CAPS))
    });
    if !size_changes {
        if ascii_text {
            return ((avail / cell_w).floor() as u32).clamp(1, remaining_chars);
        }
        let end_byte =
            byte_of_char_in_slice(text, byte_start, char_start, char_start + remaining_chars);
        if text[byte_start..end_byte].is_ascii() {
            return ((avail / cell_w).floor() as u32).clamp(1, remaining_chars);
        }
    }
    let mut lo = 1u32;
    let mut hi = remaining_chars;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let end = byte_of_char_in_slice(text, byte_start, char_start, char_start + mid);
        let w = code_range_width(
            measure,
            text,
            byte_start,
            end,
            char_start,
            char_start + mid,
            para,
            base_style,
            typeface,
            base_size,
            cell_w,
            ascii_text,
        );
        if w <= avail + 0.01 {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

#[allow(clippy::too_many_arguments)]
fn push_code_line(
    items: &mut Vec<LaidItem>,
    start_char: u32,
    end_char: u32,
    start_byte: usize,
    end_byte: usize,
    x_offset: f32,
    width: f32,
    first_line: bool,
    inline_images: Vec<LaidInlineImage>,
) {
    items.push(LaidItem::Line(LaidLine {
        start_char,
        end_char,
        start_byte,
        end_byte,
        x_offset,
        width,
        extra_space: 0.0,
        hyphenated: false,
        first_line,
        inline_images,
    }));
}

#[allow(clippy::too_many_arguments, unused_assignments)]
fn layout_code_segment(
    req: &RichLayoutRequest,
    measure: &mut dyn GlyphMeasure,
    seg_start_char: u32,
    seg_end_char: u32,
    seg_start_byte: usize,
    seg_end_byte: usize,
    base_x: f32,
    cell_w: f32,
    space_w: f32,
    left_indent: f32,
    right_indent: f32,
    base_style: InlineStyle,
    base_size: f32,
    ascii_text: bool,
    small_images: &[SmallInlineImage],
    first_line: &mut bool,
    items: &mut Vec<LaidItem>,
) {
    let text = req.text;
    let para = req.paragraph;
    let wrap_extra = (2.0 * cell_w).min((req.max_w - right_indent - base_x).max(0.0) * 0.4);
    let wrap_x = base_x + wrap_extra;
    let line_right = (req.max_w - right_indent).max(base_x + 1.0);

    // Trim leading/trailing whitespace from the hard line segment.
    let mut start_char = seg_start_char;
    let mut start_byte = seg_start_byte;
    let mut end_char = seg_end_char;
    let mut end_byte = seg_end_byte;
    while start_byte < end_byte {
        let ch = text[start_byte..].chars().next().expect("non-empty slice");
        if !ch.is_whitespace() {
            break;
        }
        start_byte += ch.len_utf8();
        start_char += 1;
    }
    while end_byte > start_byte {
        let Some(ch) = text[start_byte..end_byte].chars().next_back() else {
            break;
        };
        if !ch.is_whitespace() {
            break;
        }
        end_byte -= ch.len_utf8();
        end_char -= 1;
    }
    if start_char >= end_char && small_images.is_empty() {
        push_code_line(
            items,
            seg_start_char,
            seg_start_char,
            seg_start_byte,
            seg_start_byte,
            base_x.min(left_indent + (req.max_w - left_indent).max(0.0)),
            0.0,
            *first_line,
            Vec::new(),
        );
        *first_line = false;
        return;
    }

    let mut line_origin = base_x;
    let mut line_active = false;
    let mut line_text_started = false;
    let mut line_start_char = 0u32;
    let mut line_end_char = 0u32;
    let mut line_start_byte = 0usize;
    let mut line_end_byte = 0usize;
    let mut line_width = 0.0f32;
    let mut line_images: Vec<LaidInlineImage> = Vec::new();

    macro_rules! flush_line {
        () => {{
            push_code_line(
                items,
                line_start_char,
                line_end_char,
                line_start_byte,
                line_end_byte,
                line_origin,
                line_width,
                *first_line,
                std::mem::take(&mut line_images),
            );
            *first_line = false;
            line_active = false;
            line_text_started = false;
            line_width = 0.0;
            line_origin = wrap_x;
            line_start_char = 0;
            line_end_char = 0;
            line_start_byte = 0;
            line_end_byte = 0;
        }};
    }

    let mut byte_pos = start_byte;
    let mut char_pos = start_char;
    let mut pending_space = false;
    let mut image_i = 0usize;
    while byte_pos < end_byte
        || (image_i < small_images.len() && small_images[image_i].at_char <= seg_end_char)
    {
        if image_i < small_images.len() && small_images[image_i].at_char <= char_pos {
            let mut image = small_images[image_i];
            image_i += 1;
            let gap_after = inline_image_gap(text, image.at_char, space_w);
            let advance = image.width + gap_after;
            let mut space_before = pending_space;
            pending_space = false;
            loop {
                let avail = (line_right - line_origin).max(cell_w * 0.5);
                let space_before_w = if line_active && space_before {
                    space_w
                } else {
                    0.0
                };
                if line_active && line_width + space_before_w + advance <= avail + 0.01 {
                    line_width += space_before_w;
                    let offset_x = line_width;
                    line_width += advance;
                    line_images.push(LaidInlineImage {
                        index: image.index,
                        at_char: image.at_char,
                        offset_x,
                        width: image.width,
                        height: image.height,
                        bottom_offset: image.bottom_offset,
                        advance,
                    });
                    break;
                }
                if line_active {
                    flush_line!();
                    space_before = false;
                    continue;
                }
                if image.width > avail {
                    let factor = (avail / image.width).max(0.01);
                    image.width *= factor;
                    image.height *= factor;
                }
                line_active = true;
                line_text_started = false;
                line_start_char = image.at_char;
                line_end_char = image.at_char;
                line_start_byte = byte_of_char_in_slice(text, 0, 0, image.at_char);
                line_end_byte = line_start_byte;
                let offset_x = line_width;
                line_width += advance;
                line_images.push(LaidInlineImage {
                    index: image.index,
                    at_char: image.at_char,
                    offset_x,
                    width: image.width,
                    height: image.height,
                    bottom_offset: image.bottom_offset,
                    advance,
                });
                break;
            }
            continue;
        }
        if byte_pos >= end_byte {
            break;
        }
        let ch = text[byte_pos..].chars().next().expect("non-empty slice");
        if ch.is_whitespace() || ch == '\u{ad}' || ch == '\u{200b}' {
            if ch.is_whitespace() {
                pending_space = true;
            }
            byte_pos += ch.len_utf8();
            char_pos += 1;
            continue;
        }
        let tok_byte_start = byte_pos;
        let tok_char_start = char_pos;
        let space_before = pending_space;
        pending_space = false;
        while byte_pos < end_byte {
            if image_i < small_images.len() && small_images[image_i].at_char <= char_pos {
                break;
            }
            let c = text[byte_pos..].chars().next().expect("non-empty slice");
            if c.is_whitespace() {
                break;
            }
            byte_pos += c.len_utf8();
            char_pos += 1;
            if c == '\u{ad}' || c == '\u{200b}' {
                continue;
            }
            if code_punctuation(c) {
                break;
            }
        }
        let tok_byte_end = byte_pos;
        let tok_char_end = char_pos;

        let mut piece_byte_start = tok_byte_start;
        let mut piece_char_start = tok_char_start;
        let mut piece_space_before = space_before;
        loop {
            let piece_byte_end = tok_byte_end;
            let piece_char_end = tok_char_end;
            let remaining = piece_char_end - piece_char_start;
            if remaining == 0 {
                break;
            }
            let avail = (line_right - line_origin).max(cell_w * 0.5);
            let piece_width = code_range_width(
                measure,
                text,
                piece_byte_start,
                piece_byte_end,
                piece_char_start,
                piece_char_end,
                para,
                base_style,
                req.typeface,
                base_size,
                cell_w,
                ascii_text,
            );
            let space_before_w = if line_active && piece_space_before {
                space_w
            } else {
                0.0
            };
            if line_width + space_before_w + piece_width <= avail + 0.01 {
                if !line_active {
                    line_active = true;
                    line_text_started = true;
                    line_start_char = piece_char_start;
                    line_start_byte = piece_byte_start;
                    line_width = 0.0;
                } else if !line_text_started {
                    line_text_started = true;
                }
                if space_before_w > 0.0 {
                    line_width += space_before_w;
                }
                line_width += piece_width;
                line_end_char = piece_char_end;
                line_end_byte = piece_byte_end;
                break;
            }
            if line_active && line_width > 0.0 {
                flush_line!();
                piece_space_before = false;
                continue;
            }
            // The token is wider than a whole line: split it at characters.
            let split_chars = code_split_chars(
                measure,
                text,
                piece_byte_start,
                piece_char_start,
                remaining,
                avail,
                para,
                base_style,
                req.typeface,
                base_size,
                cell_w,
                ascii_text,
            );
            if split_chars >= remaining {
                // A single character wider than the line still makes progress.
                line_active = true;
                if !line_text_started {
                    line_start_char = piece_char_start;
                    line_start_byte = piece_byte_start;
                    line_text_started = true;
                }
                line_width = piece_width;
                line_end_char = piece_char_end;
                line_end_byte = piece_byte_end;
                break;
            }
            let split_bytes = if ascii_text {
                piece_byte_start + split_chars as usize
            } else {
                byte_of_char_in_slice(
                    text,
                    piece_byte_start,
                    piece_char_start,
                    piece_char_start + split_chars,
                )
            };
            let prefix_w = code_range_width(
                measure,
                text,
                piece_byte_start,
                split_bytes,
                piece_char_start,
                piece_char_start + split_chars,
                para,
                base_style,
                req.typeface,
                base_size,
                cell_w,
                ascii_text,
            );
            line_active = true;
            if !line_text_started {
                line_start_char = piece_char_start;
                line_start_byte = piece_byte_start;
                line_text_started = true;
            }
            line_width = prefix_w;
            line_end_char = piece_char_start + split_chars;
            line_end_byte = split_bytes;
            flush_line!();
            piece_byte_start = split_bytes;
            piece_char_start += split_chars;
            piece_space_before = false;
        }
    }
    if line_active {
        flush_line!();
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_code_paragraph(req: &RichLayoutRequest, measure: &mut dyn GlyphMeasure) -> Vec<LaidItem> {
    let para = req.paragraph;
    let block = &para.block;
    let base_style = block_base_style(block);
    let base_size = req.font_size * block.font_scale.clamp(0.4, 4.0);
    let base_face = font_face(req.typeface, base_style);
    let base_styled_size = base_size * style_size_factor(base_style);
    let (space_w, _) = measure.space_and_hyphen(base_face, base_styled_size);
    let cell_w = measure.measure("0", base_face, base_styled_size).max(0.1);
    let left_indent = block.indent_left_em * base_size;
    let right_indent = block.indent_right_em * base_size;
    let full_avail = (req.max_w - left_indent - right_indent).max(20.0);
    let text = req.text;
    let ascii_text = text.is_ascii();
    let forced = para.forced_breaks();
    let indents = para.pre_line_indents();
    let code_line_h = block_line_height(block, req.font_size, req.line_height);
    let small_specs: Vec<SmallInlineImage> = para
        .inline_images()
        .iter()
        .enumerate()
        .filter_map(|(i, img)| {
            inline_image_small(img, i as u32, req.font_size, code_line_h, req.max_w)
        })
        .collect();
    let mut items: Vec<LaidItem> = Vec::new();
    let mut first_line = true;

    let mut byte_pos = 0usize;
    let mut char_pos = 0u32;
    let mut seg_start_char = 0u32;
    let mut seg_start_byte = 0usize;
    let mut force_i = 0usize;
    let mut line_idx = 0u32;
    let mut any_line = false;
    let total_chars = text.chars().count() as u32;

    #[allow(clippy::too_many_arguments)]
    let emit_segment = |seg_start_char: u32,
                        seg_end_char: u32,
                        seg_start_byte: usize,
                        seg_end_byte: usize,
                        include_end: bool,
                        line_idx: u32,
                        items: &mut Vec<LaidItem>,
                        first_line: &mut bool,
                        measure: &mut dyn GlyphMeasure| {
        let indent_cells = indents.get(line_idx as usize).copied().unwrap_or(0);
        let max_indent = (full_avail * 0.6).max(0.0);
        let indent_px = (indent_cells as f32 * cell_w).min(max_indent);
        let base_x = left_indent + indent_px;
        let segment_images: Vec<SmallInlineImage> = small_specs
            .iter()
            .copied()
            .filter(|s| {
                s.at_char >= seg_start_char
                    && (s.at_char < seg_end_char || (include_end && s.at_char == seg_end_char))
            })
            .collect();
        layout_code_segment(
            req,
            measure,
            seg_start_char,
            seg_end_char,
            seg_start_byte,
            seg_end_byte,
            base_x,
            cell_w,
            space_w,
            left_indent,
            right_indent,
            base_style,
            base_size,
            ascii_text,
            &segment_images,
            first_line,
            items,
        );
    };

    loop {
        let at_break = forced.get(force_i).copied() == Some(char_pos);
        let at_end = byte_pos >= text.len();
        if at_break {
            let empty = seg_start_char == char_pos;
            let leading_forced = line_idx == 0 && empty && !any_line;
            if !leading_forced {
                emit_segment(
                    seg_start_char,
                    char_pos,
                    seg_start_byte,
                    byte_pos,
                    false,
                    line_idx,
                    &mut items,
                    &mut first_line,
                    measure,
                );
                any_line = true;
            }
            line_idx += 1;
            seg_start_char = char_pos;
            seg_start_byte = byte_pos;
            force_i += 1;
            continue;
        }
        if at_end {
            if seg_start_char < char_pos || (!any_line && total_chars > 0 && forced.is_empty()) {
                emit_segment(
                    seg_start_char,
                    char_pos,
                    seg_start_byte,
                    byte_pos,
                    true,
                    line_idx,
                    &mut items,
                    &mut first_line,
                    measure,
                );
            }
            break;
        }
        let ch = text[byte_pos..].chars().next().expect("non-empty slice");
        byte_pos += ch.len_utf8();
        char_pos += 1;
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
            inline_images: Vec::new(),
        }));
    }
    items
}

/// Break one rich paragraph into positioned lines (and inline image events).
#[allow(unused_assignments)]
pub fn layout_paragraph(req: &RichLayoutRequest, measure: &mut dyn GlyphMeasure) -> Vec<LaidItem> {
    let para = req.paragraph;
    let block = &para.block;
    if matches!(block.kind, BlockKind::Pre) {
        return layout_code_paragraph(req, measure);
    }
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
    let space_stretch_limit = 4.0f32;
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
    let image_specs: Vec<Option<SmallInlineImage>> = if has_images {
        images
            .iter()
            .enumerate()
            .map(|(i, img)| {
                inline_image_small(img, i as u32, req.font_size, req.line_height, req.max_w)
            })
            .collect()
    } else {
        Vec::new()
    };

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
    let mut pending_small: Vec<SmallInlineImage> = Vec::new();

    let text_len = text.len();

    // Queue images whose at_char is at/after the current character.
    let queue_images_at = |char_at: u32,
                           cursor: &mut usize,
                           pending_large: &mut Vec<(u32, u32)>,
                           pending_small: &mut Vec<SmallInlineImage>,
                           specs: &[Option<SmallInlineImage>]| {
        while *cursor < images.len() && images[*cursor].at_char <= char_at {
            let idx = *cursor as u32;
            if let Some(spec) = specs.get(*cursor).copied().flatten() {
                pending_small.push(spec);
            } else {
                pending_large.push((idx, images[*cursor].at_char));
            }
            *cursor += 1;
        }
    };

    'outer: while byte_pos < text_len
        || pending_word.is_some()
        || !pending_images.is_empty()
        || !pending_small.is_empty()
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
                if !line.text_started {
                    if !line.has_content {
                        line.start_char = word.char_start;
                        line.start_byte = word.byte_start;
                    }
                    line.text_started = true;
                }
                line.has_content = true;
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
                if justify
                    && n_cands == 0
                    && !(word.byte_end >= text_len && line.has_content)
                    && lang.is_some()
                    && (5..=48).contains(&word.char_len())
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
                        if !line.text_started {
                            if !line.has_content {
                                line.start_char = word.char_start;
                                line.start_byte = word.byte_start;
                            }
                            line.text_started = true;
                        }
                        line.has_content = true;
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
                            std::mem::replace(&mut line, LineState::new(false)),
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
                    std::mem::replace(&mut line, LineState::new(false)),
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
            line.text_started = true;
            pending_space = false;
            finalize_line(
                std::mem::replace(&mut line, LineState::new(false)),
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
                    inline_images: Vec::new(),
                }));
                first_line_pending = false;
            }
            if line.has_content {
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(false)),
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
            queue_images_at(
                char_pos,
                &mut image_cursor,
                &mut pending_images,
                &mut pending_small,
                &image_specs,
            );
        }
        if let Some(small) = pending_small.first().copied() {
            if pending_images
                .first()
                .is_none_or(|&(large_idx, _)| small.index < large_idx)
            {
                let mut image = small;
                let mut advance = image.width + inline_image_gap(text, image.at_char, space_w);
                loop {
                    let avail_line =
                        (full_avail - if line.first_line { first_indent } else { 0.0 }).max(1.0);
                    let space_before = if pending_space && line.has_content {
                        space_w
                    } else {
                        0.0
                    };
                    let available = (avail_line - line.width - space_before).max(0.0);
                    if image.width > avail_line && !line.has_content {
                        let factor = (avail_line / image.width).max(0.01);
                        image.width *= factor;
                        image.height *= factor;
                        advance = image.width + inline_image_gap(text, image.at_char, space_w);
                    }
                    if space_before + advance <= available + 0.01
                        || (!line.has_content && image.width > 0.0)
                    {
                        if line.has_content && space_before > 0.0 {
                            line.width += space_before;
                            line.spaces += 1;
                        }
                        let offset_x = line.width;
                        line.width += advance;
                        let was_empty = !line.has_content;
                        line.has_content = true;
                        if was_empty && !line.text_started {
                            line.start_char = image.at_char;
                            line.end_char = image.at_char;
                            let at_byte = byte_of_char_in_slice(text, 0, 0, image.at_char);
                            line.start_byte = at_byte;
                            line.end_byte = at_byte;
                        }
                        line.inline_images.push(LaidInlineImage {
                            index: image.index,
                            at_char: image.at_char,
                            offset_x,
                            width: image.width,
                            height: image.height,
                            bottom_offset: image.bottom_offset,
                            advance,
                        });
                        pending_small.remove(0);
                        pending_space = false;
                        break;
                    }
                    if line.has_content {
                        finalize_line(
                            std::mem::replace(&mut line, LineState::new(false)),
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
                        continue;
                    }
                    // An empty line always takes a scaled image; avoid a loop.
                    let offset_x = line.width;
                    line.width += advance;
                    line.has_content = true;
                    line.start_char = image.at_char;
                    line.end_char = image.at_char;
                    let at_byte = byte_of_char_in_slice(text, 0, 0, image.at_char);
                    line.start_byte = at_byte;
                    line.end_byte = at_byte;
                    line.inline_images.push(LaidInlineImage {
                        index: image.index,
                        at_char: image.at_char,
                        offset_x,
                        width: image.width,
                        height: image.height,
                        bottom_offset: image.bottom_offset,
                        advance,
                    });
                    pending_small.remove(0);
                    pending_space = false;
                    break;
                }
                continue 'outer;
            }
        }
        if let Some(&(img_idx, at_char)) = pending_images.first() {
            if line.has_content {
                finalize_line(
                    std::mem::replace(&mut line, LineState::new(false)),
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
    queue_images_at(
        total_chars,
        &mut image_cursor,
        &mut pending_images,
        &mut pending_small,
        &image_specs,
    );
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
            inline_images: Vec::new(),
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
    line_count: u32,
    has_aside: bool,
    fill: PageFill,
}

/// What `fill_page` needs to spread the space left below a page's last line.
#[derive(Clone, Copy)]
struct PageFill {
    last_baseline: f32,
    base_font: f32,
    line_h: f32,
    /// Set for the last page of a chapter, which may end early.
    chapter_end: bool,
}

/// Extra space for each of the `gaps` between the lines of a page, so that the
/// last line sits on the last allowed baseline. A page rarely holds a whole
/// number of lines, and the widow and orphan rules move a line or two to the
/// next page; without this the bottom margin varies from page to page.
///
/// Returns 0 when the space is no such leftover: the end of a chapter, or a
/// large gap before a picture or heading that did not fit, where the lines
/// would get visibly too loose.
pub fn page_fill_gap(leftover: f32, gaps: usize, line_h: f32, chapter_end: bool) -> f32 {
    if gaps == 0 || leftover <= 0.0 || (chapter_end && leftover >= line_h) {
        return 0.0;
    }
    let extra = leftover / gaps as f32;
    if extra > line_h * 0.3 {
        0.0
    } else {
        extra
    }
}

/// Move the units of a finished page down so that it ends at the bottom margin.
/// Everything on one baseline (table cells, labels, icons) moves together, and
/// rules move with the line above them.
fn fill_page(units: &mut [RichUnit], fill: PageFill) {
    const SAME_ROW: f32 = 1.0;
    let mut rows: Vec<f32> = units
        .iter()
        .filter_map(|u| match u {
            RichUnit::Line(l) => Some(l.baseline),
            RichUnit::TableLabel(l) => Some(l.baseline),
            _ => None,
        })
        .collect();
    let body_bottom = fill.last_baseline + fill.base_font * 0.3;
    let mut leftover = rows
        .iter()
        .fold(f32::INFINITY, |room, b| room.min(fill.last_baseline - b));
    // A picture is a row of its own, unless it is an icon beside a text line.
    let text_rows = rows.len();
    for unit in units.iter() {
        if let RichUnit::Image(img) = unit {
            let bottom = img.y + img.height;
            leftover = leftover.min(body_bottom - bottom);
            if !rows[..text_rows]
                .iter()
                .any(|b| (img.y..=bottom + SAME_ROW).contains(b))
            {
                rows.push(img.y);
            }
        }
    }
    rows.sort_by(f32::total_cmp);
    rows.dedup_by(|b, a| *b - *a < SAME_ROW);
    let extra = page_fill_gap(
        leftover,
        rows.len().saturating_sub(1),
        fill.line_h,
        fill.chapter_end,
    );
    if extra <= 0.0 {
        return;
    }
    // Shift of the last row that starts at or above `y`.
    let shift = |y: f32| {
        let row = rows.partition_point(|&r| r <= y + 0.01);
        row.saturating_sub(1) as f32 * extra
    };
    let mut line_shifts: Vec<f32> = Vec::new();
    for unit in units.iter_mut() {
        match unit {
            RichUnit::Line(l) => {
                let d = shift(l.baseline);
                line_shifts.push(d);
                l.baseline += d;
            }
            RichUnit::TableLabel(l) => l.baseline += shift(l.baseline),
            RichUnit::Rule(rule) => rule.y += shift(rule.y),
            RichUnit::InlineImage(img) => {
                img.y += line_shifts
                    .get(img.line_index as usize)
                    .copied()
                    .unwrap_or(0.0);
            }
            RichUnit::Image(img) => {
                let bottom = img.y + img.height;
                let row = rows
                    .iter()
                    .copied()
                    .find(|r| (img.y..=bottom + SAME_ROW).contains(r))
                    .unwrap_or(img.y);
                img.y += shift(row);
            }
        }
    }
}

impl PageAccum {
    fn new(
        chapter_index: usize,
        chapter_title: String,
        spine_index: usize,
        fill: PageFill,
    ) -> Self {
        Self {
            chapter_index,
            chapter_title,
            spine_index,
            anchor_para: None,
            anchor_char: 0,
            units: Vec::with_capacity(20),
            chunks: Vec::with_capacity(4),
            line_count: 0,
            has_aside: false,
            fill,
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

/// Picture size on the page: its own size next to the text (a book pixel is
/// 1/16 of the body type, as in a browser), shrunk to fit. A small icon stays
/// small.
fn fit_image(iw: u32, ih: u32, max_w: f32, max_h: f32, base_font: f32) -> (f32, f32) {
    let iw = iw.max(1) as f32;
    let ih = ih.max(1) as f32;
    let scale = (max_w / iw).min(max_h / ih).min(base_font / 16.0).max(0.01);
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
    let mut units = std::mem::take(&mut acc.units);
    fill_page(&mut units, acc.fill);
    let mut aside_groups: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut active_aside: Option<(f32, f32, f32, f32)> = None;
    if acc.has_aside {
        for unit in &units {
            if let RichUnit::Line(line) = unit {
                if line.flags & LINE_ASIDE != 0 {
                    let fs = line.font_size;
                    let top = line.baseline - fs * 0.95;
                    let bottom = line.baseline + fs * 0.42;
                    let x = (line.x - fs * 0.50).max(0.0);
                    if let Some((ax, atop, abot, afs)) = active_aside {
                        if (ax - x).abs() < 2.0 && top <= abot + fs * 0.55 {
                            active_aside = Some((ax, atop, abot.max(bottom), afs));
                            continue;
                        }
                        aside_groups.push((ax, atop, abot, afs));
                    }
                    active_aside = Some((x, top, bottom, fs));
                } else if let Some(group) = active_aside.take() {
                    aside_groups.push(group);
                }
            }
        }
    }
    if let Some(group) = active_aside {
        aside_groups.push(group);
    }
    for (x, top, bottom, fs) in aside_groups {
        units.push(RichUnit::Rule(RichRuleBox {
            x,
            y: top,
            width: (fs * 0.05).max(1.5),
            height: (bottom - top).max(1.0),
        }));
    }
    layouts.push(RichPageLayout { units });
    acc.units = Vec::with_capacity(20);
    acc.chunks.clear();
    acc.line_count = 0;
    acc.has_aside = false;
    acc.anchor_para = None;
    acc.anchor_char = 0;
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

struct TableModel {
    ncols: usize,
    widths: Vec<f32>,
    col_x: Vec<f32>,
    table_left: f32,
    total_width: f32,
    stacked: bool,
    header_para: Option<usize>,
    numeric: Vec<bool>,
    /// Starting column for each cell of a row (keyed by row index).
    placements: HashMap<u32, Vec<usize>>,
}

#[derive(Clone)]
struct LaidTableRow {
    lines: Vec<(u32, LaidLine)>,
    labels: Vec<(u32, f32, Box<str>)>, // vertical line, label width, text (with colon)
    line_count: u32,
    line_height: f32,
    block_size: f32,
    para_index: usize,
    header: bool,
}

fn char_byte_offsets(text: &str) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (b, _) in text.char_indices() {
        out.push(b);
    }
    out.push(text.len());
    out
}

fn trimmed_cell_range(
    text: &str,
    offsets: &[usize],
    cell: &TableCell,
) -> Option<(u32, u32, usize, usize)> {
    let total = offsets.len().saturating_sub(1) as u32;
    let sc = cell.start_char.min(total);
    let ec = cell.end_char.min(total).max(sc);
    let mut start_char = sc;
    let mut start_byte = offsets[sc as usize];
    let mut end_char = ec;
    let mut end_byte = offsets[ec as usize];
    while start_byte < end_byte {
        let ch = text[start_byte..].chars().next()?;
        if !ch.is_whitespace() {
            break;
        }
        start_byte += ch.len_utf8();
        start_char += 1;
    }
    while end_byte > start_byte {
        let ch = text[start_byte..end_byte].chars().next_back()?;
        if !ch.is_whitespace() {
            break;
        }
        end_byte -= ch.len_utf8();
        end_char -= 1;
    }
    if start_char >= end_char {
        None
    } else {
        Some((start_char, end_char, start_byte, end_byte))
    }
}

fn cell_image_indices(para: &RichParagraph, cell: &TableCell) -> Vec<usize> {
    let sc = cell.start_char;
    let ec = cell.end_char;
    para.inline_images()
        .iter()
        .enumerate()
        .filter(|(_, img)| img.at_char >= sc && img.at_char <= ec && (img.at_char > sc || sc == 0))
        .map(|(i, _)| i)
        .collect()
}

fn looks_numeric(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    let mut digits = false;
    for ch in t.chars() {
        if ch.is_ascii_digit() {
            digits = true;
        } else if !matches!(
            ch,
            '.' | ',' | '+' | '-' | '%' | '/' | '$' | '€' | '£' | ' ' | '\u{a0}'
        ) {
            return false;
        }
    }
    digits
}

/// Largest table grid kept as columns; bigger tables fall back to rows.
const MAX_TABLE_COLUMNS: usize = 256;
/// Largest table kept as columns; longer tables flow as ordinary rows.
const MAX_TABLE_ROWS: usize = 4096;

#[allow(clippy::too_many_arguments)]
fn build_table_models(
    paragraphs: &[String],
    rich_chapter: &RichChapter,
    base_font: f32,
    base_line_h: f32,
    max_w: f32,
    typeface: Typeface,
    language: Option<Language>,
    measure: &dyn LineMeasure,
) -> HashMap<u32, TableModel> {
    struct RowRef<'a> {
        p_idx: usize,
        para: &'a RichParagraph,
        row: &'a TableRowMeta,
    }
    let mut grouped: HashMap<u32, Vec<RowRef>> = HashMap::new();
    for (p_idx, para) in rich_chapter.paragraphs.iter().enumerate() {
        if let Some(row) = para.table_row() {
            if paragraphs.get(p_idx).is_some() {
                grouped
                    .entry(row.table_id)
                    .or_default()
                    .push(RowRef { p_idx, para, row });
            }
        }
    }
    let mut models = HashMap::new();
    for (table_id, rows) in grouped {
        let row_count = rows.len();
        if row_count > MAX_TABLE_ROWS {
            continue;
        }
        let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); row_count];
        let mut placements_map: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut ncols = 0usize;
        let mut overflow = false;
        'rows: for (ri, row) in rows.iter().enumerate() {
            let mut col = 0usize;
            let mut row_placements = Vec::with_capacity(row.row.cells.len());
            for cell in row.row.cells.iter() {
                let span = cell.colspan.max(1) as usize;
                while col < occupied[ri].len() && occupied[ri][col] {
                    col += 1;
                }
                row_placements.push(col);
                let end = col.saturating_add(span);
                if end > MAX_TABLE_COLUMNS {
                    overflow = true;
                    break 'rows;
                }
                if end > ncols {
                    ncols = end;
                    for slots in occupied.iter_mut() {
                        slots.resize(ncols, false);
                    }
                }
                let row_span = (cell.rowspan.max(1) as usize).min(row_count - ri);
                for slots in occupied.iter_mut().skip(ri).take(row_span) {
                    if slots.len() < end {
                        slots.resize(end, false);
                    }
                    for slot in slots.iter_mut().take(end).skip(col) {
                        *slot = true;
                    }
                }
                col = end;
            }
            placements_map.insert(row.row.row_index, row_placements);
        }
        if overflow || ncols == 0 {
            continue;
        }
        let first = &rows[0];
        let first_base_size = base_font * first.para.block.font_scale.clamp(0.4, 4.0);
        let table_left = first.para.block.indent_left_em * first_base_size;
        let right_indent = first.para.block.indent_right_em * first_base_size;
        let max_w = max_w.max(200.0);
        let avail_w = (max_w - table_left - right_indent).max(40.0);
        let body_style = block_base_style(&first.para.block);
        let body_face = font_face(typeface, body_style);
        let body_size = first_base_size * style_size_factor(body_style);
        let six_chars = measure
            .measure_face("000000", body_face, body_size)
            .max(body_size * 1.5);
        let gap = (base_font * 0.8).max(8.0);
        let avail_cols = (avail_w - gap * (ncols.saturating_sub(1) as f32)).max(1.0);
        if ncols > 1 && (avail_cols / ncols as f32) < six_chars {
            let header_para = rows.iter().find(|r| r.row.header).map(|r| r.p_idx);
            models.insert(
                table_id,
                TableModel {
                    ncols,
                    widths: Vec::new(),
                    col_x: Vec::new(),
                    table_left,
                    total_width: avail_w,
                    stacked: true,
                    header_para,
                    numeric: vec![false; ncols],
                    placements: placements_map.clone(),
                },
            );
            continue;
        }
        let mut natural = vec![0.0f32; ncols];
        let mut min_word = vec![0.0f32; ncols];
        let mut numeric = vec![true; ncols];
        let mut has_numeric_data = vec![false; ncols];
        let mut constraints: Vec<(usize, usize, f32)> = Vec::new();
        for row in &rows {
            let text = &paragraphs[row.p_idx];
            let offsets = char_byte_offsets(text);
            let req = RichLayoutRequest {
                text,
                paragraph: row.para,
                max_w: f32::MAX / 4.0,
                font_size: base_font,
                line_height: base_line_h,
                typeface,
                language,
            };
            let row_line_h = block_line_height(&row.para.block, base_font, base_line_h);
            let row_placements = placements_map
                .get(&row.row.row_index)
                .cloned()
                .unwrap_or_default();
            for (cell_idx, cell) in row.row.cells.iter().enumerate() {
                let span = cell.colspan.max(1) as usize;
                let col = row_placements.get(cell_idx).copied().unwrap_or(0);
                let col_end = (col + span).min(ncols);
                if col >= ncols {
                    break;
                }
                let trimmed = trimmed_cell_range(text, &offsets, cell);
                let mut width = 0.0f32;
                let mut word_w = 0.0f32;
                if let Some((cs, ce, bs, be)) = trimmed {
                    width += measure.measure_rich(&req, bs, be, cs, ce);
                    let slice = &text[bs..be];
                    let mut word_start: Option<(usize, u32)> = None;
                    let mut local_char = cs;
                    for (rel_b, ch) in slice.char_indices() {
                        if ch.is_whitespace() {
                            if let Some((wb, wc)) = word_start.take() {
                                let end_b = bs + rel_b;
                                let w = measure.measure_rich(&req, wb, end_b, wc, local_char);
                                word_w = word_w.max(w);
                            }
                        } else if word_start.is_none() {
                            word_start = Some((bs + rel_b, local_char));
                        }
                        local_char += 1;
                    }
                    if let Some((wb, wc)) = word_start {
                        let w = measure.measure_rich(&req, wb, be, wc, local_char);
                        word_w = word_w.max(w);
                    }
                    if !row.para.block.bold() && !row.row.header && col_end == col + 1 {
                        has_numeric_data[col] = true;
                        numeric[col] = numeric[col] && looks_numeric(slice);
                    }
                }
                let cell_images = cell_image_indices(row.para, cell);
                for &img_idx in &cell_images {
                    if let Some(img) = row.para.inline_images().get(img_idx) {
                        if let Some(spec) =
                            inline_image_small(img, img_idx as u32, base_font, row_line_h, avail_w)
                        {
                            width += spec.width;
                        }
                    }
                }
                if !cell_images.is_empty() {
                    let natural_lines = layout_cell(
                        text,
                        row.para,
                        &offsets,
                        cell,
                        0.0,
                        1_000_000.0,
                        Align::Left,
                        base_font,
                        base_line_h,
                        typeface,
                        language,
                        measure,
                    );
                    let natural_w = natural_lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
                    width = width.max(natural_w);
                }
                if span == 1 {
                    natural[col] = natural[col].max(width);
                    min_word[col] = min_word[col].max(word_w.min(width));
                } else {
                    constraints.push((col, col_end, width));
                }
            }
        }
        for &(col, col_end, need) in &constraints {
            let gaps = gap * col_end.saturating_sub(col + 1) as f32;
            let cur: f32 = natural[col..col_end].iter().sum::<f32>() + gaps;
            if need > cur && col_end > col {
                let extra = (need - cur) / (col_end - col) as f32;
                for w in &mut natural[col..col_end] {
                    *w += extra;
                }
            }
        }
        let natural_sum: f32 = natural.iter().sum();
        let mins: Vec<f32> = (0..ncols)
            .map(|i| {
                if natural[i] <= six_chars {
                    natural[i]
                } else {
                    natural[i].min(six_chars.max(min_word[i])).min(avail_cols)
                }
            })
            .collect();
        let min_sum: f32 = mins.iter().sum();
        let stacked =
            ncols > 1 && (min_sum > avail_cols || (avail_cols / ncols as f32) < six_chars);
        if stacked {
            let header_para = rows.iter().find(|r| r.row.header).map(|r| r.p_idx);
            models.insert(
                table_id,
                TableModel {
                    ncols,
                    widths: Vec::new(),
                    col_x: Vec::new(),
                    table_left,
                    total_width: avail_w,
                    stacked: true,
                    header_para,
                    numeric,
                    placements: placements_map.clone(),
                },
            );
            continue;
        }
        let widths: Vec<f32> = if natural_sum <= avail_cols {
            natural
        } else {
            let scale = if natural_sum > min_sum {
                ((avail_cols - min_sum) / (natural_sum - min_sum)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (0..ncols)
                .map(|i| mins[i] + (natural[i] - mins[i]) * scale)
                .collect()
        };
        let mut col_x = Vec::with_capacity(ncols);
        let mut x = table_left;
        for (i, w) in widths.iter().enumerate() {
            col_x.push(x);
            x += *w;
            if i + 1 < ncols {
                x += gap;
            }
        }
        let total_width = (x - table_left).max(1.0);
        let header_para = rows.iter().find(|r| r.row.header).map(|r| r.p_idx);
        let numeric = (0..ncols)
            .map(|i| has_numeric_data[i] && numeric[i])
            .collect();
        models.insert(
            table_id,
            TableModel {
                ncols,
                widths,
                col_x,
                table_left,
                total_width,
                stacked: false,
                header_para,
                numeric,
                placements: placements_map,
            },
        );
    }
    models
}

#[allow(clippy::too_many_arguments)]
fn layout_cell(
    row_text: &str,
    row_para: &RichParagraph,
    row_offsets: &[usize],
    cell: &TableCell,
    cell_x: f32,
    cell_width: f32,
    align: Align,
    base_font: f32,
    base_line_h: f32,
    typeface: Typeface,
    language: Option<Language>,
    measure: &dyn LineMeasure,
) -> Vec<LaidLine> {
    let total = row_offsets.len().saturating_sub(1) as u32;
    let sc = cell.start_char.min(total);
    let ec = cell.end_char.min(total).max(sc);
    let raw_byte_start = row_offsets[sc as usize];
    let raw_byte_end = row_offsets[ec as usize];
    let cell_text = &row_text[raw_byte_start..raw_byte_end];
    let image_indices = cell_image_indices(row_para, cell);
    if cell_text.trim().is_empty() && image_indices.is_empty() {
        return Vec::new();
    }
    let mut temp_spans: Vec<InlineSpan> = Vec::new();
    for span in row_para.spans() {
        let s = span.start.max(sc);
        let e = span.end.min(ec);
        if s < e {
            temp_spans.push(InlineSpan {
                start: s - sc,
                end: e - sc,
                style: span.style,
            });
        }
    }
    let nbsp: Vec<u32> = row_para
        .nbsp()
        .iter()
        .filter(|&&o| o >= sc && o < ec)
        .map(|&o| o - sc)
        .collect();
    let soft: Vec<u32> = row_para
        .soft_breaks()
        .iter()
        .filter(|&&o| o > sc && o < ec)
        .map(|&o| o - sc)
        .collect();
    let mut temp_images: Vec<InlineImage> = Vec::new();
    let mut image_map: Vec<u32> = Vec::new();
    for img_idx in image_indices {
        if let Some(img) = row_para.inline_images().get(img_idx) {
            let adjusted = img.at_char.saturating_sub(sc);
            temp_images.push(InlineImage {
                at_char: adjusted,
                href: img.href.clone(),
                alt: img.alt.clone(),
                width: img.width,
                height: img.height,
            });
            image_map.push(img_idx as u32);
        }
    }
    let forced: Vec<u32> = row_para
        .forced_breaks()
        .iter()
        .filter(|&&o| o > sc && o < ec)
        .map(|&o| o - sc)
        .collect();
    let has_extra = !temp_spans.is_empty()
        || !nbsp.is_empty()
        || !soft.is_empty()
        || !temp_images.is_empty()
        || !forced.is_empty();
    let mut block = row_para.block;
    block.kind = BlockKind::Body;
    block.align = align;
    block.indent_left_em = 0.0;
    block.indent_right_em = 0.0;
    block.indent_first_em = 0.0;
    block.space_before_em = 0.0;
    block.space_after_em = 0.0;
    let temp_para = RichParagraph {
        block,
        extra: has_extra.then(|| {
            Box::new(ParaExtra {
                spans: temp_spans.into_boxed_slice(),
                nbsp: nbsp.into_boxed_slice(),
                soft_breaks: soft.into_boxed_slice(),
                inline_images: temp_images.into_boxed_slice(),
                before: Box::new([]),
                forced_breaks: forced.into_boxed_slice(),
                pre_line_indents: Box::new([]),
                table_row: None,
                dd_icon: None,
                links: Box::new([]),
            })
        }),
    };
    let req = RichLayoutRequest {
        text: cell_text,
        paragraph: &temp_para,
        max_w: cell_width.max(1.0),
        font_size: base_font,
        line_height: base_line_h,
        typeface,
        language,
    };
    let items = measure.layout_rich(&req).unwrap_or_default();
    let mut out = Vec::new();
    for item in items {
        if let LaidItem::Line(mut line) = item {
            line.start_char += sc;
            line.end_char += sc;
            line.start_byte += raw_byte_start;
            line.end_byte += raw_byte_start;
            line.x_offset += cell_x;
            for img in &mut line.inline_images {
                if let Some(&orig) = image_map.get(img.index as usize) {
                    img.index = orig;
                }
            }
            out.push(line);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn layout_table_row_at(
    p_idx: usize,
    paragraphs: &[String],
    rich_chapter: &RichChapter,
    model: &TableModel,
    base_font: f32,
    base_line_h: f32,
    typeface: Typeface,
    language: Option<Language>,
    measure: &dyn LineMeasure,
) -> Option<LaidTableRow> {
    let row_text = paragraphs.get(p_idx)?;
    let para = rich_chapter.paragraphs.get(p_idx)?;
    let row = para.table_row()?;
    let block_size = base_font * para.block.font_scale.clamp(0.4, 4.0);
    let line_height = block_line_height(&para.block, base_font, base_line_h);
    if model.stacked {
        let mut lines: Vec<(u32, LaidLine)> = Vec::new();
        let mut labels: Vec<(u32, f32, Box<str>)> = Vec::new();
        let mut vertical = 0u32;
        let header_para = model.header_para;
        let row_placements = model
            .placements
            .get(&row.row_index)
            .cloned()
            .unwrap_or_default();
        for (cell_idx, cell) in row.cells.iter().enumerate() {
            let col_start = row_placements.get(cell_idx).copied().unwrap_or(0);
            if row.header {
                continue;
            }
            let mut label_text: Option<String> = None;
            if let Some(hp) = header_para {
                if let Some(h_text) = paragraphs.get(hp) {
                    if let Some(h_para) = rich_chapter.paragraphs.get(hp) {
                        if let Some(h_row) = h_para.table_row() {
                            let h_placements = model
                                .placements
                                .get(&h_row.row_index)
                                .cloned()
                                .unwrap_or_default();
                            for (h_idx, h_cell) in h_row.cells.iter().enumerate() {
                                let h_col = h_placements.get(h_idx).copied().unwrap_or(h_idx);
                                if h_col == col_start {
                                    let offsets = char_byte_offsets(h_text);
                                    if let Some((cs, ce, bs, be)) =
                                        trimmed_cell_range(h_text, &offsets, h_cell)
                                    {
                                        label_text = Some(format!("{}: ", h_text[bs..be].trim()));
                                        let _ = (cs, ce);
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let label = label_text.unwrap_or_default();
            let label_style = FontFace::SerifBold;
            let label_size = block_size;
            let label_w = if label.is_empty() {
                0.0
            } else {
                measure.measure_face(&label, label_style, label_size)
            };
            // A long label gets a line of its own.
            let own_line = label_w > model.total_width * 0.5;
            let inset = if own_line { 0.0 } else { label_w };
            let value_w = (model.total_width - inset).max(block_size * 4.0);
            let cell_x = model.table_left + inset;
            let cell_lines = layout_cell(
                row_text,
                para,
                &char_byte_offsets(row_text),
                cell,
                cell_x,
                value_w,
                Align::Left,
                base_font,
                base_line_h,
                typeface,
                language,
                measure,
            );
            if cell_lines.is_empty() {
                continue;
            }
            if !label.is_empty() {
                let mut label = label;
                while measure.measure_face(&label, label_style, label_size) > model.total_width
                    && label.chars().count() > 4
                {
                    let keep = label.chars().count() - 4;
                    label = label.chars().take(keep).collect::<String>() + "…: ";
                }
                labels.push((vertical, label_w, label.into_boxed_str()));
                if own_line {
                    vertical += 1;
                }
            }
            for (i, mut line) in cell_lines.into_iter().enumerate() {
                line.first_line = i == 0;
                lines.push((vertical, line));
                vertical += 1;
            }
        }
        let line_count = vertical.max(1);
        return Some(LaidTableRow {
            lines,
            labels,
            line_count,
            line_height,
            block_size,
            para_index: p_idx,
            header: row.header,
        });
    }
    let offsets = char_byte_offsets(row_text);
    let mut lines: Vec<(u32, LaidLine)> = Vec::new();
    let mut max_lines = 0u32;
    let row_placements = model
        .placements
        .get(&row.row_index)
        .cloned()
        .unwrap_or_default();
    for (cell_idx, cell) in row.cells.iter().enumerate() {
        let span = cell.colspan.max(1) as usize;
        let col = row_placements.get(cell_idx).copied().unwrap_or(cell_idx);
        let col_end = (col + span).min(model.ncols);
        if col >= model.ncols {
            break;
        }
        let cell_x = model.col_x.get(col).copied().unwrap_or(model.table_left);
        let mut cell_w = 0.0f32;
        for c in col..col_end {
            cell_w += model.widths.get(c).copied().unwrap_or(0.0);
        }
        if col_end > col + 1 {
            cell_w += (base_font * 0.8).max(8.0) * (col_end - col - 1) as f32;
        }
        let align = if col_end == col + 1 && model.numeric.get(col).copied().unwrap_or(false) {
            Align::Right
        } else {
            Align::Left
        };
        let cell_lines = layout_cell(
            row_text,
            para,
            &offsets,
            cell,
            cell_x,
            cell_w.max(1.0),
            align,
            base_font,
            base_line_h,
            typeface,
            language,
            measure,
        );
        max_lines = max_lines.max(cell_lines.len() as u32);
        for (line_no, line) in cell_lines.into_iter().enumerate() {
            lines.push((line_no as u32, line));
        }
    }
    Some(LaidTableRow {
        lines,
        labels: Vec::new(),
        line_count: max_lines,
        line_height,
        block_size,
        para_index: p_idx,
        header: row.header,
    })
}

fn slice_table_row(row: &LaidTableRow, from: u32, to: u32) -> LaidTableRow {
    let lines = row
        .lines
        .iter()
        .filter(|(v, _)| *v >= from && *v < to)
        .map(|(v, l)| (v - from, l.clone()))
        .collect();
    let labels = row
        .labels
        .iter()
        .filter(|(v, _, _)| *v >= from && *v < to)
        .map(|(v, w, t)| (v - from, *w, t.clone()))
        .collect();
    LaidTableRow {
        lines,
        labels,
        line_count: to.saturating_sub(from),
        line_height: row.line_height,
        block_size: row.block_size,
        para_index: row.para_index,
        header: row.header,
    }
}

#[allow(clippy::too_many_arguments)]
fn place_table_row_layout(
    row: &LaidTableRow,
    repeat: bool,
    draw_rule: bool,
    start_y: f32,
    acc: &mut PageAccum,
    pages: &mut Vec<RenderedPage>,
    layouts: &mut Vec<RichPageLayout>,
    chapter_paragraphs: &[String],
    margin: f32,
    model: &TableModel,
    base_font: f32,
) -> f32 {
    let mut dummy_y = start_y;
    for (line_no, line) in &row.lines {
        let baseline = start_y + *line_no as f32 * row.line_height;
        place_text_line(
            line,
            row.para_index,
            acc,
            baseline,
            margin,
            row.block_size,
            false,
            !repeat,
            false,
            &mut dummy_y,
        );
    }
    for (line_no, _label_w, text) in &row.labels {
        let baseline = start_y + *line_no as f32 * row.line_height;
        acc.units.push(RichUnit::TableLabel(RichTableLabelBox {
            x: margin + model.table_left,
            baseline,
            font_size: row.block_size,
            text: text.clone(),
        }));
    }
    let last_baseline = start_y + row.line_count.saturating_sub(1) as f32 * row.line_height;
    let rule_x = margin + model.table_left;
    let rule_w = model.total_width;
    // Keep the row units on one page when the row fits; callers flush pages.
    let _ = pages;
    let _ = layouts;
    let _ = chapter_paragraphs;
    if draw_rule && (!row.lines.is_empty() || !row.labels.is_empty()) {
        let rule_y = last_baseline + row.block_size * 0.62;
        let rule_h = if row.header {
            (base_font * 0.06).max(2.0)
        } else {
            (base_font * 0.025).max(1.0)
        };
        acc.units.push(RichUnit::Rule(RichRuleBox {
            x: rule_x,
            y: rule_y,
            width: rule_w,
            height: rule_h,
        }));
    }
    last_baseline + row.line_height + row.block_size * 0.30
}

#[allow(clippy::too_many_arguments)]
fn place_dd_icon(
    para: &RichParagraph,
    acc: &mut PageAccum,
    baseline: f32,
    margin: f32,
    block_size: f32,
    base_font: f32,
    base_line_h: f32,
) {
    let Some(icon) = para.dd_icon() else {
        return;
    };
    let indent = para.block.indent_left_em * block_size;
    if indent <= 1.0 {
        return;
    }
    let gap = base_font * 0.20;
    let Some(spec) = inline_image_small(icon, 0, base_font, base_line_h, (indent - gap).max(1.0))
    else {
        return;
    };
    let x = (margin + indent - spec.width - gap).max(margin);
    let y = baseline + spec.bottom_offset - spec.height;
    acc.units.push(RichUnit::Image(RichImageBox {
        href: icon.href.clone(),
        alt: icon.alt.clone(),
        x,
        y,
        width: spec.width,
        height: spec.height,
    }));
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
        let table_models = build_table_models(
            &chapter.paragraphs,
            rich_chapter,
            base_font,
            base_line_h,
            max_w,
            typo.typeface,
            language,
            measure,
        );
        let mut table_headers: HashMap<usize, LaidTableRow> = HashMap::new();
        let mut header_page: HashMap<u32, usize> = HashMap::new();
        let mut stacked_header_recorded: HashMap<u32, bool> = HashMap::new();
        let mut acc = PageAccum::new(
            ch_idx,
            chapter.title.clone(),
            chapter.spine_index,
            PageFill {
                last_baseline: frame.last_baseline,
                base_font,
                line_h: base_line_h,
                chapter_end: false,
            },
        );
        let mut y = frame.first_baseline;

        for (p_idx, text) in chapter.paragraphs.iter().enumerate() {
            let default_para = RichParagraph::default();
            let para = rich_chapter.paragraphs.get(p_idx).unwrap_or(&default_para);
            let block = &para.block;
            let block_size = base_font * block.font_scale.clamp(0.4, 4.0);
            let block_line_h = block_line_height(block, base_font, base_line_h);
            let mut dd_icon_placed = false;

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
                        let reserve_below = if matches!(block.kind, BlockKind::Caption) {
                            base_line_h * 1.1
                        } else {
                            0.0
                        };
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
                            reserve_below,
                        ) {
                            return None;
                        }
                    }
                }
            }

            if let Some(row_meta) = para.table_row() {
                let table_id = row_meta.table_id;
                if let Some(model) = table_models.get(&table_id) {
                    if model.stacked && row_meta.header {
                        continue;
                    }
                    if let Some(row_layout) = layout_table_row_at(
                        p_idx,
                        &chapter.paragraphs,
                        rich_chapter,
                        model,
                        base_font,
                        base_line_h,
                        typo.typeface,
                        language,
                        measure,
                    ) {
                        let next_same = rich_chapter
                            .paragraphs
                            .get(p_idx + 1)
                            .and_then(|p| p.table_row())
                            .is_some_and(|r| r.table_id == table_id);
                        // A row taller than a page is cut like a stacked one.
                        let page_lines = ((frame.last_baseline - frame.first_baseline)
                            / row_layout.line_height)
                            .floor()
                            .max(0.0) as u32
                            + 1;
                        if model.stacked || row_layout.line_count > page_lines {
                            let mut pending_row = Some(row_layout.clone());
                            while let Some(part) = pending_row.take() {
                                if y > frame.last_baseline + 0.5 && !acc.is_empty() {
                                    flush_page(
                                        &mut acc,
                                        &mut pages,
                                        &mut layouts,
                                        &chapter.paragraphs,
                                    );
                                    y = frame.first_baseline;
                                }
                                let fit_lines = if y <= frame.last_baseline + 0.5 {
                                    (((frame.last_baseline - y) / part.line_height).floor() as u32
                                        + 1)
                                    .max(1)
                                } else {
                                    1
                                };
                                if part.line_count > fit_lines {
                                    if !acc.is_empty() {
                                        flush_page(
                                            &mut acc,
                                            &mut pages,
                                            &mut layouts,
                                            &chapter.paragraphs,
                                        );
                                        y = frame.first_baseline;
                                        pending_row = Some(part);
                                        continue;
                                    }
                                    let take = fit_lines
                                        .max(1)
                                        .min(part.line_count.saturating_sub(1).max(1));
                                    let prefix = slice_table_row(&part, 0, take);
                                    let rest = slice_table_row(&part, take, part.line_count);
                                    if model.stacked
                                        && !stacked_header_recorded
                                            .get(&table_id)
                                            .copied()
                                            .unwrap_or(false)
                                    {
                                        if let Some(hp) = model.header_para {
                                            if let Some(h_text) = chapter.paragraphs.get(hp) {
                                                let nchars = h_text.chars().count() as u32;
                                                if nchars > 0 {
                                                    acc.add_line(hp, 0, nchars, 0, h_text.len());
                                                    acc.note_anchor(hp, 0);
                                                }
                                            }
                                        }
                                        stacked_header_recorded.insert(table_id, true);
                                    }
                                    let start_y = y.max(frame.first_baseline);
                                    let _ = place_table_row_layout(
                                        &prefix,
                                        false,
                                        true,
                                        start_y,
                                        &mut acc,
                                        &mut pages,
                                        &mut layouts,
                                        &chapter.paragraphs,
                                        margin,
                                        model,
                                        base_font,
                                    );
                                    flush_page(
                                        &mut acc,
                                        &mut pages,
                                        &mut layouts,
                                        &chapter.paragraphs,
                                    );
                                    y = frame.first_baseline;
                                    pending_row = Some(rest);
                                    continue;
                                }
                                if model.stacked
                                    && !stacked_header_recorded
                                        .get(&table_id)
                                        .copied()
                                        .unwrap_or(false)
                                {
                                    if let Some(hp) = model.header_para {
                                        if let Some(h_text) = chapter.paragraphs.get(hp) {
                                            let nchars = h_text.chars().count() as u32;
                                            if nchars > 0 {
                                                acc.add_line(hp, 0, nchars, 0, h_text.len());
                                                acc.note_anchor(hp, 0);
                                            }
                                        }
                                    }
                                    stacked_header_recorded.insert(table_id, true);
                                }
                                let start_y = if acc.is_empty() {
                                    y.max(frame.first_baseline)
                                } else {
                                    y
                                };
                                let next_y = place_table_row_layout(
                                    &part,
                                    false,
                                    next_same,
                                    start_y,
                                    &mut acc,
                                    &mut pages,
                                    &mut layouts,
                                    &chapter.paragraphs,
                                    margin,
                                    model,
                                    base_font,
                                );
                                y = if next_same {
                                    next_y
                                } else {
                                    next_y + block.space_after_em.max(0.0) * base_font
                                };
                            }
                            continue;
                        }
                        let last_baseline = y + row_layout.line_count.saturating_sub(1) as f32
                            * row_layout.line_height;
                        let mut needs_flush = last_baseline > frame.last_baseline + 0.5
                            || y > frame.last_baseline + 0.5;
                        if row_layout.header && next_same && !needs_flush {
                            if let Some(next_row) = layout_table_row_at(
                                p_idx + 1,
                                &chapter.paragraphs,
                                rich_chapter,
                                model,
                                base_font,
                                base_line_h,
                                typo.typeface,
                                language,
                                measure,
                            ) {
                                let header_next = last_baseline
                                    + row_layout.line_height
                                    + row_layout.block_size * 0.30
                                    + next_row.line_count.saturating_sub(1) as f32
                                        * next_row.line_height;
                                if header_next > frame.last_baseline + 0.5 {
                                    needs_flush = true;
                                }
                            }
                        }
                        if needs_flush && !acc.is_empty() {
                            flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                            y = frame.first_baseline;
                        }
                        if !row_layout.header {
                            if let Some(hp) = model.header_para {
                                let current_page = pages.len();
                                if header_page.get(&table_id).copied() != Some(current_page) {
                                    let h = match table_headers.entry(hp) {
                                        std::collections::hash_map::Entry::Occupied(o) => {
                                            Some(o.into_mut())
                                        }
                                        std::collections::hash_map::Entry::Vacant(v) => {
                                            layout_table_row_at(
                                                hp,
                                                &chapter.paragraphs,
                                                rich_chapter,
                                                model,
                                                base_font,
                                                base_line_h,
                                                typo.typeface,
                                                language,
                                                measure,
                                            )
                                            .map(|h| v.insert(h))
                                        }
                                    };
                                    if let Some(h) = h {
                                        let h_last = y + h.line_count.saturating_sub(1) as f32
                                            * h.line_height;
                                        if h_last > frame.last_baseline + 0.5 && !acc.is_empty() {
                                            flush_page(
                                                &mut acc,
                                                &mut pages,
                                                &mut layouts,
                                                &chapter.paragraphs,
                                            );
                                            y = frame.first_baseline;
                                        }
                                        y = place_table_row_layout(
                                            h,
                                            true,
                                            true,
                                            y,
                                            &mut acc,
                                            &mut pages,
                                            &mut layouts,
                                            &chapter.paragraphs,
                                            margin,
                                            model,
                                            base_font,
                                        );
                                        header_page.insert(table_id, pages.len());
                                    }
                                }
                            }
                        }
                        let row_start = if acc.is_empty() {
                            y.max(frame.first_baseline)
                        } else {
                            y
                        };
                        let next_y = place_table_row_layout(
                            &row_layout,
                            false,
                            next_same || row_layout.header,
                            row_start,
                            &mut acc,
                            &mut pages,
                            &mut layouts,
                            &chapter.paragraphs,
                            margin,
                            model,
                            base_font,
                        );
                        if row_layout.header {
                            header_page.insert(table_id, pages.len());
                            if model.header_para == Some(p_idx) {
                                table_headers.insert(p_idx, row_layout);
                            }
                        }
                        y = if next_same {
                            next_y
                        } else {
                            next_y + block.space_after_em.max(0.0) * base_font
                        };
                        continue;
                    }
                }
            }
            let req = RichLayoutRequest {
                text,
                paragraph: para,
                max_w,
                font_size: base_font,
                line_height: base_line_h,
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

            // Large type at the top of a page starts lower, so its letters stay
            // inside the top margin.
            if acc.is_empty() {
                y = y.max(frame.first_baseline + (block_size - base_font) * 0.9);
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
                        let code_block = matches!(block.kind, BlockKind::Pre);
                        if code_block {
                            // Keep at least two code lines on each side of a
                            // page break whenever the block can fit that way.
                            let too_few_first = take < 2;
                            let too_few_last = remaining - take < 2;
                            if (too_few_first || too_few_last) && !acc.is_empty() {
                                flush_page(&mut acc, &mut pages, &mut layouts, &chapter.paragraphs);
                                y = frame.first_baseline;
                                continue;
                            }
                            if too_few_last && take >= 3 {
                                take -= 1;
                            }
                        } else {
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
                    }
                    for k in 0..take {
                        let LaidItem::Line(line) = &items[idx + k] else {
                            continue;
                        };
                        let last = idx + k + 1 == total;
                        place_text_line(
                            line,
                            p_idx,
                            &mut acc,
                            y,
                            margin,
                            block_size,
                            last,
                            true,
                            block.aside(),
                            &mut y,
                        );
                        if !dd_icon_placed {
                            place_dd_icon(
                                para,
                                &mut acc,
                                y,
                                margin,
                                block_size,
                                base_font,
                                base_line_h,
                            );
                            dd_icon_placed = true;
                        }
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
                                line,
                                p_idx,
                                &mut acc,
                                y,
                                margin,
                                block_size,
                                last,
                                true,
                                block.aside(),
                                &mut y,
                            );
                            if !dd_icon_placed {
                                place_dd_icon(
                                    para,
                                    &mut acc,
                                    y,
                                    margin,
                                    block_size,
                                    base_font,
                                    base_line_h,
                                );
                                dd_icon_placed = true;
                            }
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
                        0.0,
                    );
                }
            }
        }
        acc.fill.chapter_end = true;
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
        rich,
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
    record: bool,
    aside: bool,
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
    if aside {
        flags |= LINE_ASIDE;
        acc.has_aside = true;
    }
    if record {
        acc.note_anchor(para_idx, line.start_char);
        acc.add_line(
            para_idx,
            line.start_char,
            line.end_char,
            line.start_byte,
            line.end_byte,
        );
    }
    let line_index = acc.line_count;
    acc.line_count = acc.line_count.saturating_add(1);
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
    for img in &line.inline_images {
        acc.units.push(RichUnit::InlineImage(RichInlineImageBox {
            paragraph_index: para_idx as u32,
            image_index: img.index,
            at_char: img.at_char,
            line_index,
            x: margin + line.x_offset + img.offset_x,
            y: baseline + img.bottom_offset - img.height,
            width: img.width,
            height: img.height,
            advance: img.advance,
        }));
    }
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
    reserve_below: f32,
) -> bool {
    let max_h = body_h;
    let (mut w, mut h) = if full_fit {
        fit_image(iw, ih, max_w, max_h, base_font)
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
    let reserve = reserve_below.max(0.0);
    let mut top = *y - base_font * 0.85;
    if !acc.is_empty() && top + h + reserve > body_bottom {
        flush_page(acc, pages, layouts, chapter_paragraphs);
        *y = frame.first_baseline;
        top = frame.first_baseline - base_font * 0.85;
        acc.clear_anchor();
    }
    if top + h + reserve > body_bottom {
        let s = (body_bottom - top - reserve).max(4.0) / h.max(1.0);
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
    reserve_below: f32,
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
        reserve_below,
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
        true,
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
        0.0,
    )
}

impl PageAccum {
    fn clear_anchor(&mut self) {
        self.anchor_para = None;
    }
}

#[cfg(test)]
mod image_size_tests {
    use super::*;

    fn test_line(baseline: f32) -> RichUnit {
        RichUnit::Line(RichLineBox {
            paragraph_index: 0,
            start_char: 0,
            end_char: 1,
            start_byte: 0,
            end_byte: 1,
            x: 0.0,
            baseline,
            width: 10.0,
            extra_space: 0.0,
            font_size: 10.0,
            flags: 0,
        })
    }

    #[test]
    fn page_fill_spreads_only_small_leftovers() {
        assert_eq!(page_fill_gap(20.0, 10, 20.0, false), 2.0);
        // A large gap before a picture or heading stays.
        assert_eq!(page_fill_gap(200.0, 10, 20.0, false), 0.0);
        // A chapter may end early, but not one part of a line early.
        assert_eq!(page_fill_gap(20.0, 10, 20.0, true), 0.0);
        assert_eq!(page_fill_gap(10.0, 10, 20.0, true), 1.0);
        assert_eq!(page_fill_gap(10.0, 0, 20.0, false), 0.0);
        assert_eq!(page_fill_gap(-1.0, 10, 20.0, false), 0.0);
    }

    #[test]
    fn page_fill_moves_rows_rules_and_icons_together() {
        let icon = |y: f32| {
            RichUnit::Image(RichImageBox {
                href: "i".into(),
                alt: "".into(),
                x: 0.0,
                y,
                width: 8.0,
                height: 10.0,
            })
        };
        let mut units = vec![
            test_line(20.0),
            test_line(40.0),
            // A second table cell on the same baseline.
            test_line(40.0),
            RichUnit::Rule(RichRuleBox {
                x: 0.0,
                y: 46.0,
                width: 100.0,
                height: 1.0,
            }),
            test_line(60.0),
            icon(52.0),
            // A picture on its own.
            icon(70.0),
            test_line(100.0),
        ];
        fill_page(
            &mut units,
            PageFill {
                last_baseline: 108.0,
                base_font: 10.0,
                line_h: 20.0,
                chapter_end: false,
            },
        );
        let ys: Vec<f32> = units
            .iter()
            .map(|u| match u {
                RichUnit::Line(l) => l.baseline,
                RichUnit::Rule(r) => r.y,
                RichUnit::Image(i) => i.y,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(ys, [20.0, 42.0, 42.0, 48.0, 64.0, 56.0, 76.0, 108.0]);
    }

    #[test]
    fn pictures_fit_the_page_and_icons_stay_small() {
        let fit = |w, h| fit_image(w, h, 960.0, 1300.0, 48.0);
        assert_eq!(fit(12, 12), (36.0, 36.0));
        assert_eq!(fit(480, 240), (960.0, 480.0));
        assert_eq!(fit(1000, 2600), (500.0, 1300.0));
    }
}
