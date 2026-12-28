//! Real-world EPUB reading-quality fixtures: rich markup, media, languages,
//! malformed input and saved-position compatibility.

use ruelle_core::reader::BookDocument;
use std::io::Write;
use std::path::Path;

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in bytes {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_in = Vec::with_capacity(4 + data.len());
    crc_in.extend_from_slice(kind);
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
}

pub fn rgb_png(width: u32, height: u32, seed: u32) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            raw.push(((x * 255 / width + seed * 37) & 0xff) as u8);
            raw.push(((y * 255 / height + seed * 17) & 0xff) as u8);
            raw.push((((x + y) * 255 / (width + height) + seed * 53) & 0xff) as u8);
        }
    }
    let mut z = vec![0x78, 0x01];
    let mut rest = raw.as_slice();
    while !rest.is_empty() {
        let take = rest.len().min(65535);
        let last = take == rest.len();
        z.push(if last { 1 } else { 0 });
        z.extend_from_slice(&(take as u16).to_le_bytes());
        z.extend_from_slice(&(!(take as u16)).to_le_bytes());
        z.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &z);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

pub fn rgb_jpeg(width: u16, height: u16, seed: u8) -> Vec<u8> {
    let mut data = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            data.push(((x as u32 * 255 / width as u32 + seed as u32 * 41) & 0xff) as u8);
            data.push(((y as u32 * 255 / height as u32 + seed as u32 * 23) & 0xff) as u8);
            data.push(
                (((x as u32 + y as u32) * 255 / (width as u32 + height as u32) + seed as u32 * 61)
                    & 0xff) as u8,
            );
        }
    }
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 82)
        .encode(&data, width, height, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    out
}

pub const SVG_COVER: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="600" height="900" viewBox="0 0 600 900">
  <rect x="0" y="0" width="600" height="900" fill="#2f4858"/>
  <rect x="48" y="70" width="504" height="760" fill="none" stroke="#f6f1e7" stroke-width="4"/>
  <circle cx="300" cy="330" r="120" fill="#f6f1e7"/>
  <polygon points="300,250 370,420 230,420" fill="#2f4858"/>
  <text x="300" y="600" font-family="serif" font-size="52" text-anchor="middle" fill="#f6f1e7">Reading</text>
  <text x="300" y="670" font-family="serif" font-size="32" text-anchor="middle" fill="#f6f1e7">Quality</text>
</svg>"##;

pub fn rich_fixture_epub(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#)
        .unwrap();

    let chapters = rich_chapters();
    let mut manifest = String::from(
        r#"<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cover-image" href="images/cover.svg" media-type="image/svg+xml" properties="cover-image"/>
    <item id="inline-png" href="images/inline.png" media-type="image/png"/>
    <item id="plate-png" href="images/plate.png" media-type="image/png"/>
    <item id="plate-jpg" href="images/plate.jpg" media-type="image/jpeg"/>"#,
    );
    let mut spine = String::new();
    let mut ncx = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>"#,
    );
    for (i, (title, _, _)) in chapters.iter().enumerate() {
        manifest.push_str(&format!(
            r#"<item id="c{i}" href="ch{i}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="c{i}"/>"#));
        ncx.push_str(&format!(
            r#"<navPoint id="p{i}"><navLabel><text>{}</text></navLabel><content src="ch{i}.xhtml"/></navPoint>"#,
            xml_escape(title)
        ));
    }
    let opf = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="uid">urn:uuid:fixture-rich</dc:identifier>
    <dc:title>The Reading Room</dc:title>
    <dc:creator>Quality Tester</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>{manifest}</manifest>
  <spine toc="ncx">{spine}</spine>
</package>"#
    );
    z.start_file("OEBPS/content.opf", opts).unwrap();
    z.write_all(opf.as_bytes()).unwrap();
    ncx.push_str("</navMap></ncx>");
    z.start_file("OEBPS/toc.ncx", opts).unwrap();
    z.write_all(ncx.as_bytes()).unwrap();

    z.start_file("OEBPS/images/cover.svg", opts).unwrap();
    z.write_all(SVG_COVER.as_bytes()).unwrap();
    z.start_file("OEBPS/images/inline.png", opts).unwrap();
    z.write_all(&rgb_png(96, 96, 7)).unwrap();
    z.start_file("OEBPS/images/plate.png", opts).unwrap();
    z.write_all(&rgb_png(480, 720, 3)).unwrap();
    z.start_file("OEBPS/images/plate.jpg", opts).unwrap();
    z.write_all(&rgb_jpeg(480, 720, 9)).unwrap();

    for (i, (_, lang, body)) in chapters.iter().enumerate() {
        let xhtml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" xml:lang="{lang}" lang="{lang}">
<head><title>The Reading Room</title><style>p.right {{ text-align: right; }}</style></head>
<body>{body}</body></html>"#
        );
        z.start_file(format!("OEBPS/ch{i}.xhtml"), opts).unwrap();
        z.write_all(xhtml.as_bytes()).unwrap();
    }
    z.finish().unwrap();
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn long_paragraph(target_bytes: usize) -> String {
    let sentence = "In the quiet reading room the lamp stays on while sentences gather and turn like weather over the harbor. ";
    let mut out = String::with_capacity(target_bytes + sentence.len());
    while out.len() < target_bytes {
        out.push_str(sentence);
    }
    out
}

