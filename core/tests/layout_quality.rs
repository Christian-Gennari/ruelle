//! Rich layout quality checks for code, inline pictures, tables, definition
//! lists and callouts, plus bounds on broken input.

use ruelle_core::hyphenation::Language;
use ruelle_core::layout::parse::parse_chapter;
use ruelle_core::layout::{
    self, BlockKind, FontFace, GlyphMeasure, InlineStyle, LaidItem, RichDocument,
    RichLayoutRequest, RichPageLayout, RichParagraph, RichUnit,
};
use ruelle_core::reader::{
    BookDocument, Chapter, Layout, LineMeasure, PageFrame, Paginator, Typeface, TypographySettings,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

fn document_from_html(html: &str) -> BookDocument {
    let wrapped = format!("<html><body>{html}</body></html>");
    let parsed = parse_chapter(&wrapped, "ch.xhtml", Some(Language::English), |href| {
        if href.contains("plate") {
            Some((200, 150))
        } else if href.contains("icon") {
            Some((24, 24))
        } else {
            None
        }
    });
    let chapter = Chapter {
        index: 0,
        spine_index: 0,
        title: "Quality".into(),
        href: "ch.xhtml".into(),
        paragraphs: parsed.paragraphs,
    };
    let rich = RichDocument::new(
        vec![parsed.rich],
        parsed.images.into_iter().collect(),
        None,
        Some(Language::English),
    );
    BookDocument {
        title: "Quality".into(),
        author: "Tester".into(),
        format: ruelle_core::reader::BookFormat::Epub,
        file_key: String::new(),
        file_size: 0,
        chapters: vec![chapter],
        toc: vec![],
        pdf_page_map: vec![],
        rich: Some(Arc::new(rich)),
    }
}

fn default_frame(typo: &TypographySettings, height: u32) -> PageFrame {
    PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: height as f32 - 36.0,
        paragraph_gap: typo.font_size_px * 0.52,
    }
}

fn paginate(doc: &BookDocument, width: u32, height: u32) -> (Vec<RichPageLayout>, PageFrame) {
    let typo = TypographySettings::default();
    let frame = default_frame(&typo, height);
    let measure = TestMeasure;
    let _ = Paginator::paginate_with(
        doc,
        width,
        height,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (_, layouts) = layout::rich_pages_for(doc, width, height, &typo, frame).unwrap();
    ((*layouts).clone(), frame)
}

fn is_font_file_ok() -> bool {
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../shell/fonts");
    let font = fonts.join("CodeMono-Regular.ttf");
    let licence = fonts.join("OFL-JetBrainsMono.txt");
    let size = std::fs::metadata(&font)
        .map(|m| m.len())
        .unwrap_or(u64::MAX);
    font.is_file() && licence.is_file() && size > 1000 && size <= 120 * 1024
}

#[test]
fn plain_paragraph_line_breaks_are_unchanged() {
    let text = "alpha beta gamma delta epsilon";
    let para = RichParagraph::default();
    let req = RichLayoutRequest {
        text,
        paragraph: &para,
        max_w: 300.0,
        font_size: 48.0,
        line_height: 48.0 * 1.48,
        typeface: Typeface::Serif,
        language: Some(Language::English),
    };
    let mut m = FixedGlyphMeasure;
    let items = layout::layout_paragraph(&req, &mut m);
    let lines: Vec<&layout::LaidLine> = items
        .iter()
        .filter_map(|i| match i {
            LaidItem::Line(l) => Some(l),
            _ => None,
        })
        .collect();
    let slices: Vec<&str> = lines
        .iter()
        .map(|l| &text[l.start_byte..l.end_byte])
        .collect();
    assert_eq!(slices, vec!["alpha beta", "gamma delta", "epsilon"]);
    assert!((lines[0].width - (5.0 * 24.0 + 14.4 + 4.0 * 24.0)).abs() < 0.01);
    assert_eq!(lines[0].x_offset, 0.0);
    assert!(lines.iter().all(|l| !l.hyphenated));
    assert!(lines.iter().all(|l| l.inline_images.is_empty()));
}

#[test]
fn libron_font_files_and_licence_are_present() {
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../shell/fonts");
    for file in [
        "Libron-Regular.ttf",
        "Libron-Italic.ttf",
        "Libron-Bold.ttf",
        "Libron-BoldItalic.ttf",
    ] {
        let size = std::fs::metadata(fonts.join(file))
            .unwrap_or_else(|e| panic!("missing {file}: {e}"))
            .len();
        assert!(
            (100_000..=300_000).contains(&size),
            "{file} is {size} bytes"
        );
    }
    let licence = std::fs::read_to_string(fonts.join("OFL-Libron.txt")).expect("Libron licence");
    assert!(licence.contains("Libron"));
    assert!(licence.contains("SIL OPEN FONT LICENSE"));
}

#[test]
fn libron_uses_real_bold_and_italic_faces() {
    assert_eq!(
        layout::font_face(Typeface::Libron, InlineStyle::NONE),
        FontFace::Libron
    );
    assert_eq!(
        layout::font_face(Typeface::Libron, InlineStyle::ITALIC),
        FontFace::LibronItalic
    );
    assert_eq!(
        layout::font_face(Typeface::Libron, InlineStyle::BOLD),
        FontFace::LibronBold
    );
    assert_eq!(
        layout::font_face(Typeface::Libron, InlineStyle::BOLD | InlineStyle::ITALIC),
        FontFace::LibronBoldItalic
    );
    assert_eq!(
        layout::font_face(Typeface::Libron, InlineStyle::CODE),
        FontFace::Mono
    );
}

#[test]
fn code_keeps_indent_monospace_face_and_offsets() {
    assert!(is_font_file_ok());
    assert_eq!(
        layout::font_face(Typeface::Serif, InlineStyle::CODE),
        FontFace::Mono
    );
    assert_eq!(
        layout::font_face(Typeface::Sans, InlineStyle::CODE),
        FontFace::Mono
    );
    let factor = layout::style_size_factor(InlineStyle::CODE);
    assert!((1.0..=1.15).contains(&factor), "{factor}");

    let html = r#"<pre><code>fn main() {
    let total = 0;
	println!("hi");
}</code></pre>
<p>Inline <code>code_span()</code> and <kbd>Key</kbd>.</p>"#;
    let doc = document_from_html(html);
    let rich = layout::rich_document(&doc).unwrap();
    let para_list = &rich.chapters[0].paragraphs;
    let pre_idx = para_list
        .iter()
        .position(|p| p.block.kind == BlockKind::Pre)
        .unwrap();
    let plain = &doc.chapters[0].paragraphs[pre_idx];
    assert_eq!(plain, "fn main() { let total = 0; println!(\"hi\"); }");
    assert_eq!(para_list[pre_idx].pre_line_indents(), &[0, 4, 4, 0]);
    assert!(para_list[pre_idx].block.code());

    let text = plain;
    let req = RichLayoutRequest {
        text,
        paragraph: &para_list[pre_idx],
        max_w: 800.0,
        font_size: 48.0,
        line_height: 48.0 * 1.48,
        typeface: Typeface::Serif,
        language: Some(Language::English),
    };
    let mut m = FixedGlyphMeasure;
    let items = layout::layout_paragraph(&req, &mut m);
    let lines: Vec<&layout::LaidLine> = items
        .iter()
        .filter_map(|i| match i {
            LaidItem::Line(l) => Some(l),
            _ => None,
        })
        .collect();
    assert_eq!(lines.len(), 4, "{lines:?}");
    let cell_w = 48.0 * 0.745 * factor * 0.60;
    assert!(lines[0].x_offset.abs() < 0.01);
    assert!((lines[1].x_offset - 4.0 * cell_w).abs() < 0.01);
    assert!((lines[2].x_offset - 4.0 * cell_w).abs() < 0.01);
    assert!(lines[3].x_offset.abs() < 0.01);
    assert!(lines.iter().all(|l| !l.hyphenated));
    for line in &lines {
        assert!(line.x_offset + line.width <= 800.0 + 0.5);
    }

    // Inline code inherits the monospace face and the paragraph text offsets
    // are untouched.
    let inline = &para_list[pre_idx + 1];
    let inline_text = &doc.chapters[0].paragraphs[pre_idx + 1];
    assert_eq!(inline_text, "Inline code_span() and Key.");
    let spans = inline.spans();
    assert!(spans.iter().any(|s| s.style.contains(InlineStyle::CODE)));
    let pos = inline_text.find("code_span").unwrap();
    let chars = inline_text[..pos].chars().count() as u32;
    assert!(spans
        .iter()
        .any(|s| s.style.contains(InlineStyle::CODE) && s.start == chars));
}

