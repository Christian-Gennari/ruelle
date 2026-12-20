//! Rich layout positions, hit-box coordinates and font consistency with the
//! real bundled fonts (including the Greek and monospace fallbacks).

use ruelle_core::hyphenation::Language;
use ruelle_core::layout::parse::parse_chapter;
use ruelle_core::layout::{
    self, FontFace, LaidItem, RichDocument, RichInlineImageBox, RichLayoutRequest, RichLineBox,
    RichPageLayout, RichUnit,
};
use ruelle_core::reader::{
    BookDocument, Chapter, Layout, LineMeasure, PageFrame, Paginator, Typeface, TypographySettings,
};
use ruelle_shell::draw;
use ruelle_shell::FontPack;
use std::sync::Arc;
use tiny_skia::Pixmap;

struct ShellMeasure<'a> {
    fonts: &'a FontPack,
}

impl LineMeasure for ShellMeasure<'_> {
    fn wrap(&self, text: &str, typeface: Typeface, font_px: f32, max_w: f32) -> Vec<String> {
        let font = match typeface {
            Typeface::Libron => &self.fonts.libron,
            Typeface::Serif => &self.fonts.serif,
            Typeface::Sans => &self.fonts.sans,
        };
        draw::wrap_text(font, text, font_px, max_w)
    }
    fn rich_layout_supported(&self) -> bool {
        true
    }
    fn layout_rich(&self, request: &RichLayoutRequest<'_>) -> Option<Vec<LaidItem>> {
        Some(draw::layout_rich(
            request,
            &self.fonts.serif,
            &self.fonts.serif_italic,
            &self.fonts.display,
            &self.fonts.sans,
            &self.fonts.sans_bold,
            &self.fonts.mono,
            &self.fonts.libron,
            &self.fonts.libron_italic,
            &self.fonts.libron_bold,
            &self.fonts.libron_bold_italic,
        ))
    }
    fn measure_rich(
        &self,
        request: &RichLayoutRequest<'_>,
        byte_start: usize,
        byte_end: usize,
        char_start: u32,
        _char_end: u32,
    ) -> f32 {
        draw::measure_rich_range(
            request,
            byte_start,
            byte_end,
            char_start,
            &self.fonts.serif,
            &self.fonts.serif_italic,
            &self.fonts.display,
            &self.fonts.sans,
            &self.fonts.sans_bold,
            &self.fonts.mono,
            &self.fonts.libron,
            &self.fonts.libron_italic,
            &self.fonts.libron_bold,
            &self.fonts.libron_bold_italic,
        )
    }
    fn measure_face(&self, text: &str, face: FontFace, size_px: f32) -> f32 {
        let font = match face {
            FontFace::Serif => &self.fonts.serif,
            FontFace::SerifItalic => &self.fonts.serif_italic,
            FontFace::SerifBold => &self.fonts.display,
            FontFace::Sans => &self.fonts.sans,
            FontFace::SansBold => &self.fonts.sans_bold,
            FontFace::Mono => &self.fonts.mono,
            FontFace::Libron => &self.fonts.libron,
            FontFace::LibronItalic => &self.fonts.libron_italic,
            FontFace::LibronBold => &self.fonts.libron_bold,
            FontFace::LibronBoldItalic => &self.fonts.libron_bold_italic,
        };
        draw::measure_text(font, text, size_px)
    }
}

fn document_from_html(html: &str, language: Language) -> BookDocument {
    let wrapped = format!("<html><body>{html}</body></html>");
    let parsed = parse_chapter(&wrapped, "ch.xhtml", Some(language), |_| Some((24, 24)));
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
        Some(language),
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

struct Snapshot {
    lines: Vec<RichLineBox>,
    images: Vec<RichInlineImageBox>,
}

fn snapshots(doc: &BookDocument, fonts: &FontPack) -> Vec<Snapshot> {
    let typo = TypographySettings::default();
    let frame = PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: 1448.0 - 36.0,
        paragraph_gap: typo.font_size_px * 0.52,
    };
    let measure = ShellMeasure { fonts };
    let _ = Paginator::paginate_with(
        doc,
        1072,
        1448,
        &typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (_, layouts) = layout::rich_pages_for(doc, 1072, 1448, &typo, frame).unwrap();
    layouts
        .iter()
        .map(|page: &RichPageLayout| {
            let mut lines = Vec::new();
            let mut images = Vec::new();
            for unit in &page.units {
                match unit {
                    RichUnit::Line(l) => lines.push(l.clone()),
                    RichUnit::InlineImage(i) => images.push(i.clone()),
                    _ => {}
                }
            }
            Snapshot { lines, images }
        })
        .collect()
}

fn images_for_line(snap: &Snapshot, line_index: usize) -> Vec<RichInlineImageBox> {
    snap.images
        .iter()
        .filter(|i| i.line_index as usize == line_index)
        .cloned()
        .collect()
}

fn char_slice<'a>(text: &'a str, line: &RichLineBox) -> &'a str {
    &text[line.start_byte as usize..line.end_byte as usize]
}