fn rich_chapters() -> Vec<(&'static str, &'static str, String)> {
    let ch0 = r##"
<h1 class="chapter-title">The Reading Room</h1>
<h2>A Subheading With <em>Italic</em> Words</h2>
<p>This is ordinary body text with <strong>bold words</strong>, <em>italic words</em>, <strong><em>both at once</em></strong>, and <span class="smallcaps">small caps</span> for emphasis. H<sub>2</sub>O and E = mc<sup>2</sup> need proper subscripts and superscripts.<a epub:type="noteref" href="#note1">1</a> A footnote marker sits here.</p>
<blockquote><p>A block quotation keeps its own indented voice and must not lose the words at either side of its margin.</p></blockquote>
<ul>
  <li>First unordered item with a few words</li>
  <li>Second unordered item
    <ul><li>Nested child item stays indented</li></ul>
  </li>
</ul>
<ol>
  <li>First ordered step</li>
  <li>Second ordered step</li>
  <li>Third ordered step</li>
</ol>
<div class="poem">
<p class="verse">Line one of the poem<br/>Line two of the poem<br/>Line three ends the poem</p>
</div>
<table>
  <tr><th>Name</th><th>Value</th><th>Note</th></tr>
  <tr><td>Alpha</td><td>12.5</td><td>First row</td></tr>
  <tr><td>Beta</td><td>7</td><td>Second row</td></tr>
</table>
<p class="right">Yours sincerely, right aligned.</p>
<hr/>
<p>After the section break comes a paragraph with a soft&shy;hyphen and a raw soft hyRAW_SHYphen plus a non&nbsp;breaking space and 10&nbsp;km to measure. Ligatures like ﬁ, ﬂ and ﬃ stay visible.</p>
<p>An inline picture <img src="images/inline.png" alt="inline square"/> appears in this paragraph before the final words.</p>
<p><img src="images/plate.png" alt="full page plate"/></p>
<p>A paragraph after the PNG plate keeps the reading order intact.</p>
<p><img src="images/plate.jpg" alt="jpeg plate"/></p>
<pre><code>fn main() {
    println!("hello code block");
}</code></pre>
<p>Code above and <code>inline_code()</code> inside a sentence.</p>
<p id="note1">1. A footnote body continues at the end of the chapter without vanishing.</p>
<div class="section-break">* * *</div>
"##.replace("RAW_SHY", "\u{ad}");
    let words_sv = "Den långa höstkvällen hade redan lagt sitt mörker över den lilla hamnen och de trötta fiskarna samtalade om väderleksprognoser och oöverkomliga svårigheter medan måsarna kretsade över den kalla vattenytan. ";
    let ch1 = format!("<h1>Höstkväll</h1><p>{}</p>", words_sv.repeat(3));
    let words_de = "Die außerordentliche Freundschaft zwischen den beiden Nachbarinnen begann an einem regnerischen Donnerstagnachmittag in der überfüllten Stadtbibliothek und dauerte viele Jahrzehnte. ";
    let ch2 = format!("<h1>Freundschaft</h1><p>{}</p>", words_de.repeat(3));
    let words_fr = "L’extraordinaire aventure commença un jeudi après-midi pluvieux dans la bibliothèque municipale où les lecteurs échangeaient des histoires merveilleuses et passionnantes. ";
    let ch3 = format!("<h1>Aventure</h1><p>{}</p>", words_fr.repeat(3));
    let words_el = "Η εξαιρετική περιπέτεια ξεκίνησε ένα βροχερό απόγευμα στη δημοτική βιβλιοθήκη όπου οι αναγνώστες συζητούσαν για τα βιβλία και τις ιστορίες τους. ";
    let ch4 = format!("<h1>Περιπέτεια</h1><p>{}</p>", words_el.repeat(3));
    let long = long_paragraph(200_000);
    let long_word = "Pneumonoultramicroscopicsilicovolcanoconiosis".repeat(4);
    let ch5 = format!(
        "<h1>Long Passage</h1><p>{long}</p><p>A very long word: <span>{long_word}</span> ends here.</p><p>Final short paragraph.</p>"
    );
    vec![
        ("The Reading Room", "en", ch0.to_string()),
        ("Höstkväll", "sv", ch1),
        ("Freundschaft", "de", ch2),
        ("Aventure", "fr", ch3),
        ("Περιπέτεια", "el", ch4),
        ("Long Passage", "en", ch5),
    ]
}

#[test]
fn write_fixture_when_requested() {
    if let Ok(path) = std::env::var("RUELLE_WRITE_FIXTURE") {
        rich_fixture_epub(Path::new(&path));
    }
}

#[test]
fn rich_fixture_open_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let doc = BookDocument::open(&path).unwrap();
    assert_eq!(doc.title, "The Reading Room");
    assert!(doc.chapters.len() >= 6, "{}", doc.chapters.len());
}

// ---------------------------------------------------------------------------
// Reading-quality fixtures and layout tests
// ---------------------------------------------------------------------------

