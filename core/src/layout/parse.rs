//! Rich XHTML extraction: keeps the legacy plain paragraph list (same words
//! and paragraph order for saved anchors) while recording block structure,
//! inline styles, language, images and soft-hyphen opportunities.

use super::{
    Align, BlockKind, BlockStyle, ChapterAnchor, Decoration, InlineImage, InlineLink, InlineSpan,
    InlineStyle, ParaExtra, RichChapter, RichParagraph, TableCell, TableRowMeta, BLOCK_ASIDE,
    BLOCK_BOLD, BLOCK_CODE, BLOCK_ITALIC, BLOCK_KEEP_WITH_NEXT,
};
use crate::hyphenation::Language;
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;

pub struct ParsedChapter {
    pub heading: Option<String>,
    pub paragraphs: Vec<String>,
    pub rich: RichChapter,
    pub images: Vec<(String, (u32, u32))>,
}

#[derive(Default)]
struct TagAttrs {
    style: Option<String>,
    class: Option<String>,
    align: Option<String>,
    lang: Option<String>,
    href: Option<String>,
    src: Option<String>,
    alt: Option<String>,
    width: Option<String>,
    height: Option<String>,
    epub_type: Option<String>,
    role: Option<String>,
    colspan: Option<String>,
    rowspan: Option<String>,
    id: Option<String>,
    name: Option<String>,
}

impl TagAttrs {
    fn parse(e: &quick_xml::events::BytesStart<'_>) -> Self {
        let mut out = Self::default();
        for attr in e.attributes().flatten() {
            let Ok(val) = attr.unescape_value() else {
                continue;
            };
            let key = attr.key.as_ref();
            let local = key.rsplit(|&b| b == b':').next().unwrap_or(key);
            let val = val.into_owned();
            match local {
                b"style" => out.style = Some(val),
                b"class" => out.class = Some(val),
                b"align" => out.align = Some(val),
                b"lang" => out.lang = Some(val),
                b"href" if !key.ends_with(b"src") => out.href = Some(val),
                b"src" => out.src = Some(val),
                b"alt" => out.alt = Some(val),
                b"width" => out.width = Some(val),
                b"height" => out.height = Some(val),
                b"type" if key.len() > 4 => out.epub_type = Some(val),
                b"role" => out.role = Some(val),
                b"colspan" => out.colspan = Some(val),
                b"rowspan" => out.rowspan = Some(val),
                b"id" => out.id = Some(val),
                b"name" => out.name = Some(val),
                _ => {}
            }
        }
        out
    }
    fn is_noteref(&self) -> bool {
        self.epub_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("noteref"))
            || self
                .role
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case("doc-noteref"))
            || self.class.as_deref().is_some_and(|c| {
                c.split_whitespace().any(|t| {
                    matches!(
                        t.to_ascii_lowercase().as_str(),
                        "noteref" | "footnote-ref" | "footnoteref"
                    )
                })
            })
    }
}

#[derive(Default, Clone)]
struct StyleMods {
    align: Option<Align>,
    kind: Option<BlockKind>,
    indent_left: Option<f32>,
    indent_right: Option<f32>,
    indent_first: Option<f32>,
    space_before: Option<f32>,
    space_after: Option<f32>,
    font_scale: Option<f32>,
    flags: u16,
    verse: bool,
    footnote: bool,
}

/// Largest CSS length in ems kept from a book. Positional values above this
/// would push layout coordinates to infinity; normal book styles stay far below.
const MAX_CSS_EM: f32 = 64.0;
/// Largest width or height attribute / SVG dimension kept for an image.
const MAX_IMAGE_DIMENSION: u32 = 20_000;

fn parse_length_em(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    let (num, factor) = if let Some(v) = s.strip_suffix("em") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix("rem") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix("px") {
        (v, 1.0 / 16.0)
    } else if let Some(v) = s.strip_suffix("pt") {
        (v, 1.0 / 12.0)
    } else if let Some(v) = s.strip_suffix('%') {
        (v, 0.01)
    } else {
        (s.as_str(), 1.0)
    };
    let value = num.trim().parse::<f32>().ok()? * factor;
    if !value.is_finite() {
        return None;
    }
    Some(value.clamp(-MAX_CSS_EM, MAX_CSS_EM))
}

fn parse_style_attrs(raw: &str, mods: &mut StyleMods) {
    for decl in raw.split(';') {
        let Some((key, val)) = decl.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        let lower = val.to_ascii_lowercase();
        match key.as_str() {
            "text-align" => {
                mods.align = match lower.as_str() {
                    "left" | "start" => Some(Align::Left),
                    "center" => Some(Align::Center),
                    "right" | "end" => Some(Align::Right),
                    "justify" => Some(Align::Justify),
                    _ => mods.align,
                };
            }
            "text-indent" => mods.indent_first = parse_length_em(val),
            "margin-left" | "padding-left" => mods.indent_left = parse_length_em(val),
            "margin-right" | "padding-right" => mods.indent_right = parse_length_em(val),
            "margin-top" => mods.space_before = parse_length_em(val).map(|v| v / 0.52),
            "margin-bottom" => mods.space_after = parse_length_em(val).map(|v| v / 0.52),
            "font-weight" => {
                if lower == "bold"
                    || lower == "bolder"
                    || lower.parse::<u32>().is_ok_and(|n| n >= 600)
                {
                    mods.flags |= BLOCK_BOLD;
                }
            }
            "font-style" => {
                if lower == "italic" || lower == "oblique" {
                    mods.flags |= BLOCK_ITALIC;
                }
            }
            "font-variant" | "font-variant-caps" => {
                if lower.contains("small-caps") {
                    // Small caps is carried into the paragraph's base style.
                    mods.flags |= SMALL_CAPS_MARKER;
                }
            }
            "text-transform" => {
                if lower == "uppercase" {
                    mods.flags |= UPPERCASE_MARKER;
                } else if lower == "lowercase" {
                    mods.flags |= LOWERCASE_MARKER;
                }
            }
            "font-family" if lower.contains("mono") || lower.contains("courier") => {
                mods.flags |= BLOCK_CODE;
            }
            "font-size" => {
                mods.font_scale = parse_length_em(val).map(|v| v.clamp(0.5, 2.5));
            }
            "break-after" | "page-break-after" if lower == "avoid" => {
                mods.flags |= BLOCK_KEEP_WITH_NEXT;
            }
            _ => {}
        }
    }
}

// Block flag bits beyond the public rendering flags carry text transforms
// into the paragraph's base inline style.
const SMALL_CAPS_MARKER: u16 = 1 << 8;
const UPPERCASE_MARKER: u16 = 1 << 9;
const LOWERCASE_MARKER: u16 = 1 << 10;