#[test]
fn code_line_with_indent_positions_and_width_consistency() {
    let fonts = FontPack::load_default().expect("fonts");
    let html = "<pre>  let total = 0;</pre>";
    let doc = document_from_html(html, Language::English);
    let rich = layout::rich_document(&doc).unwrap();
    let para = &rich.chapters[0].paragraphs[0];
    let text = &doc.chapters[0].paragraphs[0];
    assert_eq!(text, "let total = 0;");
    let snaps = snapshots(&doc, &fonts);
    let (snap, line_idx) = snaps
        .iter()
        .enumerate()
        .find_map(|(si, s)| {
            s.lines
                .iter()
                .position(|l| l.paragraph_index == 0)
                .map(|li| (si, li))
        })
        .map(|(si, li)| (&snaps[si], li))
        .expect("code line");
    let line = &snap.lines[line_idx];
    assert!(
        line.x > 64.0 + 10.0,
        "code line must carry its indent: {line:?}"
    );
    let imgs = images_for_line(snap, line_idx);
    let metrics =
        draw::rich_line_positions_with_images(&fonts, Typeface::Libron, para, text, line, &imgs);
    let drawn_end = *metrics.char_x.last().unwrap() - line.x;
    assert!(
        (drawn_end - line.width).abs() < 0.8,
        "code drawn {} vs measured {}",
        drawn_end,
        line.width
    );
    let mut pixmap = Pixmap::new(1072, 1448).unwrap();
    let drawn = draw::draw_rich_line_with_images(
        &mut pixmap,
        &fonts,
        Typeface::Libron,
        para,
        text,
        line,
        &imgs,
    );
    let draw_end = *drawn.char_x.last().unwrap() - line.x;
    assert!((draw_end - metrics.char_x.last().unwrap() + line.x).abs() < 0.1);
    assert_eq!(line.paragraph_index, 0);
    // A highlight on "total" lands inside this line and starts after "let ".
    let total = text.find("total").unwrap();
    let local = total - line.start_byte as usize;
    let x0 = metrics.char_x[local];
    let x1 = metrics.char_x[local + 5];
    assert!(x0 >= line.x - 0.5);
    assert!(x1 > x0 + 10.0);
    assert!(x1 <= line.x + line.width + 0.5);
    assert!(line.start_char <= total as u32 && line.end_char >= (total + 5) as u32);
}

#[test]
fn small_icon_line_offsets_highlights_and_draw_width_match() {
    let fonts = FontPack::load_default().expect("fonts");
    let html = r#"<p>Start <img src="icon.svg" width="24" height="24"/> after icon words.</p>"#;
    let doc = document_from_html(html, Language::English);
    let rich = layout::rich_document(&doc).unwrap();
    let para = &rich.chapters[0].paragraphs[0];
    let text = &doc.chapters[0].paragraphs[0];
    let snaps = snapshots(&doc, &fonts);
    let (snap, line_idx) = snaps
        .iter()
        .enumerate()
        .find_map(|(si, s)| {
            s.lines
                .iter()
                .position(|l| l.paragraph_index == 0)
                .map(|li| (si, li))
        })
        .map(|(si, li)| (&snaps[si], li))
        .expect("icon line");
    let line = &snap.lines[line_idx];
    let imgs = images_for_line(snap, line_idx);
    assert_eq!(imgs.len(), 1, "one inline icon on the line");
    let icon = &imgs[0];
    assert!(icon.x >= line.x);
    assert!(icon.x + icon.width <= line.x + line.width + 0.5);
    assert!(icon.y + icon.height <= line.baseline + 25.0);
    let metrics =
        draw::rich_line_positions_with_images(&fonts, Typeface::Libron, para, text, line, &imgs);
    let drawn_end = *metrics.char_x.last().unwrap() - line.x;
    assert!(
        (drawn_end - line.width).abs() < 1.0,
        "icon line drawn {} vs measured {}",
        drawn_end,
        line.width
    );
    let after = text.find("after").unwrap() as u32;
    let local_after = (after - line.start_char) as usize;
    let x_after = metrics.char_x[local_after];
    assert!(
        x_after >= icon.x + icon.width - 0.5,
        "text after icon starts at {x_after}, icon ends {}",
        icon.x + icon.width
    );
    let start = text.find("Start").unwrap() as u32;
    let local_start = (start - line.start_char) as usize;
    let x_start_end = metrics.char_x[local_start + 5];
    assert!(
        x_start_end <= icon.x + 0.5,
        "highlight on Start must not jump over icon: {x_start_end} > {}",
        icon.x
    );
    let mut pixmap = Pixmap::new(1072, 1448).unwrap();
    let drawn = draw::draw_rich_line_with_images(
        &mut pixmap,
        &fonts,
        Typeface::Libron,
        para,
        text,
        line,
        &imgs,
    );
    assert_eq!(
        drawn.char_x.last().unwrap().to_bits(),
        metrics.char_x.last().unwrap().to_bits()
    );
}