use ruelle_core::layout::{
    self, Align, BlockKind, FontFace, GlyphMeasure, InlineStyle, LaidItem, RichLayoutRequest,
    RichParagraph,
};
use ruelle_core::reader::{
    Layout, LineMeasure, PageFrame, Paginator, Typeface, TypographySettings,
};
use ruelle_core::store::{NewAnnotation, RuelleStore, StoredBook, StoredProgress};
use ruelle_core::AppState;
use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};
use std::sync::Arc;

fn html_fixture(path: &Path, opf_extras: &str, nav: Option<&str>, spine: &str, chapter: &str) {
    let file = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    let nav_item = if nav.is_some() {
        r#"<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>"#
    } else {
        ""
    };
    let opf = format!(
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Nav Test</dc:title><dc:language>en</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="img" href="cover.png" media-type="image/png"/>{nav_item}{opf_extras}</manifest><spine>{spine}</spine></package>"#
    );
    z.start_file("OEBPS/content.opf", opts).unwrap();
    z.write_all(opf.as_bytes()).unwrap();
    if let Some(nav_xml) = nav {
        z.start_file("OEBPS/nav.xhtml", opts).unwrap();
        z.write_all(nav_xml.as_bytes()).unwrap();
    }
    z.start_file("OEBPS/ch1.xhtml", opts).unwrap();
    z.write_all(chapter.as_bytes()).unwrap();
    z.start_file("OEBPS/ch2.xhtml", opts).unwrap();
    z.write_all(
        r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Second</h1><p>Second chapter words.</p></body></html>"#.as_bytes(),
    )
    .unwrap();
    z.start_file("OEBPS/cover.png", opts).unwrap();
    z.write_all(&rgb_png(8, 8, 1)).unwrap();
    z.finish().unwrap();
}

#[test]
fn rich_fixture_keeps_text_structure_and_media_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let doc = BookDocument::open(&path).unwrap();
    let all: String = doc
        .chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    for phrase in [
        "The Reading Room",
        "A Subheading With Italic Words",
        "bold words, italic words, both at once",
        "H2O and E = mc2",
        "A block quotation keeps its own indented voice",
        "First unordered item with a few words",
        "Nested child item stays indented",
        "First ordered step",
        "Line one of the poem",
        "Line three ends the poem",
        "Name Value Note",
        "Alpha 12.5 First row",
        "Yours sincerely, right aligned.",
        "softhyphen and a raw soft hy",
        "10 km to measure",
        "Ligatures like ﬁ, ﬂ and ﬃ stay visible",
        "An inline picture appears in this paragraph",
        "A paragraph after the PNG plate keeps the reading order intact.",
        "fn main() { println!(\"hello code block\"); }",
        "Code above and inline_code() inside a sentence.",
        "1. A footnote body continues at the end of the chapter without vanishing.",
        "Den långa höstkvällen",
        "Die außerordentliche Freundschaft",
        "L’extraordinaire aventure",
        "Η εξαιρετική περιπέτεια",
        "Final short paragraph.",
    ] {
        assert!(all.contains(phrase), "missing phrase: {phrase}");
    }
    // No word is doubled and every content word survives.
    assert_eq!(all.matches("The Reading Room").count(), 1);
    assert_eq!(all.matches("Final short paragraph.").count(), 1);
    assert_eq!(all.matches("A paragraph after the PNG plate").count(), 1);
    assert!(all.contains("H2O"));
    assert!(all.contains('\u{ad}'));
    let paragraph = doc
        .chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .find(|p| p.contains("This is ordinary body text"))
        .unwrap();
    assert!(paragraph.contains("bold words, italic words"));
    assert!(!paragraph.contains("words ,"));
    assert!(!paragraph.contains("H 2 O"));

    let rich = layout::rich_document(&doc).expect("rich metadata registered");
    assert_eq!(rich.chapters.len(), doc.chapters.len());
    assert_eq!(
        rich.chapter_language(0),
        Some(ruelle_core::hyphenation::Language::English)
    );
    assert_eq!(
        rich.chapter_language(1),
        Some(ruelle_core::hyphenation::Language::Swedish)
    );
    assert_eq!(
        rich.chapter_language(2),
        Some(ruelle_core::hyphenation::Language::German)
    );
    assert_eq!(
        rich.chapter_language(3),
        Some(ruelle_core::hyphenation::Language::French)
    );
    assert_eq!(
        rich.chapter_language(4),
        Some(ruelle_core::hyphenation::Language::Greek)
    );
    assert_eq!(
        rich.images.get("OEBPS/images/plate.png").copied(),
        Some((480, 720))
    );
    assert_eq!(
        rich.images.get("OEBPS/images/plate.jpg").copied(),
        Some((480, 720))
    );
    assert_eq!(
        rich.images.get("OEBPS/images/inline.png").copied(),
        Some((96, 96))
    );

    let ch = &rich.chapters[0];
    let heading = ch
        .paragraphs
        .iter()
        .find(|p| matches!(p.block.kind, BlockKind::Heading(1)))
        .expect("h1 block");
    assert!(heading.block.font_scale > 1.2);
    assert!(heading.block.keep_with_next());
    let body = ch
        .paragraphs
        .iter()
        .find(|p| p.block.kind == BlockKind::Body && p.extra.is_some())
        .unwrap();
    let styles: Vec<u16> = body.spans().iter().map(|s| s.style.bits()).collect();
    assert!(styles.contains(&InlineStyle::BOLD.bits()));
    assert!(styles.contains(&InlineStyle::ITALIC.bits()));
    assert!(styles.contains(&InlineStyle::SMALL_CAPS.bits()));
    assert!(styles.contains(&InlineStyle::SUPERSCRIPT.bits()));
    assert!(styles.contains(&InlineStyle::SUBSCRIPT.bits()));
    assert!(ch
        .paragraphs
        .iter()
        .any(|p| p.block.kind == BlockKind::Quote));
    assert!(ch
        .paragraphs
        .iter()
        .any(|p| matches!(p.block.kind, BlockKind::ListItem { ordered: true, .. })));
    assert!(ch.paragraphs.iter().any(|p| matches!(
        p.block.kind,
        BlockKind::ListItem {
            ordered: false,
            depth: 1,
            ..
        }
    )));
    assert!(ch
        .paragraphs
        .iter()
        .any(|p| p.block.kind == BlockKind::Verse));
    assert!(ch
        .paragraphs
        .iter()
        .any(|p| matches!(p.block.kind, BlockKind::TableRow { header: true })));
    assert!(ch.paragraphs.iter().any(|p| p.block.kind == BlockKind::Pre));
    assert!(ch.paragraphs.iter().any(|p| p.block.align == Align::Right));
    assert!(ch.paragraphs.iter().any(|p| p.block.align == Align::Center));
    assert!(ch.paragraphs.iter().any(|p| !p.nbsp().is_empty()));
    assert!(ch.paragraphs.iter().any(|p| !p.soft_breaks().is_empty()));
    assert!(ch.paragraphs.iter().any(|p| !p.forced_breaks().is_empty()));
    assert!(ch.paragraphs.iter().any(|p| !p.inline_images().is_empty()));
    assert!(ch.paragraphs.iter().any(|p| p
        .before()
        .iter()
        .any(|d| matches!(d, layout::Decoration::Image { .. }))));
}

