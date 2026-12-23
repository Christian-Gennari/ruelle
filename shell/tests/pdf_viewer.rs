use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::reader::Typeface;
use ruelle_core::{AppState, FooterProgress, PdfViewMode, PdfZoom, Screen};
use ruelle_platform::{
    DeviceProfile, Display, DisplaySpec, HardwareButton, InputEvent, Rect, RefreshMode,
};
use ruelle_shell::{Action, FontPack, Shell};
use std::path::Path;
use std::time::{Duration, Instant};

struct TestDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
    flushes: Vec<RefreshMode>,
}

impl TestDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
            flushes: Vec::new(),
        }
    }
}

impl Display for TestDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }
    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
    fn flush(&mut self, _rect: Rect, mode: RefreshMode) {
        self.flushes.push(mode);
    }
}

fn text_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for page in 1..=2 {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for line in 0..26 {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    40.into(),
                    (800 - line * 26).into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {page} line {line}: Ruelle page view renders this line with real PDF layout and text."
                ))],
            ));
        }
        ops.push(Operation::new("ET", vec![]));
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
            "MediaBox" => vec![0.into(), 0.0.into(), 595.into(), 900.into()],
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn state_with_pdf(dir: &Path, pdf: &Path) -> AppState {
    let mut state = AppState::open(dir.join("ruelle.db"), 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&ruelle_core::store::StoredBook {
            id: "b1".into(),
            title: "PDF Book".into(),
            author: "Author".into(),
            format: "pdf".into(),
            file_path: Some(pdf.to_string_lossy().into_owned()),
            file_sha256: "sha".into(),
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

fn wait_for<F: FnMut(&mut Shell, &mut TestDisplay) -> bool>(
    shell: &mut Shell,
    display: &mut TestDisplay,
    mut ready: F,
) {
    let start = Instant::now();
    loop {
        shell.poll_background(display);
        if ready(shell, display) {
            return;
        }
        if start.elapsed() > Duration::from_secs(20) {
            panic!("background work timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn pdf_opens_in_page_view_with_pdf_display_rows_and_zoom_parts() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("book.pdf");
    text_pdf(&pdf);
    let mut shell = Shell::new(
        state_with_pdf(dir.path(), &pdf),
        FontPack::load_default().unwrap(),
    );
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    assert_eq!(shell.state.screen, Screen::Reader);
    assert!(shell.state.books[0].is_pdf_page_view());
    assert_eq!(shell.state.books[0].current_page, 0);
    assert_eq!(shell.state.books[0].total_pages, 2);
    assert!(shell.hit_center(&Action::NextPage).is_some());
    let pdf_handle = shell.state.books[0].pdf.clone().unwrap();
    wait_for(&mut shell, &mut display, |_, _| {
        let key = pdf_handle.key_for(0, 0, 1072, 1448, PdfZoom::FitPage);
        pdf_handle.displayed_page().is_some_and(|(k, _)| k == key)
    });

    // Centre tap opens the reader menu; Display sheet in Page view hides
    // typography controls and offers Page (View, Zoom, Theme) + Light.
    let (cx, cy) = shell.hit_center(&Action::ToggleReaderOverlay).unwrap();
    shell.handle_input(InputEvent::TouchUp { x: cx, y: cy }, &mut display);
    assert!(shell.state.reader_overlay_open);
    shell.apply_action(Action::ToggleTypography, &mut display);
    assert!(shell.state.typography_sheet_open);
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Page),
        &mut display,
    );
    assert!(shell.state.books[0].pdf_has_text());
    assert!(shell
        .hit_center(&Action::SetPdfViewMode(PdfViewMode::Page))
        .is_some());
    assert!(shell
        .hit_center(&Action::SetPdfViewMode(PdfViewMode::Text))
        .is_some());
    assert!(shell
        .hit_center(&Action::SetPdfZoom(PdfZoom::FitPage))
        .is_some());
    assert!(shell
        .hit_center(&Action::SetPdfZoom(PdfZoom::FitWidth))
        .is_some());
    assert!(shell.hit_center(&Action::SetNightMode(true)).is_some());
    assert!(shell.hit_center(&Action::SetNightMode(false)).is_some());
    assert!(shell.hit_center(&Action::FontLarger).is_none());
    assert!(shell
        .hit_center(&Action::SetTypeface(Typeface::Sans))
        .is_none());
    assert!(shell.hit_center(&Action::SetLineHeightStop(0)).is_none());
    assert!(shell.hit_center(&Action::SetMarginStop(0)).is_none());
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Light),
        &mut display,
    );
    assert!(shell.hit_center(&Action::FrontlightDelta(10)).is_some());
    assert!(shell.hit_center(&Action::SetNightMode(true)).is_none());

    // Fit width splits the tall page into overlapping parts; a page turn
    // advances the part before the page.
    shell.apply_action(Action::SetPdfZoom(PdfZoom::FitWidth), &mut display);
    assert_eq!(shell.state.books[0].pdf_zoom, PdfZoom::FitWidth);
    shell.apply_action(Action::CloseReaderOverlay, &mut display);
    let parts = pdf_handle.parts_for_page(0, 1072, 1448, PdfZoom::FitWidth);
    assert!(parts >= 2, "expected parts, got {parts}");
    shell.apply_action(Action::NextPage, &mut display);
    assert_eq!(shell.state.books[0].current_page, 0);
    assert_eq!(shell.state.books[0].pdf_part, 1);
    let key1 = pdf_handle.key_for(0, 1, 1072, 1448, PdfZoom::FitWidth);
    wait_for(&mut shell, &mut display, |_, _| {
        pdf_handle.displayed_page().is_some_and(|(k, _)| k == key1)
    });
    shell.apply_action(Action::PrevPage, &mut display);
    assert_eq!(shell.state.books[0].pdf_part, 0);
    assert_eq!(shell.state.books[0].current_page, 0);
}

#[test]
fn pdf_text_view_overlays_the_notice_and_page_view_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("strip.pdf");
    text_pdf(&pdf);
    let mut state = state_with_pdf(dir.path(), &pdf);
    // At this spacing the second-last line crosses the top of the strip.
    state.typography.line_height = 1.30;
    let mut shell = Shell::new(state, FontPack::load_default().unwrap());
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    wait_for(&mut shell, &mut display, |shell, _| {
        shell.state.books[0].pdf_text_loaded
    });
    shell.state.books[0].percent = 0;
    shell.state.books[0].remote_percent = Some(44);
    shell.render(&mut display, RefreshMode::Full);
    assert_eq!(shell.state.books[0].pdf_view_mode, PdfViewMode::Text);
    let (w, h) = (1072u32, 1448u32);
    let strip_top = h - 108;
    let pages_before: Vec<String> = shell.state.books[0]
        .pages
        .iter()
        .map(|p| p.locator.clone())
        .collect();
    let total_before = shell.state.books[0].total_pages;
    let with_notice = display.pixels.clone();
    for action in [Action::JumpToRemoteProgress, Action::DismissRemoteProgress] {
        let rect = shell
            .hit_areas()
            .into_iter()
            .find(|(_, a)| *a == action)
            .map(|(r, _)| r)
            .unwrap_or_else(|| panic!("{action:?} missing on PDF text page"));
        assert!(rect.y >= strip_top, "{action:?} covers PDF text: {rect:?}");
        assert!(
            rect.width >= 107 && rect.height >= 107,
            "{action:?} {rect:?}"
        );
    }
    shell.apply_action(Action::DismissRemoteProgress, &mut display);
    let without_notice = display.pixels.clone();
    let mut cleared_rows = 0;
    for y in 0..strip_top as usize {
        let row = y * w as usize * 4;
        let row_end = row + w as usize * 4;
        if with_notice[row..row_end] != without_notice[row..row_end] {
            cleared_rows += 1;
            let paper = &with_notice[row..row + 4];
            assert!(
                with_notice[row..row_end]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| px.as_slice() == paper),
                "PDF text line above the strip left a half-cut glyph on row {y}"
            );
        }
    }
    assert!(
        cleared_rows > 0,
        "the notice overlay must clear the overlapping PDF text line"
    );
    assert_eq!(
        shell.state.books[0]
            .pages
            .iter()
            .map(|p| p.locator.clone())
            .collect::<Vec<_>>(),
        pages_before,
        "the notice must not change PDF text pagination"
    );
    assert_eq!(shell.state.books[0].total_pages, total_before);

    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Page), &mut display);
    assert!(shell.state.books[0].is_pdf_page_view());
    assert!(shell.hit_center(&Action::DismissRemoteProgress).is_none());
    assert!(shell.hit_center(&Action::JumpToRemoteProgress).is_none());
}

