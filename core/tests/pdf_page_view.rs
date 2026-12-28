use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::pdf_page::{GreyPage, PdfBook, PdfPageKey, PdfZoom};
use ruelle_core::reader::{BookDocument, BookFormat, TypographySettings};
use ruelle_core::{AppState, PdfViewMode};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn save_doc(doc: &mut Document, path: &Path) {
    doc.save(path).unwrap();
}

fn simple_font(doc: &mut Document) -> lopdf::ObjectId {
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    })
}

fn text_page_pdf(path: &Path, pages: &[Vec<(f32, f32, String)>]) {
    text_page_pdf_box(path, pages, 595.0, 842.0);
}

fn text_page_pdf_box(path: &Path, pages: &[Vec<(f32, f32, String)>], box_w: f32, box_h: f32) {
    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for lines in pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for (x, y, text) in lines {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    (*x).into(),
                    (*y).into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(text.as_str())],
            ));
        }
        ops.push(Operation::new("ET", vec![]));
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), box_w.into(), box_h.into()],
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    save_doc(&mut doc, path);
}

fn jpeg_rgb(w: u16, h: u16, f: impl Fn(u16, u16) -> [u8; 3]) -> Vec<u8> {
    let mut data = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        for x in 0..w {
            data.extend_from_slice(&f(x, y));
        }
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, 85);
    enc.encode(&data, w, h, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    out
}

fn jpeg_grey(w: u16, h: u16, f: impl Fn(u16, u16) -> u8) -> Vec<u8> {
    let data: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| f(x, y))
        .collect();
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 90)
        .encode(&data, w, h, jpeg_encoder::ColorType::Luma)
        .unwrap();
    out
}

/// A full-page JPEG with an optional grey JPEG soft mask.
struct Layer {
    jpeg: Vec<u8>,
    size: (u32, u32),
    mask: Option<(Vec<u8>, (u32, u32))>,
}

fn image_page_pdf(path: &Path, jpeg: &[u8], w: u32, h: u32) {
    let layer = Layer {
        jpeg: jpeg.to_vec(),
        size: (w, h),
        mask: None,
    };
    layers_page_pdf(path, &[layer], None);
}

