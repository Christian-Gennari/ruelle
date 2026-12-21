//! EPUB & PDF book parser, typography settings, and deterministic e-ink
//! paginator with EPUB CFI and PDF page anchoring.

use quick_xml::events::Event;
use quick_xml::Reader;
use ruelle_protocol::SourceAnchorKind;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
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
    /// Libron: the Nostos reading face and Ruelle's default book typeface.
    /// Old settings saved the former default as `"serif"`; those migrate here.
    #[default]
    #[serde(rename = "libron", alias = "serif")]
    Libron,
    /// Newsreader: the original Ruelle book serif.
    #[serde(rename = "newsreader")]
    Serif,
    /// Hanken Grotesk: the sans reading face.
    Sans,
}

/// Fixed stops for the Display sheet sliders and icon rows. Old saved values
/// between stops are kept as they are until the reader changes that value.
pub const FONT_SIZE_STOPS: [f32; 13] = [
    36.0, 40.0, 44.0, 48.0, 52.0, 56.0, 60.0, 64.0, 68.0, 72.0, 76.0, 80.0, 84.0,
];
pub const LINE_HEIGHT_STOPS: [f32; 4] = [1.30, 1.40, 1.48, 1.68];
pub const MARGIN_STOPS: [u32; 4] = [48, 64, 80, 96];

/// Nearest stop index for a value, used when the reader moves a slider.
pub fn nearest_stop_index(value: f32, stops: &[f32]) -> usize {
    let mut best = 0usize;
    let mut best_dist = f32::INFINITY;
    for (i, &stop) in stops.iter().enumerate() {
        let dist = (stop - value).abs();
        if dist < best_dist {
            best_dist = dist;
            best = i;
        }
    }
    best
}

/// Index of a fixed stop if `value` is already on it.
pub fn stop_index(value: f32, stops: &[f32]) -> Option<usize> {
    stops.iter().position(|&stop| (stop - value).abs() < 1e-3)
}

fn next_stop_up(stops: &[f32], value: f32) -> f32 {
    stops
        .iter()
        .copied()
        .find(|&stop| stop > value + 1e-3)
        .unwrap_or_else(|| *stops.last().unwrap_or(&value))
}

fn next_stop_down(stops: &[f32], value: f32) -> f32 {
    stops
        .iter()
        .rev()
        .copied()
        .find(|&stop| stop < value - 1e-3)
        .unwrap_or_else(|| *stops.first().unwrap_or(&value))
}

/// Quiet bottom progress footer shown during reading. `Book` and `Chapter`
/// share one compact page frame; `Off` keeps the pure full-screen page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FooterProgress {
    #[default]
    Off,
    Book,
    Chapter,
}

impl FooterProgress {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Book => "Book",
            Self::Chapter => "Chapter",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::Book,
            Self::Book => Self::Chapter,
            Self::Chapter => Self::Off,
        }
    }

    pub fn is_visible(self) -> bool {
        !matches!(self, Self::Off)
    }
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
    /// Optional quiet progress footer during reading. Missing in saved
    /// settings from older releases, which defaults to `Off` (pure page).
    #[serde(default)]
    pub footer_progress: FooterProgress,
}

impl Default for TypographySettings {
    fn default() -> Self {
        Self {
            // Stored in 300-PPI reference pixels: 48 px == 11.5 pt paperback body size.
            font_size_px: 48.0,
            line_height: 1.48,
            margin_px: 64,
            typeface: Typeface::Libron,
            full_refresh_interval: 6,
            night_mode: false,
            footer_progress: FooterProgress::Off,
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
        }
    }

    pub fn increase_font(&mut self) {
        self.font_size_px = next_stop_up(&FONT_SIZE_STOPS, self.font_size_px);
    }

    pub fn decrease_font(&mut self) {
        self.font_size_px = next_stop_down(&FONT_SIZE_STOPS, self.font_size_px);
    }

    pub fn cycle_margin(&mut self) {
        let current = self.margin_px as f32;
        self.margin_px = MARGIN_STOPS
            .iter()
            .map(|&m| m as f32)
            .find(|&m| m > current + 1e-3)
            .unwrap_or(MARGIN_STOPS[0] as f32) as u32;
    }

    pub fn cycle_line_height(&mut self) {
        self.line_height = LINE_HEIGHT_STOPS
            .iter()
            .copied()
            .find(|&h| h > self.line_height + 1e-3)
            .unwrap_or(LINE_HEIGHT_STOPS[0]);
    }

    pub fn font_size_stop_index(&self) -> Option<usize> {
        stop_index(self.font_size_px, &FONT_SIZE_STOPS)
    }

    pub fn line_height_stop_index(&self) -> Option<usize> {
        stop_index(self.line_height, &LINE_HEIGHT_STOPS)
    }

    pub fn margin_stop_index(&self) -> Option<usize> {
        stop_index(self.margin_px as f32, &MARGIN_STOPS.map(|m| m as f32))
    }

    pub fn set_font_size_stop(&mut self, index: usize) {
        self.font_size_px = FONT_SIZE_STOPS[index.min(FONT_SIZE_STOPS.len() - 1)];
    }

    pub fn set_line_height_stop(&mut self, index: usize) {
        self.line_height = LINE_HEIGHT_STOPS[index.min(LINE_HEIGHT_STOPS.len() - 1)];
    }

    pub fn set_margin_stop(&mut self, index: usize) {
        self.margin_px = MARGIN_STOPS[index.min(MARGIN_STOPS.len() - 1)];
    }

    pub fn set_full_refresh_interval(&mut self, pages: u32) {
        self.full_refresh_interval = pages;
    }
}