#[test]
fn pdf_text_view_draws_the_optional_progress_footer_without_book_chapter_reflow() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("progress.pdf");
    text_pdf(&pdf);
    let mut state = state_with_pdf(dir.path(), &pdf);
    state.typography.footer_progress = FooterProgress::Book;
    let mut shell = Shell::new(state, FontPack::load_default().unwrap());
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    wait_for(&mut shell, &mut display, |shell, _| {
        shell.state.books[0].pdf_text_loaded
    });
    let spec = display.spec();
    let pixel_has_ink = |pixels: &[u8]| {
        // 300 PPI: the compact progress strip is the last 56 px.
        let strip_top = spec.height as usize - 56;
        let row_bytes = spec.width as usize * 4;
        pixels[strip_top * row_bytes..]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
    };
    assert!(
        pixel_has_ink(&display.pixels),
        "PDF Text view draws the Book progress footer"
    );
    let book = &shell.state.books[0];
    let locators: Vec<String> = book.pages.iter().map(|p| p.locator.clone()).collect();
    let (page, total) = (book.current_page, book.total_pages);
    display.flushes.clear();
    shell.apply_action(
        Action::SetFooterProgress(FooterProgress::Chapter),
        &mut display,
    );
    assert_eq!(display.flushes.last().copied(), Some(RefreshMode::Partial));
    let book = &shell.state.books[0];
    assert_eq!(
        book.pages
            .iter()
            .map(|p| p.locator.clone())
            .collect::<Vec<_>>(),
        locators
    );
    assert_eq!(book.current_page, page);
    assert_eq!(book.total_pages, total);
    assert!(
        pixel_has_ink(&display.pixels),
        "PDF Text view draws the Chapter progress footer"
    );
}