#[test]
fn code_wraps_with_hanging_indent_and_breaks_across_pages_by_two_lines() {
    let html = r#"<pre>  let value = compute_something(alpha_one, beta_two, gamma_three, delta_four);
  let second = 1;</pre>"#;
    let doc = document_from_html(html);
    let rich = layout::rich_document(&doc).unwrap();
    let para = &rich.chapters[0].paragraphs[0];
    let text = &doc.chapters[0].paragraphs[0];
    let req = RichLayoutRequest {
        text,
        paragraph: para,
        max_w: 520.0,
        font_size: 48.0,
        line_height: 48.0 * 1.48,
        typeface: Typeface::Serif,
        language: Some(Language::English),
    };
    let mut m = FixedGlyphMeasure;
    let items = layout::layout_paragraph(&req, &mut m);
    let lines: Vec<&layout::LaidLine> = items
        .iter()
        .filter_map(|i| match i {
            LaidItem::Line(l) => Some(l),
            _ => None,
        })
        .collect();
    assert!(
        lines.len() >= 3,
        "{:?}",
        lines
            .iter()
            .map(|l| &text[l.start_byte..l.end_byte])
            .collect::<Vec<_>>()
    );
    let factor = layout::style_size_factor(InlineStyle::CODE);
    let cell_w = 48.0 * 0.745 * factor * 0.60;
    let first_hard_end = text.find("let second").unwrap();
    for line in &lines {
        let slice = &text[line.start_byte..line.end_byte];
        assert!(!line.hyphenated);
        assert!(line.start_byte <= first_hard_end || line.start_byte >= first_hard_end);
        if line.start_byte < first_hard_end {
            if line.start_char == 0 || slice.starts_with("let") {
                assert!((line.x_offset - 2.0 * cell_w).abs() < 0.01);
            } else {
                assert!(
                    (line.x_offset - 4.0 * cell_w).abs() < 0.01,
                    "wrap indent {line:?}"
                );
            }
        }
    }
    // Every visual break inside the hard line is at a space or punctuation.
    let first_lines: Vec<_> = lines
        .iter()
        .filter(|l| l.start_byte < first_hard_end)
        .collect();
    for pair in first_lines.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let gap = &text[a.end_byte..b.start_byte];
        let last = text[a.start_byte..a.end_byte].chars().next_back();
        let punct = |c: Option<char>| {
            c.is_some_and(|c| {
                matches!(
                    c,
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
                        | '"'
                        | '\''
                )
            })
        };
        assert!(
            gap.chars().any(|c| c.is_whitespace()) || punct(last),
            "break neither space nor punctuation: {:?} | {:?}",
            &text[a.start_byte..a.end_byte],
            &text[b.start_byte..b.end_byte]
        );
    }

    // A long code block splits across pages with at least two lines each side.
    let mut long = String::from("<pre>");
    for i in 0..120 {
        long.push_str(&format!("    let value_{i} = compute_{i}(alpha, beta);\n"));
    }
    long.push_str("</pre>");
    let doc = document_from_html(&long);
    let typo = TypographySettings::default();
    let frame = PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: 36.0 + typo.font_size_px + 6.5 * 48.0 * 1.48,
        paragraph_gap: typo.font_size_px * 0.52,
    };
    let measure = TestMeasure;
    let _ = Paginator::paginate_with(
        &doc,
        1072,
        1448,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (_, layouts) = layout::rich_pages_for(&doc, 1072, 1448, &typo, frame).unwrap();
    let per_page: Vec<usize> = layouts
        .iter()
        .map(|p| {
            p.units
                .iter()
                .filter(|u| matches!(u, RichUnit::Line(l) if l.paragraph_index == 0))
                .count()
        })
        .collect();
    let used: Vec<usize> = per_page.iter().copied().filter(|n| *n > 0).collect();
    assert!(used.len() >= 3, "{per_page:?}");
    for n in &used {
        assert!(*n >= 2, "code page split left {n} lines: {per_page:?}");
    }
    // Tighter code line spacing than body text.
    let mut baselines: Vec<f32> = vec![];
    for p in layouts.iter() {
        for u in &p.units {
            if let RichUnit::Line(l) = u {
                if l.paragraph_index == 0 {
                    baselines.push(l.baseline);
                }
            }
        }
    }
    let code_delta = baselines[1] - baselines[0];
    let code_size = 48.0 * 0.745 * layout::style_size_factor(InlineStyle::CODE);
    // A full page may spread its leftover space over the lines.
    let natural = code_size * 1.30;
    assert!(
        (natural - 0.2..=natural * 1.1).contains(&code_delta),
        "{code_delta}"
    );
    assert!(code_delta < 48.0 * 1.48 * 0.82);
}