/// Case-insensitive, accent-insensitive folding for search matching
/// (e.g. `"Hölderlin"` and `"Holderlin"` both fold to `"holderlin"`).
/// Typographic quotes and dashes match their plain forms, ligatures and soft
/// hyphens fold away, and runs of whitespace become one space so phrases match
/// across line breaks and styled inline runs.
pub fn fold_for_search(input: &str) -> String {
    if is_simple_ascii_search(input) {
        return input.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(input.len());
    let mut last_was_space = true;
    for ch in input.chars() {
        fold_search_char(ch, &mut out, &mut last_was_space);
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// True for printable ASCII with only single inner spaces: lowercase folding
/// then works byte by byte without touching accents or whitespace runs.
fn is_simple_ascii_search(input: &str) -> bool {
    if !input.is_ascii() {
        return false;
    }
    let bytes = input.as_bytes();
    let mut prev_space = false;
    for (i, &b) in bytes.iter().enumerate() {
        if !(0x20..=0x7e).contains(&b) {
            return false;
        }
        if b == b' ' {
            if i == 0 || i + 1 == bytes.len() || prev_space {
                return false;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
    }
    true
}

/// Append the search-folded form of one original character. `last_was_space`
/// starts as `true`, which drops leading and repeated whitespace.
pub(crate) fn fold_search_char(ch: char, out: &mut String, last_was_space: &mut bool) {
    if ch == '\u{00ad}' || ch == '\u{200b}' {
        return;
    }
    if ch.is_whitespace() {
        if !*last_was_space {
            out.push(' ');
            *last_was_space = true;
        }
        return;
    }
    *last_was_space = false;
    match ch {
        '’' | '‘' | '‚' | '‛' | 'ʼ' | '′' => {
            out.push('\'');
            return;
        }
        '“' | '”' | '„' | '‟' | '″' => {
            out.push('"');
            return;
        }
        '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' => {
            out.push('-');
            return;
        }
        '…' => {
            out.push_str("...");
            return;
        }
        _ => {}
    }
    if ch.is_ascii() {
        out.push(ch.to_ascii_lowercase());
        return;
    }
    use unicode_normalization::char::decompose_canonical;
    decompose_canonical(ch, |part| {
        if is_combining_mark(part) {
            return;
        }
        for lc in part.to_lowercase() {
            push_folded_lower(lc, out);
        }
    });
}

fn push_folded_lower(ch: char, out: &mut String) {
    match ch {
        'ø' => out.push('o'),
        'ł' => out.push('l'),
        'đ' | 'ð' => out.push('d'),
        'ß' => out.push_str("ss"),
        'æ' => out.push_str("ae"),
        'œ' => out.push_str("oe"),
        'þ' => out.push_str("th"),
        'ﬀ' => out.push_str("ff"),
        'ﬁ' => out.push_str("fi"),
        'ﬂ' => out.push_str("fl"),
        'ﬃ' => out.push_str("ffi"),
        'ﬄ' => out.push_str("ffl"),
        'ﬅ' | 'ﬆ' => out.push_str("st"),
        'ĳ' => out.push_str("ij"),
        'ſ' => out.push('s'),
        'ı' => out.push('i'),
        _ => out.push(ch),
    }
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

/// One source PDF page range inside a paragraph (character offsets, 1-based page).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfPageSpan {
    pub start_char: usize,
    pub end_char: usize,
    pub page: usize,
}

#[derive(Debug, Clone)]
pub struct BookDocument {
    pub title: String,
    pub author: String,
    pub format: BookFormat,
    /// Path, size and change time of the file: names cached pictures without
    /// reading a large book once more on each open.
    pub file_key: String,
    pub file_size: u64,
    pub chapters: Vec<Chapter>,
    pub toc: Vec<TocEntry>,
    /// For PDFs: source page spans per chapter/paragraph/character range.
    /// Empty for EPUBs and for old page-per-chapter documents (fallback:
    /// `chapter.spine_index + 1`).
    pub pdf_page_map: Vec<Vec<Vec<PdfPageSpan>>>,
    /// For EPUBs: styles, images and page layouts of the paragraphs.
    pub rich: Option<std::sync::Arc<crate::layout::RichDocument>>,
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
        let paragraph_count = paragraphs.len();
        let toc = vec![TocEntry {
            title: chapter_title.clone(),
            chapter_index: 0,
        }];
        Self {
            title: title.into(),
            author: author.into(),
            format: BookFormat::Epub,
            file_key: String::new(),
            file_size: 0,
            chapters: vec![Chapter {
                index: 0,
                spine_index: 0,
                title: chapter_title,
                href: "chapter1.xhtml".into(),
                paragraphs,
            }],
            toc,
            pdf_page_map: Vec::new(),
            rich: Some(std::sync::Arc::new(crate::layout::RichDocument::new(
                vec![crate::layout::RichChapter {
                    paragraphs: vec![Default::default(); paragraph_count],
                    ..Default::default()
                }],
                HashMap::new(),
                None,
                None,
            ))),
        }
    }

    pub fn open_epub<P: AsRef<Path>>(path: P) -> Result<Self> {
        let (file_key, file_size) = book_file_key(path.as_ref(), MAX_EPUB_FILE_BYTES)?;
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
            let ncx_full = zip_entry_path(&archive, &opf_dir, ncx_href);
            if let Ok(ncx_xml) =
                read_zip_string_with_budget(&mut archive, &ncx_full, &mut text_budget)
            {
                for (src, label) in parse_ncx_nav_points(&ncx_xml) {
                    let clean_src = percent_decode_href(src.split('#').next().unwrap_or(&src));
                    toc_labels.entry(clean_src).or_insert(label);
                }
            }
        }
        // EPUB 3 navigation document fallback (or when the NCX is missing).
        if let Some(nav_href) = opf.nav_href.as_ref() {
            let nav_full = zip_entry_path(&archive, &opf_dir, nav_href);
            if let Ok(nav_xml) =
                read_zip_string_with_budget(&mut archive, &nav_full, &mut text_budget)
            {
                for (src, label) in parse_nav_labels(&nav_xml) {
                    let clean_src = percent_decode_href(src.split('#').next().unwrap_or(&src));
                    toc_labels.entry(clean_src).or_insert(label);
                }
            }
        }

        let declared_lang = opf
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let book_language =
            declared_lang.and_then(crate::hyphenation::Language::from_tag_or_family);

        let mut chapters: Vec<Chapter> = Vec::new();
        let mut toc = Vec::new();
        let mut rich_chapters = Vec::new();
        let mut rich_images: HashMap<String, (u32, u32)> = HashMap::new();
        let mut seen_spine: HashSet<&str> = HashSet::new();
        for (spine_idx, idref) in opf.spine.iter().enumerate() {
            let Some(href) = opf.manifest.get(idref) else {
                continue;
            };
            if !seen_spine.insert(idref.as_str()) {
                // A duplicated spine item would double every word.
                continue;
            }
            if let Some(media) = opf.manifest_media.get(idref) {
                if !is_xhtml_document(media, href) {
                    continue;
                }
            } else if !has_document_extension(href) {
                continue;
            }
            let full_href = zip_entry_path(&archive, &opf_dir, href);
            let xhtml =
                match read_zip_string_with_budget(&mut archive, &full_href, &mut text_budget) {
                    Ok(xhtml) => xhtml,
                    Err(ReaderError::Limit(msg)) => return Err(ReaderError::Limit(msg)),
                    Err(_) => continue,
                };
            let parsed = crate::layout::parse::parse_chapter(
                &xhtml,
                &full_href,
                book_language,
                |resolved| {
                    let small = read_zip_prefix(&mut archive, resolved, 512)?;
                    if let Some(dims) = crate::layout::parse::image_dimensions(&small, resolved) {
                        return Some(dims);
                    }
                    let bytes = read_zip_prefix(&mut archive, resolved, 128 * 1024)?;
                    crate::layout::parse::image_dimensions(&bytes, resolved)
                },
            );
            let (heading, paragraphs) = (parsed.heading, parsed.paragraphs);
            if paragraphs.is_empty() {
                continue;
            }
            for (img_href, dims) in parsed.images {
                rich_images.entry(img_href).or_insert(dims);
            }
            let chapter_index = chapters.len();
            // A file without its own TOC label or heading continues the
            // previous section (split chapters, poems after a title page):
            // keep that title and do not list it in Contents.
            let own_title = toc_labels
                .get(&percent_decode_href(href))
                .cloned()
                .or(heading);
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
            rich_chapters.push(parsed.rich);
        }

        if chapters.is_empty() {
            chapters.push(Chapter {
                index: 0,
                spine_index: 0,
                title: opf.title.clone(),
                href: "empty.xhtml".into(),
                paragraphs: vec!["(No readable text extracted from EPUB.)".into()],
            });
            rich_chapters.push(crate::layout::RichChapter {
                paragraphs: vec![crate::layout::RichParagraph::default()],
                trailing: Box::new([]),
                language: book_language,
                href: "empty.xhtml".into(),
                anchors: Box::new([]),
            });
        }

        let language = match declared_lang {
            Some(_) => book_language,
            None => {
                let sample: String = chapters
                    .iter()
                    .take(1)
                    .flat_map(|c| c.paragraphs.iter())
                    .take(8)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                crate::hyphenation::detect_language(&sample)
                    .or(Some(crate::hyphenation::Language::English))
            }
        };
        let rich = crate::layout::RichDocument::new(
            rich_chapters,
            rich_images,
            Some(path.as_ref().to_path_buf()),
            language,
        );

        Ok(Self {
            title: opf.title,
            author: opf.author,
            format: BookFormat::Epub,
            file_key,
            file_size,
            chapters,
            toc,
            pdf_page_map: Vec::new(),
            rich: Some(std::sync::Arc::new(rich)),
        })
    }

    /// Re-extract an EPUB with the pre-rich-layout paragraph rules. Only used
    /// once per book to recover the words an old saved page started with.
    pub fn open_epub_legacy_for_migration<P: AsRef<Path>>(path: P) -> Result<Self> {
        let (file_key, file_size) = book_file_key(path.as_ref(), MAX_EPUB_FILE_BYTES)?;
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
        let mut chapters: Vec<Chapter> = Vec::new();
        let mut toc = Vec::new();
        for (spine_idx, idref) in opf.spine.iter().enumerate() {
            let Some(href) = opf.manifest.get(idref) else {
                continue;
            };
            let full_href = zip_entry_path(&archive, &opf_dir, href);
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
            let title = heading.unwrap_or_else(|| {
                chapters
                    .last()
                    .map(|c: &Chapter| c.title.clone())
                    .unwrap_or_else(|| opf.title.clone())
            });
            if toc.is_empty() {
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
            file_key,
            file_size,
            chapters,
            toc,
            pdf_page_map: Vec::new(),
            rich: None,
        })
    }

    pub fn open_pdf<P: AsRef<Path>>(path: P) -> Result<Self> {
        let (file_key, file_size) = book_file_key(path.as_ref(), MAX_PDF_FILE_BYTES)?;
        // Images are never shown (Ruelle reads a PDF's text) but would be
        // decoded into memory: a 4 MB scanned PDF needed ~180 MB, too much for
        // a 512 MB Kobo. Drop image streams while parsing.
        let doc = lopdf::Document::load_with_options(
            &path,
            lopdf::LoadOptions::with_filter(crate::pdf_text::drop_pdf_images),
        )
        .map_err(|e| ReaderError::Pdf(e.to_string()))?;

        let (title, author) = extract_pdf_metadata(&doc, path.as_ref());
        let pages = doc.get_pages();
        let mut extractor = crate::pdf_text::PdfTextExtractor::new(&doc);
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
        let sections: Vec<(usize, String)> = if outline.is_empty() {
            layout.sections.clone()
        } else {
            outline
        }
        .into_iter()
        .map(|(start, section)| {
            let section = truncate_utf8(&section, MAX_METADATA_BYTES).to_string();
            (start, section)
        })
        .collect();

        // Chapters start only at an outline entry or a detected heading.
        // Consecutive PDF pages flow inside their chapter.
        let mut starts: Vec<(usize, String)> = Vec::new();
        for (start, sec_title) in &sections {
            let start = (*start).min(page_nums.len().saturating_sub(1));
            if starts.last().is_some_and(|(s, _)| *s == start) {
                continue;
            }
            starts.push((start, sec_title.clone()));
        }
        if starts.is_empty() {
            starts.push((
                0,
                if texts.is_empty() {
                    "Page 1".into()
                } else {
                    title.clone()
                },
            ));
        } else if starts[0].0 > 0 {
            starts.insert(0, (0, title.clone()));
        }
        starts.sort_by_key(|(s, _)| *s);

        let mut chapters = Vec::new();
        let mut pdf_page_map: Vec<Vec<Vec<PdfPageSpan>>> = Vec::new();
        for (ci, (start_page, sec_title)) in starts.iter().enumerate() {
            let end_page = starts
                .get(ci + 1)
                .map(|(s, _)| *s)
                .unwrap_or(page_nums.len());
            let mut paragraphs: Vec<String> = Vec::new();
            let mut spans: Vec<Vec<PdfPageSpan>> = Vec::new();
            for idx in *start_page..end_page {
                let page_num = page_nums[idx] as usize;
                let page_paragraphs = pdf_page_paragraphs(&layout.pages[idx].join("\n"));
                if page_paragraphs.is_empty() {
                    paragraphs.push(format!("[PDF Page {page_num}]"));
                    spans.push(vec![PdfPageSpan {
                        start_char: 0,
                        end_char: format!("[PDF Page {page_num}]").chars().count(),
                        page: page_num,
                    }]);
                    continue;
                }
                for (para_idx, para) in page_paragraphs.into_iter().enumerate() {
                    let para_chars = para.chars().count();
                    let join_prev = para_idx == 0
                        && paragraphs.last().is_some_and(|prev| {
                            !prev.starts_with("[PDF Page ") && paragraph_continues(prev, &para)
                        });
                    if join_prev {
                        let prev = paragraphs.last_mut().expect("checked last");
                        let prev_trim = prev.trim_end().to_string();
                        let prev_len = prev.chars().count();
                        let last_char = prev_trim.chars().last();
                        let next_first = para.chars().next();
                        let hyphen_join = last_char == Some('-')
                            && prev_trim
                                .chars()
                                .rev()
                                .nth(1)
                                .is_some_and(|c| c.is_lowercase())
                            && next_first.is_some_and(|c| c.is_lowercase());
                        let (combined, next_start) = if hyphen_join {
                            let base: String = prev_trim
                                .chars()
                                .take(prev_trim.chars().count() - 1)
                                .collect();
                            let next_start = base.chars().count();
                            (format!("{base}{para}"), next_start)
                        } else if last_char == Some('-') {
                            let next_start = prev_trim.chars().count();
                            (format!("{prev_trim}{para}"), next_start)
                        } else {
                            let next_start = prev_len + 1;
                            (format!("{prev_trim} {para}"), next_start)
                        };
                        let _ = prev_len;
                        *prev = combined;
                        let combined_len = prev.chars().count();
                        if let Some(last_spans) = spans.last_mut() {
                            // Keep the old last span ending at the old text
                            // length (or at the removed hyphen) so page
                            // lookups stay monotonic.
                            if let Some(last) = last_spans.last_mut() {
                                last.end_char = last.end_char.min(next_start);
                            }
                            last_spans.push(PdfPageSpan {
                                start_char: next_start,
                                end_char: combined_len,
                                page: page_num,
                            });
                        }
                    } else {
                        paragraphs.push(para);
                        spans.push(vec![PdfPageSpan {
                            start_char: 0,
                            end_char: para_chars,
                            page: page_num,
                        }]);
                    }
                }
            }
            if paragraphs.is_empty() && page_nums.is_empty() {
                paragraphs.push("(Empty PDF document.)".into());
            }
            let chapter_idx = chapters.len();
            chapters.push(Chapter {
                index: chapter_idx,
                spine_index: *start_page,
                title: sec_title.clone(),
                href: format!("page-{}", start_page + 1),
                paragraphs,
            });
            pdf_page_map.push(spans);
        }

        let toc: Vec<TocEntry> = if sections.is_empty() {
            vec![TocEntry {
                title: chapters
                    .first()
                    .map(|c| c.title.clone())
                    .unwrap_or_else(|| "Page 1".into()),
                chapter_index: 0,
            }]
        } else {
            let mut out: Vec<TocEntry> = Vec::new();
            for (start, sec_title) in &sections {
                let ch_idx = chapters
                    .iter()
                    .rposition(|c| c.spine_index <= *start)
                    .unwrap_or(0);
                if out.last().is_some_and(|e| e.chapter_index == ch_idx) {
                    continue;
                }
                out.push(TocEntry {
                    title: sec_title.clone(),
                    chapter_index: ch_idx,
                });
            }
            if out.is_empty() {
                out.push(TocEntry {
                    title: chapters
                        .first()
                        .map(|c| c.title.clone())
                        .unwrap_or_else(|| "Page 1".into()),
                    chapter_index: 0,
                });
            }
            out
        };

        if chapters.is_empty() {
            chapters.push(Chapter {
                index: 0,
                spine_index: 0,
                title: "Page 1".into(),
                href: "page-1".into(),
                paragraphs: vec!["(Empty PDF document.)".into()],
            });
            pdf_page_map.push(Vec::new());
        }

        Ok(Self {
            title,
            author,
            format: BookFormat::Pdf,
            file_key,
            file_size,
            chapters,
            toc,
            pdf_page_map,
            rich: None,
        })
    }

    /// Source PDF page (1-based) for a character offset inside a paragraph.
    pub fn pdf_page_for_char(
        &self,
        chapter_index: usize,
        paragraph_index: usize,
        char_offset: usize,
    ) -> Option<usize> {
        let spans = self.pdf_page_map.get(chapter_index)?.get(paragraph_index)?;
        spans
            .iter()
            .rev()
            .find(|s| s.start_char <= char_offset)
            .or_else(|| spans.first())
            .map(|s| s.page)
    }

    /// All source PDF pages touched by a character range in one paragraph.
    pub fn pdf_pages_for_range(
        &self,
        chapter_index: usize,
        paragraph_index: usize,
        start_char: usize,
        end_char: usize,
    ) -> Vec<usize> {
        let Some(spans) = self
            .pdf_page_map
            .get(chapter_index)
            .and_then(|c| c.get(paragraph_index))
        else {
            return Vec::new();
        };
        spans
            .iter()
            .filter(|s| s.end_char > start_char && s.start_char < end_char.max(start_char + 1))
            .map(|s| s.page)
            .collect()
    }

    /// First PDF page where a chapter starts (1-based).
    pub fn chapter_pdf_start(&self, chapter_index: usize) -> usize {
        self.chapters
            .get(chapter_index)
            .map(|c| c.spine_index + 1)
            .unwrap_or(1)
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
        // Soft hyphens and zero-width spaces are invisible break hints, not
        // part of the stored words the reader selected.
        let selected: String = chars[start..end]
            .iter()
            .copied()
            .filter(|&c| c != '\u{00ad}' && c != '\u{200b}')
            .collect();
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
                let page = self
                    .pdf_page_for_char(chapter_index, paragraph_index, start_char)
                    .or_else(|| self.chapters.get(chapter_index).map(|c| c.spine_index + 1))
                    .unwrap_or(chapter_index + 1);
                let page_num = page.to_string();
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
    /// Whether `layout_rich` returns positioned lines (the shell's real-font
    /// measurer does; simple test measurers keep the legacy wrap path).
    fn rich_layout_supported(&self) -> bool {
        false
    }
    /// Lay out a styled paragraph. Returning `None` falls back to `wrap`.
    fn layout_rich(
        &self,
        _request: &crate::layout::RichLayoutRequest<'_>,
    ) -> Option<Vec<crate::layout::LaidItem>> {
        None
    }
    /// Width of a styled character range before line breaking, measured by
    /// the same font code the renderer uses.
    fn measure_rich(
        &self,
        request: &crate::layout::RichLayoutRequest<'_>,
        byte_start: usize,
        byte_end: usize,
        _char_start: u32,
        _char_end: u32,
    ) -> f32 {
        let base = request.font_size
            * request.paragraph.block.font_scale.clamp(0.4, 4.0)
            * crate::layout::style_size_factor(crate::layout::block_base_style(
                &request.paragraph.block,
            ));
        request.text[byte_start..byte_end].chars().count() as f32 * base * 0.5
    }
    /// Width of plain text in a given face and size, for table labels.
    fn measure_face(&self, text: &str, _face: crate::layout::FontFace, size_px: f32) -> f32 {
        text.chars().count() as f32 * size_px * 0.5
    }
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
        if let Some(layout) = layout {
            if layout.measure.rich_layout_supported() {
                if let Some(rich) = crate::layout::rich_document(doc) {
                    if let Some((pages, _)) = crate::layout::paginate_rich(
                        doc,
                        &rich,
                        viewport_w,
                        viewport_h,
                        typo,
                        layout.frame,
                        layout.measure,
                    ) {
                        return pages;
                    }
                }
            }
        }
        Self::legacy_paginate_with(doc, viewport_w, viewport_h, typo, layout)
    }

    /// The pre-rich-layout paginator, kept verbatim to migrate saved reading
    /// positions written by older releases.
    pub fn legacy_paginate_with(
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
            // The reader text owns the whole screen, with only narrow paper
            // margins above the first and below the last baseline.
            PageFrame {
                first_baseline: 36.0 + typo.font_size_px,
                last_baseline: viewport_h as f32 - 36.0,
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
            let flush = |cur: &mut Vec<PageParagraph>,
                         pages: &mut Vec<RenderedPage>,
                         y: &mut f32| {
                if cur.is_empty() {
                    return;
                }
                let page_idx = pages.len();
                let locator = if doc.format == BookFormat::Pdf {
                    let first = &cur[0];
                    let page = doc
                        .pdf_page_for_char(chapter.index, first.paragraph_index, first.start_char)
                        .unwrap_or(chapter.spine_index + 1);
                    format!("pdf:page:{page}")
                } else {
                    epub_page_locator(chapter.spine_index, cur[0].paragraph_index)
                };
                pages.push(RenderedPage {
                    global_page_index: page_idx,
                    chapter_index: chapter.index,
                    chapter_title: chapter.title.clone(),
                    // A PDF page can flow over several screens; each keeps
                    // the source PDF page of its first content as locator.
                    locator,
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
    pub char_end: usize,
    pub page_index: usize,
    pub excerpt_before: String,
    pub excerpt_match: String,
    pub excerpt_after: String,
}

/// Transient match marker drawn on the reader page after opening a hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMarker {
    pub chapter_index: usize,
    pub paragraph_index: usize,
    pub start_char: usize,
    pub end_char: usize,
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
    search_book_inner(doc, pages, query, max_hits, None).unwrap_or_default()
}

/// Same search, stopped promptly when `cancel` returns true (used by the
/// background book search). Returns `None` when cancelled.
pub(crate) fn search_book_cancellable(
    doc: &BookDocument,
    pages: &[RenderedPage],
    query: &str,
    max_hits: usize,
    cancel: &dyn Fn() -> bool,
) -> Option<BookSearchResults> {
    search_book_inner(doc, pages, query, max_hits, Some(cancel))
}

fn search_book_inner(
    doc: &BookDocument,
    pages: &[RenderedPage],
    query: &str,
    max_hits: usize,
    cancel: Option<&dyn Fn() -> bool>,
) -> Option<BookSearchResults> {
    let trimmed = query.trim();
    let folded_query = fold_for_search(trimmed);
    if folded_query.is_empty() {
        return Some(BookSearchResults::default());
    }
    let needle = folded_query.as_bytes();
    let needle_len = needle.len();
    let pi = kmp_prefix(needle);
    let query_is_ascii = folded_query.is_ascii();
    let mut results = BookSearchResults {
        query: trimmed.to_string(),
        hits: Vec::new(),
        total_hits: 0,
    };

    let mut folded_buf = String::new();
    let mut page_cursor = 0usize;

    for chapter in &doc.chapters {
        for (p_idx, para) in chapter.paragraphs.iter().enumerate() {
            if para.is_empty() {
                continue;
            }
            if is_simple_ascii_search(para) {
                if !query_is_ascii || needle_len > para.len() {
                    continue;
                }
                let hay = para.as_bytes();
                let mut scan = KmpState::default();
                loop {
                    let found = match next_match::<true>(hay, needle, &pi, &mut scan, cancel) {
                        Ok(found) => found,
                        Err(()) => return None,
                    };
                    let Some((start, end)) = found else {
                        break;
                    };
                    results.total_hits += 1;
                    if results.hits.len() < max_hits {
                        let page_index = find_page_for_offset(
                            pages,
                            &mut page_cursor,
                            chapter.index,
                            p_idx,
                            start,
                        );
                        let (before, matched, after) = build_excerpt(para, start, end);
                        results.hits.push(BookSearchHit {
                            chapter_index: chapter.index,
                            chapter_title: chapter.title.clone(),
                            paragraph_index: p_idx,
                            char_offset: start,
                            char_end: end,
                            page_index,
                            excerpt_before: before,
                            excerpt_match: matched,
                            excerpt_after: after,
                        });
                    }
                }
            } else {
                if !fold_search_text(para, &mut folded_buf, cancel) {
                    return None;
                }
                if folded_buf.len() < needle_len {
                    continue;
                }
                let hay = folded_buf.as_bytes();
                let mut scan = KmpState::default();
                let mut aligner = FoldAligner::new(para);
                loop {
                    let found = match next_match::<false>(hay, needle, &pi, &mut scan, cancel) {
                        Ok(found) => found,
                        Err(()) => return None,
                    };
                    let Some((start, end)) = found else {
                        break;
                    };
                    results.total_hits += 1;
                    if results.hits.len() < max_hits {
                        let Some((orig_start, orig_end, char_offset, char_end)) =
                            aligner.range_for(start, end)
                        else {
                            continue;
                        };
                        let orig_end = orig_end.min(para.len());
                        if orig_start >= orig_end {
                            continue;
                        }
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
                            char_end,
                            page_index,
                            excerpt_before: before,
                            excerpt_match: matched,
                            excerpt_after: after,
                        });
                    }
                }
            }
        }
    }

    Some(results)
}

/// Fold a whole paragraph into `out` for matching. ASCII runs avoid the
/// Unicode decomposition path so a 4M-character book stays fast.
fn fold_search_text(input: &str, out: &mut String, cancel: Option<&dyn Fn() -> bool>) -> bool {
    out.clear();
    out.reserve(input.len());
    let bytes = input.as_bytes();
    let mut last_was_space = true;
    let mut i = 0usize;
    let mut next_check = 0usize;
    while i < bytes.len() {
        if i >= next_check {
            if let Some(c) = cancel {
                if c() {
                    return false;
                }
            }
            next_check = i.saturating_add(16_384);
        }
        let b = bytes[i];
        if b < 0x80 {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            } else if (0x21..0x7f).contains(&b) {
                out.push(b.to_ascii_lowercase() as char);
                last_was_space = false;
            } else {
                fold_search_char(b as char, out, &mut last_was_space);
            }
            i += 1;
        } else {
            let ch = input[i..].chars().next().expect("valid char boundary");
            fold_search_char(ch, out, &mut last_was_space);
            i += ch.len_utf8();
        }
    }
    true
}

fn kmp_prefix(needle: &[u8]) -> Vec<usize> {
    let mut pi = vec![0usize; needle.len()];
    let mut j = 0usize;
    for i in 1..needle.len() {
        while j > 0 && needle[i] != needle[j] {
            j = pi[j - 1];
        }
        if needle[i] == needle[j] {
            j += 1;
        }
        pi[i] = j;
    }
    pi
}

#[derive(Default)]
struct KmpState {
    i: usize,
    j: usize,
}

/// Next non-overlapping match in `hay`, in folded byte offsets. KMP keeps
/// long queries and repeated text linear; cancellation is checked regularly.
fn next_match<const ASCII_CI: bool>(
    hay: &[u8],
    needle: &[u8],
    pi: &[usize],
    state: &mut KmpState,
    cancel: Option<&dyn Fn() -> bool>,
) -> std::result::Result<Option<(usize, usize)>, ()> {
    if needle.len() == 1 {
        let target = needle[0];
        loop {
            if state.i >= hay.len() {
                return Ok(None);
            }
            if let Some(c) = cancel {
                if c() {
                    return Err(());
                }
            }
            let end = (state.i + 16_384).min(hay.len());
            let found = if ASCII_CI {
                hay[state.i..end]
                    .iter()
                    .position(|&b| b.to_ascii_lowercase() == target)
            } else {
                hay[state.i..end].iter().position(|&b| b == target)
            };
            if let Some(pos) = found {
                let start = state.i + pos;
                state.i = start + 1;
                return Ok(Some((start, start + 1)));
            }
            state.i = end;
        }
    }
    loop {
        if state.i >= hay.len() {
            return Ok(None);
        }
        if let Some(c) = cancel {
            if state.i & 0x3fff == 0 && c() {
                return Err(());
            }
        }
        let b = if ASCII_CI {
            hay[state.i].to_ascii_lowercase()
        } else {
            hay[state.i]
        };
        while state.j > 0 && needle[state.j] != b {
            state.j = pi[state.j - 1];
        }
        if needle[state.j] == b {
            state.j += 1;
        }
        state.i += 1;
        if state.j == needle.len() {
            let end = state.i;
            let start = end - needle.len();
            state.j = 0;
            return Ok(Some((start, end)));
        }
    }
}

#[derive(Clone, Copy)]
struct FoldPiece {
    end: usize,
    orig_byte_start: usize,
    orig_byte_end: usize,
    orig_char_start: usize,
}

/// Maps folded byte offsets back to original char and byte offsets without
/// storing a span per byte (a single huge paragraph stays bounded in memory).
struct FoldAligner<'a> {
    para: &'a str,
    next_byte: usize,
    next_char: usize,
    folded_pos: usize,
    last_was_space: bool,
    scratch: String,
    current: Option<FoldPiece>,
}

impl<'a> FoldAligner<'a> {
    fn new(para: &'a str) -> Self {
        Self {
            para,
            next_byte: 0,
            next_char: 0,
            folded_pos: 0,
            last_was_space: true,
            scratch: String::new(),
            current: None,
        }
    }

    fn load_next(&mut self) -> Option<FoldPiece> {
        while self.next_byte < self.para.len() {
            let ch = self.para[self.next_byte..].chars().next()?;
            let orig_byte_start = self.next_byte;
            let orig_byte_end = orig_byte_start + ch.len_utf8();
            let orig_char_start = self.next_char;
            self.next_byte = orig_byte_end;
            self.next_char += 1;
            self.scratch.clear();
            fold_search_char(ch, &mut self.scratch, &mut self.last_was_space);
            let len = self.scratch.len();
            if len == 0 {
                continue;
            }
            self.folded_pos += len;
            return Some(FoldPiece {
                end: self.folded_pos,
                orig_byte_start,
                orig_byte_end,
                orig_char_start,
            });
        }
        None
    }

    fn range_for(&mut self, start: usize, end: usize) -> Option<(usize, usize, usize, usize)> {
        loop {
            if self.current.is_none() {
                self.current = self.load_next();
            }
            let piece = self.current?;
            if piece.end <= start {
                self.current = None;
                continue;
            }
            break;
        }
        let first = self.current?;
        let orig_byte_start = first.orig_byte_start;
        let orig_char_start = first.orig_char_start;
        if first.end >= end {
            return Some((
                orig_byte_start,
                first.orig_byte_end,
                orig_char_start,
                first.orig_char_start + 1,
            ));
        }
        self.current = None;
        let (orig_byte_end, orig_char_end) = loop {
            let piece = self.load_next()?;
            if piece.end >= end {
                self.current = Some(piece);
                break (piece.orig_byte_end, piece.orig_char_start + 1);
            }
        };
        Some((
            orig_byte_start,
            orig_byte_end,
            orig_char_start,
            orig_char_end,
        ))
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
    let matched_slice = &para[orig_start..orig_end];
    let after_slice = &para[orig_end..];

    const BEFORE_CHARS: usize = 42;
    const AFTER_CHARS: usize = 72;
    const MATCH_CHARS: usize = 80;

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

    // Keep stored snippets bounded even when a very long query matches a very
    // long run of text.
    let (matched, truncated) = match matched_slice.char_indices().nth(MATCH_CHARS) {
        Some((cut_idx, _)) => (format!("{}…", &matched_slice[..cut_idx]), true),
        None => (matched_slice.to_string(), false),
    };
    let after = if truncated {
        String::new()
    } else {
        match after_slice.char_indices().nth(AFTER_CHARS) {
            Some((cut_idx, _)) => {
                let head = &after_slice[..cut_idx];
                let trimmed = head
                    .rfind(char::is_whitespace)
                    .map(|sp| head[..sp].trim_end())
                    .unwrap_or(head);
                format!("{trimmed}…")
            }
            None => after_slice.to_string(),
        }
    };

    (before, matched, after)
}

pub(crate) fn epub_page_locator(spine_index: usize, paragraph_index: usize) -> String {
    format!(
        "epubcfi(/6/{}!/4/{})",
        (spine_index + 1) * 2,
        (paragraph_index + 1) * 2
    )
}

/// Version-2 page locator naming the first paragraph and character offset on
/// the page. The `/1:` offset distinguishes rich-layout progress from older
/// paragraph-only locators that need word migration.
pub(crate) fn epub_page_locator_offset(
    spine_index: usize,
    paragraph_index: usize,
    char_offset: u32,
) -> String {
    format!(
        "epubcfi(/6/{}!/4/{}/1:{})",
        (spine_index + 1) * 2,
        (paragraph_index + 1) * 2,
        char_offset
    )
}

/// Paragraph index named by a paragraph-level EPUB CFI (`/4/N` -> N/2 - 1).
pub fn cfi_paragraph_index(cfi: &str) -> Option<usize> {
    let after = cfi.split("!/4/").nth(1)?;
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    let step: usize = digits.parse().ok()?;
    (step >= 2 && step.is_multiple_of(2)).then_some(step / 2 - 1)
}

/// First page containing the paragraph named by a saved locator (used when an
/// old layout saved page 0, whose first words are the paragraph start).
pub fn page_for_locator_start(
    doc: &BookDocument,
    pages: &[RenderedPage],
    locator: &str,
) -> Option<usize> {
    let spine = cfi_spine_index(locator)?;
    let para = cfi_paragraph_index(locator).unwrap_or(0);
    let chapter = doc.chapters.iter().find(|c| c.spine_index == spine)?;
    pages
        .iter()
        .position(|p| {
            p.chapter_index == chapter.index
                && p.paragraphs
                    .iter()
                    .any(|pp| pp.paragraph_index == para && pp.start_char == 0)
        })
        .or_else(|| {
            pages.iter().position(|p| {
                p.chapter_index == chapter.index
                    && p.paragraphs.iter().any(|pp| pp.paragraph_index == para)
            })
        })
}

/// Old-layout page that a saved position names. The page index counts only
/// when that page starts where the locator says: the type settings may have
/// changed since the position was saved.
pub fn legacy_page_index(
    old_pages: &[RenderedPage],
    page_index: usize,
    locator: &str,
) -> Option<usize> {
    if old_pages
        .get(page_index)
        .is_some_and(|p| p.locator == locator)
    {
        return Some(page_index);
    }
    old_pages.iter().position(|p| p.locator == locator)
}

/// Map the first words of an old-layout page onto the page holding the same
/// paragraph character offset in the new layout.
pub fn map_legacy_page_words(
    new_pages: &[RenderedPage],
    old_pages: &[RenderedPage],
    old_page_index: usize,
) -> Option<usize> {
    let old = old_pages.get(old_page_index)?;
    let first = old.paragraphs.first()?;
    let para = first.paragraph_index;
    let target = first.start_char;
    let mut fallback = None;
    for (i, page) in new_pages.iter().enumerate() {
        if page.chapter_index != old.chapter_index {
            continue;
        }
        for pp in &page.paragraphs {
            if pp.paragraph_index != para {
                continue;
            }
            let start = pp.start_char;
            let end = start + pp.text.chars().count();
            if target >= start && target < end {
                return Some(i);
            }
            if fallback.is_none() {
                fallback = Some(i);
            }
        }
    }
    fallback
}

/// Map an old-layout page onto the new page carrying the same first words,
/// ignoring whitespace differences between the old and new extraction.
pub fn map_legacy_page_words_by_text(
    new_pages: &[RenderedPage],
    old_pages: &[RenderedPage],
    old_page_index: usize,
) -> Option<usize> {
    let old = old_pages.get(old_page_index)?;
    let first = old.paragraphs.first()?;
    let pattern: String = first
        .text
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(28)
        .collect();
    if pattern.chars().count() >= 4 {
        for (i, page) in new_pages.iter().enumerate() {
            if page.chapter_index != old.chapter_index {
                continue;
            }
            for pp in &page.paragraphs {
                if pp.paragraph_index != first.paragraph_index {
                    continue;
                }
                let ns: String = pp.text.chars().filter(|c| !c.is_whitespace()).collect();
                if ns.contains(pattern.as_str()) {
                    return Some(i);
                }
            }
        }
    }
    map_legacy_page_words(new_pages, old_pages, old_page_index)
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

/// Largest EPUB file the reader will open (a Kobo has 447 MB of RAM).
const MAX_EPUB_FILE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest PDF file read whole for page rendering or text extraction.
pub(crate) const MAX_PDF_FILE_BYTES: u64 = 128 * 1024 * 1024;

fn book_file_key(path: &Path, max: u64) -> Result<(String, u64)> {
    let meta = std::fs::metadata(path)?;
    let len = meta.len();
    if len > max {
        return Err(ReaderError::Limit(format!(
            "file is {len} bytes, over the {max} byte limit"
        )));
    }
    let changed = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok((format!("{}\0{len}\0{changed}", path.display()), len))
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
/// Longest book title, author or chapter label kept for the UI.
pub(crate) const MAX_METADATA_BYTES: usize = 1024;

/// Cut `s` at a UTF-8 character boundary no later than `max` bytes.
pub(crate) fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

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
    let initial = entry.size().clamp(64 * 1024, limit.max(64 * 1024)) as usize;
    let mut bytes = Vec::with_capacity(initial.min(limit as usize));
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = entry.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if bytes.len() as u64 + n as u64 > limit {
            return Err(ReaderError::Limit(format!(
                "'{name}' exceeds the {limit} byte limit"
            )));
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    let read = bytes.len() as u64;
    *budget = budget.saturating_sub(read);
    Ok(decode_book_text(bytes))
}

/// Text of a book file. EPUB allows UTF-8 and UTF-16; older books also use
/// Windows-1252 or Latin-1. Bytes that fit no encoding become U+FFFD, so one
/// bad byte does not cost the reader the chapter.
fn decode_book_text(bytes: Vec<u8>) -> String {
    let utf16 = |skip: usize, unit: fn([u8; 2]) -> u16| {
        let units = bytes[skip..].as_chunks::<2>().0.iter().map(|&c| unit(c));
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
    };
    match bytes.as_slice() {
        [0xFF, 0xFE, ..] => return utf16(2, u16::from_le_bytes),
        [0xFE, 0xFF, ..] => return utf16(2, u16::from_be_bytes),
        [b'<', 0, ..] => return utf16(0, u16::from_le_bytes),
        [0, b'<', ..] => return utf16(0, u16::from_be_bytes),
        _ => {}
    }
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return text,
        Err(err) => err.into_bytes(),
    };
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
    if ["windows-1252", "iso-8859-1", "latin1"]
        .iter()
        .any(|name| head.contains(name))
    {
        return bytes.iter().map(|&b| windows_1252_char(b)).collect();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn windows_1252_char(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9F => HIGH[usize::from(byte - 0x80)],
        _ => char::from(byte),
    }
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

/// Archive name of a manifest or TOC href. Hrefs are URLs, so a name that is
/// not in the archive as written is percent-decoded ("CR%21.html").
fn zip_entry_path<R: Read + Seek>(archive: &zip::ZipArchive<R>, dir: &Path, href: &str) -> String {
    let raw = join_zip_path(dir, href);
    if archive.index_for_name(&raw).is_some() {
        raw
    } else {
        join_zip_path(dir, &percent_decode_href(href))
    }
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
    language: Option<String>,
    manifest: HashMap<String, String>,
    manifest_media: HashMap<String, String>,
    spine: Vec<String>,
    ncx_href: Option<String>,
    nav_href: Option<String>,
}

fn parse_opf(xml: &str) -> Result<ParsedOpf> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut title = String::new();
    let mut author = String::new();
    let mut language: Option<String> = None;
    let mut manifest = HashMap::new();
    let mut manifest_media = HashMap::new();
    let mut spine = Vec::new();
    let mut ncx_href = None;
    let mut nav_href = None;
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
                } else if name == b"language" {
                    capture = Some("language");
                } else if name == b"item" {
                    record_manifest_item(
                        &e,
                        &mut manifest,
                        &mut manifest_media,
                        &mut ncx_href,
                        &mut nav_href,
                    );
                } else if name == b"itemref" {
                    record_spine_item(&e, &mut spine);
                }
            }
            Ok(Event::Empty(e)) => {
                let qname = e.name();
                let name = local_name(qname.as_ref());
                if name == b"item" {
                    record_manifest_item(
                        &e,
                        &mut manifest,
                        &mut manifest_media,
                        &mut ncx_href,
                        &mut nav_href,
                    );
                } else if name == b"itemref" {
                    record_spine_item(&e, &mut spine);
                }
            }
            Ok(Event::Text(t)) => {
                if let Some(field) = capture {
                    if let Some(txt) = text_of(&t) {
                        let s = txt.trim();
                        if field == "title" && title.is_empty() {
                            title = truncate_utf8(s, MAX_METADATA_BYTES).to_string();
                        } else if field == "creator" && author.is_empty() {
                            author = truncate_utf8(s, MAX_METADATA_BYTES).to_string();
                        } else if field == "language" && language.is_none() && !s.is_empty() {
                            language = Some(truncate_utf8(s, 64).to_string());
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
        language,
        manifest,
        manifest_media,
        spine,
        ncx_href,
        nav_href,
    })
}

fn record_manifest_item(
    e: &quick_xml::events::BytesStart<'_>,
    manifest: &mut HashMap<String, String>,
    manifest_media: &mut HashMap<String, String>,
    ncx_href: &mut Option<String>,
    nav_href: &mut Option<String>,
) {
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
    if let (Some(id), Some(href)) = (id, href) {
        let mt = media_type.unwrap_or_default();
        if mt == "application/x-dtbncx+xml" {
            *ncx_href = Some(href.clone());
        }
        let is_nav = properties
            .as_deref()
            .is_some_and(|p| p.split_whitespace().any(|t| t == "nav"));
        if is_nav
            || (nav_href.is_none()
                && mt.contains("xhtml")
                && (id.eq_ignore_ascii_case("nav")
                    || id.eq_ignore_ascii_case("toc")
                    || href.to_ascii_lowercase().contains("nav")))
        {
            *nav_href = Some(href.clone());
        }
        manifest_media.insert(id.clone(), mt);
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
            let initial = entry
                .size()
                .clamp(64 * 1024, MAX_COVER_BYTES.max(64 * 1024))
                as usize;
            let mut bytes = Vec::with_capacity(initial.min(MAX_COVER_BYTES as usize));
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = entry.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                if bytes.len() as u64 + n as u64 > MAX_COVER_BYTES {
                    return None;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            return Some(bytes);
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
        let is_raster =
            mt == "image/jpeg" || mt == "image/jpg" || mt == "image/png" || mt == "image/svg+xml";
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

fn has_document_extension(href: &str) -> bool {
    let lower = href
        .split(['#', '?'])
        .next()
        .unwrap_or(href)
        .to_ascii_lowercase();
    lower.ends_with(".xhtml")
        || lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".xml")
        || !lower.contains('.')
}

fn is_xhtml_document(media: &str, href: &str) -> bool {
    let mt = media.trim().to_ascii_lowercase();
    if mt.is_empty() {
        return has_document_extension(href);
    }
    mt.contains("xhtml") || mt == "text/html" || mt == "application/xml" || mt == "text/xml"
}

fn read_zip_prefix<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    max: usize,
) -> Option<Vec<u8>> {
    let normalized = name.trim_start_matches('/');
    let entry = archive.by_name(normalized).ok()?;
    let mut out = Vec::with_capacity(entry.size().min(max as u64) as usize);
    entry.take(max as u64).read_to_end(&mut out).ok()?;
    Some(out)
}

fn parse_nav_labels(xml: &str) -> Vec<(String, String)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = false;
    reader.config_mut().allow_unmatched_ends = true;
    let mut buf = Vec::new();
    let mut entries = Vec::new();
    let mut nav_depth = 0usize;
    let mut in_toc_nav = false;
    let mut saw_nav = false;
    let mut anchor_href: Option<String> = None;
    let mut anchor_label = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref()).to_ascii_lowercase();
                if name == b"nav" {
                    nav_depth += 1;
                    if nav_depth == 1 {
                        let mut is_toc = false;
                        for attr in e.attributes().flatten() {
                            let key = attr.key.as_ref();
                            let local = key.rsplit(|&b| b == b':').next().unwrap_or(key);
                            if local == b"type" {
                                if let Ok(v) = attr.unescape_value() {
                                    if v.to_ascii_lowercase().contains("toc") {
                                        is_toc = true;
                                    }
                                }
                            }
                        }
                        in_toc_nav = is_toc || !saw_nav;
                        saw_nav = true;
                    }
                } else if name == b"a" && in_toc_nav && nav_depth == 1 {
                    anchor_href = e.attributes().flatten().find_map(|a| {
                        (a.key.as_ref() == b"href")
                            .then(|| a.unescape_value().ok().map(|v| v.into_owned()))
                            .flatten()
                    });
                    anchor_label.clear();
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref()).to_ascii_lowercase();
                if name == b"nav" && nav_depth == 0 {
                    saw_nav = true;
                }
            }
            Ok(Event::Text(t)) if anchor_href.is_some() => {
                if let Some(txt) = text_of(&t) {
                    anchor_label.push_str(&txt);
                    anchor_label.push(' ');
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref()).to_ascii_lowercase();
                if name == b"a" && anchor_href.is_some() {
                    let label = normalize_whitespace(&anchor_label);
                    let label = truncate_utf8(&label, MAX_METADATA_BYTES)
                        .trim_end()
                        .to_string();
                    if let Some(href) = anchor_href.take() {
                        if !href.is_empty() && !label.is_empty() {
                            entries.push((href, label));
                        }
                    }
                } else if name == b"nav" {
                    nav_depth = nav_depth.saturating_sub(1);
                    if nav_depth == 0 {
                        in_toc_nav = false;
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    entries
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
        .map(|(src, label)| {
            let label = normalize_whitespace(&label);
            let label = truncate_utf8(&label, MAX_METADATA_BYTES)
                .trim_end()
                .to_string();
            (src, label)
        })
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

pub(crate) fn html_entity(name: &str) -> Option<&'static str> {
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
                                heading = Some(
                                    truncate_utf8(&cleaned, MAX_METADATA_BYTES)
                                        .trim_end()
                                        .to_string(),
                                );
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

/// Whether the first paragraph on the next PDF page continues the last
/// paragraph of the previous page. A sentence end starts a new paragraph; a
/// trailing hyphen is a broken word or compound and joins.
fn paragraph_continues(prev: &str, next: &str) -> bool {
    let prev = prev.trim_end();
    let next = next.trim_start();
    if prev.is_empty() || next.is_empty() {
        return false;
    }
    let mut chars = prev.chars().rev().peekable();
    while matches!(
        chars.peek(),
        Some('"') | Some('\'') | Some('”') | Some('’') | Some(')') | Some(']')
    ) {
        chars.next();
    }
    match chars.next() {
        Some('-') => true,
        Some('.' | '!' | '?' | '…' | '。' | '！' | '？') => false,
        Some(_) => true,
        None => false,
    }
}

fn line_ends_sentence(line: &str) -> bool {
    let mut chars = line.trim_end().chars().rev().peekable();
    while matches!(
        chars.peek(),
        Some('"') | Some('\'') | Some('”') | Some('’') | Some(')') | Some(']')
    ) {
        chars.next();
    }
    matches!(
        chars.next(),
        Some('.' | '!' | '?' | ':' | '…' | '。' | '！' | '？')
    )
}

/// Turns one page of extracted PDF text (one line per text line) into
/// paragraphs: broken lines in the middle of a sentence are joined again,
/// hyphenated line breaks are repaired, ligatures are expanded to ASCII, and
/// a paragraph ends at a blank line, at a short line that ends a sentence, or
/// at a heading line.
fn pdf_page_paragraphs(text: &str) -> Vec<String> {
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let expanded = crate::layout::expand_ligatures(line);
            normalize_whitespace(&expanded)
        })
        .collect();
    let mut lengths: Vec<usize> = lines
        .iter()
        .map(|l| l.chars().count())
        .filter(|&n| n > 20)
        .collect();
    lengths.sort_unstable();
    let typical = lengths.get((lengths.len() * 3) / 4).copied().unwrap_or(60) as f32;

    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, paragraphs: &mut Vec<String>| {
        let p = normalize_whitespace(current);
        if !p.is_empty() {
            paragraphs.push(p);
        }
        current.clear();
    };
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() {
            flush(&mut current, &mut paragraphs);
            continue;
        }
        if !current.is_empty() {
            if current.ends_with('\u{ad}') {
                current.pop();
            } else if current.ends_with('-') {
                let broken = current
                    .chars()
                    .rev()
                    .nth(1)
                    .is_some_and(|c| c.is_lowercase())
                    && line.chars().next().is_some_and(|c| c.is_lowercase());
                if broken {
                    current.pop();
                } else if current.ends_with(" -") {
                    current.push(' ');
                }
            } else {
                current.push(' ');
            }
        }
        current.push_str(line);
        let len = line.chars().count() as f32;
        let trimmed = line.trim_end();
        let ends_sentence = line_ends_sentence(trimmed);
        let broken_word = trimmed.ends_with(['-', '\u{ad}']);
        let next = lines.get(i + 1).map(String::as_str).unwrap_or("");
        let next_starts_lower = next
            .chars()
            .find(|c| !c.is_whitespace())
            .is_some_and(|c| c.is_lowercase());
        let continuation_punct = trimmed
            .chars()
            .last()
            .is_some_and(|c| matches!(c, ',' | ';' | ':' | '-' | '–' | '—'));
        let flush_line = if ends_sentence {
            len < typical * 0.85
        } else if continuation_punct {
            false
        } else if len < typical * 0.6 {
            !next_starts_lower
        } else {
            false
        };
        if !broken_word && flush_line {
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
    if t.is_empty() || t.chars().count() > 18 {
        return false;
    }
    let core = t.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '-' | '–'
                    | '—'
                    | '−'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | '·'
                    | '•'
                    | '|'
                    | '~'
                    | '*'
                    | '\''
                    | '"'
                    | '<'
                    | '>'
                    | '.'
            )
    });
    if core.is_empty() {
        return false;
    }
    let roman = |s: &str| {
        !s.is_empty()
            && s.chars().count() <= 10
            && s.chars()
                .all(|c| matches!(c.to_ascii_lowercase(), 'i' | 'v' | 'x' | 'l'))
    };
    if core.chars().all(|c| c.is_ascii_digit()) || roman(core) {
        return true;
    }
    let lower = core.to_ascii_lowercase();
    for prefix in ["page ", "page. ", "p. ", "p ", "pg. ", "pg "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty() && (rest.chars().all(|c| c.is_ascii_digit()) || roman(rest)) {
                return true;
            }
        }
    }
    let parts: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | '-' | '–' | '—' | '|'))
        .filter(|part| !part.is_empty())
        .collect();
    parts.len() == 2
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1].chars().all(|c| c.is_ascii_digit())
}