#[test]
fn noteref_links_resolve_to_the_note_paragraph_and_keep_their_text_span() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let doc = BookDocument::open(&path).unwrap();
    let rich = layout::rich_document(&doc).expect("rich metadata");
    let body_idx = doc.chapters[0]
        .paragraphs
        .iter()
        .position(|p| p.contains("A footnote marker sits here"))
        .expect("paragraph with noteref");
    let links = rich.chapters[0].paragraphs[body_idx].links();
    assert_eq!(links.len(), 1);
    let chars: Vec<char> = doc.chapters[0].paragraphs[body_idx].chars().collect();
    let text: String = chars[links[0].start as usize..links[0].end as usize]
        .iter()
        .collect();
    assert_eq!(text, "1");
    let note_idx = doc.chapters[0]
        .paragraphs
        .iter()
        .position(|p| p.starts_with("1. A footnote body"))
        .expect("note paragraph");
    assert_eq!(
        links[0].target,
        Some(layout::LinkTarget {
            chapter_index: 0,
            paragraph_index: note_idx,
            char_offset: 0,
        })
    );
}

fn write_link_fixture(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    z.start_file("OEBPS/content.opf", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Links</dc:title><dc:language>en</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="notes" href="notes.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/><itemref idref="notes"/></spine></package>"#).unwrap();
    z.start_file("OEBPS/ch1.xhtml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><p>First sentence with a<a id="ref-1" class="noteref" href="notes.xhtml#note-1"><sup>*</sup></a> note and <a href="https://example.com">web</a>.</p></body></html>"#).unwrap();
    z.start_file("OEBPS/notes.xhtml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Notes</h1><p id="note-1">The note text. <a href="ch1.xhtml#ref-1">Back</a></p></body></html>"#).unwrap();
    z.finish().unwrap();
}

#[test]
fn cross_chapter_links_and_backrefs_resolve_and_external_links_stay_inert() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.epub");
    write_link_fixture(&path);
    let doc = BookDocument::open(&path).unwrap();
    let rich = layout::rich_document(&doc).expect("rich metadata");
    assert_eq!(doc.chapters.len(), 2);
    let body = &rich.chapters[0].paragraphs[0];
    let links = body.links();
    assert_eq!(links.len(), 2);
    assert_eq!(links[1].target, None, "external links are not tappable");
    let chars: Vec<char> = doc.chapters[0].paragraphs[0].chars().collect();
    let text: String = chars[links[0].start as usize..links[0].end as usize]
        .iter()
        .collect();
    assert_eq!(text, "*");
    assert_eq!(
        links[0].target,
        Some(layout::LinkTarget {
            chapter_index: 1,
            paragraph_index: 1,
            char_offset: 0,
        })
    );
    let note_links = rich.chapters[1].paragraphs[1].links();
    assert_eq!(note_links.len(), 1);
    assert_eq!(
        note_links[0].target,
        Some(layout::LinkTarget {
            chapter_index: 0,
            paragraph_index: 0,
            char_offset: links[0].start as usize,
        })
    );
}

struct FixedGlyphMeasure;

impl GlyphMeasure for FixedGlyphMeasure {
    fn measure(&mut self, text: &str, face: FontFace, size: f32) -> f32 {
        let factor = match face {
            FontFace::Serif => 0.50,
            FontFace::SerifItalic => 0.51,
            FontFace::SerifBold => 0.52,
            FontFace::Sans => 0.52,
            FontFace::SansBold => 0.56,
            FontFace::Mono => 0.60,
            FontFace::Libron => 0.49,
            FontFace::LibronItalic => 0.50,
            FontFace::LibronBold => 0.53,
            FontFace::LibronBoldItalic => 0.54,
        };
        text.chars()
            .map(|c| if c == ' ' { size * 0.30 } else { size * factor })
            .sum()
    }
}

struct TestMeasure;

impl TestMeasure {
    fn wrap_fixed(text: &str, font_px: f32, max_w: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current = String::new();
        let mut width = 0.0f32;
        let mut m = FixedGlyphMeasure;
        let space = m.measure(" ", FontFace::Serif, font_px);
        for word in text.split_whitespace() {
            let ww = m.measure(word, FontFace::Serif, font_px);
            if !current.is_empty() && width + space + ww > max_w {
                lines.push(std::mem::take(&mut current));
                width = 0.0;
            }
            if ww > max_w {
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    width = 0.0;
                }
                let mut piece = String::new();
                let mut pw = 0.0;
                for ch in word.chars() {
                    let cw = m.measure(&ch.to_string(), FontFace::Serif, font_px);
                    if !piece.is_empty() && pw + cw > max_w {
                        lines.push(std::mem::take(&mut piece));
                        pw = 0.0;
                    }
                    piece.push(ch);
                    pw += cw;
                }
                if !piece.is_empty() {
                    current = piece;
                    width = pw;
                }
                continue;
            }
            if !current.is_empty() {
                current.push(' ');
                width += space;
            }
            current.push_str(word);
            width += ww;
        }
        if !current.is_empty() {
            lines.push(current);
        }
        lines
    }
}

impl LineMeasure for TestMeasure {
    fn wrap(&self, text: &str, _: Typeface, font_px: f32, max_w: f32) -> Vec<String> {
        Self::wrap_fixed(text, font_px, max_w)
    }
    fn rich_layout_supported(&self) -> bool {
        true
    }
    fn layout_rich(&self, request: &RichLayoutRequest<'_>) -> Option<Vec<LaidItem>> {
        let mut m = FixedGlyphMeasure;
        Some(layout::layout_paragraph(request, &mut m))
    }
    fn measure_rich(
        &self,
        request: &RichLayoutRequest<'_>,
        byte_start: usize,
        byte_end: usize,
        char_start: u32,
        _char_end: u32,
    ) -> f32 {
        let mut m = FixedGlyphMeasure;
        layout::measure_rich_range(request, byte_start, byte_end, char_start, &mut m)
    }
    fn measure_face(&self, text: &str, face: FontFace, size_px: f32) -> f32 {
        let mut m = FixedGlyphMeasure;
        m.measure(text, face, size_px)
    }
}

fn default_frame(typo: &TypographySettings, height: u32) -> PageFrame {
    PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: height as f32 - 36.0,
        paragraph_gap: typo.font_size_px * 0.52,
    }
}