#[test]
fn small_images_stay_in_line_and_dt_icon_sits_in_dd_hanging_indent() {
    let html = r#"<p>Start <img src="icon.svg" width="24" height="24"/> middle words continue here.</p>
<ul><li><img src="icon.svg" width="24" height="24"/> List item with icon words.</li></ul>
<table><tr><th>Icon</th><th>Value</th></tr><tr><td><img src="icon.svg" width="24" height="24"/> One</td><td>42.5</td></tr></table>
<pre>  <img src="icon.svg" width="24" height="24"/> code icon line</pre>
<dl><dt><img src="icon.svg" width="24" height="24"/></dt><dd>Definition body next to an icon term.</dd></dl>
<figure><img src="plate.svg" width="200" height="150"/><figcaption>Caption stays with picture.</figcaption></figure>"#;
    let doc = document_from_html(html);
    let rich = layout::rich_document(&doc).unwrap();
    let paras = &rich.chapters[0].paragraphs;
    let texts = &doc.chapters[0].paragraphs;
    let (layouts, frame) = paginate(&doc, 1072, 1448);
    let typo = TypographySettings::default();
    let line_h = typo.font_size_px * typo.line_height;
    let margin = typo.margin_px as f32;

    // Paragraph with icon: no block image unit, one inline image in a line.
    let para_p = paras
        .iter()
        .position(|p| p.block.kind == BlockKind::Body && !p.inline_images().is_empty())
        .unwrap();
    let mut inline_icon_units = 0usize;
    let mut block_for_p = 0usize;
    for page in &layouts {
        for unit in &page.units {
            match unit {
                RichUnit::InlineImage(img) if img.paragraph_index as usize == para_p => {
                    inline_icon_units += 1;
                    assert!((img.width - img.height).abs() < 0.1, "{img:?}");
                    // Clear of the descenders of the line above.
                    assert!(img.height <= line_h - typo.font_size_px * 0.25, "{img:?}");
                    assert!(img.height >= typo.font_size_px, "{img:?}");
                    let bottom = img.y + img.height;
                    let baseline =
                        layouts
                            .iter()
                            .flat_map(|p| p.units.iter())
                            .find_map(|u| match u {
                                RichUnit::Line(l)
                                    if l.paragraph_index as usize == para_p
                                        && (l.baseline - bottom).abs() < 120.0 =>
                                {
                                    Some(l.baseline)
                                }
                                _ => None,
                            });
                    assert!(baseline.is_some());
                    assert!((bottom - baseline.unwrap()).abs() < 0.5);
                }
                RichUnit::Image(img) if img.href.contains("icon") && img.href.contains("icon") => {
                    // Only the dt/dd hanging icon may be an Image for an icon.
                    if img.x >= margin && img.x + img.width > margin + 80.0 {
                        block_for_p += 1;
                    }
                }
                _ => {}
            }
        }
    }
    assert_eq!(inline_icon_units, 1, "icon should sit inline once");
    assert_eq!(block_for_p, 0);

    // List item keeps its icon inline in the first line.
    let list_p = paras
        .iter()
        .position(|p| matches!(p.block.kind, BlockKind::ListItem { .. }))
        .unwrap();
    assert!(layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .any(|u| matches!(
            u,
            RichUnit::InlineImage(img) if img.paragraph_index as usize == list_p
        )));

    // Table cell keeps icon and its text on one line inside the first cell.
    let table_p = paras
        .iter()
        .position(|p| {
            p.table_row().is_some() && p.block.kind == BlockKind::TableRow { header: false }
        })
        .unwrap();
    let row_text = &texts[table_p];
    let one_pos = row_text.find("One").unwrap();
    let one_chars = row_text[..one_pos].chars().count() as u32;
    let mut table_icon_line = None;
    let mut table_icon = None;
    for page in &layouts {
        for unit in &page.units {
            match unit {
                RichUnit::Line(l)
                    if l.paragraph_index as usize == table_p
                        && l.start_char <= one_chars
                        && l.end_char > one_chars =>
                {
                    table_icon_line = Some(l.clone());
                }
                RichUnit::InlineImage(img) if img.paragraph_index as usize == table_p => {
                    table_icon = Some(img.clone());
                }
                _ => {}
            }
        }
    }
    assert!(table_icon_line.is_some(), "cell line with One missing");
    assert!(table_icon.is_some(), "cell icon missing");
    assert!(table_icon_line.as_ref().unwrap().width > table_icon.as_ref().unwrap().width);

    // Pre line includes the inline icon and keeps its code indent.
    let pre_p = paras
        .iter()
        .position(|p| p.block.kind == BlockKind::Pre)
        .unwrap();
    let pre_icon = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .find_map(|u| match u {
            RichUnit::InlineImage(img) if img.paragraph_index as usize == pre_p => {
                Some(img.clone())
            }
            _ => None,
        })
        .expect("pre inline icon");
    let pre_line = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .find_map(|u| match u {
            RichUnit::Line(l) if l.paragraph_index as usize == pre_p => Some(l.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        pre_icon.x >= pre_line.x - 0.5,
        "pre icon should start at the code line"
    );
    assert!(pre_line.x > margin + 10.0, "pre line keeps leading indent");

    // dt icon only: image sits to the left of the dd first line, on its baseline.
    let dd_p = paras
        .iter()
        .position(|p| p.block.kind == BlockKind::DefDesc)
        .unwrap();
    let dd_line = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .find_map(|u| match u {
            RichUnit::Line(l) if l.paragraph_index as usize == dd_p => Some(l.clone()),
            _ => None,
        })
        .unwrap();
    let dd_icon = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .find_map(|u| match u {
            RichUnit::Image(img)
                if img.href.contains("icon")
                    && img.x < margin + 20.0
                    && (img.x + img.width) <= dd_line.x + 0.5 =>
            {
                Some(img.clone())
            }
            _ => None,
        })
        .expect("dt icon placed in dd indent");
    assert!(dd_icon.x + dd_icon.width < dd_line.x + 0.5);
    assert!((dd_icon.y + dd_icon.height - dd_line.baseline).abs() < 0.5);
    assert!(dd_line.baseline <= frame.last_baseline + 0.5);

    // Large picture stays a centred block image; caption is on the same page.
    let mut plate_page = None;
    let mut caption_page = None;
    let caption_p = paras
        .iter()
        .position(|p| p.block.kind == BlockKind::Caption)
        .unwrap();
    for (page_idx, page) in layouts.iter().enumerate() {
        for unit in &page.units {
            match unit {
                RichUnit::Image(img) if img.href.contains("plate") => {
                    plate_page = Some(page_idx);
                    let expected = layout_fit_image(200, 150, 944.0, 1280.0, 48.0);
                    assert!((img.width - expected.0).abs() < 1.0, "{img:?}");
                    assert!((img.height - expected.1).abs() < 1.0, "{img:?}");
                    let centred = margin + (944.0 - img.width) / 2.0;
                    assert!((img.x - centred).abs() < 1.0, "{img:?}");
                }
                RichUnit::Line(l) if l.paragraph_index as usize == caption_p => {
                    caption_page = Some(page_idx);
                }
                _ => {}
            }
        }
    }
    assert_eq!(
        plate_page, caption_page,
        "caption must stay with its picture"
    );
}

fn layout_fit_image(iw: u32, ih: u32, max_w: f32, max_h: f32, base_font: f32) -> (f32, f32) {
    let scale = (max_w / iw as f32)
        .min(max_h / ih as f32)
        .min(base_font / 16.0)
        .max(0.01);
    (iw as f32 * scale, ih as f32 * scale)
}

#[test]
fn figure_caption_stays_with_picture_near_page_bottom() {
    let caption_p = 1usize;
    for words in (40..=120).step_by(7) {
        let filler = "filler words keep the page busy while the figure approaches the bottom "
            .repeat(words / 8 + 1);
        let html = format!(
            r#"<p>{filler}</p><figure><img src="plate.svg" width="200" height="150"/><figcaption>Caption at the bottom.</figcaption></figure>"#
        );
        let doc = document_from_html(&html);
        let (layouts, _) = paginate(&doc, 1072, 1448);
        let mut plate_page = None;
        let mut caption_page = None;
        for (i, page) in layouts.iter().enumerate() {
            for unit in &page.units {
                match unit {
                    RichUnit::Image(img) if img.href.contains("plate") => plate_page = Some(i),
                    RichUnit::Line(l) if l.paragraph_index as usize == caption_p => {
                        caption_page = Some(i)
                    }
                    _ => {}
                }
            }
        }
        if let Some(pp) = plate_page {
            assert_eq!(Some(pp), caption_page, "words={words}");
        }
    }
}

#[test]
fn tables_lay_out_columns_numeric_alignment_colspan_and_rules() {
    let html = r#"<table>
<tr><th>Name</th><th>Count</th><th>Description</th></tr>
<tr><td>Alpha</td><td>12.5</td><td>First row with a long description that wraps inside its column.</td></tr>
<tr><td>Beta</td><td>7</td><td>Second row.</td></tr>
<tr><td>Gamma</td><td>123456</td><td>Third row.</td></tr>
</table>
<table>
<tr><th colspan="2">Spanning Header</th><th>Tail</th></tr>
<tr><td>One</td><td>Two</td><td>Three</td></tr>
</table>
<table>
<tr><th>First</th><th>Second</th></tr>
<tr><td rowspan="2">Tall</td><td>RightOne</td></tr>
<tr><td>RightTwo</td></tr>
</table>"#;
    let doc = document_from_html(html);
    let rich = layout::rich_document(&doc).unwrap();
    let paras = &rich.chapters[0].paragraphs;
    let texts = &doc.chapters[0].paragraphs;
    assert_eq!(texts[0], "Name Count Description");
    assert_eq!(
        texts[1],
        "Alpha 12.5 First row with a long description that wraps inside its column."
    );
    let first_row = paras[0].table_row().expect("header row meta");
    assert!(first_row.header && first_row.cells.len() == 3);
    let header_line = &paras[0];
    assert!(header_line.block.bold());
    let span_row = paras
        .iter()
        .position(|p| p.table_row().is_some_and(|r| r.table_id == 2))
        .unwrap();
    let span_meta = paras[span_row].table_row().unwrap();
    assert_eq!(span_meta.cells[0].colspan, 2);

    // Table 1 body is on paragraph indices 1..=3.
    let (layouts, _) = paginate(&doc, 1072, 1448);
    let lines_for = |p: usize| -> Vec<layout::RichLineBox> {
        layouts
            .iter()
            .flat_map(|page| page.units.iter())
            .filter_map(|u| match u {
                RichUnit::Line(l) if l.paragraph_index as usize == p => Some(l.clone()),
                _ => None,
            })
            .collect()
    };
    let alpha = lines_for(1);
    let beta = lines_for(2);
    let gamma = lines_for(3);
    assert!(
        alpha.len() >= 2,
        "description column should wrap: {alpha:?}"
    );
    assert!(!beta.is_empty() && !gamma.is_empty());
    // Text column left aligned at the same x.
    let name_x = alpha[0].x;
    assert!((beta[0].x - name_x).abs() < 0.5);
    assert!((gamma[0].x - name_x).abs() < 0.5);
    // Numeric column right aligned: right edges match.
    let find_line =
        |lines: &[layout::RichLineBox], text: &str, full: &str| -> layout::RichLineBox {
            lines
                .iter()
                .find(|l| &text[l.start_byte as usize..l.end_byte as usize] == full)
                .unwrap_or_else(|| panic!("missing {full} in {lines:?}"))
                .clone()
        };
    let alpha_rows = &texts[1];
    let count_12 = find_line(&alpha, alpha_rows, "12.5");
    let beta_rows = &texts[2];
    let count_7 = find_line(&beta, beta_rows, "7");
    let gamma_rows = &texts[3];
    let count_123 = find_line(&gamma, gamma_rows, "123456");
    let right = |l: &layout::RichLineBox| l.x + l.width;
    assert!((right(&count_12) - right(&count_7)).abs() < 0.6);
    assert!((right(&count_12) - right(&count_123)).abs() < 0.6);
    // Wrapped description lines stay inside their column (don't run past count right edge).
    for l in &alpha {
        let slice = &alpha_rows[l.start_byte as usize..l.end_byte as usize];
        if slice.starts_with("First")
            || slice.starts_with("row")
            || slice.starts_with("wraps")
            || slice.starts_with("inside")
            || slice.starts_with("its")
            || slice.starts_with("column")
        {
            assert!(l.x >= right(&count_12) - 0.5);
            assert!(l.x + l.width <= 1072.0 - 64.0 + 0.5);
        }
    }
    // Each row's lines stay on the same page; header rule stronger than hairline.
    let mut page_for_row = std::collections::HashMap::new();
    let mut rule_heights: Vec<(usize, f32)> = vec![];
    for (pi, page) in layouts.iter().enumerate() {
        for unit in &page.units {
            match unit {
                RichUnit::Line(l) if l.paragraph_index >= 1 && l.paragraph_index <= 3 => {
                    let entry = page_for_row.entry(l.paragraph_index).or_insert(pi);
                    assert_eq!(*entry, pi, "row split across pages");
                }
                RichUnit::Rule(r) if r.x < 200.0 && r.height < 6.0 => {
                    rule_heights.push((pi, r.height));
                }
                _ => {}
            }
        }
    }
    assert!(page_for_row.len() == 3);
    assert!(
        rule_heights.len() >= 4,
        "expected row rules: {rule_heights:?}"
    );
    let header_rule = rule_heights.iter().map(|&(_, h)| h).fold(0.0f32, f32::max);
    let min_rule = rule_heights
        .iter()
        .map(|&(_, h)| h)
        .fold(f32::MAX, f32::min);
    assert!(header_rule > min_rule, "header rule should be stronger");

    // Colspan table: spanning header starts at first column, Tail aligns with
    // the third column of the next row.
    let span_lines: Vec<layout::RichLineBox> = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .filter_map(|u| match u {
            RichUnit::Line(l) if l.paragraph_index as usize == span_row => Some(l.clone()),
            _ => None,
        })
        .collect();
    let tail = span_lines
        .iter()
        .find(|l| &texts[span_row][l.start_byte as usize..l.end_byte as usize] == "Tail")
        .expect("tail header");
    let next_lines: Vec<layout::RichLineBox> = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .filter_map(|u| match u {
            RichUnit::Line(l) if l.paragraph_index as usize == span_row + 1 => Some(l.clone()),
            _ => None,
        })
        .collect();
    let one = next_lines
        .iter()
        .find(|l| &texts[span_row + 1][l.start_byte as usize..l.end_byte as usize] == "One")
        .unwrap();
    let two = next_lines
        .iter()
        .find(|l| &texts[span_row + 1][l.start_byte as usize..l.end_byte as usize] == "Two")
        .unwrap();
    let three = next_lines
        .iter()
        .find(|l| &texts[span_row + 1][l.start_byte as usize..l.end_byte as usize] == "Three")
        .unwrap();
    assert!((tail.x - three.x).abs() < 1.0);
    assert!((one.x - span_lines[0].x).abs() < 0.5);
    assert!(one.x < two.x && two.x < three.x);

    // Rowspan falls back to an empty cell in the following row instead of
    // shifting its remaining cell into the wrong column.
    let right_one_p = texts.iter().position(|t| t.contains("RightOne")).unwrap();
    let right_two_p = texts.iter().position(|t| t.contains("RightTwo")).unwrap();
    let lines_for = |p: usize| -> Vec<layout::RichLineBox> {
        layouts
            .iter()
            .flat_map(|p| p.units.iter())
            .filter_map(|u| match u {
                RichUnit::Line(l) if l.paragraph_index as usize == p => Some(l.clone()),
                _ => None,
            })
            .collect()
    };
    let right_one = lines_for(right_one_p)
        .into_iter()
        .find(|l| &texts[right_one_p][l.start_byte as usize..l.end_byte as usize] == "RightOne")
        .unwrap();
    let right_two = lines_for(right_two_p)
        .into_iter()
        .find(|l| &texts[right_two_p][l.start_byte as usize..l.end_byte as usize] == "RightTwo")
        .unwrap();
    assert!((right_one.x - right_two.x).abs() < 0.5);
    let right_header_p = texts
        .iter()
        .position(|t| t.contains("First Second"))
        .unwrap();
    let first_header = lines_for(right_header_p)
        .into_iter()
        .find(|l| &texts[right_header_p][l.start_byte as usize..l.end_byte as usize] == "First")
        .unwrap();
    assert!(right_one.x > first_header.x + 10.0);
}

#[test]
fn tables_stack_when_columns_are_too_narrow_and_repeat_headers() {
    // 10 columns force the stacked layout with "Header: value" lines.
    let mut html = String::from("<table><tr>");
    for i in 1..=10 {
        html.push_str(&format!("<th>Column {i}</th>"));
    }
    html.push_str("</tr><tr>");
    for i in 1..=10 {
        html.push_str(&format!("<td>value {i}</td>"));
    }
    html.push_str("</tr></table>");
    let doc = document_from_html(&html);
    let rich = layout::rich_document(&doc).unwrap();
    let (layouts, _) = paginate(&doc, 1072, 1448);
    let labels: Vec<String> = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .filter_map(|u| match u {
            RichUnit::TableLabel(l) => Some(l.text.to_string()),
            _ => None,
        })
        .collect();
    for i in 1..=10 {
        assert!(
            labels
                .iter()
                .any(|l| l.starts_with(&format!("Column {i}: "))),
            "missing label {i}: {labels:?}"
        );
    }
    let row_p = 1usize;
    let row_lines: Vec<layout::RichLineBox> = layouts
        .iter()
        .flat_map(|p| p.units.iter())
        .filter_map(|u| match u {
            RichUnit::Line(l) if l.paragraph_index as usize == row_p => Some(l.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(row_lines.len(), 10);
    for l in &row_lines {
        let slice = &doc.chapters[0].paragraphs[row_p][l.start_byte as usize..l.end_byte as usize];
        assert!(slice.starts_with("value "));
        let label_x = l.x - 0.0;
        assert!(label_x > 64.0 + 20.0, "value should sit after its label");
    }
    // Header row text is kept on the page for search and anchors once.
    let header_mentions: usize = layouts
        .iter()
        .map(|p| {
            p.units
                .iter()
                .filter(|u| matches!(u, RichUnit::Line(l) if l.paragraph_index == 0))
                .count()
        })
        .sum();
    assert_eq!(
        header_mentions, 0,
        "stacked header uses labels, not raw lines"
    );
    let rich_meta = rich.chapters[0].paragraphs[0].table_row().unwrap();
    assert!(rich_meta.header);

    // Long table repeats its header row after a page break, and no row splits.
    let mut long = String::from("<table><tr><th>Name</th><th>Value</th></tr>");
    for i in 0..60 {
        long.push_str(&format!("<tr><td>Row {i}</td><td>{i}.5</td></tr>"));
    }
    long.push_str("</table>");
    let doc = document_from_html(&long);
    let (layouts, _) = paginate(&doc, 1072, 1448);
    let mut pages_with_rows = 0usize;
    let mut pages_with_header = 0usize;
    for page in &layouts {
        let has_rows = page
            .units
            .iter()
            .any(|u| matches!(u, RichUnit::Line(l) if l.paragraph_index > 0));
        let has_header = page
            .units
            .iter()
            .any(|u| matches!(u, RichUnit::Line(l) if l.paragraph_index == 0));
        if has_rows {
            pages_with_rows += 1;
            if has_header {
                pages_with_header += 1;
            }
        }
    }
    assert!(pages_with_rows >= 2, "long table should cross pages");
    assert_eq!(
        pages_with_rows, pages_with_header,
        "header repeats on every page holding table rows"
    );
    // Header paragraph appears in page chunks exactly once (not duplicated by repeats).
    let pages = {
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
        )
    };
    let header_chunks: usize = pages
        .iter()
        .map(|p| {
            p.paragraphs
                .iter()
                .filter(|pp| pp.paragraph_index == 0)
                .count()
        })
        .sum();
    assert_eq!(header_chunks, 1);
}

#[test]
fn table_cells_keep_offsets_for_search_highlights_and_saved_positions() {
    let html = r#"<p>Before table paragraph.</p><table><tr><th>Name</th><th>Count</th></tr><tr><td>Alpha</td><td>12.5</td></tr></table><p>After table paragraph.</p>"#;
    let doc = document_from_html(html);
    let row_idx = 2usize;
    let row_text = &doc.chapters[0].paragraphs[row_idx];
    assert_eq!(row_text, "Alpha 12.5");
    let alpha_start = row_text.find("Alpha").unwrap();
    let saved_anchor = doc.build_anchor(0, row_idx, alpha_start, alpha_start + 5);
    assert_eq!(saved_anchor.selected_text, "Alpha");
    let (layouts, _) = paginate(&doc, 1072, 1448);
    let mut matching_lines = 0usize;
    for page in &layouts {
        for unit in &page.units {
            if let RichUnit::Line(l) = unit {
                if l.paragraph_index as usize == row_idx {
                    assert!(l.start_byte as usize >= l.start_byte as usize);
                    if l.start_byte as usize <= alpha_start
                        && l.end_byte as usize >= alpha_start + 5
                    {
                        matching_lines += 1;
                        assert_eq!(
                            &row_text[l.start_byte as usize..l.end_byte as usize],
                            "Alpha"
                        );
                        assert!(matches!(unit, RichUnit::Line(_)));
                    }
                }
            }
        }
    }
    assert_eq!(matching_lines, 1);
    let words = ruelle_core::reader::search_book(&doc, &[], "Alpha", 10);
    assert_eq!(words.total_hits, 1);
    assert_eq!(words.hits[0].paragraph_index, row_idx);
    assert_eq!(words.hits[0].char_offset, alpha_start);
}

#[test]
fn definition_lists_and_callouts_tighten_spacing_with_left_rule() {
    let html = r#"<dl>
<dt>Term One</dt><dd>First definition body text with enough words to wrap onto a second line for measurement.</dd>
<dt>Term Two</dt><dd>Second definition body.</dd>
</dl>
<aside class="callout note"><h4>Note</h4><p>Keep the label directly above this callout text.</p></aside>
<aside class="tip"><h4>Tip</h4><p>Try the short example first.</p></aside>
<aside class="warning"><h4>Warning</h4><p>This action cannot be undone.</p></aside>"#;
    let doc = document_from_html(html);
    let rich = layout::rich_document(&doc).unwrap();
    let paras = &rich.chapters[0].paragraphs;
    let texts = &doc.chapters[0].paragraphs;
    let dt1 = paras
        .iter()
        .position(|p| p.block.kind == BlockKind::DefTerm)
        .unwrap();
    let dd1 = paras
        .iter()
        .position(|p| p.block.kind == BlockKind::DefDesc)
        .unwrap();
    assert!(paras[dt1].block.space_after_em <= 0.12);
    assert!(paras[dd1].block.space_after_em >= paras[dt1].block.space_after_em);
    let aside_heads: Vec<usize> = paras
        .iter()
        .enumerate()
        .filter(|(_, p)| p.block.aside() && matches!(p.block.kind, BlockKind::Heading(_)))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(aside_heads.len(), 3);
    for &i in &aside_heads {
        assert!(paras[i].block.space_after_em <= 0.12);
        assert!(paras[i + 1].block.aside());
    }
    let (layouts, _) = paginate(&doc, 1072, 1448);
    let mut dt_baseline = None;
    let mut dd_baseline = None;
    let mut aside_rules = 0usize;
    let mut head_baseline = 0.0;
    let mut body_baseline = 0.0;
    for page in &layouts {
        for unit in &page.units {
            match unit {
                RichUnit::Line(l) => {
                    if l.paragraph_index as usize == dt1 {
                        dt_baseline = Some(l.baseline);
                    }
                    if l.paragraph_index as usize == dd1 && dd_baseline.is_none() {
                        dd_baseline = Some(l.baseline);
                    }
                    if l.paragraph_index as usize == aside_heads[0] {
                        head_baseline = l.baseline;
                    }
                    if l.paragraph_index as usize == aside_heads[0] + 1 && body_baseline == 0.0 {
                        body_baseline = l.baseline;
                    }
                }
                RichUnit::Rule(r) if r.height > r.width && r.width < 8.0 => {
                    aside_rules += 1;
                }
                _ => {}
            }
        }
    }
    let dt_b = dt_baseline.unwrap();
    let dd_b = dd_baseline.unwrap();
    assert!(
        dd_b - dt_b <= 48.0 * 1.48 + 0.12 * 48.0 + 0.5,
        "dt->dd gap {}",
        dd_b - dt_b
    );
    assert!(body_baseline - head_baseline <= 48.0 * 1.48 + 0.12 * 48.0 + 5.0);
    assert!(
        aside_rules >= 3,
        "expected a left rule per callout: {aside_rules}"
    );
    let _ = texts;
}

#[test]
fn broken_tables_and_long_single_line_pre_are_bounded() {
    let long_line = "x".repeat(100_000);
    let html = format!(
        r#"<table><tr><td>Unclosed table<span>still text<tr><td>More
<table><tr><td>Outer<table><tr><td>Inner</td></tr></table>After</td></tr></table>
<table><tr><td></td><td></td><td></td></tr><tr><td>a</td><td>b</td></tr></table>
<table><tr>{}</tr><tr>{}</tr></table>
<pre>{long_line}</pre>"#,
        (0..200).map(|_| "<th>H</th>").collect::<String>(),
        (0..200).map(|_| "<td>v</td>").collect::<String>()
    );
    let start = Instant::now();
    let doc = document_from_html(&html);
    let rich = layout::rich_document(&doc).unwrap();
    assert!(!doc.chapters[0].paragraphs.is_empty());
    let pre_idx = rich.chapters[0]
        .paragraphs
        .iter()
        .position(|p| p.block.kind == BlockKind::Pre)
        .expect("long pre paragraph");
    assert_eq!(doc.chapters[0].paragraphs[pre_idx].chars().count(), 100_000);
    let (layouts, frame) = paginate(&doc, 1072, 1448);
    assert!(!layouts.is_empty());
    assert!(
        layouts.len() > 20,
        "long single-line pre should paginate, got {}",
        layouts.len()
    );
    for (pi, page) in layouts.iter().enumerate() {
        for unit in &page.units {
            match unit {
                RichUnit::Line(l) => {
                    assert!(l.x >= 64.0 - 0.5);
                    assert!(l.x + l.width <= 1072.0 - 64.0 + 0.5);
                    assert!(
                        l.baseline <= frame.last_baseline + 0.5,
                        "page {pi} line {l:?} last {}",
                        frame.last_baseline
                    );
                }
                RichUnit::Rule(r) => {
                    assert!(r.x >= 0.0 && r.x <= 1008.0);
                }
                _ => {}
            }
        }
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(8),
        "broken/long input took {elapsed:?}"
    );
}

#[test]
fn cells_with_paragraphs_stay_table_rows_and_layout_tables_flow() {
    let long = "word ".repeat(200);
    let html = format!(
        r#"<table><tr><th><p>Key</p></th><th><p>Meaning</p></th></tr>
<tr><td><p>One</p></td><td><p>First part.</p><p>Second part.</p></td></tr>
<tr><td>Two<br/>lines</td><td><div>Other</div></td></tr></table>
<table><tr><td><p>{long}</p><p>After the long text.</p></td><td><p>Side</p></td></tr></table>
<table><tr><td>Outer</td><td><table><tr><td>Inner a</td><td>Inner b</td></tr></table></td><td>Tail</td></tr></table>
<table><tr><td>Seen<img src="plate.svg" width="200" height="150"/></td><td>beside</td></tr></table>"#
    );
    let doc = document_from_html(&html);
    let rich = layout::rich_document(&doc).unwrap();
    let paras = &rich.chapters[0].paragraphs;
    let texts = &doc.chapters[0].paragraphs;
    assert_eq!(texts[0], "Key Meaning");
    assert_eq!(texts[1], "One First part. Second part.");
    assert_eq!(texts[2], "Two lines Other");
    for para in &paras[..3] {
        assert_eq!(para.table_row().expect("row").cells.len(), 2);
    }
    // A cell with long text flows as ordinary paragraphs, in order.
    assert!(texts[3].starts_with("word word"));
    assert!(texts[4].starts_with("After the long text."));
    assert!(paras[3].table_row().is_none() && paras[4].table_row().is_none());
    let all = texts.join(" ");
    for word in [
        "Side", "Outer", "Inner a", "Inner b", "Tail", "Seen", "beside",
    ] {
        assert_eq!(all.matches(word).count(), 1, "{word}");
    }
    let inner = texts.iter().position(|t| t == "Inner a Inner b").unwrap();
    assert_eq!(paras[inner].table_row().expect("inner row").cells.len(), 2);

    let (layouts, _) = paginate(&doc, 1072, 1448);
    let units = || layouts.iter().flat_map(|p| p.units.iter());
    let second: Vec<_> = units()
        .filter_map(|u| match u {
            RichUnit::Line(l) if l.paragraph_index == 1 => Some(l.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(second.len(), 3, "one key line and two paragraph lines");
    assert_eq!(second[1].x, second[2].x);
    assert!(units().any(|u| matches!(u, RichUnit::Image(i) if i.href.contains("plate"))));
}

/// Run with `RUELLE_EPUB_DIR=<dir> cargo test -p ruelle-core --test layout_quality -- --ignored --nocapture`.
#[test]
#[ignore = "needs RUELLE_EPUB_DIR"]
fn real_books_put_every_word_on_a_page_inside_the_margins() {
    let dir = std::env::var("RUELLE_EPUB_DIR").expect("RUELLE_EPUB_DIR");
    let typo = TypographySettings::default();
    let frame = default_frame(&typo, 1448);
    let right = 1072.0 - typo.margin_px as f32;
    let mut bad = 0usize;
    for (n, entry) in std::fs::read_dir(dir).unwrap().flatten().enumerate() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("epub") {
            continue;
        }
        let doc = BookDocument::open(&path).expect("book opens");
        let measure = TestMeasure;
        let layout = Layout {
            measure: &measure,
            frame,
        };
        let pages = Paginator::paginate_with(&doc, 1072, 1448, &typo, Some(layout));
        let Some((_, layouts)) = layout::rich_pages_for(&doc, 1072, 1448, &typo, frame) else {
            println!("{n}: no rich pages");
            continue;
        };
        let rich = layout::rich_document(&doc).unwrap();
        let mut covered: Vec<Vec<Vec<bool>>> = doc
            .chapters
            .iter()
            .map(|c| c.paragraphs.iter().map(|p| vec![false; p.len()]).collect())
            .collect();
        let (mut wide, mut low, mut images) = (0, 0, 0);
        for (page, units) in pages.iter().zip(layouts.iter()) {
            for unit in &units.units {
                match unit {
                    RichUnit::Line(l) => {
                        let para = &mut covered[page.chapter_index][l.paragraph_index as usize];
                        para[l.start_byte as usize..l.end_byte as usize].fill(true);
                        let is_wide = l.x + l.width > right + 2.0;
                        let is_low = l.baseline > frame.last_baseline + typo.font_size_px * 0.3;
                        wide += is_wide as usize;
                        low += is_low as usize;
                        if is_wide || is_low {
                            let para = &rich.chapters[page.chapter_index].paragraphs
                                [l.paragraph_index as usize];
                            println!(
                                "   off the page: chapter {} {l:?} {:?} {:?}",
                                page.chapter_index,
                                para.block.kind,
                                para.table_row()
                            );
                        }
                    }
                    RichUnit::Image(_) | RichUnit::InlineImage(_) => images += 1,
                    _ => {}
                }
            }
        }
        let (mut rows, mut lost, mut lost_header, mut total) = (0, 0, 0, 0);
        for (c, chapter) in doc.chapters.iter().enumerate() {
            for (p, text) in chapter.paragraphs.iter().enumerate() {
                let row = rich.chapters[c].paragraphs[p].table_row();
                rows += row.is_some() as usize;
                let missing = text
                    .char_indices()
                    .filter(|(b, ch)| !ch.is_whitespace() && *ch != '\u{ad}' && !covered[c][p][*b])
                    .count();
                total += text.len();
                if row.is_some_and(|r| r.header) {
                    lost_header += missing;
                } else {
                    if missing > 0 && lost < 40 {
                        println!(
                            "   chapter {c} paragraph {p} row {}: {missing} missing",
                            row.is_some()
                        );
                    }
                    lost += missing;
                }
            }
        }
        println!(
            "{n} {}: {total} bytes, {} pages, {rows} rows, {images} pictures, lost {lost}, \
             headers as labels {lost_header}, wide {wide}, low {low}",
            path.file_stem().unwrap().to_string_lossy(),
            pages.len()
        );
        bad += (lost + wide + low > 0) as usize;
    }
    assert_eq!(bad, 0, "{bad} books have text off the page");
}