#[test]
fn switching_pdf_to_text_loads_background_and_keeps_text_controls() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("book.pdf");
    text_pdf(&pdf);
    let mut shell = Shell::new(
        state_with_pdf(dir.path(), &pdf),
        FontPack::load_default().unwrap(),
    );
    let mut display = TestDisplay::new(DeviceProfile::ClaraBw);
    shell.apply_action(Action::OpenBook(0), &mut display);
    shell.apply_action(Action::NextPage, &mut display);
    assert_eq!(shell.state.books[0].current_page, 1);

    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Text), &mut display);
    assert_eq!(shell.state.books[0].pdf_view_mode, PdfViewMode::Text);
    wait_for(&mut shell, &mut display, |shell, _| {
        shell.state.books[0].pdf_text_loaded
    });
    let book = &shell.state.books[0];
    assert!(book.total_pages >= 1);
    assert!(book.pages[book.current_page]
        .locator
        .starts_with("pdf:page:"));

    shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    shell.apply_action(Action::ToggleTypography, &mut display);
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Text),
        &mut display,
    );
    assert!(shell.hit_center(&Action::FontLarger).is_some());
    assert!(shell
        .hit_center(&Action::SetPdfViewMode(PdfViewMode::Page))
        .is_none());
    // The Page tab holds the View row alongside Margins, Theme, and Progress.
    shell.apply_action(
        Action::SetDisplayTab(ruelle_core::DisplayTab::Page),
        &mut display,
    );
    assert!(shell
        .hit_center(&Action::SetPdfViewMode(PdfViewMode::Page))
        .is_some());
    assert!(shell.hit_center(&Action::SetMarginStop(0)).is_some());
    assert!(shell.hit_center(&Action::SetNightMode(true)).is_some());
    assert!(shell
        .hit_center(&Action::SetFooterProgress(
            ruelle_core::FooterProgress::Book
        ))
        .is_some());
    // Switching back keeps the place and restores page view.
    shell.apply_action(Action::SetPdfViewMode(PdfViewMode::Page), &mut display);
    assert!(shell.state.books[0].is_pdf_page_view());
    assert_eq!(shell.state.books[0].current_page, 1);
    assert_eq!(shell.state.books[0].total_pages, 2);
    let _ = HardwareButton::PageNext;
}