fn parse_class_attrs(raw: &str, mods: &mut StyleMods) {
    for token in raw.split_whitespace() {
        let token_lower = token.to_ascii_lowercase();
        if token_lower.contains("callout") {
            mods.flags |= BLOCK_ASIDE;
        }
        match token_lower.as_str() {
            "right" | "text-right" | "align-right" | "ra" => mods.align = Some(Align::Right),
            "center" | "text-center" | "centered" | "align-center" | "ca" => {
                mods.align = Some(Align::Center)
            }
            "left" | "text-left" | "align-left" => mods.align = Some(Align::Left),
            "justify" | "text-justify" => mods.align = Some(Align::Justify),
            "smallcaps" | "small-caps" | "caps" => mods.flags |= SMALL_CAPS_MARKER,
            "poem" | "poetry" | "verse" => {
                mods.verse = true;
                mods.align = Some(Align::Left);
            }
            "epigraph" => {
                mods.align = Some(Align::Left);
                mods.indent_left.get_or_insert(1.5);
                mods.indent_right.get_or_insert(1.5);
            }
            "footnote" | "endnote" => mods.footnote = true,
            "section-break" | "sectionbreak" | "scene-break" | "asterism" | "divider" => {
                mods.align = Some(Align::Center);
                mods.space_before.get_or_insert(0.9);
                mods.space_after.get_or_insert(0.9);
            }
            "noindent" | "no-indent" => mods.indent_first = Some(0.0),
            "indent" => mods.indent_first = Some(1.2),
            "bold" | "strong" => mods.flags |= BLOCK_BOLD,
            "italic" | "italics" | "em" => mods.flags |= BLOCK_ITALIC,
            "code" | "pre" | "sourcecode" | "monospace" => mods.flags |= BLOCK_CODE,
            "keep" | "keep-next" => mods.flags |= BLOCK_KEEP_WITH_NEXT,
            "note" | "tip" | "warning" | "caution" | "important" | "admonition" => {
                mods.flags |= BLOCK_ASIDE
            }
            _ => {}
        }
    }
}

fn mods_from_attrs(attrs: &TagAttrs) -> StyleMods {
    let mut mods = StyleMods::default();
    if let Some(align) = attrs.align.as_deref() {
        mods.align = match align.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Align::Left),
            "center" => Some(Align::Center),
            "right" => Some(Align::Right),
            "justify" => Some(Align::Justify),
            _ => None,
        };
    }
    if let Some(class) = attrs.class.as_deref() {
        parse_class_attrs(class, &mut mods);
    }
    if let Some(style) = attrs.style.as_deref() {
        parse_style_attrs(style, &mut mods);
    }
    mods
}

#[derive(Clone)]
struct Ctx {
    tag: &'static str,
    mods: StyleMods,
    is_list: Option<(bool, u8)>,
    next_number: u16,
    marker_used: bool,
    item_kind: Option<(bool, u16, u8)>,
}

#[derive(Default)]
struct Builder {
    plain: String,
    char_count: u32,
    spans: Vec<InlineSpan>,
    nbsp: Vec<u32>,
    soft_breaks: Vec<u32>,
    inline_images: Vec<InlineImage>,
    forced_breaks: Vec<u32>,
    pending_space: bool,
    pending_space_nbsp: bool,
    pre_line_indents: Vec<u32>,
    pre_indent: u32,
    pre_line_has_content: bool,
    pre_line_indent_pushed: bool,
    links: Vec<InlineLink>,
}

impl Builder {
    fn flush_pending_space(&mut self) {
        if !self.pending_space {
            return;
        }
        let nbsp = self.pending_space_nbsp;
        self.pending_space = false;
        self.pending_space_nbsp = false;
        if self.plain.is_empty() {
            return;
        }
        if self.plain.ends_with(' ') {
            if nbsp {
                let off = self.char_count.saturating_sub(1);
                if self.nbsp.last().copied() != Some(off) {
                    self.nbsp.push(off);
                }
            }
            return;
        }
        let off = self.char_count;
        self.plain.push(' ');
        self.char_count += 1;
        if nbsp {
            self.nbsp.push(off);
        }
    }

    fn push_char(&mut self, ch: char, style: InlineStyle) {
        let offset = self.char_count;
        self.plain.push(ch);
        self.char_count += 1;
        if !style.is_none() {
            if let Some(last) = self.spans.last_mut() {
                if last.end == offset && last.style == style {
                    last.end += 1;
                    return;
                }
            }
            self.spans.push(InlineSpan {
                start: offset,
                end: offset + 1,
                style,
            });
        }
    }

    fn push_ascii_word(&mut self, word: &str, style: InlineStyle) {
        let len = word.len() as u32;
        let offset = self.char_count;
        self.plain.push_str(word);
        self.char_count += len;
        if !style.is_none() {
            if let Some(last) = self.spans.last_mut() {
                if last.end == offset && last.style == style {
                    last.end += len;
                    return;
                }
            }
            self.spans.push(InlineSpan {
                start: offset,
                end: offset + len,
                style,
            });
        }
    }

    fn take_extra(&mut self) -> Builder {
        std::mem::take(self)
    }
}

struct RowBuild {
    table_id: u32,
    row_index: u32,
    header: bool,
    cells: Vec<TableCell>,
    /// The row holds more than cells can show (long text, big pictures, a
    /// nested table): its text flows as ordinary paragraphs.
    broken: bool,
}

/// Characters after which a paragraph inside a cell starts a paragraph of its
/// own. Some books put whole chapters in one layout table cell.
const CELL_TEXT_LIMIT: u32 = 600;

/// Tallest picture (in book pixels) that a table cell shows with its text.
const CELL_IMAGE_HEIGHT: u32 = 36;

fn parse_span(raw: Option<&str>, max: u16) -> u16 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .map(|v| v.clamp(1, max as u32) as u16)
        .unwrap_or(1)
}

struct ParserState<'a> {
    blocks: Vec<Ctx>,
    inline_stack: Vec<(&'static str, u16)>,
    inline_counts: [u8; 8],
    builder: Builder,
    heading: Option<String>,
    paragraphs: Vec<String>,
    rich_paragraphs: Vec<RichParagraph>,
    pending_before: Vec<Decoration>,
    chapter_zip_path: String,
    images: HashMap<String, (u32, u32)>,
    resolve_image: &'a mut dyn FnMut(&str) -> Option<(u32, u32)>,
    in_body: bool,
    skip_depth: usize,
    pre_depth: usize,
    language: Option<Language>,
    chapter_language: Option<Language>,
    table_ids: Vec<u32>,
    next_table_id: u32,
    table_row_counts: HashMap<u32, u32>,
    row_captures: Vec<RowBuild>,
    open_cells: Vec<(usize, usize)>,
    pending_row: Option<RowBuild>,
    pending_dt_icon: Option<InlineImage>,
    anchors: Vec<ChapterAnchor>,
    link_stack: Vec<(u32, Option<Box<str>>)>,
}

impl<'a> ParserState<'a> {
    fn current_inline_style(&self) -> InlineStyle {
        let mut bits = 0u16;
        for (i, &count) in self.inline_counts.iter().enumerate() {
            if count > 0 {
                bits |= 1 << i;
            }
        }
        InlineStyle(bits)
    }