/// A repeated running-head candidate at the top of a page, ignoring a page
/// number printed above the header: `(line_index, alphabetic key)`.
fn running_head_candidate(lines: &[String]) -> Option<(usize, String)> {
    let mut index = 0usize;
    while index < lines.len() && index < 2 && is_page_number(&lines[index]) {
        index += 1;
    }
    let line = lines.get(index)?;
    if line.chars().count() > 80 {
        return None;
    }
    let key = running_head_key(line);
    (key.chars().count() >= 3).then_some((index, key))
}

/// Printed books repeat the chapter (or book) title and the page number at
/// the top of each page. Read as text they break paragraphs in the middle of
/// a sentence. A short top line that occurs at the top of 3 or more pages
/// (2 on a two-page document) is a running head: remove it, and use the
/// chapter heads as sections. A chapter's opening page has no running head,
/// so its section starts there.
fn pdf_layout(pages: &[Vec<String>], book_title: &str) -> PdfLayout {
    let min_repeat = if pages.len() >= 3 {
        3
    } else if pages.len() == 2 {
        2
    } else {
        usize::MAX
    };
    let candidates: Vec<Option<(usize, String)>> = pages
        .iter()
        .map(|lines| running_head_candidate(lines))
        .collect();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, key) in candidates.iter().flatten() {
        *counts.entry(key.clone()).or_default() += 1;
    }
    let heads: Vec<Option<String>> = candidates
        .iter()
        .map(|candidate| {
            candidate
                .as_ref()
                .filter(|(_, key)| counts.get(key).copied().unwrap_or(0) >= min_repeat)
                .map(|(_, key)| key.clone())
        })
        .collect();

    let mut out = PdfLayout::default();
    let mut head_titles: HashMap<String, String> = HashMap::new();
    for (lines, head) in pages.iter().zip(&heads) {
        let mut lines = lines.clone();
        if let Some(key) = head {
            let index = lines
                .iter()
                .position(|line| !is_page_number(line) && running_head_key(line) == *key)
                .unwrap_or(0);
            let raw = lines.remove(index);
            let title: String = raw
                .split_whitespace()
                .filter(|w| !is_page_number(w))
                .collect::<Vec<_>>()
                .join(" ");
            head_titles.entry(key.clone()).or_insert(title);
        }
        // Standalone page numbers can sit above the running head or below
        // it; remove them from both page edges.
        for _ in 0..2 {
            if lines.first().is_some_and(|l| is_page_number(l)) {
                lines.remove(0);
            } else {
                break;
            }
        }
        for _ in 0..2 {
            if lines.last().is_some_and(|l| is_page_number(l)) {
                lines.pop();
            } else {
                break;
            }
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

fn extract_pdf_metadata(doc: &lopdf::Document, path: &Path) -> (String, String) {
    let fallback_title = truncate_utf8(
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Untitled PDF"),
        MAX_METADATA_BYTES,
    )
    .to_string();
    let mut title = None;
    let mut author = None;

    if let Ok(info_ref) = doc.trailer.get(b"Info") {
        if let Ok(info_dict) = doc.dereference(info_ref).and_then(|(_, obj)| obj.as_dict()) {
            if let Ok(obj) = info_dict.get(b"Title") {
                if let Ok(bytes) = obj.as_str() {
                    let raw = String::from_utf8_lossy(bytes);
                    let s = truncate_utf8(raw.trim(), MAX_METADATA_BYTES)
                        .trim_end()
                        .to_string();
                    if !s.is_empty() {
                        title = Some(s);
                    }
                }
            }
            if let Ok(obj) = info_dict.get(b"Author") {
                if let Ok(bytes) = obj.as_str() {
                    let raw = String::from_utf8_lossy(bytes);
                    let s = truncate_utf8(raw.trim(), MAX_METADATA_BYTES)
                        .trim_end()
                        .to_string();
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

pub(crate) fn local_name(full: &[u8]) -> &[u8] {
    full.rsplit(|b| *b == b':').next().unwrap_or(full)
}

fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

#[cfg(test)]
mod legacy_position_tests {
    use super::*;

    #[test]
    fn a_saved_page_index_counts_only_when_its_locator_agrees() {
        let page = |i: usize, para: usize| RenderedPage {
            global_page_index: i,
            chapter_index: 0,
            chapter_title: String::new(),
            locator: epub_page_locator(0, para),
            paragraphs: Vec::new(),
        };
        let pages = [page(0, 0), page(1, 3), page(2, 3), page(3, 7)];
        let at = |index, para| legacy_page_index(&pages, index, &epub_page_locator(0, para));
        assert_eq!(at(2, 3), Some(2));
        assert_eq!(at(2, 7), Some(3));
        assert_eq!(at(9, 3), Some(1));
        assert_eq!(at(1, 5), None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn book_text_in_old_and_wide_encodings_is_read() {
        let xml = "<p>Malmö – “é”</p>";
        let mut le = vec![0xFF, 0xFE];
        le.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(super::decode_book_text(le), xml);
        let be: Vec<u8> = xml.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(super::decode_book_text(be), xml);
        assert_eq!(
            super::decode_book_text(
                b"<?xml encoding='windows-1252'?><p>Malm\xf6 \x96 \x93\xe9\x94</p>".to_vec()
            ),
            "<?xml encoding='windows-1252'?><p>Malmö – “é”</p>"
        );
        assert_eq!(
            super::decode_book_text(b"<p>ok \xff ok</p>".to_vec()),
            "<p>ok \u{FFFD} ok</p>"
        );
    }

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
        assert_eq!(hash_file(&epub_path).unwrap().0.len(), 64);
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

    #[test]
    fn footer_progress_defaults_to_off_and_round_trips_all_modes() {
        // Saved typography from #177 and earlier releases has no field.
        let old: TypographySettings =
            serde_json::from_str(r#"{"font_size_px":52.0,"line_height":1.6}"#)
                .expect("old settings load");
        assert_eq!(old.footer_progress, FooterProgress::Off);

        for (mode, wire) in [
            (FooterProgress::Off, "off"),
            (FooterProgress::Book, "book"),
            (FooterProgress::Chapter, "chapter"),
        ] {
            let settings = TypographySettings {
                footer_progress: mode,
                ..TypographySettings::default()
            };
            let json = serde_json::to_string(&settings).expect("serialize");
            assert!(json.contains(&format!(r#""footer_progress":"{wire}""#)));
            let back: TypographySettings = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back.footer_progress, mode);
            assert_eq!(settings.scaled_for_dpi(227).footer_progress, mode);
        }
        assert_eq!(FooterProgress::default(), FooterProgress::Off);
        assert_eq!(FooterProgress::Off.cycle(), FooterProgress::Book);
        assert_eq!(FooterProgress::Book.cycle(), FooterProgress::Chapter);
        assert_eq!(FooterProgress::Chapter.cycle(), FooterProgress::Off);
        assert_eq!(FooterProgress::Book.label(), "Book");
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
            file_key: String::new(),
            file_size: total_bytes as u64,
            toc: Vec::new(),
            chapters,
            pdf_page_map: Vec::new(),
            rich: None,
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