#[test]
fn layout_hyphenates_by_language_only_when_justified_and_respects_margins() {
    let cases = [
        ("hyphenation", ruelle_core::hyphenation::Language::English),
        ("Freundschaft", ruelle_core::hyphenation::Language::German),
        ("bibliothèque", ruelle_core::hyphenation::Language::French),
        ("höstkvällen", ruelle_core::hyphenation::Language::Swedish),
        ("βιβλιοθήκη", ruelle_core::hyphenation::Language::Greek),
    ];
    for (word, lang) in cases {
        let text = format!("warm words around {word} and more words after");
        let mut para = RichParagraph::default();
        para.block.align = Align::Justify;
        let mut m = FixedGlyphMeasure;
        let max_w = m.measure(&text, FontFace::Serif, 48.0) * 0.52;
        let req = RichLayoutRequest {
            text: &text,
            paragraph: &para,
            max_w,
            font_size: 48.0,
            line_height: 48.0 * 1.48,
            typeface: Typeface::Serif,
            language: Some(lang),
        };
        let items = layout::layout_paragraph(&req, &mut m);
        let lines: Vec<_> = items
            .iter()
            .filter_map(|i| match i {
                LaidItem::Line(l) => Some(l),
                _ => None,
            })
            .collect();
        assert!(lines.len() >= 2, "{word}: {lines:?}");
        assert!(
            lines.iter().any(|l| l.hyphenated),
            "{word} should be hyphenated in justified text: {lines:?}"
        );
        let mut rebuilt = String::new();
        for line in &lines {
            assert!(line.x_offset >= -0.01);
            assert!(
                line.x_offset + line.width <= max_w + 0.5,
                "{word} line outside margin: {line:?} max {max_w}"
            );
            let start = line.start_char as usize;
            let end = line.end_char as usize;
            rebuilt.extend(text.chars().skip(start).take(end - start));
        }
        let nonspace = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
        assert_eq!(nonspace(&rebuilt), nonspace(&text), "{word} lost chars");

        para.block.align = Align::Left;
        let req = RichLayoutRequest {
            text: &text,
            paragraph: &para,
            max_w,
            font_size: 48.0,
            line_height: 48.0 * 1.48,
            typeface: Typeface::Serif,
            language: Some(lang),
        };
        let items = layout::layout_paragraph(&req, &mut m);
        assert!(
            items
                .iter()
                .all(|i| !matches!(i, LaidItem::Line(l) if l.hyphenated)),
            "{word} should not pattern-hyphenate ragged text"
        );
    }
    // Soft hyphen and long-word breaking.
    let mut para = RichParagraph::default();
    para.block.align = Align::Left;
    let text = "prefix supercalifragilisticexpialidocious suffix";
    let mut m = FixedGlyphMeasure;
    let max_w = m.measure("prefix super", FontFace::Serif, 48.0);
    let req = RichLayoutRequest {
        text,
        paragraph: &para,
        max_w,
        font_size: 48.0,
        line_height: 48.0 * 1.48,
        typeface: Typeface::Serif,
        language: None,
    };
    let items = layout::layout_paragraph(&req, &mut m);
    let lines: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            LaidItem::Line(l) => Some(l),
            _ => None,
        })
        .collect();
    assert!(lines.len() >= 4);
    for line in &lines {
        assert!(line.x_offset + line.width <= max_w + 0.5);
    }
    let rebuilt: String = "".into();
    let _ = (para.extra.take(), rebuilt);
}