    fn record_anchor(&mut self, id: &str) {
        let id = id.trim();
        if id.is_empty() {
            return;
        }
        self.anchors.push(ChapterAnchor {
            id: id.into(),
            paragraph_index: self.rich_paragraphs.len() as u32,
            char_offset: self.builder.char_count,
        });
    }

    fn record_block_anchor(&mut self, attrs: &TagAttrs) {
        if let Some(id) = attrs.id.as_deref() {
            self.record_anchor(id);
        }
    }

    fn record_inline_anchor(&mut self, attrs: &TagAttrs) {
        if attrs.id.is_none() && attrs.name.is_none() {
            return;
        }
        self.builder.flush_pending_space();
        if let Some(id) = attrs.id.as_deref() {
            self.record_anchor(id);
        }
        if let Some(name) = attrs.name.as_deref() {
            self.record_anchor(name);
        }
    }

    fn start_link(&mut self, attrs: &TagAttrs) {
        let href = attrs
            .href
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(Box::<str>::from);
        if href.is_some() || attrs.id.is_some() || attrs.name.is_some() {
            self.builder.flush_pending_space();
        }
        if let Some(id) = attrs.id.as_deref() {
            self.record_anchor(id);
        }
        if let Some(name) = attrs.name.as_deref() {
            self.record_anchor(name);
        }
        self.link_stack.push((self.builder.char_count, href));
    }

    fn finish_link(&mut self) {
        let Some((start, href)) = self.link_stack.pop() else {
            return;
        };
        let end = self.builder.char_count;
        if let Some(href) = href {
            if end > start {
                self.builder.links.push(InlineLink {
                    start,
                    end,
                    href,
                    target: None,
                });
            }
        }
    }

    fn push_inline(&mut self, tag: &'static str, style: InlineStyle) {
        for (i, count) in self.inline_counts.iter_mut().enumerate() {
            if style.0 & (1 << i) != 0 {
                *count = count.saturating_add(1);
            }
        }
        self.inline_stack.push((tag, style.0));
    }

    fn pop_inline(&mut self, tag: &str) {
        let pos = self.inline_stack.iter().rposition(|(name, _)| *name == tag);
        let Some(pos) = pos else {
            return;
        };
        let (_, bits) = self.inline_stack.remove(pos);
        for (i, count) in self.inline_counts.iter_mut().enumerate() {
            if bits & (1 << i) != 0 {
                *count = count.saturating_sub(1);
            }
        }
    }

    fn in_pre(&self) -> bool {
        self.pre_depth > 0
    }

    fn push_context(
        &mut self,
        tag: &'static str,
        mods: StyleMods,
        is_list: Option<(bool, u8)>,
        item_kind: Option<(bool, u16, u8)>,
    ) {
        self.blocks.push(Ctx {
            tag,
            mods,
            is_list,
            next_number: 1,
            marker_used: false,
            item_kind,
        });
    }

    fn pop_context(&mut self, tag: &str) {
        if let Some(pos) = self.blocks.iter().rposition(|c| c.tag == tag) {
            self.blocks.remove(pos);
        }
    }

    /// Keep a paragraph boundary inside a table cell as a line break, so the
    /// row stays one paragraph. False when the text must be flushed.
    fn break_line_in_cell(&mut self) -> bool {
        let Some(&(row_idx, cell_idx)) = self.open_cells.last() else {
            return false;
        };
        let Some(row) = self.row_captures.get(row_idx).filter(|r| !r.broken) else {
            return false;
        };
        if row_idx + 1 != self.row_captures.len() {
            return false;
        }
        let Some(start) = row.cells.get(cell_idx).map(|c| c.start_char) else {
            return false;
        };
        let at = self.builder.char_count;
        if at.saturating_sub(start) > CELL_TEXT_LIMIT {
            return false;
        }
        if at > start {
            if self.builder.forced_breaks.last() != Some(&at) {
                self.builder.forced_breaks.push(at);
            }
            self.builder.pending_space = true;
            self.builder.pending_space_nbsp = false;
        }
        true
    }

    /// Text of an unfinished row leaves the builder: cell offsets no longer
    /// match, so the rest of the row flows as ordinary paragraphs.
    fn break_open_rows(&mut self) {
        for row in &mut self.row_captures {
            row.broken = true;
            row.cells.clear();
        }
    }