/// One page of full-page image layers, with a text in the given render mode.
fn layers_page_pdf(path: &Path, layers: &[Layer], text_mode: Option<i64>) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let image = |(w, h): (u32, u32), space: &str| {
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => space,
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        }
    };
    let mut operations = Vec::new();
    if let Some(mode) = text_mode {
        operations.extend([
            Operation::new("BT", vec![]),
            Operation::new("Tr", vec![mode.into()]),
            Operation::new("Tf", vec!["F1".into(), 40.into()]),
            Operation::new("Td", vec![60.into(), 60.into()]),
            Operation::new("Tj", vec![Object::string_literal("Searchable words")]),
            Operation::new("ET", vec![]),
        ]);
    }
    let mut xobjects = lopdf::Dictionary::new();
    for (i, layer) in layers.iter().enumerate() {
        let mut dict = image(layer.size, "DeviceRGB");
        if let Some((mask, size)) = &layer.mask {
            let id = doc.add_object(Stream::new(image(*size, "DeviceGray"), mask.clone()));
            dict.set("SMask", id);
        }
        let name = format!("Im{i}");
        xobjects.set(
            name.clone(),
            doc.add_object(Stream::new(dict, layer.jpeg.clone())),
        );
        operations.extend([
            Operation::new("q", vec![]),
            Operation::new(
                "cm",
                vec![
                    595.into(),
                    0.into(),
                    0.into(),
                    842.into(),
                    0.into(),
                    0.into(),
                ],
            ),
            Operation::new("Do", vec![name.into()]),
            Operation::new("Q", vec![]),
        ]);
    }
    let content = Content { operations };
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    let font = simple_font(&mut doc);
    let resources = doc.add_object(dictionary! {
        "XObject" => xobjects,
        "Font" => dictionary! { "F1" => font },
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => resources,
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
    doc.trailer.set("Root", catalog_id);
    save_doc(&mut doc, path);
}

fn wait_page(pdf: &PdfBook, key: PdfPageKey) -> Option<Arc<GreyPage>> {
    let start = Instant::now();
    loop {
        pdf.poll_page(&key);
        if let Some((k, page)) = pdf.displayed_page() {
            if k == key {
                return Some(page);
            }
        }
        if pdf.failed_for(&key) {
            return None;
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("page render timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn book_state(dir: &Path, name: &str, pdf: &Path) -> AppState {
    let mut state = AppState::open(dir.join(format!("{name}.db")), 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&ruelle_core::store::StoredBook {
            id: "b1".into(),
            title: "Test PDF".into(),
            author: "Author".into(),
            format: "pdf".into(),
            file_path: Some(pdf.to_string_lossy().into_owned()),
            file_sha256: "sha-pdf".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    state
}

#[test]
fn pdf_page_renders_text_and_crops_odd_even_margins_with_outlier() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("margins.pdf");
    // Odd pages have text from x=60..400, even from x=170..500; page 5 is an
    // outlier extending further left. All should stay un-cut.
    let words = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"];
    let pages: Vec<Vec<(f32, f32, String)>> = (0..6)
        .map(|i| {
            let (mut x0, x1) = if i % 2 == 0 {
                (60.0, 420.0)
            } else {
                (170.0, 510.0)
            };
            let mut lines = Vec::new();
            for line in 0..8 {
                if i == 4 && line == 5 {
                    x0 = 25.0;
                }
                lines.push((
                    x0,
                    (760 - line * 30) as f32,
                    format!(
                        "{} margin sample line {} of readable text on this PDF page",
                        words[i], line
                    ),
                ));
            }
            let _ = x1;
            lines
        })
        .collect();
    text_page_pdf(&path, &pages);

    let pdf = PdfBook::open(&path).unwrap();
    assert_eq!(pdf.page_count, 6);
    let odd = pdf.crop_for_page(0);
    let even = pdf.crop_for_page(1);
    assert!(
        odd.x0 < even.x0,
        "odd/even boxes differ: {odd:?} vs {even:?}"
    );
    assert!(odd.x0 > 0.0 && odd.x1 < 1.0);
    // Render normal page and check ink is visible and no error.
    let key = pdf.key_for(0, 0, 1072, 1448, PdfZoom::FitPage);
    pdf.request_page(0, 0, 1072, 1448, PdfZoom::FitPage);
    let page = wait_page(&pdf, key).expect("page rendered");
    assert_eq!(page.width, 1072);
    assert_eq!(page.height, 1448);
    assert!(page.pixels.iter().any(|&v| v < 128));

    // Outlier page 4 (unsampled) extends left of the odd crop box. It must
    // render with the larger box, not clip its left edge.
    let k4 = pdf.key_for(4, 0, 1072, 1448, PdfZoom::FitPage);
    pdf.request_page(4, 0, 1072, 1448, PdfZoom::FitPage);
    let p4 = wait_page(&pdf, k4).expect("outlier rendered");
    let mut left = p4.width;
    for y in 0..p4.height {
        for x in 0..left {
            if p4.pixels[(y * p4.width + x) as usize] < 128 {
                left = x;
                break;
            }
        }
    }
    assert!(
        left > 20 && left < 120,
        "outlier content was clipped or missing (leftmost ink at {left})"
    );
}

#[test]
fn scan_page_with_yellow_paper_is_normalised_and_reduced_jpeg_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.pdf");
    let jpeg = jpeg_rgb(1800, 2400, |x, y| {
        let ink =
            (200..1500).contains(&x) && (300..2200).contains(&y) && (x / 24 + y / 24) % 4 == 0;
        if ink {
            [40, 38, 30]
        } else {
            [226, 214, 168]
        }
    });
    image_page_pdf(&path, &jpeg, 1800, 2400);
    let pdf = PdfBook::open(&path).unwrap();
    assert!(!pdf.has_text());
    let key = pdf.key_for(0, 0, 1072, 1448, PdfZoom::FitPage);
    pdf.request_page(0, 0, 1072, 1448, PdfZoom::FitPage);
    let page = wait_page(&pdf, key).expect("scan rendered");
    // Paper becomes near white and ink dark.
    let paper = page.pixels[(100 * 1072 + 100) as usize];
    assert!(paper > 240, "paper pixel {paper}");
    let dark = page.pixels.iter().filter(|&&v| v < 80).count();
    assert!(dark > 1000, "dark ink pixels {dark}");
    let stats = pdf.stats();
    assert_eq!(stats.errors, 0);
}

#[test]
fn fit_width_shows_a_jpeg_scan_undistorted_and_part_by_part() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.pdf");
    // A black square near the top and another near the bottom.
    let (w, h) = (1190u16, 1684u16);
    let jpeg = jpeg_rgb(w, h, |x, y| {
        let square = |x0: u16, y0: u16| (x0..x0 + 200).contains(&x) && (y0..y0 + 200).contains(&y);
        if square(400, 200) || square(700, 1400) {
            [0; 3]
        } else {
            [255; 3]
        }
    });
    image_page_pdf(&path, &jpeg, w as u32, h as u32);
    let pdf = PdfBook::open(&path).unwrap();
    // 1190 wide: one image pixel is one screen pixel.
    let (vw, vh) = (1190u32, 900u32);
    let ink = |page: &GreyPage| -> (u32, u32, u32, u32) {
        let mut found = (u32::MAX, u32::MAX, 0, 0);
        for (i, _) in page.pixels.iter().enumerate().filter(|(_, &v)| v < 128) {
            let (x, y) = (i as u32 % vw, i as u32 / vw);
            found = (
                found.0.min(x),
                found.1.min(y),
                found.2.max(x),
                found.3.max(y),
            );
        }
        found
    };
    let near = |got: (u32, u32, u32, u32), want: (u32, u32, u32, u32)| {
        let close = |a: u32, b: u32| a.abs_diff(b) <= 3;
        assert!(
            close(got.0, want.0)
                && close(got.1, want.1)
                && close(got.2, want.2)
                && close(got.3, want.3),
            "ink at {got:?}, expected {want:?}"
        );
    };
    let parts = pdf.parts_for_page(0, vw, vh, PdfZoom::FitWidth);
    assert_eq!(parts, 2);
    let render = |part: usize| {
        pdf.request_page(0, part, vw, vh, PdfZoom::FitWidth);
        wait_page(&pdf, pdf.key_for(0, part, vw, vh, PdfZoom::FitWidth)).expect("part")
    };
    near(ink(&render(0)), (400, 200, 600, 400));
    // The last part ends at the bottom of the page.
    near(ink(&render(1)), (700, 616, 900, 816));
}

#[test]
fn layered_scan_draws_masked_ink_on_white_paper_under_invisible_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layers.pdf");
    let paper = |_: u16, _: u16| [214, 206, 188];
    let layers = [
        Layer {
            jpeg: jpeg_rgb(400, 566, paper),
            size: (400, 566),
            mask: None,
        },
        Layer {
            jpeg: jpeg_rgb(1190, 1684, |_, _| [30, 28, 26]),
            size: (1190, 1684),
            mask: Some((
                jpeg_grey(1190, 1684, |x, y| {
                    let line = (200..1000).contains(&x) && (300..1300).contains(&y);
                    if line && (y / 20) % 2 == 0 {
                        255
                    } else {
                        0
                    }
                }),
                (1190, 1684),
            )),
        },
    ];
    let render = |mode: i64| {
        layers_page_pdf(&path, &layers, Some(mode));
        let pdf = PdfBook::open(&path).unwrap();
        assert!(pdf.has_text());
        pdf.request_page(0, 0, 595, 842, PdfZoom::FitPage);
        wait_page(&pdf, pdf.key_for(0, 0, 595, 842, PdfZoom::FitPage)).expect("page")
    };
    let page = render(3);
    let at = |x: usize, y: usize| page.pixels[y * 595 + x];
    assert!(at(50, 50) > 245, "paper {}", at(50, 50));
    assert!(at(300, 205) < 20, "ink {}", at(300, 205));
    assert!(at(300, 215) > 235, "between lines {}", at(300, 215));
}

#[test]
fn zoom_fit_width_produces_overlapping_parts_and_turns_between_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tall.pdf");
    let lines: Vec<(f32, f32, String)> = (0..40)
        .map(|i| {
            (
                40.0,
                1360.0 - i as f32 * 32.0,
                format!("Line {i} of a tall PDF page with content down its length."),
            )
        })
        .collect();
    text_page_pdf_box(&path, &[lines], 595.0, 1400.0);
    let pdf = PdfBook::open(&path).unwrap();
    let parts = pdf.parts_for_page(0, 1072, 1448, PdfZoom::FitWidth);
    assert!(parts >= 2, "expected multiple parts, got {parts}");
    let p0 = pdf.key_for(0, 0, 1072, 1448, PdfZoom::FitWidth);
    pdf.request_page(0, 0, 1072, 1448, PdfZoom::FitWidth);
    let first = wait_page(&pdf, p0).expect("part 0");
    let p1 = pdf.key_for(0, 1, 1072, 1448, PdfZoom::FitWidth);
    pdf.request_page(0, 1, 1072, 1448, PdfZoom::FitWidth);
    let second = wait_page(&pdf, p1).expect("part 1");
    assert_ne!(
        first.pixels, second.pixels,
        "next part must show more of the page"
    );
}

#[test]
fn pdf_text_flows_across_pages_joins_paragraphs_and_keeps_page_locators() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flow.pdf");
    let p1 = vec![
        (
            60.0,
            760.0,
            "This paragraph begins on the first PDF page and continues without".to_string(),
        ),
        (
            60.0,
            740.0,
            "ending on this page because the sentence is not finished yet".to_string(),
        ),
    ];
    let p2 = vec![
        (
            60.0,
            760.0,
            "on the next page with a broken hy-".to_string(),
        ),
        (
            60.0,
            740.0,
            "phenated word and then ends the sentence.".to_string(),
        ),
        (
            60.0,
            700.0,
            "A new paragraph starts here and ends cleanly.".to_string(),
        ),
    ];
    let p3 = vec![(
        60.0,
        760.0,
        "Another page starts a fresh sentence here.".to_string(),
    )];
    text_page_pdf(&path, &[p1, p2, p3]);
    let doc = BookDocument::open(&path).unwrap();
    assert_eq!(doc.format, BookFormat::Pdf);
    assert_eq!(
        doc.chapters.len(),
        1,
        "pages flow in one chapter without headings"
    );
    let para0 = &doc.chapters[0].paragraphs[0];
    assert!(para0.contains("yet on the next page"), "joined: {para0}");
    assert!(para0.contains("hyphenated word"), "hyphen joined: {para0}");
    assert_eq!(
        doc.pdf_page_for_char(0, 0, 0),
        Some(1),
        "paragraph starts on page 1"
    );
    let later = para0.find("next page").unwrap();
    let later_char = para0[..later].chars().count();
    assert_eq!(doc.pdf_page_for_char(0, 0, later_char), Some(2));
    let anchor = doc.build_anchor(0, 0, later_char, later_char + 4);
    assert_eq!(anchor.source_anchor_value.as_deref(), Some("2"));
    let pages =
        ruelle_core::reader::Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
    assert!(!pages.is_empty());
    assert_eq!(pages[0].locator, "pdf:page:1");
    // Page 1 and page 2 content are in one chapter/paragraph and flow
    // without a forced break between PDF pages.
    assert_eq!(pages[0].locator, "pdf:page:1");
    let joined = pages
        .iter()
        .flat_map(|p| p.paragraphs.iter())
        .any(|pp| pp.text.contains("yet on the next page"));
    assert!(joined);
}