#[test]
fn rich_pagination_has_no_lost_or_doubled_words_and_stays_in_margins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let doc = BookDocument::open(&path).unwrap();
    let rich = layout::rich_document(&doc).unwrap();
    let typo = TypographySettings::default();
    let frame = default_frame(&typo, 1448);
    let measure = TestMeasure;
    let width = 1072u32;
    let height = 1448u32;
    let pages = Paginator::paginate_with(
        &doc,
        width,
        height,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (_, layouts) = layout::rich_pages_for(&doc, width, height, &typo, frame).unwrap();
    assert_eq!(pages.len(), layouts.len());
    assert!(pages.len() > 20, "{}", pages.len());
    let margin = typo.margin_px as f32;
    let mut image_units = 0usize;
    for layout_page in layouts.iter() {
        for unit in &layout_page.units {
            match unit {
                layout::RichUnit::Line(line) => {
                    assert!(line.x >= margin - 0.5, "line left of margin: {line:?}");
                    let right = line.x + line.width;
                    assert!(
                        right <= width as f32 - margin + 0.5,
                        "line outside margin: {line:?}"
                    );
                    assert!(
                        line.baseline <= frame.last_baseline + 0.5,
                        "line below frame: {line:?}"
                    );
                }
                layout::RichUnit::Image(img) => {
                    image_units += 1;
                    assert!(img.x >= margin - 0.5);
                    assert!(img.x + img.width <= width as f32 - margin + 0.5);
                    assert!(img.width > 1.0 && img.height > 1.0);
                }
                layout::RichUnit::Rule(rule) => {
                    assert!(rule.x >= margin);
                    assert!(rule.x + rule.width <= width as f32 - margin + 0.5);
                }
                layout::RichUnit::InlineImage(_) | layout::RichUnit::TableLabel(_) => {}
            }
        }
    }
    assert!(
        image_units >= 3,
        "expected inline and block images, got {image_units}"
    );

    // Every non-whitespace character of every chapter paragraph is shown
    // exactly once, in order, across pages.
    for (ci, chapter) in doc.chapters.iter().enumerate() {
        for (pi, para) in chapter.paragraphs.iter().enumerate() {
            let n = para.chars().count();
            if n == 0 {
                continue;
            }
            let mut covered = vec![0u8; n];
            for page in &pages {
                if page.chapter_index != ci {
                    continue;
                }
                for pp in &page.paragraphs {
                    if pp.paragraph_index != pi {
                        continue;
                    }
                    let start = pp.start_char;
                    let text_len = pp.text.chars().count();
                    assert!(start + text_len <= n, "chunk past paragraph: {pp:?}");
                    assert_eq!(
                        pp.text,
                        para.chars().skip(start).take(text_len).collect::<String>(),
                        "chunk text mismatch ch{ci} p{pi}"
                    );
                    for (k, ch) in para.chars().skip(start).take(text_len).enumerate() {
                        if !ch.is_whitespace() {
                            covered[start + k] += 1;
                        }
                    }
                }
            }
            for (k, ch) in para.chars().enumerate() {
                if !ch.is_whitespace() {
                    assert_eq!(
                        covered[k], 1,
                        "char {k} {ch:?} of ch{ci} p{pi} covered {} times",
                        covered[k]
                    );
                }
            }
        }
    }
    let _ = rich;
}

#[test]
fn headings_never_stand_alone_at_the_bottom_of_a_page() {
    // Use the fixture EPUB and shrink the page frame to force headings near
    // the bottom of a page.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let doc = BookDocument::open(&path).unwrap();
    let typo = TypographySettings::default();
    let measure = TestMeasure;
    // A frame small enough that page breaks happen inside rich chapter 0.
    let frame = PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: 36.0 + typo.font_size_px + 7.0 * typo.font_size_px * typo.line_height,
        paragraph_gap: typo.font_size_px * 0.52,
    };
    let pages = Paginator::paginate_with(
        &doc,
        1072,
        1448,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (rich, layouts) = layout::rich_pages_for(&doc, 1072, 1448, &typo, frame).unwrap();
    assert_eq!(pages.len(), layouts.len());
    for (i, page) in layouts.iter().enumerate() {
        let mut last_text_para: Option<u32> = None;
        for unit in &page.units {
            if let layout::RichUnit::Line(l) = unit {
                last_text_para = Some(l.paragraph_index);
            }
        }
        if let Some(pi) = last_text_para {
            let ci = pages[i].chapter_index;
            if let Some(ch) = rich.chapters.get(ci) {
                if let Some(para) = ch.paragraphs.get(pi as usize) {
                    assert!(
                        !para.block.keep_with_next(),
                        "page {i} ends with heading paragraph {pi} alone at the bottom"
                    );
                }
            }
        }
    }
}

