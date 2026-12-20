//! Damaged and extreme EPUB/PDF inputs must open quickly with bounded memory:
//! either into the readable parts or into the normal error page, never a crash
//! or a hang.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream, StringFormat};
use ruelle_core::layout::{
    self, Decoration, FontFace, GlyphMeasure, InlineImage, LaidItem, RichImageBox,
    RichInlineImageBox, RichLayoutRequest, RichLineBox, RichRuleBox, RichTableLabelBox, RichUnit,
};
use ruelle_core::pdf_page::PdfBook;
use ruelle_core::reader::{
    BookDocument, Layout, LineMeasure, PageFrame, Paginator, Typeface, TypographySettings,
};
use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MB: usize = 1024 * 1024;

struct CountingAlloc;
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let size = layout.size();
            let live = ALLOCATED.fetch_add(size, Ordering::SeqCst) + size;
            PEAK.fetch_max(live, Ordering::SeqCst);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        ALLOCATED.fetch_sub(layout.size(), Ordering::SeqCst);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            if new_size >= layout.size() {
                let delta = new_size - layout.size();
                let live = ALLOCATED.fetch_add(delta, Ordering::SeqCst) + delta;
                PEAK.fetch_max(live, Ordering::SeqCst);
            } else {
                ALLOCATED.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
            }
        }
        new_ptr
    }
}

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc;

static SERIAL: Mutex<()> = Mutex::new(());

struct MemGuard {
    baseline: usize,
}

impl MemGuard {
    fn start() -> Self {
        let baseline = ALLOCATED.load(Ordering::SeqCst);
        PEAK.store(baseline, Ordering::SeqCst);
        Self { baseline }
    }

    fn peak_delta(&self) -> usize {
        PEAK.load(Ordering::SeqCst).saturating_sub(self.baseline)
    }
}

fn run_case(name: &str, max_ms: u64, max_bytes: usize, f: impl FnOnce()) {
    let mem = MemGuard::start();
    let start = Instant::now();
    f();
    let elapsed = start.elapsed();
    let peak = mem.peak_delta();
    assert!(
        elapsed < Duration::from_millis(max_ms),
        "{name} took {elapsed:?} (limit {max_ms} ms)"
    );
    assert!(
        peak <= max_bytes,
        "{name} peak allocation {peak} bytes exceeds {max_bytes} bytes"
    );
}

fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn simple_epub(path: &Path, chapter: &[u8]) {
    write_zip(
        path,
        &[
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            (
                "content.opf",
                br#"<?xml version="1.0"?><package><metadata><title>Test Book</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ),
            ("ch1.xhtml", chapter),
        ],
    );
}

fn patch_zip_uncompressed_size(bytes: &mut [u8], target: &str, new_size: u32) {
    let mut i = 0usize;
    while i + 30 <= bytes.len() {
        if &bytes[i..i + 4] == b"PK\x03\x04" {
            let nlen = u16::from_le_bytes([bytes[i + 26], bytes[i + 27]]) as usize;
            let elen = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
            if &bytes[i + 30..i + 30 + nlen] == target.as_bytes() {
                bytes[i + 22..i + 26].copy_from_slice(&new_size.to_le_bytes());
            }
            let csize = u32::from_le_bytes(bytes[i + 18..i + 22].try_into().unwrap()) as usize;
            i += 30 + nlen + elen + csize;
        } else {
            i += 1;
        }
    }
    let mut i = 0usize;
    while i + 46 <= bytes.len() {
        if &bytes[i..i + 4] == b"PK\x01\x02" {
            let nlen = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
            let elen = u16::from_le_bytes([bytes[i + 30], bytes[i + 31]]) as usize;
            let clen = u16::from_le_bytes([bytes[i + 32], bytes[i + 33]]) as usize;
            if &bytes[i + 46..i + 46 + nlen] == target.as_bytes() {
                bytes[i + 24..i + 28].copy_from_slice(&new_size.to_le_bytes());
            }
            i += 46 + nlen + elen + clen;
        } else {
            i += 1;
        }
    }
}

fn write_epub_with_big_entry(path: &Path, entry_name: &str, size_mb: usize) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("META-INF/container.xml", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    zip.start_file("content.opf", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0"?><package><metadata><title>Bomb</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="img" href="big.bin" media-type="image/png"/></manifest><spine><itemref idref="c1"/></spine></package>"#).unwrap();
    if entry_name == "big.bin" {
        zip.start_file("ch1.xhtml", opts).unwrap();
        zip.write_all(b"<html><body><p>Readable chapter text.</p></body></html>")
            .unwrap();
        zip.start_file("big.bin", opts).unwrap();
    } else {
        zip.start_file("ch1.xhtml", opts).unwrap();
    }
    let chunk = vec![0u8; 1024 * 1024];
    for _ in 0..size_mb {
        zip.write_all(&chunk).unwrap();
    }
    if entry_name != "big.bin" {
        zip.start_file("big.bin", opts).unwrap();
        zip.write_all(b"not an image").unwrap();
    }
    zip.finish().unwrap();
}

struct FixedGlyphMeasure;

impl GlyphMeasure for FixedGlyphMeasure {
    fn measure(&mut self, text: &str, _face: FontFace, size: f32) -> f32 {
        text.chars()
            .map(|c| if c == ' ' { size * 0.30 } else { size * 0.50 })
            .sum()
    }
}

struct TestMeasure;

impl LineMeasure for TestMeasure {
    fn wrap(&self, text: &str, _: Typeface, font_px: f32, max_w: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current = String::new();
        let mut width = 0.0f32;
        for word in text.split_whitespace() {
            let word_w = word.chars().count() as f32 * font_px * 0.5;
            if !current.is_empty() && width + font_px * 0.3 + word_w > max_w {
                lines.push(std::mem::take(&mut current));
                width = 0.0;
            }
            if !current.is_empty() {
                current.push(' ');
                width += font_px * 0.3;
            }
            current.push_str(word);
            width += word_w;
        }
        if !current.is_empty() {
            lines.push(current);
        }
        lines
    }

    fn rich_layout_supported(&self) -> bool {
        true
    }

    fn layout_rich(&self, request: &RichLayoutRequest<'_>) -> Option<Vec<LaidItem>> {
        let mut measure = FixedGlyphMeasure;
        Some(layout::layout_paragraph(request, &mut measure))
    }

    fn measure_rich(
        &self,
        request: &RichLayoutRequest<'_>,
        byte_start: usize,
        byte_end: usize,
        char_start: u32,
        _char_end: u32,
    ) -> f32 {
        let mut measure = FixedGlyphMeasure;
        layout::measure_rich_range(request, byte_start, byte_end, char_start, &mut measure)
    }

    fn measure_face(&self, text: &str, _: FontFace, size_px: f32) -> f32 {
        text.chars().count() as f32 * size_px * 0.16
    }
}

fn rich_paginate(doc: &BookDocument) -> Vec<ruelle_core::layout::RichPageLayout> {
    let typo = TypographySettings::default();
    let frame = PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: 1448.0 - 36.0,
        paragraph_gap: typo.font_size_px * 0.52,
    };
    let measure = TestMeasure;
    let pages = Paginator::paginate_with(
        doc,
        1072,
        1448,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    assert!(!pages.is_empty());
    let (_, layouts) = layout::rich_pages_for(doc, 1072, 1448, &typo, frame).unwrap();
    (*layouts).clone()
}

fn assert_line_box_finite(line: &RichLineBox) {
    assert!(line.x.is_finite() && line.baseline.is_finite() && line.width.is_finite());
    assert!(line.extra_space.is_finite() && line.font_size.is_finite());
}

fn assert_image_box_finite(image: &RichImageBox) {
    assert!(image.x.is_finite() && image.y.is_finite());
    assert!(image.width.is_finite() && image.height.is_finite());
}

fn assert_inline_image_finite(image: &RichInlineImageBox) {
    assert!(image.x.is_finite() && image.y.is_finite());
    assert!(image.width.is_finite() && image.height.is_finite() && image.advance.is_finite());
}

fn assert_rule_box_finite(rule: &RichRuleBox) {
    assert!(rule.x.is_finite() && rule.y.is_finite());
    assert!(rule.width.is_finite() && rule.height.is_finite());
}

fn assert_label_finite(label: &RichTableLabelBox) {
    assert!(label.x.is_finite() && label.baseline.is_finite() && label.font_size.is_finite());
}

fn assert_decoration_finite(decoration: &Decoration) {
    if let Decoration::Image { width, height, .. } = decoration {
        assert!(*width > 0 && *height > 0 && *width <= 20_000 && *height <= 20_000);
    }
}

fn assert_inline_image_positive(image: &InlineImage) {
    assert!(image.width > 0 && image.height > 0);
    assert!(image.width <= 20_000 && image.height <= 20_000);
}

fn pdf_with_text(path: &Path, pages: usize) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for page in 1..=pages {
        let ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new("Td", vec![50.into(), 700.into()]),
            Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {page} has readable words and a second line of text."
                ))],
            ),
            Operation::new("ET", vec![]),
        ];
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn write_encrypted_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    let encrypt_id = doc.add_object(dictionary! {
        "Filter" => "Standard",
        "V" => 1,
        "R" => 2,
        "O" => Object::String(b"0123456789abcdef".to_vec(), StringFormat::Literal),
        "U" => Object::String(b"0123456789abcdef".to_vec(), StringFormat::Literal),
        "P" => -4,
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Encrypt", encrypt_id);
    doc.save(path).unwrap();
}

fn write_zero_page_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn write_cyclic_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![pages_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn write_extreme_page_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![
            Object::Real(-1.0e9),
            Object::Real(-1.0e9),
            Object::Real(1.0e9),
            Object::Real(1.0e9),
        ],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn write_utf16_xml(bytes: &mut Vec<u8>, xml: &str) {
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
}

fn xorshift(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

#[test]
fn hostile_book_files_stay_bounded_and_fast() {
    let _serial = SERIAL.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixtures = root.join("fixtures");
    fs::create_dir(&fixtures).unwrap();

    // --- EPUB truncation at many offsets ---------------------------------
    let base_epub = fixtures.join("base.epub");
    let chapter = format!(
        "<html><body><h1>Title</h1><p>{}</p><p>Second paragraph &amp; text.</p></body></html>",
        "words in the chapter ".repeat(40)
    );
    simple_epub(&base_epub, chapter.as_bytes());
    let epub_bytes = fs::read(&base_epub).unwrap();
    let len = epub_bytes.len();
    let offsets: Vec<usize> = [
        0,
        1,
        2,
        3,
        4,
        7,
        15,
        31,
        63,
        127,
        len / 8,
        len / 4,
        len / 3,
        len / 2,
        len * 2 / 3,
        len * 3 / 4,
        len.saturating_sub(32),
        len.saturating_sub(16),
        len.saturating_sub(8),
        len.saturating_sub(4),
        len.saturating_sub(1),
    ]
    .into_iter()
    .filter(|&cut| cut < len)
    .collect();
    let trunc_dir = fixtures.join("epub_trunc");
    fs::create_dir(&trunc_dir).unwrap();
    let trunc_files: Vec<_> = offsets
        .iter()
        .enumerate()
        .map(|(i, &cut)| {
            let path = trunc_dir.join(format!("t{i}.epub"));
            fs::write(&path, &epub_bytes[..cut]).unwrap();
            path
        })
        .collect();
    run_case("epub truncation", 2000, 16 * MB, || {
        for path in &trunc_files {
            let _ = BookDocument::open(path);
            let _ = ruelle_core::reader::extract_epub_cover(path);
        }
    });

    // --- EPUB random byte changes (fixed seed) ---------------------------
    let mutation_dir = fixtures.join("epub_mut");
    fs::create_dir(&mutation_dir).unwrap();
    let mut state = 0xA5A5_1234u32;
    let mutation_files: Vec<_> = (0..40)
        .map(|case| {
            let mut bytes = epub_bytes.clone();
            for _ in 0..8 {
                let value = xorshift(&mut state);
                let index = (value as usize) % bytes.len();
                bytes[index] ^= (value >> 8) as u8;
            }
            let path = mutation_dir.join(format!("m{case}.epub"));
            fs::write(&path, &bytes).unwrap();
            path
        })
        .collect();
    run_case("epub random byte changes", 2000, 16 * MB, || {
        for path in &mutation_files {
            let _ = BookDocument::open(path);
            let _ = ruelle_core::reader::extract_epub_cover(path);
        }
    });

    // --- Zip entry with a false uncompressed size ------------------------
    let cover_bomb = fixtures.join("false_cover_size.epub");
    write_epub_with_big_entry(&cover_bomb, "big.bin", 64);
    let mut cover_bytes = fs::read(&cover_bomb).unwrap();
    patch_zip_uncompressed_size(&mut cover_bytes, "big.bin", 100);
    fs::write(&cover_bomb, &cover_bytes).unwrap();
    run_case("zip false cover size", 3000, 24 * MB, || {
        let doc = BookDocument::open(&cover_bomb).unwrap();
        assert!(
            layout::load_image_bytes(&doc, "big.bin").is_none(),
            "a false-size entry must not decompress past the image cap"
        );
    });
    drop(cover_bytes);

    let chapter_bomb = fixtures.join("false_chapter_size.epub");
    write_epub_with_big_entry(&chapter_bomb, "ch1.xhtml", 20);
    let mut chapter_bytes = fs::read(&chapter_bomb).unwrap();
    patch_zip_uncompressed_size(&mut chapter_bytes, "ch1.xhtml", 10);
    fs::write(&chapter_bomb, &chapter_bytes).unwrap();
    drop(chapter_bytes);
    run_case("zip false chapter size", 3000, 40 * MB, || {
        assert!(BookDocument::open(&chapter_bomb).is_err());
    });

    // --- Path traversal entry and href names ------------------------------
    let traversal = fixtures.join("traversal.epub");
    write_zip(
        &traversal,
        &[
            ("META-INF/container.xml", br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#),
            ("content.opf", br#"<package><metadata><title>Traversal</title></metadata><manifest><item id="c1" href="../../ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#),
            ("ch1.xhtml", b"<html><body><p>Path normalized text.</p></body></html>"),
            ("../escape.xhtml", b"<html><body><p>Escaped text.</p></body></html>"),
            ("/abs.xhtml", b"<html><body><p>Absolute text.</p></body></html>"),
            ("..\\win.xhtml", b"<html><body><p>Backslash text.</p></body></html>"),
        ],
    );
    run_case("path traversal names", 1000, 16 * MB, || {
        let doc = BookDocument::open(&traversal).unwrap();
        assert_eq!(doc.chapters[0].paragraphs, ["Path normalized text."]);
    });

    // --- Missing / cyclic spine and nav entries ---------------------------
    let cyclic = fixtures.join("cyclic_nav.epub");
    write_zip(
        &cyclic,
        &[
            ("META-INF/container.xml", br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#),
            ("content.opf", br#"<package><metadata><title>Cyclic</title></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="loop" href="content.opf" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="missing"/><itemref idref="loop"/><itemref idref="c1"/><itemref idref="c1"/></spine></package>"#),
            ("nav.xhtml", br#"<html><body><nav epub:type="toc"><ol><li><a href="nav.xhtml#self">Self</a></li><li><a href="content.opf">Loop</a></li></ol></nav></body></html>"#),
            ("toc.ncx", br#"<ncx><navMap><navPoint><navLabel><text>Self</text></navLabel><content src="toc.ncx#self"/><navPoint><navLabel><text>Nested</text></navLabel><content src="nav.xhtml#self"/></navPoint></navPoint></navMap></ncx>"#),
            ("ch1.xhtml", b"<html><body><p>Readable after missing spine entries.</p></body></html>"),
        ],
    );
    run_case("cyclic spine and nav", 1000, 16 * MB, || {
        let doc = BookDocument::open(&cyclic).unwrap();
        assert!(!doc.chapters.is_empty());
        assert!(doc.chapters[0]
            .paragraphs
            .iter()
            .any(|p| p.contains("Readable after missing spine entries.")));
    });

    // --- XHTML nested thousands of levels deep ----------------------------
    let deep = fixtures.join("deep.epub");
    let mut deep_html = String::from("<html><body>");
    for _ in 0..10_000 {
        deep_html.push_str("<ul><li>");
    }
    deep_html.push_str("<p>Deep text here.</p>");
    for _ in 0..10_000 {
        deep_html.push_str("</li></ul>");
    }
    deep_html.push_str("</body></html>");
    simple_epub(&deep, deep_html.as_bytes());
    run_case("deeply nested xhtml", 3000, 40 * MB, || {
        let doc = BookDocument::open(&deep).unwrap();
        assert!(doc.chapters[0]
            .paragraphs
            .iter()
            .any(|p| p.contains("Deep text here.")));
        let pages = rich_paginate(&doc);
        assert!(!pages.is_empty());
    });

    // --- One 5 MB paragraph with no spaces --------------------------------
    let long_para = fixtures.join("long.epub");
    {
        let file = fs::File::create(&long_para).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
        )
        .unwrap();
        zip.start_file("content.opf", opts).unwrap();
        zip.write_all(br#"<package><metadata><title>Long</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#).unwrap();
        zip.start_file("ch1.xhtml", opts).unwrap();
        zip.write_all(b"<html><body><p>").unwrap();
        zip.write_all(&vec![b'a'; 5_000_000]).unwrap();
        zip.write_all(b"</p></body></html>").unwrap();
        zip.finish().unwrap();
    }
    run_case("five megabyte paragraph", 6000, 48 * MB, || {
        let doc = BookDocument::open(&long_para).unwrap();
        assert_eq!(doc.chapters[0].paragraphs[0].len(), 5_000_000);
        let typo = TypographySettings::default();
        let pages = Paginator::paginate(&doc, 1072, 1448, &typo);
        assert!(!pages.is_empty());
    });

    // --- 20,000 tiny paragraphs -------------------------------------------
    let many = fixtures.join("many.epub");
    let mut many_html = String::from("<html><body>");
    for i in 0..20_000 {
        many_html.push_str(&format!("<p>p{i} x y z.</p>"));
    }
    many_html.push_str("</body></html>");
    simple_epub(&many, many_html.as_bytes());
    run_case("twenty thousand paragraphs", 3000, 48 * MB, || {
        let doc = BookDocument::open(&many).unwrap();
        assert_eq!(doc.chapters[0].paragraphs.len(), 20_000);
        let pages = rich_paginate(&doc);
        assert!(!pages.is_empty());
    });

    // --- Tables with rowspan/colspan 1,000,000 ----------------------------
    let table = fixtures.join("tables.epub");
    let mut table_html = String::from(
        "<html><body><table><tr><td colspan=\"1000000\" rowspan=\"1000000\">Single cell text</td></tr></table><table><tr>",
    );
    for i in 0..4_000 {
        table_html.push_str(&format!(
            "<td colspan=\"1000000\" rowspan=\"1000000\">c{i}</td>"
        ));
    }
    table_html.push_str("</tr></table></body></html>");
    simple_epub(&table, table_html.as_bytes());
    run_case("extreme table spans", 2500, 32 * MB, || {
        let doc = BookDocument::open(&table).unwrap();
        assert!(doc.chapters[0]
            .paragraphs
            .iter()
            .any(|p| p.contains("Single cell text")));
        let pages = rich_paginate(&doc);
        assert!(!pages.is_empty());
    });

    // --- Broken UTF-8, UTF-16 and unknown entities ------------------------
    let bad_utf8 = fixtures.join("bad_utf8.epub");
    write_zip(
        &bad_utf8,
        &[
            ("META-INF/container.xml", br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#),
            ("content.opf", br#"<package><metadata><title>Bad UTF8</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#),
            ("ch1.xhtml", b"<html><body><p>\xff\xfe broken &unknown; &#x110000; text</p></body></html>"),
        ],
    );
    let utf16_container = fixtures.join("utf16_container.epub");
    {
        let mut container = Vec::new();
        write_utf16_xml(
            &mut container,
            r#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
        );
        let mut opf = Vec::new();
        write_utf16_xml(
            &mut opf,
            r#"<?xml version="1.0"?><package><metadata><title>T</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
        );
        write_zip(
            &utf16_container,
            &[
                ("META-INF/container.xml", &container),
                ("content.opf", &opf),
                ("ch1.xhtml", b"<html><body><p>Text.</p></body></html>"),
            ],
        );
    }
    let utf16_chapter = fixtures.join("utf16_chapter.epub");
    {
        let mut chapter = Vec::new();
        write_utf16_xml(
            &mut chapter,
            r#"<html><body><p>UTF-16 chapter text.</p></body></html>"#,
        );
        write_zip(
            &utf16_chapter,
            &[
                ("META-INF/container.xml", br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#),
                ("content.opf", br#"<package><metadata><title>UTF16</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#),
                ("ch1.xhtml", &chapter),
            ],
        );
    }
    let entities = fixtures.join("entities.epub");
    simple_epub(
        &entities,
        b"<html><body><p>Keep &amp; &nbsp; &unknown; &#99999999; text.</p></body></html>",
    );
    run_case("broken encodings and entities", 2000, 24 * MB, || {
        let text = |path: &Path| {
            BookDocument::open(path).unwrap().chapters[0]
                .paragraphs
                .join(" ")
        };
        assert!(text(&bad_utf8).contains("broken"));
        assert_eq!(text(&utf16_container), "Text.");
        assert_eq!(text(&utf16_chapter), "UTF-16 chapter text.");
        let entities = BookDocument::open(&entities).unwrap();
        let text = entities.chapters[0].paragraphs.join(" ");
        assert!(text.contains("Keep") && text.contains("text."), "{text}");
    });

    // --- CSS with extreme or NaN-like sizes -------------------------------
    let css = fixtures.join("css.epub");
    simple_epub(
        &css,
        br#"<html><body>
<p style="font-size:NaNem;margin-left:NaNem;margin-right:infem;margin-top:1e30em;margin-bottom:-1e30em;text-indent:infem">Hello world this is a paragraph with several words to wrap.</p>
<p style="font-size:1e30em;margin-left:1e30em;margin-right:-1e30em;text-indent:-1e30em;padding-left:9999999999999999999999999em">Second paragraph text follows here.</p>
</body></html>"#,
    );
    run_case("extreme css sizes", 2000, 16 * MB, || {
        let doc = BookDocument::open(&css).unwrap();
        let rich = layout::rich_document(&doc).unwrap();
        for paragraph in &rich.chapters[0].paragraphs {
            let b = &paragraph.block;
            assert!(b.font_scale.is_finite());
            assert!(b.indent_left_em.is_finite() && b.indent_right_em.is_finite());
            assert!(b.indent_first_em.is_finite());
            assert!(b.space_before_em.is_finite() && b.space_after_em.is_finite());
            for decoration in paragraph.before() {
                assert_decoration_finite(decoration);
            }
            for image in paragraph.inline_images() {
                assert_inline_image_positive(image);
            }
        }
        let pages = rich_paginate(&doc);
        for page in &pages {
            for unit in &page.units {
                match unit {
                    RichUnit::Line(line) => assert_line_box_finite(line),
                    RichUnit::Image(image) => assert_image_box_finite(image),
                    RichUnit::InlineImage(image) => assert_inline_image_finite(image),
                    RichUnit::Rule(rule) => assert_rule_box_finite(rule),
                    RichUnit::TableLabel(label) => assert_label_finite(label),
                }
            }
        }
    });

    // --- Huge metadata title, malformed SVG and cover extraction ----------
    let cover_case = fixtures.join("huge_metadata_cover.epub");
    {
        let huge_title = "T".repeat(1_000_000);
        let opf = format!(
            r#"<package><metadata><title>{huge_title}</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="cover" href="cover.svg" media-type="image/svg+xml" properties="cover-image"/></manifest><spine><itemref idref="c1"/></spine></package>"#
        );
        write_zip(
            &cover_case,
            &[
                ("META-INF/container.xml", br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#),
                ("content.opf", opf.as_bytes()),
                ("ch1.xhtml", b"<html><body><p>Text with <img src=\"cover.svg\" width=\"1e30\" height=\"1e30\"/></p></body></html>"),
                ("cover.svg", br##"<svg viewBox="0 0" width="100" height="100"><use href="#self"/><image href="cover.svg"/></svg>"##),
            ],
        );
    }
    run_case("huge metadata and svg cover", 2000, 24 * MB, || {
        let doc = BookDocument::open(&cover_case).unwrap();
        assert!(doc.title.len() <= 1024);
        assert_eq!(doc.chapters.len(), 1);
        let rich = layout::rich_document(&doc).unwrap();
        for image in rich.chapters[0].paragraphs[0].inline_images() {
            assert_inline_image_positive(image);
        }
        let pages = rich_paginate(&doc);
        assert!(!pages.is_empty());
        assert!(ruelle_core::reader::extract_epub_cover(&cover_case).is_some());
    });

    // --- Empty files ------------------------------------------------------
    let empty_epub = fixtures.join("empty.epub");
    let empty_pdf = fixtures.join("empty.pdf");
    fs::write(&empty_epub, b"").unwrap();
    fs::write(&empty_pdf, b"").unwrap();
    run_case("empty files", 1000, 8 * MB, || {
        assert!(BookDocument::open(&empty_epub).is_err());
        assert!(ruelle_core::reader::extract_epub_cover(&empty_epub).is_none());
        assert!(BookDocument::open(&empty_pdf).is_err());
    });

    // --- PDF truncations at many offsets and random byte changes ----------
    let base_pdf = fixtures.join("base.pdf");
    pdf_with_text(&base_pdf, 2);
    let pdf_bytes = fs::read(&base_pdf).unwrap();
    let plen = pdf_bytes.len();
    let pdf_offsets: Vec<usize> = [
        0,
        1,
        5,
        9,
        16,
        32,
        64,
        128,
        256,
        plen / 8,
        plen / 4,
        plen / 3,
        plen / 2,
        plen * 2 / 3,
        plen * 3 / 4,
        plen.saturating_sub(32),
        plen.saturating_sub(16),
        plen.saturating_sub(8),
        plen.saturating_sub(4),
        plen.saturating_sub(1),
    ]
    .into_iter()
    .filter(|&cut| cut < plen)
    .collect();
    let pdf_trunc_dir = fixtures.join("pdf_trunc");
    fs::create_dir(&pdf_trunc_dir).unwrap();
    let pdf_trunc_files: Vec<_> = pdf_offsets
        .iter()
        .enumerate()
        .map(|(i, &cut)| {
            let path = pdf_trunc_dir.join(format!("t{i}.pdf"));
            fs::write(&path, &pdf_bytes[..cut]).unwrap();
            path
        })
        .collect();
    let pdf_mut_dir = fixtures.join("pdf_mut");
    fs::create_dir(&pdf_mut_dir).unwrap();
    let mut state = 0x5EED_9876u32;
    let pdf_mutation_files: Vec<_> = (0..30)
        .map(|case| {
            let mut bytes = pdf_bytes.clone();
            for _ in 0..6 {
                let value = xorshift(&mut state);
                let index = (value as usize) % bytes.len();
                bytes[index] ^= (value >> 8) as u8;
            }
            let path = pdf_mut_dir.join(format!("m{case}.pdf"));
            fs::write(&path, &bytes).unwrap();
            path
        })
        .collect();
    run_case("pdf truncation and mutations", 3000, 40 * MB, || {
        for path in pdf_trunc_files.iter().chain(pdf_mutation_files.iter()) {
            let _ = BookDocument::open(path);
            let _ = PdfBook::open(path);
        }
    });

    // --- Encrypted, zero-page, cyclic and extreme-size PDFs ----------------
    let encrypted = fixtures.join("encrypted.pdf");
    write_encrypted_pdf(&encrypted);
    let zero_pages = fixtures.join("zero.pdf");
    write_zero_page_pdf(&zero_pages);
    let cyclic_pdf = fixtures.join("cyclic.pdf");
    write_cyclic_pdf(&cyclic_pdf);
    let extreme_pdf = fixtures.join("extreme.pdf");
    write_extreme_page_pdf(&extreme_pdf);
    run_case("special pdf structures", 2000, 32 * MB, || {
        let _ = BookDocument::open(&encrypted);
        let _ = PdfBook::open(&encrypted);
        let zero = BookDocument::open(&zero_pages).unwrap();
        assert_eq!(zero.chapters.len(), 1);
        let _ = PdfBook::open(&zero_pages);
        let _ = BookDocument::open(&cyclic_pdf);
        let _ = PdfBook::open(&cyclic_pdf);
        let extreme = BookDocument::open(&extreme_pdf).unwrap();
        assert!(!extreme.chapters.is_empty());
        let pdf = PdfBook::open(&extreme_pdf).unwrap();
        assert!(pdf.page_size(0).is_none());
    });
}

#[test]
#[ignore = "longer randomized damage run"]
fn long_random_book_damage_stays_safe() {
    let _serial = SERIAL.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let epub = root.join("base.epub");
    let chapter = format!(
        "<html><body><h1>Title</h1><p>{}</p></body></html>",
        "words in this chapter ".repeat(60)
    );
    simple_epub(&epub, chapter.as_bytes());
    let epub_bytes = fs::read(&epub).unwrap();
    let pdf = root.join("base.pdf");
    pdf_with_text(&pdf, 2);
    let pdf_bytes = fs::read(&pdf).unwrap();

    let mut state = 0xDEAD_BEEF_u32;
    let start = Instant::now();
    for case in 0..300 {
        let mut bytes = epub_bytes.clone();
        for _ in 0..12 {
            let value = xorshift(&mut state);
            let index = (value as usize) % bytes.len();
            bytes[index] ^= (value >> 8) as u8;
        }
        let path = root.join(format!("e{case}.epub"));
        fs::write(&path, &bytes).unwrap();
        let _ = BookDocument::open(&path);
        let _ = ruelle_core::reader::extract_epub_cover(&path);

        let mut bytes = pdf_bytes.clone();
        for _ in 0..12 {
            let value = xorshift(&mut state);
            let index = (value as usize) % bytes.len();
            bytes[index] ^= (value >> 8) as u8;
        }
        let path = root.join(format!("p{case}.pdf"));
        fs::write(&path, &bytes).unwrap();
        let _ = BookDocument::open(&path);
        let _ = PdfBook::open(&path);
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "random damage run took too long"
        );
    }
}