#[test]
fn saved_progress_and_highlights_resolve_after_pdf_text_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.pdf");
    let mut pages = Vec::new();
    for page in 1..=4 {
        let mut lines = vec![
            (280.0, 810.0, format!("{page}")),
            (50.0, 790.0, "Running Head".to_string()),
        ];
        for line in 0..12 {
            lines.push((
                60.0,
                760.0 - line as f32 * 24.0,
                format!(
                    "Page {page} line {line} carries enough readable text to fill the screen and keep the reading place clear."
                ),
            ));
        }
        lines.push((
            60.0,
            760.0 - 12.0 * 24.0,
            format!("Page {page} has the target phrase alpha{page} beta{page} for the reader."),
        ));
        lines.push((280.0, 50.0, format!("- {page} -")));
        pages.push(lines);
    }
    text_page_pdf(&path, &pages);
    let db = dir.path().join("saved.db");
    let mut state = book_state(dir.path(), "saved", &path);
    state.open_book(0);
    assert!(state.set_pdf_view_mode(PdfViewMode::Text));
    let start = Instant::now();
    loop {
        state.poll_background();
        if state.books[0].pdf_text_loaded {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("text extraction timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!state.books[0]
        .document
        .chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .any(|p| p.contains("Running Head") || p.contains("- 2 -")));
    let (chapter, para, selected, start_char, end_char) = {
        let doc = &state.books[0].document;
        let mut found = None;
        for chapter in &doc.chapters {
            for (pi, p) in chapter.paragraphs.iter().enumerate() {
                if let Some(byte_start) = p.find("target phrase alpha3 beta3") {
                    let start_char = p[..byte_start].chars().count();
                    let end_char = start_char + "target phrase alpha3 beta3".chars().count();
                    found = Some((
                        chapter.index,
                        pi,
                        "target phrase alpha3 beta3".to_string(),
                        start_char,
                        end_char,
                    ));
                }
            }
        }
        found.expect("target phrase paragraph")
    };
    let anchor = state.books[0]
        .document
        .build_anchor(chapter, para, start_char, end_char);
    assert_eq!(anchor.source_anchor_value.as_deref(), Some("3"));
    let hl_idx = state.add_highlight_span(
        "b1".into(),
        (chapter, para),
        Some((start_char, end_char)),
        selected.clone(),
        String::new(),
        ruelle_protocol::HighlightColour::Sage,
        vec![],
    );
    assert_eq!(state.highlights[hl_idx].selected_text, selected);
    let stored = state.store.list_highlight_rows().unwrap();
    assert_eq!(stored[0].selected_text.as_deref(), Some(selected.as_str()));

    let page3 = state.books[0].text_page_for_pdf_page(2);
    assert!(state.jump_to_page(page3));
    let saved_locator = state
        .store
        .get_progress("b1")
        .unwrap()
        .unwrap()
        .locator
        .clone();
    assert!(saved_locator.starts_with("pdf:page:"), "{saved_locator}");
    drop(state);

    let reopened = AppState::open(&db, 1072, 1448).unwrap();
    let mut state = reopened;
    state.open_book(0);
    assert_eq!(state.books[0].pdf_view_mode, PdfViewMode::Text);
    let start = Instant::now();
    loop {
        state.poll_background();
        if state.books[0].pdf_text_loaded {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("text extraction timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let book = &state.books[0];
    assert_eq!(
        book.pages[book.current_page].locator, saved_locator,
        "saved PDF page position stays put"
    );
    let saved_page = &book.pages[book.current_page];
    let covers3 = saved_page.paragraphs.iter().any(|pp| {
        let end = pp.start_char + pp.text.chars().count();
        book.document
            .pdf_pages_for_range(
                saved_page.chapter_index,
                pp.paragraph_index,
                pp.start_char,
                end,
            )
            .contains(&3)
    });
    assert!(covers3, "saved position covers source PDF page 3");
    let hl = &state.highlights[0];
    let para_text = &book.document.chapters[hl.chapter_index].paragraphs[hl.paragraph_index];
    assert!(para_text.contains(&selected));
    assert_eq!(hl.start_char, Some(start_char));
    assert_eq!(hl.end_char, Some(end_char));
    assert_eq!(
        book.document
            .pdf_page_for_char(hl.chapter_index, hl.paragraph_index, start_char),
        Some(3)
    );
}

#[test]
fn switching_page_and_text_keeps_the_pdf_place_and_progress_format() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("switch.pdf");
    let mut pages = Vec::new();
    for i in 1..=8 {
        let mut lines = Vec::new();
        for line in 0..18 {
            lines.push((
                60.0,
                (790 - line * 28) as f32,
                format!(
                    "Page {i} line {line}: this page carries enough readable text to fill a screen of its own and make the reading place clear."
                ),
            ));
        }
        pages.push(lines);
    }
    text_page_pdf(&path, &pages);
    let mut state = book_state(dir.path(), "switch", &path);
    state.open_book(0);
    assert_eq!(state.books[0].pdf_view_mode, PdfViewMode::Page);
    assert!(!state.books[0].pdf_text_loaded, "text extracted lazily");
    assert!(state.books[0].total_pages == 8);
    for _ in 0..2 {
        state.next_page();
    }
    assert_eq!(state.books[0].current_page, 2);
    let prog = state.store.get_progress("b1").unwrap().unwrap();
    assert_eq!(prog.locator, "pdf:page:3");

    assert!(state.set_pdf_view_mode(PdfViewMode::Text));
    let start = Instant::now();
    loop {
        state.poll_background();
        if state.books[0].pdf_text_loaded {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("text extraction timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let book = &state.books[0];
    let loc = book
        .pages
        .get(book.current_page)
        .map(|p| p.locator.clone())
        .unwrap();
    assert!(
        loc == "pdf:page:3" || loc == "pdf:page:2",
        "landed at {loc}"
    );
    assert!(book.pages.get(book.current_page).is_some());
    assert!(book.document.chapters[0]
        .paragraphs
        .iter()
        .any(|p| p.contains("Page 3")));

    // Back to Page stays at the same PDF page.
    assert!(state.set_pdf_view_mode(PdfViewMode::Page));
    assert_eq!(state.books[0].current_page, 2);
    assert_eq!(state.books[0].total_pages, 8);
}

#[test]
fn pdf_choice_is_kept_per_book_and_no_text_pdf_hides_text() {
    let dir = tempfile::tempdir().unwrap();
    let text_path = dir.path().join("text.pdf");
    text_page_pdf(
        &text_path,
        &[vec![(
            60.0,
            760.0,
            "Some readable text in this PDF page.".to_string(),
        )]],
    );
    let image_path = dir.path().join("image.pdf");
    let jpeg = jpeg_rgb(300, 420, |_, _| [220, 210, 170]);
    image_page_pdf(&image_path, &jpeg, 300, 420);

    let db = dir.path().join("prefs.db");
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    for (id, path) in [("b1", &text_path), ("b2", &image_path)] {
        state
            .store
            .upsert_book(&ruelle_core::store::StoredBook {
                id: id.into(),
                title: id.into(),
                author: "A".into(),
                format: "pdf".into(),
                file_path: Some(path.to_string_lossy().into_owned()),
                file_sha256: format!("sha-{id}"),
                file_size: 1,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "reading".into(),
                updated_at: "2026-12-19T00:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            })
            .unwrap();
    }
    state.reload_from_store().unwrap();
    state.open_book(0);
    assert!(state.books[0].pdf_has_text());
    assert!(state.set_pdf_view_mode(PdfViewMode::Text));
    assert!(state.set_pdf_zoom(PdfZoom::FitWidth));
    state.open_book(1);
    assert!(!state.books[1].pdf_has_text());
    assert!(!state.set_pdf_view_mode(PdfViewMode::Text));
    // Reopen store: book 1 keeps Text, book 2 stayed Page.
    let mut reopened = AppState::open(&db, 1072, 1448).unwrap();
    let i1 = reopened.books.iter().position(|b| b.id == "b1").unwrap();
    reopened.open_book(i1);
    assert_eq!(reopened.books[i1].pdf_view_mode, PdfViewMode::Text);
    assert_eq!(reopened.books[i1].pdf_zoom, PdfZoom::FitWidth);
    let i2 = reopened.books.iter().position(|b| b.id == "b2").unwrap();
    reopened.open_book(i2);
    assert_eq!(reopened.books[i2].pdf_view_mode, PdfViewMode::Page);
    assert_eq!(reopened.books[i2].pdf_zoom, PdfZoom::FitPage);
}

#[test]
fn broken_pdf_shows_error_and_absurd_page_is_refused_without_crashing() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.pdf");
    std::fs::write(&broken, b"%PDF-1.5\nnot a real pdf").unwrap();
    let mut state = book_state(dir.path(), "broken", &broken);
    state.open_book(0);
    assert!(state.books[0].open_failed);
    assert!(state.books[0].document.chapters[0].paragraphs[0].contains("could not open"));

    // A page claiming an absurd size renders a blank page with its number,
    // never hangs or allocates it.
    let huge = dir.path().join("huge.pdf");
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 999999.into(), 999999.into()],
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
    save_doc(&mut doc, &huge);
    let pdf = PdfBook::open(&huge).unwrap();
    let key = pdf.key_for(0, 0, 1072, 1448, PdfZoom::FitPage);
    pdf.request_page(0, 0, 1072, 1448, PdfZoom::FitPage);
    assert!(wait_page(&pdf, key).is_none());
    assert!(pdf.failed_for(&key));
}

#[test]
fn opening_a_pdf_does_not_extract_text_until_needed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lazy.pdf");
    let words = ["alpha", "bravo", "charlie"];
    let pages: Vec<Vec<(f32, f32, String)>> = (0..3)
        .map(|i| {
            vec![(
                60.0,
                760.0,
                format!(
                    "Lazy text with {} word is waiting to be extracted.",
                    words[i]
                ),
            )]
        })
        .collect();
    text_page_pdf(&path, &pages);
    let mut state = book_state(dir.path(), "lazy", &path);
    let start = Instant::now();
    state.open_book(0);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "opening stays fast"
    );
    let pdf = state.books[0].pdf.as_ref().unwrap().clone();
    assert!(
        !pdf.text_requested(),
        "opening must not start text extraction"
    );
    assert!(!state.books[0].pdf_text_loaded);
    // Search triggers background extraction without blocking.
    state.open_book_search();
    state.book_search_query = "waiting".into();
    state.run_book_search();
    assert!(state.book_search_results.hits.is_empty());
    assert!(pdf.text_requested());
    let wait = Instant::now();
    while !state.books[0].pdf_text_loaded {
        state.poll_background();
        if wait.elapsed() > Duration::from_secs(20) {
            panic!("background text extraction timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(state.book_search_results.hits.len(), 3);
    // Opening a search result shows Text for this visit only.
    assert!(state.select_book_search_hit(0));
    assert_eq!(state.screen, ruelle_core::Screen::Reader);
    assert_eq!(state.books[0].pdf_view_mode, PdfViewMode::Text);
    assert!(!state.pdf_view_modes.contains_key("b1"));
}

#[test]
fn old_saved_position_and_old_highlight_land_at_the_right_pdf_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.pdf");
    let mut pages = Vec::new();
    for i in 1..=5 {
        let mut lines = Vec::new();
        for line in 0..10 {
            lines.push((
                60.0,
                (780 - line * 30) as f32,
                format!("Page {i} line {line}: legacy saved reading position and highlight text."),
            ));
        }
        pages.push(lines);
    }
    text_page_pdf(&path, &pages);
    let mut state = book_state(dir.path(), "old", &path);
    // Old saved position: Ruelle pdf:page locator from the text release.
    state
        .store
        .save_progress(&ruelle_core::store::StoredProgress {
            book_id: "b1".into(),
            locator: "pdf:page:4".into(),
            chapter_index: 3,
            page_index: 3,
            total_pages: 5,
            percent: 75,
            updated_at: "2026-12-18T00:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: true,

            reopen_pending: false,
        })
        .unwrap();
    // Old PDF highlight: source anchor is the page number, no CFI range.
    state
        .store
        .upsert_annotation(&ruelle_core::store::StoredAnnotation {
            note_id: "h-old".into(),
            book_id: "b1".into(),
            kind: ruelle_protocol::NoteKind::Note,
            selected_text: Some("Page 4 line 3".into()),
            content: "old note".into(),
            highlight_colour: ruelle_protocol::HighlightColour::Sage,
            cfi_range: None,
            source_anchor_kind: ruelle_protocol::SourceAnchorKind::PdfPage,
            source_anchor_value: Some("4".into()),
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec![],
            created_at: "2026-12-18T00:00:00Z".into(),
            updated_at: "2026-12-18T00:00:00Z".into(),
            base_updated_at: None,
            deleted_at: None,
            dirty: false,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    state.open_book(0);
    assert_eq!(
        state.books[0].current_page, 3,
        "old pdf:page:4 opens on page 4"
    );

    // Opening an old highlight switches to Text for this visit, resolves the
    // paragraph, and lands near page 4.
    assert!(state.open_highlight(0));
    let start = Instant::now();
    loop {
        state.poll_background();
        if state.books[0].pdf_text_loaded && state.annotation_sheet_open {
            break;
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("highlight text load timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(state.annotation_sheet_open);
    let book = &state.books[0];
    assert_eq!(book.pdf_view_mode, PdfViewMode::Text);
    assert!(
        !state.pdf_view_modes.contains_key("b1"),
        "kept choice unchanged"
    );
    let page = book.pages.get(book.current_page).unwrap();
    assert!(
        page.locator == "pdf:page:4" || page.locator == "pdf:page:3",
        "highlight page locator {}",
        page.locator
    );
    let hl = &state.highlights[0];
    assert!(hl.selected_text.contains("Page 4 line 3"));
    assert!(book
        .document
        .chapters
        .get(hl.chapter_index)
        .is_some_and(|c| c.paragraphs.get(hl.paragraph_index).is_some()));
}

#[test]
fn text_flows_without_a_screen_break_per_pdf_page() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shortpages.pdf");
    let pages: Vec<Vec<(f32, f32, String)>> = (1..=4)
        .map(|i| {
            vec![
                (60.0, 760.0, format!("Page {i} short opening line.")),
                (
                    60.0,
                    735.0,
                    "This page fits with the others on one screen.".to_string(),
                ),
            ]
        })
        .collect();
    text_page_pdf(&path, &pages);
    let doc = BookDocument::open(&path).unwrap();
    let pages =
        ruelle_core::reader::Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
    assert_eq!(pages.len(), 1, "four short PDF pages flow on one screen");
    assert_eq!(pages[0].locator, "pdf:page:1");
}

#[test]
fn cache_never_grows_past_three_pages_when_turning_fast() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("many.pdf");
    let pages: Vec<Vec<(f32, f32, String)>> = (1..=8)
        .map(|i| vec![(60.0, 760.0, format!("Rendered page {i} text."))])
        .collect();
    text_page_pdf(&path, &pages);
    let pdf = PdfBook::open(&path).unwrap();
    for page in 0..8 {
        pdf.request_page(page, 0, 1072, 1448, PdfZoom::FitPage);
    }
    let key = pdf.key_for(7, 0, 1072, 1448, PdfZoom::FitPage);
    let _ = wait_page(&pdf, key);
    let stats = pdf.stats();
    assert!(
        stats.max_cache_len <= 3,
        "cache grew to {}",
        stats.max_cache_len
    );
    assert!(stats.dropped > 0 || stats.max_cache_len <= 3);
}

#[test]
fn headings_start_new_text_chapters_and_screens_break_only_there() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chapters.pdf");
    let mut pages = Vec::new();
    for i in 0..3 {
        pages.push(vec![
            (60.0, 780.0, "Alpha Chapter".to_string()),
            (60.0, 740.0, format!("Alpha body {i} continues the flowing text of this chapter with enough words for a paragraph.")),
        ]);
    }
    for i in 0..3 {
        pages.push(vec![
            (60.0, 780.0, "Beta Chapter".to_string()),
            (60.0, 740.0, format!("Beta body {i} continues the flowing text of the next chapter with enough words for a paragraph.")),
        ]);
    }
    text_page_pdf(&path, &pages);
    let doc = BookDocument::open(&path).unwrap();
    assert_eq!(
        doc.chapters.len(),
        2,
        "{:?}",
        doc.chapters.iter().map(|c| &c.title).collect::<Vec<_>>()
    );
    assert_eq!(doc.chapters[0].spine_index, 0);
    assert_eq!(doc.chapters[1].spine_index, 3);
    assert_eq!(doc.toc.len(), 2);
    let rendered =
        ruelle_core::reader::Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
    let mut seen_ch = Vec::new();
    for p in &rendered {
        if seen_ch.last() != Some(&p.chapter_index) {
            seen_ch.push(p.chapter_index);
        }
    }
    assert_eq!(seen_ch, vec![0, 1], "only chapters start new screens");
}

/// `cargo test --release -p ruelle-core --test pdf_page_view bench_large_colour_scan -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_large_colour_scan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large-scan.pdf");
    let jpeg = jpeg_rgb(3600, 4800, |x, y| {
        if (240..3300).contains(&x) && (300..4500).contains(&y) && ((x / 36 + y / 36) % 5 == 0) {
            [55, 50, 40]
        } else {
            [232, 220, 170]
        }
    });
    image_page_pdf(&path, &jpeg, 3600, 4800);
    let t = Instant::now();
    let pdf = PdfBook::open(&path).unwrap();
    let open_ms = t.elapsed().as_millis();
    let key = pdf.key_for(0, 0, 1072, 1448, PdfZoom::FitPage);
    let t = Instant::now();
    pdf.request_page(0, 0, 1072, 1448, PdfZoom::FitPage);
    let page = wait_page(&pdf, key).expect("large scan rendered");
    let page_ms = t.elapsed().as_millis();
    let _ = page;
    let peak = std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:").map(|v| v.trim().to_string()))
        .unwrap_or_default();
    println!("large colour scan 3600x4800: open={open_ms} ms page={page_ms} ms peak={peak}");
}