#[test]
fn legacy_progress_and_highlight_open_at_the_same_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let db = dir.path().join("ruelle.db");
    let width = 1072u32;
    let height = 1448u32;
    let typo = TypographySettings {
        font_size_px: 48.0,
        line_height: 1.48,
        margin_px: 64,
        ..TypographySettings::default()
    }
    .scaled_for_dpi(300);
    let frame = default_frame(&typo, height);
    let measure = TestMeasure;
    let old_doc = BookDocument::open_epub_legacy_for_migration(&path).unwrap();
    let old_pages = Paginator::legacy_paginate_with(
        &old_doc,
        width,
        height,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    assert!(old_pages.len() > 3);
    let old_idx = 1usize.min(old_pages.len() - 2);
    let old_page = &old_pages[old_idx];
    let old_first = old_page.paragraphs[0].clone();
    let old_words: Vec<&str> = old_first.text.split_whitespace().take(3).collect();
    assert!(!old_words.is_empty());

    // Pick a highlight late in a paragraph with inline tags, where the old
    // extractor had extra spaces around tags and moved char offsets.
    let (hl_ch, hl_p, hl_start, hl_end, hl_selected, anchor) = {
        let mut found = None;
        'scan: for ch in old_doc.chapters.iter() {
            for (pi, para) in ch.paragraphs.iter().enumerate() {
                if let Some(pos) = para.find("footnote marker sits here") {
                    let start = para[..pos].chars().count();
                    let selected = "footnote marker sits here";
                    let end = start + selected.chars().count();
                    let anchor = old_doc.build_anchor(ch.index, pi, start, end);
                    found = Some((ch.index, pi, start, end, selected.to_string(), anchor));
                    break 'scan;
                }
            }
        }
        found.expect("highlight phrase in fixture")
    };
    assert!(hl_selected.contains("footnote"));

    {
        let store = RuelleStore::open(&db).unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        store
            .upsert_book(&StoredBook {
                work_id: None,
                has_file: true,
                id: "b-rich".into(),
                title: "The Reading Room".into(),
                author: "Quality Tester".into(),
                format: "epub".into(),
                file_path: Some(path.to_string_lossy().into_owned()),
                file_sha256: "fixture-hash".into(),
                file_size: size,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "reading".into(),
                updated_at: "2026-12-19T12:00:00Z".into(),
                deleted: false,
            })
            .unwrap();
        store
            .save_progress(&StoredProgress {
                book_id: "b-rich".into(),
                locator: old_page.locator.clone(),
                chapter_index: old_page.chapter_index,
                page_index: old_idx,
                total_pages: old_pages.len(),
                percent: (old_idx * 100 / old_pages.len().max(1)) as u8,
                updated_at: "2026-12-19T12:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: false,

                reopen_pending: false,
            })
            .unwrap();
        store
            .create_annotation(NewAnnotation {
                book_id: "b-rich".into(),
                kind: NoteKind::Note,
                selected_text: Some(hl_selected.clone()),
                content: "saved highlight".into(),
                highlight_colour: HighlightColour::Sage,
                cfi_range: anchor.cfi_range.clone(),
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: anchor.source_anchor_value.clone(),
                context_before: anchor.context_before.clone(),
                context_after: anchor.context_after.clone(),
                passage_title: None,
                passage_end: None,
                topic_ids: vec![],
            })
            .unwrap();
    }

    let mut state = AppState::open(&db, width, height).unwrap();
    state.set_line_measure(Arc::new(TestMeasure));
    state.set_page_frame(frame);
    state.open_book(0);
    let book = state.active_book().unwrap();
    assert!(!book.open_failed);
    assert!(book.total_pages > old_pages.len() || book.total_pages != old_pages.len());
    let page_text: String = book
        .active_page()
        .unwrap()
        .paragraphs
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let nonspace = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
    let page_ns = nonspace(&page_text);
    let old_snippet: String = old_words.join("");
    assert!(
        page_ns.contains(&old_snippet),
        "opened page should hold old first words {old_words:?}; page was {page_text:?}"
    );

    // The stored highlight resolved to the new paragraph and same words.
    let hl = state
        .highlights
        .iter()
        .find(|h| h.book_id == "b-rich")
        .expect("stored highlight loaded");
    assert_eq!((hl.chapter_index, hl.paragraph_index), (hl_ch, hl_p));
    let new_para = &book.document.chapters[hl_ch].paragraphs[hl_p];
    let new_chars: Vec<char> = new_para.chars().collect();
    let span = hl
        .start_char
        .zip(hl.end_char)
        .map(|(s, e)| new_chars[s..e].iter().collect::<String>())
        .unwrap_or_else(|| new_para.clone());
    assert_eq!(
        nonspace(&span),
        nonspace(&hl.selected_text),
        "highlight span words differ: {span:?} vs {:?}",
        hl.selected_text
    );
    assert_eq!(state.highlights.len(), 1);
    let selected_for_jump = hl.selected_text.clone();
    assert!(state.open_highlight(0));
    let hl_page = state.active_book().unwrap().active_page().unwrap();
    let hl_page_text: String = hl_page
        .paragraphs
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        nonspace(&hl_page_text).contains(&nonspace(&selected_for_jump)),
        "highlight jump page lacks its words: {hl_page_text:?}"
    );
    let _ = (hl_start, hl_end, &anchor);
}