#[test]
fn table_cell_highlights_have_right_x_ranges_and_paragraph() {
    let fonts = FontPack::load_default().expect("fonts");
    let html = r#"<table><tr><th>Name</th><th>Count</th></tr><tr><td>Alpha</td><td>12.5</td></tr></table>"#;
    let doc = document_from_html(html, Language::English);
    let rich = layout::rich_document(&doc).unwrap();
    let row_idx = 1usize;
    let para = &rich.chapters[0].paragraphs[row_idx];
    let text = &doc.chapters[0].paragraphs[row_idx];
    assert_eq!(text, "Alpha 12.5");
    let alpha_start = text.find("Alpha").unwrap() as u32;
    let count_start = text.find("12.5").unwrap() as u32;
    let snaps = snapshots(&doc, &fonts);
    let mut found_alpha = false;
    let mut found_count = false;
    let mut count_line_x = 0.0f32;
    let mut alpha_line_x = 0.0f32;
    for (si, snap) in snaps.iter().enumerate() {
        for (li, line) in snap.lines.iter().enumerate() {
            if line.paragraph_index as usize != row_idx {
                continue;
            }
            let imgs = images_for_line(snap, li);
            let metrics = draw::rich_line_positions_with_images(
                &fonts,
                Typeface::Libron,
                para,
                text,
                line,
                &imgs,
            );
            let local = |ch: u32| (ch - line.start_char) as usize;
            if line.start_char <= alpha_start && line.end_char >= alpha_start + 5 {
                let x0 = metrics.char_x[local(alpha_start)];
                let x1 = metrics.char_x[local(alpha_start + 5)];
                assert!(x1 > x0);
                assert!(x0 >= line.x - 0.5 && x1 <= line.x + line.width + 0.5);
                assert_eq!(char_slice(text, line), "Alpha");
                alpha_line_x = line.x;
                found_alpha = true;
            }
            if line.start_char <= count_start && line.end_char >= count_start + 4 {
                let x0 = metrics.char_x[local(count_start)];
                let x1 = metrics.char_x[local(count_start + 4)];
                assert!(x1 > x0);
                assert!(x0 >= line.x - 0.5 && x1 <= line.x + line.width + 0.5);
                assert_eq!(char_slice(text, line), "12.5");
                // Right aligned numeric cell: text ends at the column right edge.
                assert!((x1 - (line.x + line.width)).abs() < 0.8, "{line:?} {x1}");
                count_line_x = line.x;
                found_count = true;
            }
            // A line from the header or another paragraph never claims row chars.
            if line.paragraph_index as usize != row_idx {
                assert!(!(line.start_char <= alpha_start && line.end_char > alpha_start));
            }
            let _ = si;
        }
    }
    assert!(found_alpha && found_count);
    assert!(alpha_line_x < count_line_x);
}