    fn flush_current(&mut self, tight_after: bool) {
        if !self.builder.plain.is_empty() || !self.builder.inline_images.is_empty() {
            self.break_open_rows();
        }
        let builder = self.builder.take_extra();
        let row_meta = self.pending_row.take();
        if builder.plain.is_empty() {
            // An image-only paragraph becomes a block decoration before the
            // next paragraph (or at the chapter end).
            for img in builder.inline_images {
                self.pending_before.push(Decoration::Image {
                    href: img.href,
                    alt: img.alt,
                    width: img.width,
                    height: img.height,
                });
            }
            return;
        }
        let mut block = BlockStyle::default();
        let mut kind_set = false;
        // Apply contexts from outermost to innermost.
        for ctx in self.blocks.iter_mut() {
            let m = &ctx.mods;
            if let Some(align) = m.align {
                block.align = align;
            }
            if let Some(indent) = m.indent_left {
                block.indent_left_em = indent;
            } else if ctx.mods.kind == Some(BlockKind::Quote) {
                block.indent_left_em += 1.5;
            }
            if let Some(indent) = m.indent_right {
                block.indent_right_em = indent;
            } else if ctx.mods.kind == Some(BlockKind::Quote) {
                block.indent_right_em += 1.5;
            }
            if let Some(indent) = m.indent_first {
                block.indent_first_em = indent;
            }
            if let Some(space) = m.space_before {
                block.space_before_em = block.space_before_em.max(space);
            }
            if let Some(space) = m.space_after {
                block.space_after_em = space;
            }
            if let Some(scale) = m.font_scale {
                block.font_scale = scale;
            }
            block.flags |= m.flags
                & (BLOCK_BOLD
                    | BLOCK_ITALIC
                    | BLOCK_CODE
                    | BLOCK_KEEP_WITH_NEXT
                    | BLOCK_ASIDE
                    | SMALL_CAPS_MARKER
                    | UPPERCASE_MARKER
                    | LOWERCASE_MARKER);
            if let Some(k) = m.kind {
                match k {
                    BlockKind::Quote => {
                        if !kind_set {
                            block.kind = BlockKind::Quote;
                            kind_set = true;
                        }
                    }
                    BlockKind::Verse => {
                        block.kind = BlockKind::Verse;
                        block.align = Align::Left;
                        kind_set = true;
                    }
                    BlockKind::Footnote => {
                        block.kind = BlockKind::Footnote;
                        block.font_scale = block.font_scale.min(0.9);
                        kind_set = true;
                    }
                    BlockKind::Heading(level) => {
                        block.kind = BlockKind::Heading(level);
                        kind_set = true;
                    }
                    BlockKind::Pre => {
                        block.kind = BlockKind::Pre;
                        block.align = Align::Left;
                        block.flags |= BLOCK_CODE;
                        block.font_scale = 0.745;
                        block.space_after_em = 0.90;
                        kind_set = true;
                    }
                    BlockKind::Caption => {
                        block.kind = BlockKind::Caption;
                        block.flags |= BLOCK_ITALIC;
                        block.align = Align::Center;
                        block.font_scale = 0.9;
                        kind_set = true;
                    }
                    BlockKind::DefTerm => {
                        block.kind = BlockKind::DefTerm;
                        block.flags |= BLOCK_BOLD;
                        block.align = Align::Left;
                        block.space_after_em = 0.10;
                        kind_set = true;
                    }
                    BlockKind::DefDesc => {
                        block.kind = BlockKind::DefDesc;
                        block.indent_left_em = block.indent_left_em.max(1.5);
                        block.space_after_em = 0.45;
                        kind_set = true;
                    }
                    BlockKind::TableRow { header } => {
                        block.kind = BlockKind::TableRow { header };
                        block.align = Align::Left;
                        block.font_scale = 0.94;
                        if header {
                            block.flags |= BLOCK_BOLD;
                        }
                        block.space_after_em = 0.32;
                        kind_set = true;
                    }
                    BlockKind::ListItem { .. } => {}
                    BlockKind::Body => {}
                }
            }
            if let Some((ordered, number, depth)) = ctx.item_kind {
                let marker = !ctx.marker_used;
                if marker {
                    ctx.marker_used = true;
                }
                block.kind = BlockKind::ListItem {
                    ordered,
                    depth,
                    number,
                    marker,
                };
                block.align = Align::Left;
                block.indent_left_em = 1.5 + depth as f32 * 1.5;
                block.space_after_em = 0.34;
                kind_set = true;
            }
        }
        if block.flags & BLOCK_ASIDE != 0 {
            block.indent_left_em = block.indent_left_em.max(1.0);
            if matches!(block.kind, BlockKind::Heading(_)) {
                block.space_before_em = 0.45;
                block.space_after_em = 0.08;
                block.font_scale = block.font_scale.min(0.98);
            } else {
                block.space_after_em = block.space_after_em.min(0.30);
            }
        }
        let dd_icon = if matches!(block.kind, BlockKind::DefDesc) {
            self.pending_dt_icon.take()
        } else {
            None
        };
        if let Some(icon) = self.pending_dt_icon.take() {
            self.pending_before.insert(
                0,
                Decoration::Image {
                    href: icon.href,
                    alt: icon.alt,
                    width: icon.width,
                    height: icon.height,
                },
            );
        }
        // Block-level text transforms become base inline spans through the
        // extra style bits carried on block.flags.
        let mut base_spans = builder.spans;
        if block.flags & SMALL_CAPS_MARKER != 0
            || block.flags & UPPERCASE_MARKER != 0
            || block.flags & LOWERCASE_MARKER != 0
        {
            let mut transform = InlineStyle::NONE;
            if block.flags & SMALL_CAPS_MARKER != 0 {
                transform = transform | InlineStyle::SMALL_CAPS;
            }
            if block.flags & UPPERCASE_MARKER != 0 {
                transform = transform | InlineStyle::UPPERCASE;
            }
            if block.flags & LOWERCASE_MARKER != 0 {
                transform = transform | InlineStyle::LOWERCASE;
            }
            let end = builder.char_count;
            base_spans.push(InlineSpan {
                start: 0,
                end,
                style: transform,
            });
            base_spans.sort_by_key(|s| s.start);
        }
        block.flags &= !(SMALL_CAPS_MARKER | UPPERCASE_MARKER | LOWERCASE_MARKER);
        if !kind_set && block.space_after_em == 0.52 {
            block.space_after_em = 0.52;
        }
        if tight_after {
            block.space_after_em = 0.06;
        }
        let before = std::mem::take(&mut self.pending_before);
        let table_row = row_meta.filter(|row| !row.cells.is_empty()).map(|row| {
            let header = row.header || matches!(block.kind, BlockKind::TableRow { header: true });
            Box::new(TableRowMeta {
                table_id: row.table_id,
                row_index: row.row_index,
                header,
                cells: row.cells.into_boxed_slice(),
            })
        });
        let has_extra = !base_spans.is_empty()
            || !builder.nbsp.is_empty()
            || !builder.soft_breaks.is_empty()
            || !builder.inline_images.is_empty()
            || !builder.forced_breaks.is_empty()
            || !builder.pre_line_indents.is_empty()
            || !builder.links.is_empty()
            || !before.is_empty()
            || table_row.is_some()
            || dd_icon.is_some();
        let extra = has_extra.then(|| {
            Box::new(ParaExtra {
                spans: base_spans.into_boxed_slice(),
                nbsp: builder.nbsp.into_boxed_slice(),
                soft_breaks: builder.soft_breaks.into_boxed_slice(),
                inline_images: builder.inline_images.into_boxed_slice(),
                before: before.into_boxed_slice(),
                forced_breaks: builder.forced_breaks.into_boxed_slice(),
                pre_line_indents: builder.pre_line_indents.into_boxed_slice(),
                table_row,
                dd_icon: dd_icon.map(Box::new),
                links: builder.links.into_boxed_slice(),
            })
        });
        self.paragraphs.push(builder.plain);
        self.rich_paragraphs.push(RichParagraph { block, extra });
        self.builder = Builder::default();
    }

