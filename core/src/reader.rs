//! EPUB & PDF book parser, typography settings, and deterministic e-ink
//! paginator with EPUB CFI and PDF page anchoring.

use quick_xml::events::Event;
use quick_xml::Reader;
use ruelle_protocol::SourceAnchorKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum ReaderError {
    Io(std::io::Error),
    Zip(zip::result::ZipError),
    Xml(String),
    Pdf(String),
    UnsupportedFormat(String),
    Limit(String),
}

impl std::fmt::Display for ReaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Zip(e) => write!(f, "epub zip error: {e}"),
            Self::Xml(e) => write!(f, "epub xml error: {e}"),
            Self::Pdf(e) => write!(f, "pdf error: {e}"),
            Self::UnsupportedFormat(ext) => write!(f, "unsupported format: {ext}"),
            Self::Limit(msg) => write!(f, "epub entry too large: {msg}"),
        }
    }
}

impl std::error::Error for ReaderError {}

impl From<std::io::Error> for ReaderError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<zip::result::ZipError> for ReaderError {
    fn from(value: zip::result::ZipError) -> Self {
        Self::Zip(value)
    }
}

pub type Result<T> = std::result::Result<T, ReaderError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BookFormat {
    Epub,
    Pdf,
}

impl BookFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Epub => "epub",
            Self::Pdf => "pdf",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Typeface {
    #[default]
    Serif,
    Sans,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FooterProgressMode {
    #[default]
    Book,
    Chapter,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypographySettings {
    pub font_size_px: f32,
    pub line_height: f32,
    pub margin_px: u32,
    pub typeface: Typeface,
    /// Pages between full e-ink flashes. `0` means only on chapter boundaries.
    pub full_refresh_interval: u32,
    pub night_mode: bool,
    pub footer_progress: FooterProgressMode,
    /// Running head and progress footer around the page. `false` gives the
    /// text the whole screen; the reader menu still shows progress.
    pub page_chrome: bool,
}

impl Default for TypographySettings {
    fn default() -> Self {
        Self {
            // Stored in 300-PPI reference pixels: 48 px == 11.5 pt paperback body size.
            font_size_px: 48.0,
            line_height: 1.48,
            margin_px: 64,
            typeface: Typeface::Serif,
            full_refresh_interval: 6,
            night_mode: false,
            footer_progress: FooterProgressMode::Book,
            page_chrome: true,
        }
    }
}

impl TypographySettings {
    /// Scale reference 300-PPI typography settings to the active panel's physical DPI
    /// so text and margins keep identical physical point/mm sizes across 300 PPI
    /// (Clara/Libra/Sage), 227 PPI (Elipsa 2E), and 212 PPI (Nia) displays.
    pub fn scaled_for_dpi(&self, dpi: u16) -> Self {
        let scale = dpi.clamp(160, 400) as f32 / 300.0;
        Self {
            font_size_px: (self.font_size_px * scale).max(16.0),
            line_height: self.line_height,
            margin_px: ((self.margin_px as f32) * scale).round().max(24.0) as u32,
            typeface: self.typeface,
            full_refresh_interval: self.full_refresh_interval,
            night_mode: self.night_mode,
            footer_progress: self.footer_progress,
            page_chrome: self.page_chrome,
        }
    }

    pub fn increase_font(&mut self) {
        self.font_size_px = (self.font_size_px + 4.0).min(84.0);
    }

    pub fn decrease_font(&mut self) {
        self.font_size_px = (self.font_size_px - 4.0).max(36.0);
    }

    pub fn cycle_margin(&mut self) {
        self.margin_px = match self.margin_px {
            0..=55 => 64,
            56..=76 => 88,
            _ => 48,
        };
    }

    pub fn cycle_line_height(&mut self) {
        self.line_height = if self.line_height < 1.38 {
            1.48
        } else if self.line_height < 1.60 {
            1.68
        } else {
            1.30
        };
    }

    pub fn toggle_footer_progress(&mut self) {
        self.footer_progress = match self.footer_progress {
            FooterProgressMode::Book => FooterProgressMode::Chapter,
            FooterProgressMode::Chapter => FooterProgressMode::Book,
        };
    }

    pub fn set_full_refresh_interval(&mut self, pages: u32) {
        self.full_refresh_interval = pages;
    }
}

/// Case-insensitive, accent-insensitive folding for search matching
/// (e.g. `"Hölderlin"` and `"Holderlin"` both fold to `"holderlin"`).
pub fn fold_for_search(input: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    if input.is_ascii() {
        return input.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(input.len());
    for c in input.nfd() {
        if is_combining_mark(c) {
            continue;
        }
        match c {
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'đ' | 'Đ' | 'ð' | 'Ð' => out.push('d'),
            'ß' => out.push_str("ss"),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'þ' | 'Þ' => out.push_str("th"),
            _ => {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

#[inline]
pub(crate) fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub index: usize,
    /// Position in the EPUB spine (or PDF page index). Differs from `index`
    /// when empty spine items (covers, image pages) are skipped; CFIs shared
    /// with Nostos must use the spine position.
    pub spine_index: usize,
    pub title: String,
    pub href: String,
    pub paragraphs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub chapter_index: usize,
}

#[derive(Debug, Clone)]
pub struct BookDocument {
    pub title: String,
    pub author: String,
    pub format: BookFormat,
    pub file_sha256: String,
    pub file_size: u64,
    pub chapters: Vec<Chapter>,
    pub toc: Vec<TocEntry>,
}

impl BookDocument {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let p = path.as_ref();
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "epub" => Self::open_epub(p),
            "pdf" => Self::open_pdf(p),
            other => Err(ReaderError::UnsupportedFormat(other.to_string())),
        }
    }

    pub fn from_paragraphs(
        title: impl Into<String>,
        author: impl Into<String>,
        chapter_title: impl Into<String>,
        paragraphs: Vec<String>,
    ) -> Self {
        let chapter_title = chapter_title.into();
        let toc = vec![TocEntry {
            title: chapter_title.clone(),
            chapter_index: 0,
        }];
        Self {
            title: title.into(),
            author: author.into(),
            format: BookFormat::Epub,
            file_sha256: String::new(),
            file_size: 0,
            chapters: vec![Chapter {
                index: 0,
                spine_index: 0,
                title: chapter_title,
                href: "chapter1.xhtml".into(),
                paragraphs,
            }],
            toc,
        }
    }

    pub fn open_epub<P: AsRef<Path>>(path: P) -> Result<Self> {
        let (file_sha256, file_size) = hash_file(&path)?;
        let file = File::open(&path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        let mut text_budget = MAX_EPUB_TEXT_BYTES;

        let container_xml =
            read_zip_string_with_budget(&mut archive, "META-INF/container.xml", &mut text_budget)?;
        let opf_path = parse_container_rootfile(&container_xml)
            .ok_or_else(|| ReaderError::Xml("missing rootfile in container.xml".into()))?;
        let opf_dir = Path::new(&opf_path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();

        let opf_xml = read_zip_string_with_budget(&mut archive, &opf_path, &mut text_budget)?;
        let opf = parse_opf(&opf_xml)?;

        let mut toc_labels: HashMap<String, String> = HashMap::new();
        if let Some(ncx_href) = opf.ncx_href.as_ref() {
            let ncx_full = join_zip_path(&opf_dir, ncx_href);
            if let Ok(ncx_xml) =
                read_zip_string_with_budget(&mut archive, &ncx_full, &mut text_budget)
            {
                for (src, label) in parse_ncx_nav_points(&ncx_xml) {
                    let clean_src = src.split('#').next().unwrap_or(&src).to_string();
                    toc_labels.entry(clean_src).or_insert(label);
                }
            }
        }

        let mut chapters: Vec<Chapter> = Vec::new();
        let mut toc = Vec::new();
        for (spine_idx, idref) in opf.spine.iter().enumerate() {
            let Some(href) = opf.manifest.get(idref) else {
                continue;
            };
            let full_href = join_zip_path(&opf_dir, href);
            let xhtml =
                match read_zip_string_with_budget(&mut archive, &full_href, &mut text_budget) {
                    Ok(xhtml) => xhtml,
                    Err(ReaderError::Limit(msg)) => return Err(ReaderError::Limit(msg)),
                    Err(_) => continue,
                };
            let (heading, paragraphs) = extract_xhtml_paragraphs(&xhtml);
            if paragraphs.is_empty() {
                continue;
            }
            let chapter_index = chapters.len();
            // A file without its own TOC label or heading continues the
            // previous section (split chapters, poems after a title page):
            // keep that title and do not list it in Contents.
            let own_title = toc_labels.get(href).cloned().or(heading);
            let title = match (&own_title, chapters.last()) {
                (Some(t), _) => t.clone(),
                (None, Some(prev)) => prev.title.clone(),
                (None, None) => opf.title.clone(),
            };
            if own_title.is_some() || toc.is_empty() {
                toc.push(TocEntry {
                    title: title.clone(),
                    chapter_index,
                });
            }
            chapters.push(Chapter {
                index: chapter_index,
                spine_index: spine_idx,
                title,
                href: href.clone(),
                paragraphs,
            });
        }

        if chapters.is_empty() {
            chapters.push(Chapter {
                index: 0,
                spine_index: 0,
                title: opf.title.clone(),
                href: "empty.xhtml".into(),
                paragraphs: vec!["(No readable text extracted from EPUB.)".into()],
            });
        }

        Ok(Self {
            title: opf.title,
            author: opf.author,
            format: BookFormat::Epub,
            file_sha256,
            file_size,
            chapters,
            toc,
        })
    }

    pub fn open_pdf<P: AsRef<Path>>(path: P) -> Result<Self> {
        let (file_sha256, file_size) = hash_file(&path)?;
        // Images are never shown (Ruelle reads a PDF's text) but would be
        // decoded into memory: a 4 MB scanned PDF needed ~180 MB, too much for
        // a 512 MB Kobo. Drop image streams while parsing.
        let doc = lopdf::Document::load_with_options(
            &path,
            lopdf::LoadOptions::with_filter(drop_pdf_images),
        )
        .map_err(|e| ReaderError::Pdf(e.to_string()))?;

        let (title, author) = extract_pdf_metadata(&doc, path.as_ref());
        let pages = doc.get_pages();
        let mut extractor = PdfTextExtractor::new(&doc);
        let page_nums: Vec<u32> = pages.keys().copied().collect();
        let texts: Vec<Vec<String>> = pages
            .values()
            .map(|&id| {
                extractor
                    .page_text(id)
                    .lines()
                    .map(normalize_whitespace)
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .collect();
        let layout = pdf_layout(&texts, &title);
        let outline = pdf_outline(&doc, &page_nums);
        let sections = if outline.is_empty() {
            layout.sections.clone()
        } else {
            outline
        };

        let mut chapters = Vec::new();
        for (idx, (page_num, lines)) in page_nums.iter().zip(&layout.pages).enumerate() {
            let paragraphs = pdf_page_paragraphs(&lines.join("\n"));
            let paragraphs = if paragraphs.is_empty() {
                vec![format!("[PDF Page {page_num}]")]
            } else {
                paragraphs
            };
            let label = sections
                .iter()
                .rev()
                .find(|(start, _)| *start <= idx)
                .map(|(_, t)| t.clone())
                .unwrap_or_else(|| format!("Page {page_num}"));
            chapters.push(Chapter {
                index: idx,
                spine_index: idx,
                title: label,
                href: format!("page-{page_num}"),
                paragraphs,
            });
        }

        let toc: Vec<TocEntry> = if sections.is_empty() {
            // No outline and no running heads: list every tenth page, not
            // hundreds of "Page N" rows.
            let step = if chapters.len() > 30 { 10 } else { 1 };
            chapters
                .iter()
                .step_by(step)
                .map(|c| TocEntry {
                    title: format!("Page {}", c.index + 1),
                    chapter_index: c.index,
                })
                .collect()
        } else {
            sections
                .iter()
                .map(|(start, t)| TocEntry {
                    title: t.clone(),
                    chapter_index: *start,
                })
                .collect()
        };

        if chapters.is_empty() {
            chapters.push(Chapter {
                index: 0,
                spine_index: 0,
                title: "Page 1".into(),
                href: "page-1".into(),
                paragraphs: vec!["(Empty PDF document.)".into()],
            });
        }

        Ok(Self {
            title,
            author,
            format: BookFormat::Pdf,
            file_sha256,
            file_size,
            chapters,
            toc,
        })
    }

    /// Compute an EPUB CFI or PDF page anchor for a paragraph span, plus
    /// ~64-char surrounding context for resilient Nostos re-anchoring.
    pub fn build_anchor(
        &self,
        chapter_index: usize,
        paragraph_index: usize,
        start_char: usize,
        end_char: usize,
    ) -> AnchorSpec {
        let text = self
            .chapters
            .get(chapter_index)
            .and_then(|c| c.paragraphs.get(paragraph_index))
            .map(String::as_str)
            .unwrap_or("");
        let chars: Vec<char> = text.chars().collect();
        let start = start_char.min(chars.len());
        let end = end_char.clamp(start, chars.len());
        let selected: String = chars[start..end].iter().collect();
        let before_start = start.saturating_sub(64);
        let after_end = (end + 64).min(chars.len());
        let context_before: String = chars[before_start..start].iter().collect();
        let context_after: String = chars[end..after_end].iter().collect();

        match self.format {
            BookFormat::Epub => {
                let spine_index = self
                    .chapters
                    .get(chapter_index)
                    .map(|c| c.spine_index)
                    .unwrap_or(chapter_index);
                let spine_step = (spine_index + 1) * 2;
                let para_step = (paragraph_index + 1) * 2;
                let start_cfi = format!("epubcfi(/6/{spine_step}!/4/{para_step},/1:{start})");
                let range_cfi =
                    format!("epubcfi(/6/{spine_step}!/4/{para_step},/1:{start},/1:{end})");
                AnchorSpec {
                    selected_text: selected,
                    cfi_range: Some(range_cfi),
                    source_anchor_kind: SourceAnchorKind::EpubCfi,
                    source_anchor_value: Some(start_cfi),
                    context_before: (!context_before.is_empty()).then_some(context_before),
                    context_after: (!context_after.is_empty()).then_some(context_after),
                }
            }
            BookFormat::Pdf => {
                let page_num = (chapter_index + 1).to_string();
                AnchorSpec {
                    selected_text: selected,
                    cfi_range: None,
                    source_anchor_kind: SourceAnchorKind::PdfPage,
                    source_anchor_value: Some(page_num),
                    context_before: (!context_before.is_empty()).then_some(context_before),
                    context_after: (!context_after.is_empty()).then_some(context_after),
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorSpec {
    pub selected_text: String,
    pub cfi_range: Option<String>,
    pub source_anchor_kind: SourceAnchorKind,
    pub source_anchor_value: Option<String>,
    pub context_before: Option<String>,
    pub context_after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageParagraph {
    pub paragraph_index: usize,
    /// Character offset of `text` inside `chapter.paragraphs[paragraph_index]`.
    pub start_char: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPage {
    pub global_page_index: usize,
    pub chapter_index: usize,
    pub chapter_title: String,
    pub locator: String,
    pub paragraphs: Vec<PageParagraph>,
}

/// Wraps text exactly like the screen renderer does. The shell supplies one
/// backed by the real fonts so pages hold exactly what the reader can draw;
/// without one the paginator falls back to an average-width estimate.
pub trait LineMeasure: Send + Sync {
    fn wrap(&self, text: &str, typeface: Typeface, font_px: f32, max_w: f32) -> Vec<String>;
}

/// Where body text goes on a reader page, in device pixels: the first
/// baseline, the last allowed baseline and the space after a paragraph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageFrame {
    pub first_baseline: f32,
    pub last_baseline: f32,
    pub paragraph_gap: f32,
}

/// Pagination inputs that belong to the renderer.
#[derive(Clone, Copy)]
pub struct Layout<'a> {
    pub measure: &'a dyn LineMeasure,
    pub frame: PageFrame,
}

/// Deterministic paginator dividing chapters into e-ink pages based on viewport
/// dimensions and `TypographySettings`.
pub struct Paginator;

impl Paginator {
    pub fn paginate(
        doc: &BookDocument,
        viewport_w: u32,
        viewport_h: u32,
        typo: &TypographySettings,
    ) -> Vec<RenderedPage> {
        Self::paginate_with(doc, viewport_w, viewport_h, typo, None)
    }

    pub fn paginate_with(
        doc: &BookDocument,
        viewport_w: u32,
        viewport_h: u32,
        typo: &TypographySettings,
        layout: Option<Layout<'_>>,
    ) -> Vec<RenderedPage> {
        let max_w = viewport_w
            .saturating_sub(typo.margin_px.saturating_mul(2))
            .max(200) as f32;
        let line_h = (typo.font_size_px * typo.line_height).max(1.0);
        let frame = layout.map(|l| l.frame).unwrap_or_else(|| {
            let vertical_chrome = ((viewport_h as f32) * 0.18).clamp(180.0, 270.0);
            PageFrame {
                first_baseline: vertical_chrome * 0.55,
                last_baseline: viewport_h as f32 - vertical_chrome * 0.45,
                paragraph_gap: typo.font_size_px * 0.52,
            }
        });
        let avg_char_w = (typo.font_size_px * 0.49).max(8.0);
        let chars_per_line = (max_w / avg_char_w).floor().max(20.0) as usize;
        let wrap = |text: &str| -> Vec<String> {
            match layout {
                Some(l) => l
                    .measure
                    .wrap(text, typo.typeface, typo.font_size_px, max_w),
                None => estimate_wrap(text, chars_per_line),
            }
        };

        let mut pages = Vec::new();
        for chapter in &doc.chapters {
            // Mirror the renderer: a line is drawn while its baseline is at or
            // above `last_baseline`; paragraphs are followed by `paragraph_gap`.
            let mut y = frame.first_baseline;
            let mut cur: Vec<PageParagraph> = Vec::new();
            let flush =
                |cur: &mut Vec<PageParagraph>, pages: &mut Vec<RenderedPage>, y: &mut f32| {
                    if cur.is_empty() {
                        return;
                    }
                    let page_idx = pages.len();
                    pages.push(RenderedPage {
                        global_page_index: page_idx,
                        chapter_index: chapter.index,
                        chapter_title: chapter.title.clone(),
                        // A PDF page can fill several screens; each keeps the
                        // PDF page as its locator.
                        locator: if doc.format == BookFormat::Pdf {
                            format!("pdf:page:{}", chapter.index + 1)
                        } else {
                            epub_page_locator(chapter.spine_index, cur[0].paragraph_index)
                        },
                        paragraphs: std::mem::take(cur),
                    });
                    *y = frame.first_baseline;
                };
            for (p_idx, para) in chapter.paragraphs.iter().enumerate() {
                let mut lines = wrap(para);
                if lines.is_empty() {
                    lines.push(String::new());
                }
                let mut rest: &[String] = &lines;
                let mut para_chars: Option<Vec<char>> = None;
                let mut char_cursor = 0usize;
                while !rest.is_empty() {
                    let fit = if y > frame.last_baseline {
                        0
                    } else {
                        (((frame.last_baseline - y) / line_h).floor() as usize + 1).min(rest.len())
                    };
                    // Keep short paragraphs whole on the next page instead of
                    // leaving a single orphan line, unless the page is empty.
                    let take = if fit == rest.len() {
                        fit
                    } else if cur.is_empty() {
                        fit.max(1)
                    } else if fit >= 2 && rest.len() - fit >= 2 {
                        fit
                    } else {
                        0
                    };
                    if take == 0 {
                        flush(&mut cur, &mut pages, &mut y);
                        continue;
                    }
                    let (now, later) = rest.split_at(take);
                    let whole = later.is_empty() && now.len() == lines.len();
                    let chunk_text = if whole { para.clone() } else { now.join(" ") };
                    let start_char = if whole { 0 } else { char_cursor };
                    if !whole && !later.is_empty() {
                        let chars = para_chars.get_or_insert_with(|| para.chars().collect());
                        char_cursor = advance_para_char_offset(chars, char_cursor, &chunk_text);
                    }
                    cur.push(PageParagraph {
                        paragraph_index: p_idx,
                        start_char,
                        text: chunk_text,
                    });
                    rest = later;
                    if rest.is_empty() {
                        y += take as f32 * line_h + frame.paragraph_gap;
                    } else {
                        flush(&mut cur, &mut pages, &mut y);
                    }
                }
            }
            flush(&mut cur, &mut pages, &mut y);
        }

        if pages.is_empty() {
            pages.push(RenderedPage {
                global_page_index: 0,
                chapter_index: 0,
                chapter_title: doc.title.clone(),
                locator: epub_page_locator(0, 0),
                paragraphs: vec![],
            });
        }
        pages
    }
}

fn advance_para_char_offset(para_chars: &[char], from: usize, chunk: &str) -> usize {
    let mut i = from;
    let n = para_chars.len();
    while i < n && para_chars[i].is_whitespace() {
        i += 1;
    }
    for ch in chunk.chars() {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookSearchHit {
    pub chapter_index: usize,
    pub chapter_title: String,
    pub paragraph_index: usize,
    pub char_offset: usize,
    pub page_index: usize,
    pub excerpt_before: String,
    pub excerpt_match: String,
    pub excerpt_after: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookSearchResults {
    pub query: String,
    pub hits: Vec<BookSearchHit>,
    pub total_hits: usize,
}

/// Fast, in-memory case- and accent-insensitive full-text search across an open
/// book (`"Holderlin"` matches `"Hölderlin"`). Materializes up to `max_hits`
/// excerpts while still counting `total_hits`.
pub fn search_book(
    doc: &BookDocument,
    pages: &[RenderedPage],
    query: &str,
    max_hits: usize,
) -> BookSearchResults {
    let trimmed = query.trim();
    let folded_query = fold_for_search(trimmed);
    if folded_query.is_empty() {
        return BookSearchResults::default();
    }
    let query_is_ascii = folded_query.is_ascii();
    let mut results = BookSearchResults {
        query: trimmed.to_string(),
        hits: Vec::new(),
        total_hits: 0,
    };

    let mut folded_buf = String::new();
    let mut byte_spans: Vec<(usize, usize)> = Vec::new();
    let mut page_cursor = 0usize;

    for chapter in &doc.chapters {
        for (p_idx, para) in chapter.paragraphs.iter().enumerate() {
            if para.is_empty() {
                continue;
            }
            if para.is_ascii() {
                if !query_is_ascii {
                    continue;
                }
                folded_buf.clear();
                folded_buf.push_str(para);
                folded_buf.make_ascii_lowercase();
                let mut pos = 0usize;
                while let Some(rel) = folded_buf[pos..].find(&folded_query) {
                    let start = pos + rel;
                    let end = start + folded_query.len();
                    results.total_hits += 1;
                    if results.hits.len() < max_hits {
                        let char_offset = start; // ASCII: bytes == chars
                        let page_index = find_page_for_offset(
                            pages,
                            &mut page_cursor,
                            chapter.index,
                            p_idx,
                            char_offset,
                        );
                        let (before, matched, after) = build_excerpt(para, start, end);
                        results.hits.push(BookSearchHit {
                            chapter_index: chapter.index,
                            chapter_title: chapter.title.clone(),
                            paragraph_index: p_idx,
                            char_offset,
                            page_index,
                            excerpt_before: before,
                            excerpt_match: matched,
                            excerpt_after: after,
                        });
                    }
                    pos = end.max(start + 1);
                }
            } else {
                fold_with_byte_spans(para, &mut folded_buf, &mut byte_spans);
                let mut pos = 0usize;
                while let Some(rel) = folded_buf[pos..].find(&folded_query) {
                    let start = pos + rel;
                    let end = start + folded_query.len();
                    results.total_hits += 1;
                    if results.hits.len() < max_hits && start < byte_spans.len() && end > start {
                        let orig_start = byte_spans[start].0;
                        let orig_end = byte_spans[end - 1].1.min(para.len());
                        let char_offset = para[..orig_start].chars().count();
                        let page_index = find_page_for_offset(
                            pages,
                            &mut page_cursor,
                            chapter.index,
                            p_idx,
                            char_offset,
                        );
                        let (before, matched, after) = build_excerpt(para, orig_start, orig_end);
                        results.hits.push(BookSearchHit {
                            chapter_index: chapter.index,
                            chapter_title: chapter.title.clone(),
                            paragraph_index: p_idx,
                            char_offset,
                            page_index,
                            excerpt_before: before,
                            excerpt_match: matched,
                            excerpt_after: after,
                        });
                    }
                    pos = end.max(start + 1);
                }
            }
        }
    }

    results
}

fn fold_with_byte_spans(input: &str, out: &mut String, spans: &mut Vec<(usize, usize)>) {
    use unicode_normalization::char::decompose_canonical;
    out.clear();
    spans.clear();
    let mut push_piece = |s: &str, orig_start: usize, orig_end: usize| {
        out.push_str(s);
        for _ in 0..s.len() {
            spans.push((orig_start, orig_end));
        }
    };
    let mut tmp = [0u8; 4];
    for (orig_start, ch) in input.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        decompose_canonical(ch, |c| {
            if is_combining_mark(c) {
                return;
            }
            match c {
                'ø' | 'Ø' => push_piece("o", orig_start, orig_end),
                'ł' | 'Ł' => push_piece("l", orig_start, orig_end),
                'đ' | 'Đ' | 'ð' | 'Ð' => push_piece("d", orig_start, orig_end),
                'ß' => push_piece("ss", orig_start, orig_end),
                'æ' | 'Æ' => push_piece("ae", orig_start, orig_end),
                'œ' | 'Œ' => push_piece("oe", orig_start, orig_end),
                'þ' | 'Þ' => push_piece("th", orig_start, orig_end),
                _ => {
                    for lc in c.to_lowercase() {
                        let enc = lc.encode_utf8(&mut tmp);
                        push_piece(enc, orig_start, orig_end);
                    }
                }
            }
        });
    }
}

fn find_page_for_offset(
    pages: &[RenderedPage],
    cursor: &mut usize,
    chapter_idx: usize,
    para_idx: usize,
    char_offset: usize,
) -> usize {
    if pages.is_empty() {
        return 0;
    }
    while *cursor + 1 < pages.len() && pages[*cursor].chapter_index < chapter_idx {
        *cursor += 1;
    }
    let mut first_para_page: Option<usize> = None;
    let mut best_page: Option<usize> = None;
    let mut i = *cursor;
    while i < pages.len() && pages[i].chapter_index == chapter_idx {
        let mut saw_after = false;
        for pp in &pages[i].paragraphs {
            if pp.paragraph_index == para_idx {
                if first_para_page.is_none() {
                    first_para_page = Some(i);
                }
                if pp.start_char <= char_offset {
                    best_page = Some(i);
                }
            } else if pp.paragraph_index > para_idx {
                saw_after = true;
                break;
            }
        }
        if saw_after {
            break;
        }
        i += 1;
    }
    if let Some(fp) = first_para_page {
        *cursor = fp;
    }
    best_page.or(first_para_page).unwrap_or(*cursor)
}

fn build_excerpt(para: &str, orig_start: usize, orig_end: usize) -> (String, String, String) {
    let before_slice = &para[..orig_start];
    let matched = para[orig_start..orig_end].to_string();
    let after_slice = &para[orig_end..];

    const BEFORE_CHARS: usize = 42;
    const AFTER_CHARS: usize = 72;

    // Take only the last BEFORE_CHARS without scanning the whole prefix: a
    // single long paragraph can be megabytes and is searched hit by hit.
    let before = match before_slice.char_indices().rev().nth(BEFORE_CHARS - 1) {
        Some((cut_idx, _)) if cut_idx > 0 => {
            let tail = &before_slice[cut_idx..];
            let trimmed = tail
                .find(char::is_whitespace)
                .map(|sp| tail[sp..].trim_start())
                .unwrap_or(tail);
            format!("…{trimmed}")
        }
        _ => before_slice.to_string(),
    };

    let after = match after_slice.char_indices().nth(AFTER_CHARS) {
        Some((cut_idx, _)) => {
            let head = &after_slice[..cut_idx];
            let trimmed = head
                .rfind(char::is_whitespace)
                .map(|sp| head[..sp].trim_end())
                .unwrap_or(head);
            format!("{trimmed}…")
        }
        None => after_slice.to_string(),
    };

    (before, matched, after)
}

fn epub_page_locator(spine_index: usize, paragraph_index: usize) -> String {
    format!(
        "epubcfi(/6/{}!/4/{})",
        (spine_index + 1) * 2,
        (paragraph_index + 1) * 2
    )
}

/// Spine position named by an EPUB CFI (`epubcfi(/6/N!…)` → N/2 - 1).
pub fn cfi_spine_index(cfi: &str) -> Option<usize> {
    let rest = cfi.split("/6/").nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let step: usize = digits.parse().ok()?;
    (step >= 2).then(|| step / 2 - 1)
}

fn estimate_wrap(text: &str, chars_per_line: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let len = word.chars().count();
        let cur_len = cur.chars().count();
        if cur_len > 0 && cur_len + 1 + len > chars_per_line {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

pub fn hash_file<P: AsRef<Path>>(path: P) -> Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16384];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let hex = format!("{:x}", hasher.finalize());
    Ok((hex, total))
}

const MAX_EPUB_TEXT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_TEXT_BYTES: u64 = 16 * 1024 * 1024;

fn read_zip_string<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str) -> Result<String> {
    let mut budget = MAX_ZIP_TEXT_BYTES;
    read_zip_string_with_budget(archive, name, &mut budget)
}

fn read_zip_string_with_budget<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    budget: &mut u64,
) -> Result<String> {
    let normalized = name.trim_start_matches('/');
    let mut entry = archive.by_name(normalized)?;
    let limit = (*budget).min(MAX_ZIP_TEXT_BYTES);
    if entry.size() > limit {
        return Err(ReaderError::Limit(format!(
            "'{name}' is {} bytes, over the {limit} byte limit",
            entry.size()
        )));
    }
    let mut out = String::new();
    let read = entry.by_ref().take(limit + 1).read_to_string(&mut out)?;
    if read as u64 > limit {
        return Err(ReaderError::Limit(format!(
            "'{name}' exceeds the {limit} byte limit"
        )));
    }
    *budget = budget.saturating_sub(read as u64);
    Ok(out)
}

fn join_zip_path(dir: &Path, href: &str) -> String {
    let joined: PathBuf = if dir.as_os_str().is_empty() {
        PathBuf::from(href)
    } else {
        dir.join(href)
    };
    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            std::path::Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    parts.join("/")
}

fn parse_container_rootfile(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e))
                if local_name(e.name().as_ref()) == b"rootfile" =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"full-path" {
                        if let Ok(val) = attr.unescape_value() {
                            return Some(val.into_owned());
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

struct ParsedOpf {
    title: String,
    author: String,
    manifest: HashMap<String, String>,
    spine: Vec<String>,
    ncx_href: Option<String>,
}

fn parse_opf(xml: &str) -> Result<ParsedOpf> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut title = String::new();
    let mut author = String::new();
    let mut manifest = HashMap::new();
    let mut spine = Vec::new();
    let mut ncx_href = None;
    let mut capture: Option<&'static str> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                if name == b"title" {
                    capture = Some("title");
                } else if name == b"creator" {
                    capture = Some("creator");
                } else if name == b"item" {
                    record_manifest_item(&e, &mut manifest, &mut ncx_href);
                } else if name == b"itemref" {
                    record_spine_item(&e, &mut spine);
                }
            }
            Ok(Event::Empty(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                if name == b"item" {
                    record_manifest_item(&e, &mut manifest, &mut ncx_href);
                } else if name == b"itemref" {
                    record_spine_item(&e, &mut spine);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(field) = capture {
                    if let Some(txt) = text_of(&t) {
                        let s = txt.trim();
                        if field == "title" && title.is_empty() {
                            title = s.to_string();
                        } else if field == "creator" && author.is_empty() {
                            author = s.to_string();
                        }
                    }
                }
            }
            Ok(Event::End(_)) => capture = None,
            Ok(Event::Eof) => break,
            Err(e) => return Err(ReaderError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    if title.is_empty() {
        title = "Untitled Book".into();
    }
    if author.is_empty() {
        author = "Unknown Author".into();
    }
    Ok(ParsedOpf {
        title,
        author,
        manifest,
        spine,
        ncx_href,
    })
}

fn record_manifest_item(
    e: &quick_xml::events::BytesStart<'_>,
    manifest: &mut HashMap<String, String>,
    ncx_href: &mut Option<String>,
) {
    let mut id = None;
    let mut href = None;
    let mut media_type = None;
    for attr in e.attributes().flatten() {
        let Ok(v) = attr.unescape_value() else {
            continue;
        };
        match attr.key.as_ref() {
            b"id" => id = Some(v.into_owned()),
            b"href" => href = Some(v.into_owned()),
            b"media-type" => media_type = Some(v.into_owned()),
            _ => {}
        }
    }
    if let (Some(id), Some(href)) = (id, href) {
        if media_type.as_deref() == Some("application/x-dtbncx+xml") {
            *ncx_href = Some(href.clone());
        }
        manifest.insert(id, href);
    }
}

fn record_spine_item(e: &quick_xml::events::BytesStart<'_>, spine: &mut Vec<String>) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == b"idref" {
            if let Ok(v) = attr.unescape_value() {
                spine.push(v.into_owned());
            }
        }
    }
}

/// Lazily extract the embedded cover image bytes (JPEG or PNG) from an EPUB file
/// for the sleep screen (#78). Returns `None` if the book is not an EPUB, has no
/// cover image, or the image exceeds the safety cap.
pub fn extract_epub_cover<P: AsRef<Path>>(path: P) -> Option<Vec<u8>> {
    const MAX_COVER_BYTES: u64 = 8 * 1024 * 1024;
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let container_xml = read_zip_string(&mut archive, "META-INF/container.xml").ok()?;
    let opf_path = parse_container_rootfile(&container_xml)?;
    let opf_xml = read_zip_string(&mut archive, &opf_path).ok()?;
    let opf_dir = Path::new(&opf_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let cover_href = find_opf_cover_href(&opf_xml)?;
    let candidates = [
        join_zip_path(&opf_dir, &cover_href),
        join_zip_path(&opf_dir, &percent_decode_href(&cover_href)),
    ];
    for candidate in candidates {
        let normalized = candidate.trim_start_matches('/');
        if let Ok(mut entry) = archive.by_name(normalized) {
            if entry.size() == 0 || entry.size() > MAX_COVER_BYTES {
                return None;
            }
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            if entry
                .by_ref()
                .take(MAX_COVER_BYTES + 1)
                .read_to_end(&mut bytes)
                .is_ok()
                && bytes.len() as u64 <= MAX_COVER_BYTES
            {
                return Some(bytes);
            }
            return None;
        }
    }
    None
}

fn find_opf_cover_href(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut cover_meta_id: Option<String> = None;
    let mut epub3_cover_href: Option<String> = None;
    let mut image_items: Vec<(String, String, String)> = Vec::new();

    let mut inspect_item = |e: &quick_xml::events::BytesStart<'_>| {
        let mut id = None;
        let mut href = None;
        let mut media_type = None;
        let mut properties = None;
        for attr in e.attributes().flatten() {
            let Ok(v) = attr.unescape_value() else {
                continue;
            };
            match attr.key.as_ref() {
                b"id" => id = Some(v.into_owned()),
                b"href" => href = Some(v.into_owned()),
                b"media-type" => media_type = Some(v.into_owned()),
                b"properties" => properties = Some(v.into_owned()),
                _ => {}
            }
        }
        let Some(href) = href else {
            return;
        };
        let mt = media_type.unwrap_or_default().to_ascii_lowercase();
        let is_raster = mt == "image/jpeg" || mt == "image/jpg" || mt == "image/png";
        if is_raster
            && properties
                .as_deref()
                .is_some_and(|p| p.split_whitespace().any(|tok| tok == "cover-image"))
        {
            epub3_cover_href = Some(href.clone());
        }
        if is_raster {
            image_items.push((id.unwrap_or_default(), href, mt));
        }
    };

    let mut inspect_meta = |e: &quick_xml::events::BytesStart<'_>| {
        let mut name = None;
        let mut content = None;
        for attr in e.attributes().flatten() {
            let Ok(v) = attr.unescape_value() else {
                continue;
            };
            match attr.key.as_ref() {
                b"name" => name = Some(v.into_owned()),
                b"content" => content = Some(v.into_owned()),
                _ => {}
            }
        }
        if name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case("cover"))
        {
            if let Some(c) = content {
                if !c.is_empty() {
                    cover_meta_id = Some(c);
                }
            }
        }
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                if name == b"item" {
                    inspect_item(&e);
                } else if name == b"meta" {
                    inspect_meta(&e);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if let Some(href) = epub3_cover_href {
        return Some(href);
    }
    if let Some(ref meta_id) = cover_meta_id {
        if let Some((_, href, _)) = image_items.iter().find(|(id, _, _)| id == meta_id) {
            return Some(href.clone());
        }
    }
    // Fallback: manifest image whose id or filename clearly denotes the cover.
    image_items
        .iter()
        .find(|(id, href, _)| {
            let id_l = id.to_ascii_lowercase();
            let file_l = Path::new(href)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            id_l == "cover"
                || id_l == "cover-image"
                || id_l.contains("cover")
                || file_l == "cover"
                || file_l.contains("cover")
        })
        .map(|(_, href, _)| href.clone())
}

fn percent_decode_href(raw: &str) -> String {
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

fn parse_ncx_nav_points(xml: &str) -> Vec<(String, String)> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    // (src, label) per navPoint in document order; nested navPoints (Part >
    // Chapter) each keep their own label. Only text inside a navPoint's own
    // navLabel counts, never the book's docTitle.
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut in_label = false;
    let mut in_text = false;

    let src_of = |e: &quick_xml::events::BytesStart<'_>| {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == b"src")
            .and_then(|a| a.unescape_value().ok())
            .map(|v| v.into_owned())
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match local_name(e.name().as_ref()) {
                b"navPoint" => {
                    entries.push((String::new(), String::new()));
                    open.push(entries.len() - 1);
                }
                b"navLabel" => in_label = !open.is_empty(),
                b"text" => in_text = in_label,
                b"content" => {
                    if let (Some(&i), Some(src)) = (open.last(), src_of(&e)) {
                        entries[i].0 = src;
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if local_name(e.name().as_ref()) == b"content" {
                    if let (Some(&i), Some(src)) = (open.last(), src_of(&e)) {
                        entries[i].0 = src;
                    }
                }
            }
            Ok(Event::Text(t)) if in_text => {
                if let (Some(&i), Some(txt)) = (open.last(), text_of(&t)) {
                    entries[i].1.push_str(&txt);
                }
            }
            Ok(Event::End(e)) => match local_name(e.name().as_ref()) {
                b"navPoint" => {
                    open.pop();
                }
                b"navLabel" => in_label = false,
                b"text" => in_text = false,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    entries
        .into_iter()
        .map(|(src, label)| (src, normalize_whitespace(&label)))
        .filter(|(src, label)| !src.is_empty() && !label.is_empty())
        .collect()
}

/// Text of an XML text node. XHTML in real EPUBs often uses HTML named
/// entities (`&nbsp;`, `&mdash;`) without declaring them; strict unescaping
/// failed on those and the whole text node was silently dropped.
fn text_of(t: &quick_xml::events::BytesText<'_>) -> Option<String> {
    let raw = String::from_utf8_lossy(t.as_ref());
    if !raw.contains('&') {
        return Some(raw.into_owned());
    }
    // Resolve entity by entity so one unknown name keeps the rest.
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw.as_ref();
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        // Entity names are at most 32 bytes; do not scan the whole rest of a
        // long text node for a semicolon on every stray '&'.
        let end = after
            .bytes()
            .take(33)
            .position(|b| b == b';')
            .filter(|&e| e > 0 && e <= 32);
        let resolved = end.and_then(|e| {
            let name = &after[..e];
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
                    _ => html_entity(name).map(str::to_string),
                }
            };
            decoded.map(|d| (d, e))
        });
        match resolved {
            Some((d, e)) => {
                out.push_str(&d);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Some(out)
}

fn html_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "nbsp" => "\u{a0}",
        "ensp" | "emsp" | "thinsp" => " ",
        "mdash" => "\u{2014}",
        "ndash" => "\u{2013}",
        "hellip" => "\u{2026}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "sbquo" => "\u{201a}",
        "ldquo" => "\u{201c}",
        "rdquo" => "\u{201d}",
        "bdquo" => "\u{201e}",
        "laquo" => "\u{ab}",
        "raquo" => "\u{bb}",
        "lsaquo" => "\u{2039}",
        "rsaquo" => "\u{203a}",
        "bull" => "\u{2022}",
        "middot" => "\u{b7}",
        "copy" => "\u{a9}",
        "reg" => "\u{ae}",
        "trade" => "\u{2122}",
        "sect" => "\u{a7}",
        "para" => "\u{b6}",
        "dagger" => "\u{2020}",
        "Dagger" => "\u{2021}",
        "deg" => "\u{b0}",
        "times" => "\u{d7}",
        "divide" => "\u{f7}",
        "frac12" => "\u{bd}",
        "frac14" => "\u{bc}",
        "frac34" => "\u{be}",
        "shy" | "zwnj" | "zwj" => "",
        "aacute" => "á",
        "Aacute" => "Á",
        "agrave" => "à",
        "Agrave" => "À",
        "acirc" => "â",
        "auml" => "ä",
        "Auml" => "Ä",
        "aring" => "å",
        "Aring" => "Å",
        "aelig" => "æ",
        "AElig" => "Æ",
        "ccedil" => "ç",
        "Ccedil" => "Ç",
        "eacute" => "é",
        "Eacute" => "É",
        "egrave" => "è",
        "Egrave" => "È",
        "ecirc" => "ê",
        "euml" => "ë",
        "iacute" => "í",
        "igrave" => "ì",
        "icirc" => "î",
        "iuml" => "ï",
        "ntilde" => "ñ",
        "Ntilde" => "Ñ",
        "oacute" => "ó",
        "Oacute" => "Ó",
        "ograve" => "ò",
        "ocirc" => "ô",
        "ouml" => "ö",
        "Ouml" => "Ö",
        "oslash" => "ø",
        "Oslash" => "Ø",
        "oelig" => "œ",
        "OElig" => "Œ",
        "szlig" => "ß",
        "uacute" => "ú",
        "ugrave" => "ù",
        "ucirc" => "û",
        "uuml" => "ü",
        "Uuml" => "Ü",
        "yacute" => "ý",
        "yuml" => "ÿ",
        "eth" => "ð",
        "thorn" => "þ",
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "pi" => "π",
        "sigma" => "σ",
        "omega" => "ω",
        "Omega" => "Ω",
        "larr" => "←",
        "rarr" => "→",
        "uarr" => "↑",
        "darr" => "↓",
        "le" => "≤",
        "ge" => "≥",
        "ne" => "≠",
        "plusmn" => "±",
        "prime" => "′",
        "Prime" => "″",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "iexcl" => "¡",
        "iquest" => "¿",
        _ => return None,
    })
}

fn extract_xhtml_paragraphs(xhtml: &str) -> (Option<String>, Vec<String>) {
    let mut reader = Reader::from_str(xhtml);
    // Real-world XHTML is often not well formed (stray or mismatched end
    // tags). Stopping at the first error dropped the rest of the chapter.
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    let mut errors = 0;
    let mut last_pos = 0;
    let mut buf = Vec::new();
    let mut heading: Option<String> = None;
    let mut paragraphs = Vec::new();
    let mut in_body = false;
    let mut in_skip = false;
    let mut in_heading = false;
    let mut current = String::new();

    let flush = |current: &mut String, paragraphs: &mut Vec<String>| {
        let cleaned = normalize_whitespace(current);
        if !cleaned.is_empty() {
            paragraphs.push(cleaned);
        }
        current.clear();
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref()).to_ascii_lowercase();
                match name.as_slice() {
                    b"body" => in_body = true,
                    b"script" | b"style" | b"head" => in_skip = true,
                    b"h1" | b"h2" | b"h3" => {
                        flush(&mut current, &mut paragraphs);
                        in_heading = true;
                    }
                    b"p" | b"blockquote" | b"li" | b"div" | b"pre" | b"tr" | b"dt" | b"dd"
                    | b"h4" | b"h5" | b"h6" | b"figcaption" | b"section" => {
                        flush(&mut current, &mut paragraphs);
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref()).to_ascii_lowercase();
                match name.as_slice() {
                    b"body" => {
                        flush(&mut current, &mut paragraphs);
                        in_body = false;
                    }
                    b"script" | b"style" | b"head" => in_skip = false,
                    b"h1" | b"h2" | b"h3" => {
                        let cleaned = normalize_whitespace(&current);
                        if !cleaned.is_empty() {
                            if heading.is_none() {
                                heading = Some(cleaned.clone());
                            }
                            paragraphs.push(cleaned);
                        }
                        current.clear();
                        in_heading = false;
                    }
                    b"p" | b"blockquote" | b"li" | b"pre" | b"tr" | b"dt" | b"dd" | b"h4"
                    | b"h5" | b"h6" | b"figcaption" => {
                        flush(&mut current, &mut paragraphs);
                    }
                    _ => {}
                }
            }
            // A line break inside verse or an address starts a new line.
            Ok(Event::Empty(e))
                if in_body
                    && !in_skip
                    && local_name(e.name().as_ref()).eq_ignore_ascii_case(b"br") =>
            {
                flush(&mut current, &mut paragraphs);
            }
            Ok(Event::Text(t)) if (in_body || in_heading) && !in_skip => {
                if let Some(txt) = text_of(&t) {
                    current.push_str(&txt);
                    current.push(' ');
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                // Skip the broken markup and keep reading, unless the reader
                // stopped advancing.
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
    flush(&mut current, &mut paragraphs);
    (heading, paragraphs)
}

/// Turns one page of extracted PDF text (one line per text line) into
/// paragraphs: words broken across lines are joined again, and a paragraph
/// ends at a blank line, at a short line that ends a sentence, or at a very
/// short line (a heading, a page number).
fn pdf_page_paragraphs(text: &str) -> Vec<String> {
    let lines: Vec<String> = text.lines().map(normalize_whitespace).collect();
    let mut lengths: Vec<usize> = lines
        .iter()
        .map(|l| l.chars().count())
        .filter(|&n| n > 20)
        .collect();
    lengths.sort_unstable();
    let typical = lengths.get(lengths.len() / 2).copied().unwrap_or(60) as f32;

    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, paragraphs: &mut Vec<String>| {
        let p = normalize_whitespace(current);
        if !p.is_empty() {
            paragraphs.push(p);
        }
        current.clear();
    };
    for line in &lines {
        if line.is_empty() {
            flush(&mut current, &mut paragraphs);
            continue;
        }
        let hyphen_break = current.ends_with('-')
            && current
                .chars()
                .rev()
                .nth(1)
                .is_some_and(|c| c.is_lowercase())
            && line.chars().next().is_some_and(|c| c.is_lowercase());
        if current.ends_with('\u{ad}') || hyphen_break {
            current.pop();
        } else if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(line);
        let len = line.chars().count() as f32;
        let ends_sentence = line.ends_with(['.', '?', '!', ':', '"', '\u{201d}']);
        let broken_word = line.ends_with(['-', '\u{ad}']);
        if !broken_word && (len < typical * 0.6 || (ends_sentence && len < typical * 0.85)) {
            flush(&mut current, &mut paragraphs);
        }
    }
    flush(&mut current, &mut paragraphs);
    // Soft hyphens left inside a line only hide where a word may break.
    paragraphs
        .into_iter()
        .map(|p| {
            let p = p.replace("\u{ad} ", "").replace('\u{ad}', "");
            join_broken_words(&fold_ocr_symbols(&p))
        })
        .collect()
}

/// OCR text layers often contain fullwidth punctuation (`，` `：`) and `〇`
/// for a misread `o`; Ruelle's reading fonts have no glyphs for them.
fn fold_ocr_symbols(p: &str) -> String {
    p.chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            '\u{3007}' => 'o',
            _ => c,
        })
        .collect()
}

/// `phenomenolo- gist` → `phenomenologist`: a hyphen between lowercase
/// letters followed by a space is a line break, not a real hyphen (those have
/// no space: `Merleau-Ponty`, `self-efficacy`).
fn join_broken_words(p: &str) -> String {
    let chars: Vec<char> = p.chars().collect();
    let mut out = String::with_capacity(p.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '-'
            && i > 0
            && chars[i - 1].is_lowercase()
            && chars.get(i + 1) == Some(&' ')
            && chars.get(i + 2).is_some_and(|c| c.is_lowercase())
        {
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Page text without running heads and page numbers, plus the sections
/// (first page index, title) that the running heads show.
#[derive(Debug, Clone, Default, PartialEq)]
struct PdfLayout {
    pages: Vec<Vec<String>>,
    sections: Vec<(usize, String)>,
}

/// Letters only, lowercase: `"22 Moral Responsibilities, Ethical Rules"` and
/// `"Moral Responsibilities, Ethical Rules 23"` give the same key.
fn running_head_key(line: &str) -> String {
    line.chars()
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_page_number(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty()
        && t.len() <= 6
        && (t.chars().all(|c| c.is_ascii_digit())
            || t.chars()
                .all(|c| matches!(c.to_ascii_lowercase(), 'i' | 'v' | 'x' | 'l')))
}

/// Printed books repeat the chapter (or book) title and the page number at
/// the top of each page. Read as text they break paragraphs in the middle of
/// a sentence. A short first line that occurs at the top of 3 or more pages
/// is a running head: remove it, and use the chapter heads as sections. A
/// chapter's opening page has no running head, so its section starts there.
fn pdf_layout(pages: &[Vec<String>], book_title: &str) -> PdfLayout {
    let head_of = |lines: &Vec<String>| -> Option<String> {
        let first = lines.first()?;
        if first.chars().count() > 80 {
            return None;
        }
        let key = running_head_key(first);
        (key.chars().count() >= 3).then_some(key)
    };
    let mut counts: HashMap<String, usize> = HashMap::new();
    for lines in pages {
        if let Some(key) = head_of(lines) {
            *counts.entry(key).or_default() += 1;
        }
    }
    let heads: Vec<Option<String>> = pages
        .iter()
        .map(|l| head_of(l).filter(|k| counts.get(k).copied().unwrap_or(0) >= 3))
        .collect();

    let mut out = PdfLayout::default();
    let mut head_titles: HashMap<String, String> = HashMap::new();
    for (lines, head) in pages.iter().zip(&heads) {
        let mut lines = lines.clone();
        if let Some(key) = head {
            let title: String = lines
                .remove(0)
                .split_whitespace()
                .filter(|w| !is_page_number(w))
                .collect::<Vec<_>>()
                .join(" ");
            head_titles.entry(key.clone()).or_insert(title);
        }
        if lines.first().is_some_and(|l| is_page_number(l)) {
            lines.remove(0);
        }
        if lines.last().is_some_and(|l| is_page_number(l)) {
            lines.pop();
        }
        out.pages.push(lines);
    }

    // A head that recurs around other heads (the book title on every left
    // page) names the book, not a chapter.
    let span = |key: &str| {
        let first = heads.iter().position(|h| h.as_deref() == Some(key));
        let last = heads.iter().rposition(|h| h.as_deref() == Some(key));
        first.zip(last)
    };
    let title_key = running_head_key(book_title);
    let book_level = |key: &str| -> bool {
        if key == title_key {
            return true;
        }
        let Some((first, last)) = span(key) else {
            return true;
        };
        heads[first..=last]
            .iter()
            .flatten()
            .any(|other| other != key && span(other).is_some_and(|(f, _)| f > first))
    };

    let mut seen: Vec<String> = Vec::new();
    for (idx, head) in heads.iter().enumerate() {
        let Some(key) = head else { continue };
        if seen.contains(key) || book_level(key) {
            continue;
        }
        seen.push(key.clone());
        let mut start = idx;
        let floor = out.sections.last().map(|(s, _)| s + 1).unwrap_or(0);
        if idx > floor && heads[idx - 1].is_none() {
            start = idx - 1;
        }
        let head_title = head_titles.get(key).cloned().unwrap_or_default();
        // The opening page usually prints the full chapter title.
        let title = pages[start]
            .first()
            .filter(|l| {
                start != idx
                    && l.chars().count() <= 120
                    && running_head_key(l).contains(key.as_str())
            })
            .map(|l| {
                l.split_whitespace()
                    .skip_while(|w| is_page_number(w.trim_end_matches('.')))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or(head_title);
        out.sections.push((start, title));
    }
    out
}

/// Sections from the PDF's own outline (bookmarks), when it has one.
fn pdf_outline(doc: &lopdf::Document, page_nums: &[u32]) -> Vec<(usize, String)> {
    let Ok(toc) = doc.get_toc() else {
        return Vec::new();
    };
    let mut sections: Vec<(usize, String)> = toc
        .toc
        .iter()
        .filter_map(|entry| {
            let idx = page_nums.iter().position(|&n| n as usize == entry.page)?;
            let title = normalize_whitespace(&entry.title);
            (!title.is_empty()).then_some((idx, title))
        })
        .collect();
    sections.sort_by_key(|(idx, _)| *idx);
    sections
}

/// Extracts the text of PDF pages. It decodes each font's encoding (its
/// ToUnicode CMap can take tens of milliseconds to parse) once per document,
/// not once per page as `lopdf::Document::extract_text` does: a 266-page
/// scanned book took 9 s on a desktop and much longer on a Kobo.
struct PdfTextExtractor<'a> {
    doc: &'a lopdf::Document,
    encodings: HashMap<usize, Option<lopdf::Encoding<'a>>>,
}

impl<'a> PdfTextExtractor<'a> {
    fn new(doc: &'a lopdf::Document) -> Self {
        Self {
            doc,
            encodings: HashMap::new(),
        }
    }

    fn page_text(&mut self, page_id: lopdf::ObjectId) -> String {
        let doc = self.doc;
        let fonts = doc.get_page_fonts(page_id).unwrap_or_default();
        let mut by_name: HashMap<Vec<u8>, usize> = HashMap::new();
        for (name, font) in fonts {
            let key = font as *const lopdf::Dictionary as usize;
            self.encodings.entry(key).or_insert_with(|| {
                font.get_font_encoding_with_limit(doc, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
                    .ok()
            });
            by_name.insert(name, key);
        }
        let Ok(data) =
            doc.get_page_content_with_limit(page_id, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        else {
            return String::new();
        };
        let Ok(content) = lopdf::content::Content::decode(&data) else {
            return String::new();
        };
        let mut text = String::new();
        let mut current: Option<&lopdf::Encoding> = None;
        for op in &content.operations {
            match op.operator.as_str() {
                "Tf" => {
                    current = op
                        .operands
                        .first()
                        .and_then(|o| o.as_name().ok())
                        .and_then(|n| by_name.get(n))
                        .and_then(|k| self.encodings.get(k))
                        .and_then(|e| e.as_ref());
                }
                "Tj" | "TJ" => {
                    if let Some(enc) = current {
                        collect_pdf_text(&mut text, enc, &op.operands);
                    }
                }
                "'" | "\"" => {
                    if let Some(enc) = current {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        let operand = if op.operator == "'" {
                            op.operands.first()
                        } else {
                            op.operands.get(2)
                        };
                        if let Some(o) = operand {
                            collect_pdf_text(&mut text, enc, std::slice::from_ref(o));
                        }
                    }
                }
                "T*" | "ET" if !text.is_empty() && !text.ends_with('\n') => text.push('\n'),
                _ => {}
            }
        }
        text
    }
}

fn collect_pdf_text(text: &mut String, encoding: &lopdf::Encoding, operands: &[lopdf::Object]) {
    for operand in operands {
        match operand {
            lopdf::Object::String(bytes, _) => {
                let _ = encoding.write_to_string(bytes, text);
            }
            lopdf::Object::Array(items) => {
                collect_pdf_text(text, encoding, items);
                text.push(' ');
            }
            lopdf::Object::Integer(i) if *i < -100 => text.push(' '),
            lopdf::Object::Real(r) if *r < -100.0 => text.push(' '),
            _ => {}
        }
    }
}

fn drop_pdf_images(
    id: (u32, u16),
    object: &mut lopdf::Object,
) -> Option<((u32, u16), lopdf::Object)> {
    if let lopdf::Object::Stream(stream) = object {
        let is_image = stream
            .dict
            .get(b"Subtype")
            .and_then(|o| o.as_name())
            .map(|n| n == b"Image")
            .unwrap_or(false);
        if is_image {
            return None;
        }
    }
    // lopdf keeps `object` itself for top-level objects and uses the returned
    // copy only for objects inside object streams, so leave `object` intact.
    Some((id, object.clone()))
}

fn extract_pdf_metadata(doc: &lopdf::Document, path: &Path) -> (String, String) {
    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled PDF")
        .to_string();
    let mut title = None;
    let mut author = None;

    if let Ok(info_ref) = doc.trailer.get(b"Info") {
        if let Ok(info_dict) = doc.dereference(info_ref).and_then(|(_, obj)| obj.as_dict()) {
            if let Ok(obj) = info_dict.get(b"Title") {
                if let Ok(bytes) = obj.as_str() {
                    let s = String::from_utf8_lossy(bytes).trim().to_string();
                    if !s.is_empty() {
                        title = Some(s);
                    }
                }
            }
            if let Ok(obj) = info_dict.get(b"Author") {
                if let Ok(bytes) = obj.as_str() {
                    let s = String::from_utf8_lossy(bytes).trim().to_string();
                    if !s.is_empty() {
                        author = Some(s);
                    }
                }
            }
        }
    }
    (
        title.unwrap_or(fallback_title),
        author.unwrap_or_else(|| "Unknown Author".into()),
    )
}

fn local_name(full: &[u8]) -> &[u8] {
    full.rsplit(|b| *b == b':').next().unwrap_or(full)
}

fn normalize_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn opens_real_epub_parses_toc_paginates_and_builds_cfi() {
        let dir = tempdir().unwrap();
        let epub_path = dir.path().join("meditations.epub");
        let file = File::create(&epub_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();

        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Meditations</dc:title>
    <dc:creator>Marcus Aurelius</dc:creator>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="c1"/>
    <itemref idref="c2"/>
  </spine>
</package>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/toc.ncx", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/">
  <navMap>
    <navPoint id="p1"><navLabel><text>Book IV</text></navLabel><content src="ch1.xhtml"/></navPoint>
    <navPoint id="p2"><navLabel><text>Book V</text></navLabel><content src="ch2.xhtml"/></navPoint>
  </navMap>
</ncx>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        zip.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
<h1>Book IV</h1>
<p>Men seek retreats for themselves, houses in the country, sea-shores, and mountains.</p>
<p>For nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul.</p>
</body></html>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/ch2.xhtml", opts).unwrap();
        zip.write_all(
            br#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
<h1>Book V</h1>
<p>In the morning when thou risest unwillingly, let this thought be present: I am rising to the work of a human being.</p>
</body></html>"#,
        )
        .unwrap();
        zip.finish().unwrap();

        let doc = BookDocument::open(&epub_path).unwrap();
        assert_eq!(doc.title, "Meditations");
        assert_eq!(doc.author, "Marcus Aurelius");
        assert_eq!(doc.format, BookFormat::Epub);
        assert_eq!(doc.file_sha256.len(), 64);
        assert_eq!(doc.chapters.len(), 2);
        assert_eq!(doc.toc[0].title, "Book IV");
        assert_eq!(doc.toc[1].title, "Book V");

        let pages = Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
        assert!(pages.len() >= 2);
        assert!(pages[0].locator.starts_with("epubcfi(/6/2!/4/"));

        let anchor = doc.build_anchor(0, 2, 4, 48);
        assert_eq!(anchor.source_anchor_kind, SourceAnchorKind::EpubCfi);
        assert!(anchor.cfi_range.unwrap().contains("/1:4,/1:48"));
        assert!(anchor.selected_text.starts_with("nowhere"));
    }

    #[test]
    fn opens_real_pdf_and_extracts_pages_and_anchors() {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Document, Object, Stream};

        let dir = tempdir().unwrap();
        let pdf_path = dir.path().join("essay.pdf");

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![50.into(), 700.into()]),
                Operation::new(
                    "Tj",
                    vec![Object::string_literal("Reserve a back shop all our own.")],
                ),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
                "Resources" => resources_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        let info_id = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Of Solitude"),
            "Author" => Object::string_literal("Michel de Montaigne"),
        });
        doc.trailer.set("Root", catalog_id);
        doc.trailer.set("Info", info_id);
        doc.save(&pdf_path).unwrap();

        let parsed = BookDocument::open(&pdf_path).unwrap();
        assert_eq!(parsed.title, "Of Solitude");
        assert_eq!(parsed.author, "Michel de Montaigne");
        assert_eq!(parsed.format, BookFormat::Pdf);
        assert_eq!(parsed.chapters.len(), 1);
        assert!(parsed.chapters[0].paragraphs[0].contains("back shop"));

        let anchor = parsed.build_anchor(0, 0, 0, 19);
        assert_eq!(anchor.source_anchor_kind, SourceAnchorKind::PdfPage);
        assert_eq!(anchor.source_anchor_value.as_deref(), Some("1"));
    }

    #[test]
    fn a_long_pdf_page_flows_over_several_screens_without_losing_text() {
        let para = "Resonance is not an echo but a responsive relationship. ".repeat(12);
        let mut doc =
            BookDocument::from_paragraphs("Rosa", "Hartmut Rosa", "Page 1", vec![para; 8]);
        doc.format = BookFormat::Pdf;
        doc.chapters.push(Chapter {
            index: 1,
            spine_index: 1,
            title: "Page 2".into(),
            href: "page-2".into(),
            paragraphs: vec!["Short second page.".into()],
        });
        let pages = Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
        let first: Vec<_> = pages.iter().filter(|p| p.chapter_index == 0).collect();
        assert!(first.len() > 1, "page 1 needs more than one screen");
        assert!(first.iter().all(|p| p.locator == "pdf:page:1"));
        let shown: usize = first
            .iter()
            .flat_map(|p| &p.paragraphs)
            .map(|p| p.text.split_whitespace().count())
            .sum();
        let source: usize = doc.chapters[0]
            .paragraphs
            .iter()
            .map(|p| p.split_whitespace().count())
            .sum();
        assert_eq!(
            shown, source,
            "every word of the PDF page is on some screen"
        );
        assert_eq!(pages.last().unwrap().locator, "pdf:page:2");
    }

    #[test]
    fn typography_scaled_for_dpi_preserves_physical_points() {
        let base = TypographySettings::default();
        assert_eq!(base.font_size_px, 48.0);
        assert_eq!(base.margin_px, 64);

        let at_300 = base.scaled_for_dpi(300);
        assert!((at_300.font_size_px - 48.0).abs() < 0.01);
        assert_eq!(at_300.margin_px, 64);

        // Elipsa 2E (227 PPI): ~11.5 pt physical body size preserved
        let at_227 = base.scaled_for_dpi(227);
        let pts_300 = at_300.font_size_px * 72.0 / 300.0;
        let pts_227 = at_227.font_size_px * 72.0 / 227.0;
        assert!((pts_300 - pts_227).abs() < 0.05);
        assert_eq!(at_227.margin_px, 48);

        // Nia (212 PPI)
        let at_212 = base.scaled_for_dpi(212);
        let pts_212 = at_212.font_size_px * 72.0 / 212.0;
        assert!((pts_300 - pts_212).abs() < 0.05);
        assert_eq!(at_212.margin_px, 45);
    }
}

#[cfg(test)]
mod xhtml_extraction_tests {
    use super::extract_xhtml_paragraphs;

    fn paras(body: &str) -> Vec<String> {
        extract_xhtml_paragraphs(&format!(
            "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><body>{body}</body></html>"
        ))
        .1
    }

    #[test]
    fn broken_markup_does_not_drop_the_rest_of_the_chapter() {
        let p =
            paras("<p>one</p></tr></td><p>two <b>bold <i>it</p><ul><li>three</li></ul><p>four</p>");
        assert!(p.iter().any(|x| x.contains("four")), "{p:?}");
        assert!(p.iter().any(|x| x == "three"), "{p:?}");
    }

    #[test]
    fn html_named_entities_keep_their_text() {
        let p = paras("<p>Wait&nbsp;&mdash; it&rsquo;s here&hellip; caf&eacute; &bogus; end</p>");
        assert_eq!(
            p,
            vec!["Wait \u{2014} it\u{2019}s here\u{2026} café &bogus; end"]
        );
    }

    #[test]
    fn verse_lines_lists_and_preformatted_text_are_kept_apart() {
        let p = paras("<p>Line one<br/>Line two</p><pre>code a</pre><dl><dt>term</dt><dd>meaning</dd></dl><h4>Small heading</h4><p>after</p>");
        assert_eq!(
            p,
            vec![
                "Line one",
                "Line two",
                "code a",
                "term",
                "meaning",
                "Small heading",
                "after"
            ]
        );
    }

    #[test]
    fn ncx_labels_ignore_doc_title_and_keep_nested_points_apart() {
        let ncx = r#"<ncx><docTitle><text>Book</text></docTitle><navMap>
            <navPoint><navLabel><text>Part One</text></navLabel><content src="p1.xhtml"/>
              <navPoint><navLabel><text>Chapter 1</text></navLabel><content src="c1.xhtml#a"/></navPoint>
              <navPoint><navLabel><text>Chapter 2</text></navLabel><content src="c2.xhtml"/></navPoint>
            </navPoint>
            <navPoint><navLabel><text>Part Two</text></navLabel><content src="p2.xhtml"/></navPoint>
          </navMap></ncx>"#;
        let got = super::parse_ncx_nav_points(ncx);
        let labels: Vec<&str> = got.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["Part One", "Chapter 1", "Chapter 2", "Part Two"]);
        assert_eq!(got[1].0, "c1.xhtml#a");
    }
}

#[cfg(test)]
mod pagination_fit_tests {
    use super::*;

    /// Fixed-width wrap: 3 words per line.
    struct ThreeWords;
    impl LineMeasure for ThreeWords {
        fn wrap(&self, text: &str, _: Typeface, _: f32, _: f32) -> Vec<String> {
            text.split_whitespace()
                .collect::<Vec<_>>()
                .chunks(3)
                .map(|c| c.join(" "))
                .collect()
        }
    }

    fn words(n: usize, tag: &str) -> String {
        (0..n)
            .map(|i| format!("{tag}{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn pages_never_hold_more_than_the_frame_and_no_text_is_lost() {
        let paragraphs = vec![
            words(5, "a"),
            words(400, "long"), // far longer than a page
            words(2, "b"),
            words(31, "c"),
            words(1, "d"),
        ];
        let doc = BookDocument::from_paragraphs("T", "A", "Ch", paragraphs.clone());
        let typo = TypographySettings {
            font_size_px: 10.0,
            line_height: 1.0,
            ..TypographySettings::default()
        };
        let frame = PageFrame {
            first_baseline: 10.0,
            last_baseline: 100.0, // 10 lines per page
            paragraph_gap: 5.0,
        };
        let layout = Layout {
            measure: &ThreeWords,
            frame,
        };
        let pages = Paginator::paginate_with(&doc, 600, 800, &typo, Some(layout));

        for page in &pages {
            // Replay the renderer.
            let mut y = frame.first_baseline;
            for pp in &page.paragraphs {
                let lines = ThreeWords.wrap(&pp.text, Typeface::Serif, 10.0, 0.0);
                for _ in &lines {
                    assert!(
                        y <= frame.last_baseline,
                        "line drawn below the frame on {page:?}"
                    );
                    y += 10.0;
                }
                y += frame.paragraph_gap;
            }
        }
        for (i, para) in paragraphs.iter().enumerate() {
            let rebuilt: Vec<&str> = pages
                .iter()
                .flat_map(|p| p.paragraphs.iter())
                .filter(|pp| pp.paragraph_index == i)
                .flat_map(|pp| pp.text.split_whitespace())
                .collect();
            assert_eq!(
                rebuilt,
                para.split_whitespace().collect::<Vec<_>>(),
                "paragraph {i}"
            );
        }
        // 400 words / 3 per line = 134 lines -> spread over >= 14 pages.
        assert!(pages.len() >= 14, "{}", pages.len());
    }

    #[test]
    fn search_book_matches_accents_case_insensitively_and_maps_split_pages() {
        let long_para = format!(
            "{} Friedrich Hölderlin wrote of quiet rivers and steep mountain paths. {}",
            words(60, "intro"),
            words(60, "outro")
        );
        let mut doc = BookDocument::from_paragraphs(
            "Essays",
            "Author",
            "Chapter I",
            vec!["Nothing to see on the first paragraph.".into(), long_para],
        );
        doc.chapters.push(Chapter {
            index: 1,
            spine_index: 1,
            title: "Chapter II".into(),
            href: "ch2.xhtml".into(),
            paragraphs: vec!["Søren Kierkegaard and café conversations about HÖLDERLIN.".into()],
        });
        let typo = TypographySettings {
            font_size_px: 10.0,
            line_height: 1.0,
            ..TypographySettings::default()
        };
        let frame = PageFrame {
            first_baseline: 10.0,
            last_baseline: 100.0,
            paragraph_gap: 5.0,
        };
        let layout = Layout {
            measure: &ThreeWords,
            frame,
        };
        let pages = Paginator::paginate_with(&doc, 600, 800, &typo, Some(layout));

        let res = search_book(&doc, &pages, "Holderlin", 50);
        assert_eq!(res.total_hits, 2);
        assert_eq!(res.hits.len(), 2);
        assert_eq!(res.hits[0].excerpt_match, "Hölderlin");
        assert_eq!(res.hits[0].chapter_title, "Chapter I");
        // Split paragraph: "Hölderlin" is well past the first page of paragraph 1.
        assert!(
            res.hits[0].page_index >= 1,
            "expected hit on later page of split paragraph, got {}",
            res.hits[0].page_index
        );
        assert_eq!(res.hits[1].excerpt_match, "HÖLDERLIN");
        assert_eq!(res.hits[1].chapter_title, "Chapter II");

        let cafe = search_book(&doc, &pages, "cafe", 50);
        assert_eq!(cafe.total_hits, 1);
        assert_eq!(cafe.hits[0].excerpt_match, "café");

        let soren = search_book(&doc, &pages, "soren", 50);
        assert_eq!(soren.total_hits, 1);
        assert_eq!(soren.hits[0].excerpt_match, "Søren");
    }

    #[test]
    fn search_book_is_fast_on_three_megabyte_book() {
        // ~3 MB synthetic War and Peace-sized text.
        let chunk = "Prince Andrei looked up at the lofty infinite sky above Austerlitz and reflected on the vanity of earthly ambition while the smoke drifted quietly over the field. ";
        let para = chunk.repeat(4); // ~660 bytes
        let mut chapters = Vec::new();
        for ch in 0..30 {
            let mut paragraphs = Vec::with_capacity(160);
            for p in 0..160 {
                if ch == 15 && p == 80 {
                    paragraphs.push(
                        "Natasha stood by the window listening to Friedrich Hölderlin in the moonlight."
                            .into(),
                    );
                } else {
                    paragraphs.push(para.clone());
                }
            }
            chapters.push(Chapter {
                index: ch,
                spine_index: ch,
                title: format!("Book {}", ch + 1),
                href: format!("ch{ch}.xhtml"),
                paragraphs,
            });
        }
        let total_bytes: usize = chapters
            .iter()
            .flat_map(|c| c.paragraphs.iter())
            .map(String::len)
            .sum();
        assert!(total_bytes > 3_000_000, "expected >3MB, got {total_bytes}");
        let doc = BookDocument {
            title: "War and Peace".into(),
            author: "Leo Tolstoy".into(),
            format: BookFormat::Epub,
            file_sha256: String::new(),
            file_size: total_bytes as u64,
            toc: Vec::new(),
            chapters,
        };
        let start = std::time::Instant::now();
        let res = search_book(&doc, &[], "Holderlin", 200);
        let elapsed = start.elapsed();
        assert_eq!(res.total_hits, 1);
        assert_eq!(res.hits[0].chapter_index, 15);
        assert!(
            elapsed.as_secs_f32() < 1.0,
            "3MB search took {:?}, must be < 1s",
            elapsed
        );
    }

    #[test]
    fn extract_epub_cover_supports_epub3_and_epub2_metadata() {
        use std::io::Write;
        let dir = tempfile::tempdir().expect("tempdir");
        // Minimal valid 1x1 PNG bytes
        let png_bytes: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let write_epub = |path: &Path, opf: &str, include_image: bool| {
            let file = File::create(path).expect("create epub");
            let mut z = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opts).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", opts).unwrap();
            z.write_all(opf.as_bytes()).unwrap();
            if include_image {
                z.start_file("OEBPS/images/cover.png", opts).unwrap();
                z.write_all(&png_bytes).unwrap();
            }
            z.finish().unwrap();
        };

        // EPUB 3 properties="cover-image"
        let epub3 = dir.path().join("epub3.epub");
        write_epub(
            &epub3,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><manifest><item id="c1" href="images/cover.png" media-type="image/png" properties="cover-image"/></manifest><spine/></package>"#,
            true,
        );
        assert_eq!(
            extract_epub_cover(&epub3).as_deref(),
            Some(png_bytes.as_slice())
        );

        // EPUB 2 <meta name="cover" content="cover-id"/>
        let epub2 = dir.path().join("epub2.epub");
        write_epub(
            &epub2,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata><meta name="cover" content="img-main"/></metadata><manifest><item id="img-main" href="images/cover.png" media-type="image/png"/></manifest><spine/></package>"#,
            true,
        );
        assert_eq!(
            extract_epub_cover(&epub2).as_deref(),
            Some(png_bytes.as_slice())
        );

        // No cover image -> None
        let nocover = dir.path().join("nocover.epub");
        write_epub(
            &nocover,
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><manifest></manifest><spine/></package>"#,
            false,
        );
        assert_eq!(extract_epub_cover(&nocover), None);
    }
}
#[cfg(test)]
mod pdf_paragraph_tests {
    use super::pdf_page_paragraphs;

    #[test]
    fn pdf_ocr_symbols_fold_to_ascii() {
        assert_eq!(
            pdf_page_paragraphs(
                "a state \u{3007}f alienation\u{FF0C} then\u{FF1A} more text here.\n"
            ),
            vec!["a state of alienation, then: more text here."]
        );
    }

    #[test]
    fn pdf_lines_become_paragraphs_with_broken_words_joined() {
        let page = "The World as a Point of Aggression\n\
I\n\
The starting point for my reflections is the insight that\n\
human beings are always already situated in a world, as the\n\
French phenomenolo-\n\
gist Maurice Merleau-Ponty puts it. Resonance means react\u{ad}\n\
ing to the impulse that calls us.\n\
A second paragraph starts here and runs over the full width\n\
of the line until it ends.\n";
        assert_eq!(
            pdf_page_paragraphs(page),
            vec![
                "The World as a Point of Aggression",
                "I",
                "The starting point for my reflections is the insight that human beings are \
always already situated in a world, as the French phenomenologist Maurice \
Merleau-Ponty puts it. Resonance means reacting to the impulse that calls us.",
                "A second paragraph starts here and runs over the full width of the line until it ends.",
            ]
        );
    }
}

#[cfg(test)]
mod pdf_layout_tests {
    use super::pdf_layout;

    fn page(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn running_heads_become_sections_and_leave_the_text() {
        let body = "and the sentence goes on across the page break without a stop";
        let pages = vec![
            page(&["Contents", "Introduction", "1. Moral Rules"]),
            page(&["Introduction: Morality in Modern Times", "First words."]),
            page(&["2 Introduction", body]),
            page(&["Introduction 3", body]),
            page(&["4 Introduction", body]),
            page(&["1 Moral Rules", "Opening words."]),
            page(&["6 Moral Rules", body]),
            page(&["Moral Rules 7", body]),
            page(&["8 Moral Rules", body, "8"]),
        ];
        let layout = pdf_layout(&pages, "Postmodern Ethics");
        assert_eq!(
            layout.sections,
            vec![
                (1, "Introduction: Morality in Modern Times".to_string()),
                (5, "Moral Rules".to_string()),
            ]
        );
        assert_eq!(layout.pages[2], vec![body.to_string()]);
        assert_eq!(layout.pages[3], vec![body.to_string()]);
        assert_eq!(
            layout.pages[8],
            vec![body.to_string()],
            "page number removed"
        );
        assert_eq!(layout.pages[1][0], "Introduction: Morality in Modern Times");
    }

    #[test]
    fn the_book_title_on_every_left_page_is_not_a_section() {
        let body = "text that runs on and on through the book";
        let mut pages = Vec::new();
        for (n, chapter) in [
            (10, "Resonance"),
            (12, "Resonance"),
            (14, "Resonance"),
            (16, "Control"),
            (18, "Control"),
            (20, "Control"),
        ] {
            pages.push(page(&[
                &format!("{n} The Uncontrollability of the World"),
                body,
            ]));
            pages.push(page(&[&format!("{chapter} {}", n + 1), body]));
        }
        let layout = pdf_layout(&pages, "uncontrollability");
        let titles: Vec<&str> = layout.sections.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(titles, vec!["Resonance", "Control"]);
        assert!(layout.pages.iter().all(|p| p == &vec![body.to_string()]));
    }
}