#[test]
fn epub3_nav_without_ncx_and_bad_spine_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nav.epub");
    let nav = r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Contents One</a></li><li><a href="ch2.xhtml#start">Contents Two</a></li></ol></nav></body></html>"#;
    let chapter = r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Heading One</h1><p>First chapter text &amp; entities.</p><p>Broken <b>markup <i>continues here</p><p>After break &lt;kept&gt;.</p><script>ignore_this()</script><p><![CDATA[CData words stay.]]></p></body></html>"#;
    html_fixture(
        &path,
        r#"<item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>"#,
        Some(nav),
        r#"<itemref idref="missing"/><itemref idref="img"/><itemref idref="c1"/><itemref idref="c1"/><itemref idref="c2"/>"#,
        chapter,
    );
    let doc = BookDocument::open(&path).unwrap();
    assert_eq!(
        doc.chapters.len(),
        2,
        "image, missing and duplicate skipped"
    );
    assert_eq!(doc.chapters[0].paragraphs[0], "Heading One");
    assert_eq!(doc.toc.len(), 2);
    assert_eq!(doc.toc[0].title, "Contents One");
    assert_eq!(doc.toc[1].title, "Contents Two");
    let all = doc.chapters[0].paragraphs.join("\n");
    assert!(all.contains("First chapter text & entities."), "{all}");
    assert!(all.contains("After break <kept>."), "{all}");
    assert!(all.contains("CData words stay."), "{all}");
    assert!(!all.contains("ignore_this"), "{all}");
    assert_eq!(all.matches("First chapter text").count(), 1);
}

#[test]
fn long_paragraph_and_long_word_open_and_paginate_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let start = std::time::Instant::now();
    let doc = BookDocument::open(&path).unwrap();
    let longest = doc
        .chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .max_by_key(|p| p.len())
        .unwrap();
    assert!(longest.len() > 200_000);
    assert!(doc
        .chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .any(|p| p.contains("Pneumonoultramicroscopic")
            && p.contains("Pneumonoultramicroscopicsilicovolcanoconiosis")));
    let typo = TypographySettings::default();
    let frame = default_frame(&typo, 1448);
    let measure = TestMeasure;
    let pages = Paginator::paginate_with(
        &doc,
        1072,
        1448,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    assert!(pages.len() > 50);
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 4.0, "took {elapsed:?}");
}

#[test]
fn svg_cover_is_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.epub");
    rich_fixture_epub(&path);
    let cover = ruelle_core::reader::extract_epub_cover(&path).expect("svg cover bytes");
    let text = String::from_utf8_lossy(&cover);
    assert!(text.contains("<svg"));
    assert!(text.contains("Reading"));
}

#[test]
fn percent_encoded_manifest_names_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("encoded.epub");
    let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in [
        (
            "META-INF/container.xml",
            r#"<container><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>"#,
        ),
        (
            "OEBPS/content.opf",
            r#"<package><metadata><title>T</title></metadata><manifest><item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/><item id="a" href="Text/CR%21%20one.html" media-type="application/xhtml+xml"/></manifest><spine toc="ncx"><itemref idref="a"/></spine></package>"#,
        ),
        (
            "OEBPS/toc.ncx",
            r#"<ncx><navMap><navPoint><navLabel><text>First</text></navLabel><content src="Text/CR%21%20one.html#top"/></navPoint></navMap></ncx>"#,
        ),
        (
            "OEBPS/Text/CR! one.html",
            "<html><body><p>The words are here.</p></body></html>",
        ),
    ] {
        z.start_file(name, opts).unwrap();
        z.write_all(body.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    let doc = BookDocument::open(&path).unwrap();
    assert_eq!(doc.chapters[0].paragraphs, ["The words are here."]);
    assert_eq!(doc.toc[0].title, "First");
}

#[test]
fn only_the_first_line_of_a_paragraph_is_marked_first() {
    let doc = BookDocument::from_paragraphs("T", "A", "C", vec![long_paragraph(2_000); 3]);
    let typo = TypographySettings::default();
    let frame = default_frame(&typo, 1448);
    let measure = TestMeasure;
    Paginator::paginate_with(
        &doc,
        1072,
        1448,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (_, pages) = layout::rich_pages_for(&doc, 1072, 1448, &typo, frame).unwrap();
    let mut lines = 0;
    for unit in pages.iter().flat_map(|p| &p.units) {
        if let layout::RichUnit::Line(line) = unit {
            lines += 1;
            assert_eq!(
                line.flags & layout::LINE_FIRST != 0,
                line.start_char == 0,
                "line at {}",
                line.start_char
            );
        }
    }
    assert!(lines > 20);
}