    fn push_literal_text(&mut self, raw: &str, style: InlineStyle) {
        if raw.is_empty() {
            return;
        }
        let pre = self.in_pre();
        if !pre && raw.is_ascii() {
            let bytes = raw.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    self.builder.pending_space = true;
                    i += 1;
                }
                if i >= bytes.len() {
                    break;
                }
                self.builder.flush_pending_space();
                let start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                self.builder.push_ascii_word(&raw[start..i], style);
            }
            return;
        }
        for ch in raw.chars() {
            self.push_text_char(ch, style, pre);
        }
    }

    fn push_text_char(&mut self, ch: char, style: InlineStyle, pre: bool) {
        if ch == '\n' && pre {
            if !self.builder.pre_line_indent_pushed {
                self.builder.pre_line_indents.push(self.builder.pre_indent);
                self.builder.pre_line_indent_pushed = true;
            }
            // Keep the normalized plain space for anchors, but remember the
            // hard line break for the renderer.
            self.builder.forced_breaks.push(self.builder.char_count);
            self.builder.pending_space = !self.builder.plain.is_empty();
            self.builder.pending_space_nbsp = false;
            self.builder.pre_indent = 0;
            self.builder.pre_line_has_content = false;
            self.builder.pre_line_indent_pushed = false;
            return;
        }
        if ch.is_whitespace() {
            if pre && !self.builder.pre_line_has_content {
                self.builder.pre_indent =
                    self.builder
                        .pre_indent
                        .saturating_add(if ch == '\t' { 4 } else { 1 });
            }
            self.builder.pending_space = true;
            if ch == '\u{a0}' {
                self.builder.pending_space_nbsp = true;
            }
            return;
        }
        if pre && !self.builder.pre_line_has_content {
            if !self.builder.pre_line_indent_pushed {
                self.builder.pre_line_indents.push(self.builder.pre_indent);
                self.builder.pre_line_indent_pushed = true;
            }
            self.builder.pre_line_has_content = true;
        }
        self.builder.flush_pending_space();
        self.builder.push_char(ch, style);
    }

    fn push_text_node(&mut self, raw: &str, style: InlineStyle) {
        if !raw.contains('&') {
            self.push_literal_text(raw, style);
            return;
        }
        let mut rest = raw;
        let mut literal = String::new();
        while let Some(amp) = rest.find('&') {
            literal.push_str(&rest[..amp]);
            if !literal.is_empty() {
                self.push_literal_text(&literal, style);
                literal.clear();
            }
            let after = &rest[amp + 1..];
            let end = after
                .bytes()
                .take(33)
                .position(|b| b == b';')
                .filter(|&e| e > 0 && e <= 32);
            let resolved = end.and_then(|e| {
                let name = &after[..e];
                if name == "shy" {
                    return Some((None, e));
                }
                let decoded = if let Some(num) = name.strip_prefix('#') {
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => num.parse().ok(),
                    };
                    code.and_then(char::from_u32).map(String::from)
                } else {
                    match name {
                        "amp" => Some("&".to_string()),
                        "lt" => Some("<".to_string()),
                        "gt" => Some(">".to_string()),
                        "quot" => Some("\"".to_string()),
                        "apos" => Some("'".to_string()),
                        _ => crate::reader::html_entity(name).map(str::to_string),
                    }
                };
                decoded.map(|d| (Some(d), e))
            });
            match resolved {
                Some((decoded, e)) => {
                    if let Some(text) = decoded {
                        self.push_literal_text(&text, style);
                    } else {
                        // &shy; leaves the plain text untouched for anchor
                        // compatibility and adds a zero-width break point.
                        self.builder.flush_pending_space();
                        self.builder.soft_breaks.push(self.builder.char_count);
                    }
                    rest = &after[e + 1..];
                }
                None => {
                    self.push_literal_text("&", style);
                    rest = after;
                }
            }
        }
        if !rest.is_empty() {
            self.push_literal_text(rest, style);
        }
    }

    fn resolve_image(&mut self, src: &str, attrs: &TagAttrs) -> Option<(String, u32, u32)> {
        let src = src.trim();
        if src.is_empty() {
            return None;
        }
        let href = resolve_href(&self.chapter_zip_path, src);
        let (mut w, mut h) = if let Some(&dims) = self.images.get(&href) {
            dims
        } else {
            let dims = (self.resolve_image)(&href).unwrap_or_else(|| {
                if href.to_ascii_lowercase().ends_with(".svg") {
                    (600, 900)
                } else {
                    (300, 200)
                }
            });
            self.images.insert(href.clone(), dims);
            dims
        };
        if let Some(v) = attrs.width.as_deref().and_then(parse_px_dim) {
            w = v;
        }
        if let Some(v) = attrs.height.as_deref().and_then(parse_px_dim) {
            h = v;
        }
        Some((href, w.max(1), h.max(1)))
    }

    fn push_image(&mut self, attrs: &TagAttrs) {
        let Some(src) = attrs.src.as_deref() else {
            return;
        };
        let Some((href, w, h)) = self.resolve_image(src, attrs) else {
            return;
        };
        if h > CELL_IMAGE_HEIGHT {
            self.break_open_rows();
        }
        let alt = attrs.alt.clone().unwrap_or_default();
        self.builder.flush_pending_space();
        let at_char = self.builder.char_count;
        self.builder.inline_images.push(InlineImage {
            at_char,
            href: href.into_boxed_str(),
            alt: alt.into_boxed_str(),
            width: w,
            height: h,
        });
        // Replaced elements separate surrounding words just like the old
        // extractor did when it appended a space after each text node.
        self.builder.pending_space = true;
        self.builder.pending_space_nbsp = false;
    }

    fn open_ctx(&mut self, tag: &'static str, attrs: &TagAttrs, base_kind: Option<BlockKind>) {
        let mut mods = mods_from_attrs(attrs);
        if mods.kind.is_none() {
            mods.kind = base_kind;
        }
        if mods.verse {
            mods.kind = Some(BlockKind::Verse);
        }
        if mods.footnote {
            mods.kind = Some(BlockKind::Footnote);
        }
        if attrs.epub_type.as_deref().is_some_and(|t| {
            matches!(
                t.to_ascii_lowercase().as_str(),
                "footnote" | "endnote" | "rearnote"
            )
        }) {
            mods.kind = Some(BlockKind::Footnote);
        }
        if !self.builder.plain.is_empty()
            && matches!(
                tag,
                "p" | "blockquote"
                    | "div"
                    | "section"
                    | "article"
                    | "aside"
                    | "center"
                    | "pre"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "dt"
                    | "dd"
                    | "figcaption"
                    | "li"
                    | "ul"
                    | "ol"
                    | "table"
                    | "tr"
            )
            && !(matches!(tag, "p" | "div" | "center") && self.break_line_in_cell())
        {
            self.flush_current(false);
        }
        self.record_block_anchor(attrs);
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = tag.as_bytes()[1] - b'0';
                mods.kind = Some(BlockKind::Heading(level));
                mods.flags |= BLOCK_BOLD | BLOCK_KEEP_WITH_NEXT;
                if mods.align.is_none() {
                    mods.align = Some(Align::Left);
                }
                mods.font_scale = Some(match level {
                    1 => 1.48,
                    2 => 1.28,
                    3 => 1.14,
                    4 => 1.06,
                    5 => 1.0,
                    _ => 0.94,
                });
                mods.space_before = Some(0.55);
                mods.space_after = Some(0.78);
                self.push_context(tag, mods, None, None);
            }
            "pre" => {
                mods.kind = Some(BlockKind::Pre);
                mods.align = Some(Align::Left);
                mods.flags |= BLOCK_CODE;
                mods.space_after = Some(0.52);
                self.push_context(tag, mods, None, None);
                self.pre_depth += 1;
            }
            "blockquote" => {
                mods.kind = Some(BlockKind::Quote);
                self.push_context(tag, mods, None, None);
            }
            "ul" | "ol" => {
                let ordered = tag == "ol";
                let depth = self
                    .blocks
                    .iter()
                    .rev()
                    .find_map(|c| c.is_list.map(|(_, depth)| depth.saturating_add(1)))
                    .unwrap_or(0);
                self.push_context(tag, mods, Some((ordered, depth)), None);
            }
            "li" => {
                let (ordered, depth, number) = if let Some(list) =
                    self.blocks.iter_mut().rev().find(|c| c.is_list.is_some())
                {
                    let (ordered, depth) = list.is_list.unwrap_or((false, 0));
                    let number = list.next_number;
                    list.next_number = list.next_number.saturating_add(1);
                    (ordered, depth, number)
                } else {
                    (false, 0, 1)
                };
                self.push_context(tag, mods, None, Some((ordered, number, depth)));
            }
            "table" => {
                self.next_table_id = self.next_table_id.saturating_add(1);
                self.table_ids.push(self.next_table_id);
                self.push_context(tag, mods, None, None);
            }
            "tr" => {
                if !self.builder.plain.is_empty() {
                    self.flush_current(false);
                }
                mods.kind = Some(BlockKind::TableRow { header: false });
                let table_id = self.table_ids.last().copied().unwrap_or(0);
                let row_index = {
                    let counter = self.table_row_counts.entry(table_id).or_insert(0);
                    let idx = *counter;
                    *counter = counter.saturating_add(1);
                    idx
                };
                self.row_captures.push(RowBuild {
                    table_id,
                    row_index,
                    header: false,
                    cells: Vec::new(),
                    broken: false,
                });
                self.push_context(tag, mods, None, None);
            }
            "td" | "th" => {
                if tag == "th" {
                    if let Some(row) = self.blocks.iter_mut().rev().find(|c| c.tag == "tr") {
                        row.mods.kind = Some(BlockKind::TableRow { header: true });
                    }
                    if let Some(row) = self.row_captures.last_mut() {
                        row.header = true;
                    }
                }
                if !self.builder.plain.is_empty() {
                    self.builder.pending_space = true;
                    self.builder.pending_space_nbsp = false;
                }
                let cell = TableCell {
                    start_char: self.builder.char_count,
                    end_char: self.builder.char_count,
                    colspan: parse_span(attrs.colspan.as_deref(), 256),
                    rowspan: parse_span(attrs.rowspan.as_deref(), 64),
                    header: tag == "th",
                };
                if let Some(row) = self.row_captures.last_mut() {
                    let cell_idx = row.cells.len();
                    if !row.broken {
                        row.cells.push(cell);
                    }
                    let row_idx = self.row_captures.len() - 1;
                    self.open_cells.push((row_idx, cell_idx));
                }
                self.push_context(tag, mods, None, None);
            }
            "dt" => {
                mods.kind = Some(BlockKind::DefTerm);
                self.push_context(tag, mods, None, None);
            }
            "dd" => {
                mods.kind = Some(BlockKind::DefDesc);
                self.push_context(tag, mods, None, None);
            }
            "figcaption" => {
                if self.builder.plain.is_empty() && !self.builder.inline_images.is_empty() {
                    self.flush_current(false);
                }
                mods.kind = Some(BlockKind::Caption);
                self.push_context(tag, mods, None, None);
            }
            "center" => {
                mods.align = Some(Align::Center);
                mods.kind = None;
                self.push_context(tag, mods, None, None);
            }
            "div" | "section" | "article" | "aside" => {
                if tag == "aside" {
                    mods.flags |= BLOCK_ASIDE;
                }
                if mods.kind.is_none() && mods.verse {
                    mods.kind = Some(BlockKind::Verse);
                }
                self.push_context(tag, mods, None, None);
            }
            "p" => {
                if mods.verse {
                    mods.kind = Some(BlockKind::Verse);
                }
                self.push_context(tag, mods, None, None);
            }
            _ => {}
        }
    }

    fn close_ctx(&mut self, tag: &str) {
        match tag {
            "body" => {
                self.flush_current(false);
                self.in_body = false;
            }
            "h1" | "h2" | "h3" => {
                let before = self.paragraphs.len();
                self.flush_current(false);
                if self.heading.is_none() && self.paragraphs.len() > before {
                    self.heading = self.paragraphs.last().map(|heading| {
                        crate::reader::truncate_utf8(heading, crate::reader::MAX_METADATA_BYTES)
                            .trim_end()
                            .to_string()
                    });
                }
                self.pop_context(tag);
            }
            "p" if self.break_line_in_cell() => self.pop_context(tag),
            "p" | "blockquote" | "li" | "pre" | "h4" | "h5" | "h6" | "figcaption" => {
                self.flush_current(false);
                self.pop_context(tag);
                if tag == "pre" {
                    self.pre_depth = self.pre_depth.saturating_sub(1);
                }
            }
            "dt" => {
                let images = &mut self.builder.inline_images;
                if self.builder.plain.is_empty()
                    && images.len() == 1
                    && images[0].height <= CELL_IMAGE_HEIGHT
                {
                    self.pending_dt_icon = images.pop();
                    self.builder = Builder::default();
                } else {
                    self.flush_current(false);
                }
                self.pop_context(tag);
            }
            "dd" => {
                self.flush_current(false);
                self.pop_context(tag);
            }
            "tr" => {
                let row = self.row_captures.pop();
                let previous = self.pending_row.replace(row.unwrap_or(RowBuild {
                    table_id: 0,
                    row_index: 0,
                    header: false,
                    cells: Vec::new(),
                    broken: false,
                }));
                self.flush_current(false);
                self.pending_row = previous;
                self.pop_context(tag);
            }
            "td" | "th" => {
                if !self.builder.plain.is_empty() {
                    self.builder.pending_space = true;
                    self.builder.pending_space_nbsp = false;
                }
                if let Some((row_idx, cell_idx)) = self.open_cells.pop() {
                    if let Some(row) = self.row_captures.get_mut(row_idx) {
                        if let Some(cell) = row.cells.get_mut(cell_idx) {
                            cell.end_char = self.builder.char_count;
                        }
                    }
                }
                self.pop_context(tag);
            }
            "table" => {
                self.pop_context(tag);
                self.table_ids.pop();
            }
            "div" | "center" if self.break_line_in_cell() => self.pop_context(tag),
            "div" | "section" | "article" | "aside" | "center" => {
                self.flush_current(false);
                self.pop_context(tag);
            }
            "ul" | "ol" => {
                self.pop_context(tag);
            }
            _ => {}
        }
    }
}