#[test]
fn greek_and_mono_fallback_draw_and_measure_widths_match() {
    let fonts = FontPack::load_default().expect("fonts");
    let html = r#"<p>Ἑλληνικὴ βιβλιοθήκη καὶ λόγος</p><pre>Ἑλληνικὴ βιβλιοθήκη</pre><p>Mixed Ελληνικά and latin words together.</p>"#;
    let doc = document_from_html(html, Language::Greek);
    let rich = layout::rich_document(&doc).unwrap();
    let snaps = snapshots(&doc, &fonts);
    let mut checked = 0usize;
    let mut pixmap = Pixmap::new(1072, 1448).unwrap();
    for (p_idx, para) in rich.chapters[0].paragraphs.iter().enumerate() {
        let text = &doc.chapters[0].paragraphs[p_idx];
        for snap in &snaps {
            for (li, line) in snap.lines.iter().enumerate() {
                if line.paragraph_index as usize != p_idx {
                    continue;
                }
                let imgs = images_for_line(snap, li);
                let metrics = draw::rich_line_positions_with_images(
                    &fonts,
                    Typeface::Libron,
                    para,
                    text,
                    line,
                    &imgs,
                );
                let drawn = draw::draw_rich_line_with_images(
                    &mut pixmap,
                    &fonts,
                    Typeface::Libron,
                    para,
                    text,
                    line,
                    &imgs,
                );
                let pos_end = *metrics.char_x.last().unwrap() - line.x;
                let draw_end = *drawn.char_x.last().unwrap() - line.x;
                assert!(
                    (pos_end - line.width).abs() < 1.2,
                    "p{p_idx} {:?}: positions width {pos_end} vs measured {} line {:?}",
                    char_slice(text, line),
                    line.width,
                    line
                );
                assert!(
                    (draw_end - line.width).abs() < 1.2,
                    "p{p_idx} {:?}: draw width {draw_end} vs measured {}",
                    char_slice(text, line),
                    line.width
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 3, "checked {checked} Greek/mixed lines");
}

struct HashText(std::collections::hash_map::DefaultHasher);

impl std::fmt::Write for HashText {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        std::hash::Hasher::write(&mut self.0, s.as_bytes());
        Ok(())
    }
}

fn debug_hash(value: &dyn std::fmt::Debug) -> u64 {
    use std::fmt::Write;
    let mut out = HashText(std::collections::hash_map::DefaultHasher::new());
    write!(out, "{value:?}").unwrap();
    std::hash::Hasher::finish(&out.0)
}

/// Prints one hash per real book and setting, to compare two versions.
/// `RUELLE_EPUB_DIR=<dir> cargo test --release -p ruelle-shell
/// --test layout_quality -- --ignored --nocapture`.
#[test]
#[ignore = "needs RUELLE_EPUB_DIR"]
fn real_book_layout_hashes() {
    let dir = std::env::var("RUELLE_EPUB_DIR").expect("RUELLE_EPUB_DIR");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "epub"))
        .collect();
    files.sort();
    let fonts = FontPack::load_default().expect("fonts");
    let measure = ShellMeasure { fonts: &fonts };
    for path in files {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let Ok(doc) = BookDocument::open(&path) else {
            println!("{name}: does not open");
            continue;
        };
        let text = debug_hash(&(&doc.title, &doc.author, &doc.chapters, &doc.toc));
        println!("{name} text {text:016x}");
        for (size, line_height, margin_px, typeface) in [
            (48.0, 1.48, 64, Typeface::Serif),
            (36.0, 1.3, 40, Typeface::Sans),
            (61.0, 1.6, 110, Typeface::Serif),
            (90.0, 1.48, 64, Typeface::Serif),
        ] {
            let typo = TypographySettings {
                font_size_px: size,
                line_height,
                margin_px,
                typeface,
                ..TypographySettings::default()
            };
            let frame = PageFrame {
                first_baseline: 36.0 + size,
                last_baseline: 1448.0 - 132.0,
                paragraph_gap: size * 0.52,
            };
            let layout = Layout {
                measure: &measure,
                frame,
            };
            let pages = Paginator::paginate_with(&doc, 1072, 1448, &typo, Some(layout));
            let boxes = layout::rich_pages_for(&doc, 1072, 1448, &typo, frame)
                .map(|(_, layouts)| debug_hash(&layouts));
            if let Ok(out) = std::env::var("RUELLE_LAYOUT_OUT") {
                let (_, layouts) = layout::rich_pages_for(&doc, 1072, 1448, &typo, frame).unwrap();
                let text: String = (pages.iter().zip(layouts.iter()))
                    .map(|(page, layout)| format!("{page:?}\n{layout:?}\n"))
                    .collect();
                std::fs::write(format!("{out}/{name}-{size}.txt"), text).unwrap();
            }
            println!(
                "{name} {size} pages {} {:016x} {boxes:x?}",
                pages.len(),
                debug_hash(&pages)
            );
        }
    }
}