fn parse_px_dim(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_end_matches("px").trim();
    if s.ends_with('%') {
        return None;
    }
    s.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.round().clamp(1.0, MAX_IMAGE_DIMENSION as f32) as u32)
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn resolve_href(chapter_zip_path: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href);
    let href = href.split('?').next().unwrap_or(href);
    let decoded = percent_decode(href);
    let joined = if decoded.starts_with('/') {
        decoded.trim_start_matches('/').to_string()
    } else {
        let base = chapter_zip_path
            .rsplit_once('/')
            .map(|(d, _)| d)
            .unwrap_or("");
        if base.is_empty() {
            decoded
        } else {
            format!("{base}/{decoded}")
        }
    };
    let mut parts: Vec<&str> = Vec::new();
    for comp in joined.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Resolve an href from a chapter to the archive path and fragment it names.
/// Returns `None` for external links, empty hrefs and URI schemes.
pub fn resolve_link_href(chapter_zip_path: &str, raw: &str) -> Option<(String, String)> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("//") {
        return None;
    }
    let first_delim = raw.find(['/', '?', '#']);
    if let Some(colon) = raw.find(':') {
        if first_delim.is_none_or(|d| colon < d) {
            return None;
        }
    }
    let (path_part, fragment_part) = match raw.split_once('#') {
        Some((p, f)) => (p, f),
        None => (raw, ""),
    };
    let path_part = path_part.split('?').next().unwrap_or(path_part);
    let path = if path_part.is_empty() {
        chapter_zip_path.to_string()
    } else {
        resolve_href(chapter_zip_path, path_part)
    };
    Some((path, percent_decode(fragment_part)))
}

fn lower_tag_into<'a>(raw: &[u8], buf: &'a mut [u8; 16]) -> &'a str {
    if raw.len() > buf.len() {
        return "";
    }
    for (slot, &b) in buf.iter_mut().zip(raw.iter()) {
        *slot = b.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..raw.len()]).unwrap_or("")
}

/// Parse one XHTML chapter into the legacy plain paragraphs and rich metadata.
pub fn parse_chapter(
    xhtml: &str,
    chapter_zip_path: &str,
    book_language: Option<Language>,
    mut resolve_image: impl FnMut(&str) -> Option<(u32, u32)>,
) -> ParsedChapter {
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    let mut buf = Vec::new();
    let mut errors = 0usize;
    let mut last_pos = 0u64;
    let est_paragraphs = (xhtml.len() / 300).clamp(8, 5000);
    let mut state = ParserState {
        blocks: Vec::new(),
        inline_stack: Vec::new(),
        inline_counts: [0; 8],
        builder: Builder::default(),
        heading: None,
        paragraphs: Vec::with_capacity(est_paragraphs),
        rich_paragraphs: Vec::with_capacity(est_paragraphs),
        pending_before: Vec::new(),
        chapter_zip_path: chapter_zip_path.to_string(),
        images: HashMap::new(),
        resolve_image: &mut resolve_image as &mut dyn FnMut(&str) -> Option<(u32, u32)>,
        in_body: false,
        skip_depth: 0,
        pre_depth: 0,
        language: book_language,
        chapter_language: None,
        table_ids: Vec::new(),
        next_table_id: 0,
        table_row_counts: HashMap::new(),
        row_captures: Vec::new(),
        open_cells: Vec::new(),
        pending_row: None,
        pending_dt_icon: None,
        anchors: Vec::new(),
        link_stack: Vec::new(),
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if state.skip_depth > 0 {
                    state.skip_depth += 1;
                } else {
                    let qname = e.name();
                    let raw_name = crate::reader::local_name(qname.as_ref());
                    let mut name_buf = [0u8; 16];
                    let tag = lower_tag_into(raw_name, &mut name_buf);
                    if matches!(
                        tag,
                        "script" | "style" | "head" | "title" | "noscript" | "svg"
                    ) {
                        state.skip_depth = 1;
                    } else if tag == "html" || tag == "body" {
                        let attrs = TagAttrs::parse(&e);
                        if state.chapter_language.is_none() {
                            state.chapter_language =
                                attrs.lang.as_deref().and_then(Language::from_tag_or_family);
                        }
                        if tag == "body" {
                            state.in_body = true;
                        }
                    } else if tag == "br" {
                        if !state.break_line_in_cell() {
                            state.flush_current(true);
                        }
                    } else if tag == "hr" {
                        state.pending_before.push(Decoration::SectionBreak);
                    } else if tag == "img" {
                        if state.in_body {
                            let attrs = TagAttrs::parse(&e);
                            state.push_image(&attrs);
                        }
                    } else if let Some(static_tag) = static_block_tag(tag) {
                        if state.in_body {
                            let attrs = TagAttrs::parse(&e);
                            state.open_ctx(static_tag, &attrs, None);
                        }
                    } else if state.in_body {
                        // Inline elements.
                        let attrs = TagAttrs::parse(&e);
                        if tag != "a" {
                            state.record_inline_anchor(&attrs);
                        }
                        match tag {
                            "b" | "strong" => {
                                let (t, s) = ("b", InlineStyle::BOLD);
                                state.push_inline(t, s);
                            }
                            "i" | "em" | "cite" | "var" => {
                                let (t, s) = ("i", InlineStyle::ITALIC);
                                state.push_inline(t, s);
                            }
                            "sup" => state.push_inline("sup", InlineStyle::SUPERSCRIPT),
                            "sub" => state.push_inline("sub", InlineStyle::SUBSCRIPT),
                            "code" | "kbd" | "samp" | "tt" => {
                                state.push_inline("code", InlineStyle::CODE)
                            }
                            "a" => {
                                state.start_link(&attrs);
                                let style = if attrs.is_noteref() {
                                    InlineStyle::SUPERSCRIPT
                                } else {
                                    InlineStyle::NONE
                                };
                                state.push_inline("a", style);
                            }
                            "span" => {
                                let mods = mods_from_attrs(&attrs);
                                let mut style = InlineStyle::NONE;
                                if mods.flags & BLOCK_BOLD != 0 {
                                    style = style | InlineStyle::BOLD;
                                }
                                if mods.flags & BLOCK_ITALIC != 0 {
                                    style = style | InlineStyle::ITALIC;
                                }
                                if mods.flags & BLOCK_CODE != 0 {
                                    style = style | InlineStyle::CODE;
                                }
                                if mods.flags & SMALL_CAPS_MARKER != 0 {
                                    style = style | InlineStyle::SMALL_CAPS;
                                }
                                if mods.flags & UPPERCASE_MARKER != 0 {
                                    style = style | InlineStyle::UPPERCASE;
                                }
                                if mods.flags & LOWERCASE_MARKER != 0 {
                                    style = style | InlineStyle::LOWERCASE;
                                }
                                if mods.footnote {
                                    style = style | InlineStyle::SUPERSCRIPT;
                                }
                                state.push_inline("span", style);
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if state.skip_depth > 0 {
                    // self-closing inside skipped subtree: stay skipped
                } else {
                    let qname = e.name();
                    let raw_name = crate::reader::local_name(qname.as_ref());
                    let mut name_buf = [0u8; 16];
                    let tag = lower_tag_into(raw_name, &mut name_buf);
                    if tag == "br" {
                        if !state.break_line_in_cell() {
                            state.flush_current(true);
                        }
                    } else if tag == "hr" {
                        state.pending_before.push(Decoration::SectionBreak);
                    } else if tag == "img" && state.in_body {
                        let attrs = TagAttrs::parse(&e);
                        state.push_image(&attrs);
                    } else if state.in_body {
                        let attrs = TagAttrs::parse(&e);
                        state.record_inline_anchor(&attrs);
                    }
                }
            }
            Ok(Event::End(e)) => {
                if state.skip_depth > 0 {
                    state.skip_depth -= 1;
                } else {
                    let qname = e.name();
                    let raw_name = crate::reader::local_name(qname.as_ref());
                    let mut name_buf = [0u8; 16];
                    let tag = lower_tag_into(raw_name, &mut name_buf);
                    if tag == "body" {
                        state.close_ctx("body");
                    } else if state.in_body {
                        if static_block_tag(tag).is_some() {
                            state.close_ctx(tag);
                        } else {
                            match tag {
                                "b" | "strong" => state.pop_inline("b"),
                                "i" | "em" | "cite" | "var" => state.pop_inline("i"),
                                "sup" => state.pop_inline("sup"),
                                "sub" => state.pop_inline("sub"),
                                "code" | "kbd" | "samp" | "tt" => state.pop_inline("code"),
                                "a" => {
                                    state.pop_inline("a");
                                    state.finish_link();
                                }
                                "span" => state.pop_inline("span"),
                                _ => {}
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if state.in_body && state.skip_depth == 0 {
                    let raw = String::from_utf8_lossy(t.as_ref());
                    let style = state.current_inline_style();
                    state.push_text_node(&raw, style);
                }
            }
            Ok(Event::CData(c)) => {
                if state.in_body && state.skip_depth == 0 {
                    let raw = String::from_utf8_lossy(c.as_ref());
                    let style = state.current_inline_style();
                    state.push_literal_text(&raw, style);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                errors += 1;
                let pos = reader.buffer_position();
                if errors > 10_000 || pos == last_pos {
                    break;
                }
                last_pos = pos;
            }
            _ => {}
        }
        buf.clear();
    }
    if !state.builder.plain.is_empty() {
        state.flush_current(false);
    }
    if !state.builder.inline_images.is_empty() {
        let imgs = std::mem::take(&mut state.builder.inline_images);
        for img in imgs {
            state.pending_before.push(Decoration::Image {
                href: img.href,
                alt: img.alt,
                width: img.width,
                height: img.height,
            });
        }
    }
    let images: Vec<(String, (u32, u32))> = state.images.into_iter().collect();
    let rich = RichChapter {
        paragraphs: state.rich_paragraphs,
        trailing: state.pending_before.into_boxed_slice(),
        href: chapter_zip_path.into(),
        anchors: state.anchors.into_boxed_slice(),
        language: state.chapter_language.or_else(|| {
            if state.language.is_none() {
                let sample: String = state
                    .paragraphs
                    .iter()
                    .take(4)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                crate::hyphenation::detect_language(&sample)
            } else {
                None
            }
        }),
    };
    ParsedChapter {
        heading: state.heading,
        paragraphs: state.paragraphs,
        rich,
        images,
    }
}

fn static_block_tag(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "p" => "p",
        "blockquote" => "blockquote",
        "div" => "div",
        "section" => "section",
        "article" => "article",
        "aside" => "aside",
        "center" => "center",
        "pre" => "pre",
        "h1" => "h1",
        "h2" => "h2",
        "h3" => "h3",
        "h4" => "h4",
        "h5" => "h5",
        "h6" => "h6",
        "ul" => "ul",
        "ol" => "ol",
        "li" => "li",
        "table" => "table",
        "tr" => "tr",
        "td" => "td",
        "th" => "th",
        "dt" => "dt",
        "dd" => "dd",
        "figcaption" => "figcaption",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Image headers
// ---------------------------------------------------------------------------

/// Width and height from an image header (PNG, JPEG or SVG text prefix).
pub fn image_dimensions(bytes: &[u8], href: &str) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        if w > 0 && h > 0 && w <= MAX_IMAGE_DIMENSION && h <= MAX_IMAGE_DIMENSION {
            return Some((w, h));
        }
        return None;
    }
    if bytes.len() >= 4 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        let mut i = 2usize;
        while i + 4 <= bytes.len() {
            if bytes[i] != 0xff {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xff {
                i += 1;
                continue;
            }
            if matches!(marker, 0xd8 | 0xd9 | 0x01) || (0xd0..=0xd7).contains(&marker) {
                i += 2;
                continue;
            }
            if marker == 0xda {
                break;
            }
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if len < 2 {
                break;
            }
            if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) && len >= 7 {
                if i + 9 <= bytes.len() {
                    let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                    let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                    if w > 0 && h > 0 {
                        return Some((w, h));
                    }
                }
                return None;
            }
            i += 2 + len;
        }
        return None;
    }
    let lower = href.to_ascii_lowercase();
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]);
    if lower.ends_with(".svg") || head.contains("<svg") {
        let tag_start = head.find("<svg")?;
        let tag_end = head[tag_start..].find('>').map(|i| tag_start + i)?;
        let tag = &head[tag_start..tag_end];
        let width = svg_attr(tag, "width");
        let height = svg_attr(tag, "height");
        let viewbox = svg_attr(tag, "viewBox").or_else(|| svg_attr(tag, "viewbox"));
        let max = MAX_IMAGE_DIMENSION as f32;
        let valid = |v: f32| v.is_finite() && v > 0.0 && v <= max;
        let vb = viewbox.and_then(|v| {
            let nums: Vec<f32> = v
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter_map(|n| n.parse().ok())
                .collect();
            if nums.len() >= 4 && valid(nums[2]) && valid(nums[3]) {
                Some((nums[2], nums[3]))
            } else {
                None
            }
        });
        let parse_attr = |s: Option<&str>| {
            s.and_then(|raw| {
                let t = raw.trim().trim_end_matches("px");
                if t.ends_with('%') {
                    None
                } else {
                    t.parse::<f32>().ok().filter(|v| valid(*v))
                }
            })
        };
        let w = parse_attr(width).or(vb.map(|v| v.0));
        let h = parse_attr(height).or(vb.map(|v| v.1));
        if let (Some(w), Some(h)) = (w, h) {
            return Some((
                w.round().clamp(1.0, max) as u32,
                h.round().clamp(1.0, max) as u32,
            ));
        }
        if let Some(w) = parse_attr(width) {
            return Some((
                w.round().clamp(1.0, max) as u32,
                (w * 1.5).round().clamp(1.0, max) as u32,
            ));
        }
        return Some((300, 450));
    }
    None
}

fn svg_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(pos) = rest.find(name) {
        let after = &rest[pos + name.len()..];
        let before_ok = pos == 0
            || rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || c == '<');
        if before_ok {
            let after = after.trim_start();
            if let Some(v) = after.strip_prefix('=') {
                let v = v.trim_start();
                let quote = v.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let inner = &v[1..];
                    if let Some(end) = inner.find(quote) {
                        return Some(&inner[..end]);
                    }
                }
            }
        }
        rest = after;
    }
    None
}
