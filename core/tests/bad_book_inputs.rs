use ruelle_core::reader::{BookDocument, Paginator, TypographySettings};
use ruelle_core::store::{StoredBook, StoredProgress};
use ruelle_core::{AppState, Screen};
use std::io::Write;
use std::path::Path;

type ZipFiles<'a> = Vec<(&'a str, &'a [u8])>;

fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    for (name, data) in files {
        z.start_file(*name, opts).unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap();
}

fn simple_epub(path: &Path, chapter: &[u8]) {
    write_zip(
        path,
        &[
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            (
                "OEBPS/content.opf",
                br#"<?xml version="1.0"?><package><metadata><title>Test Book</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ),
            ("OEBPS/ch1.xhtml", chapter),
        ],
    );
}

fn state_with_book(dir: &Path, name: &str, file: &Path) -> AppState {
    let db = dir.join(name);
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Test Book".into(),
            author: "Author".into(),
            format: if file.extension().is_some_and(|e| e == "pdf") {
                "pdf".into()
            } else {
                "epub".into()
            },
            file_path: Some(file.to_string_lossy().into_owned()),
            file_sha256: "sha".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-09T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    state.open_book(0);
    assert_eq!(state.screen, Screen::Reader);
    assert!(state.books[0].total_pages >= 1);
    assert!(!state.books[0].pages.is_empty());
    let page_ok = state.books[0]
        .pages
        .get(state.books[0].current_page)
        .is_some();
    assert!(page_ok);
    state
}

#[test]
fn broken_epub_inputs_give_the_error_page_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty.epub", Vec::new()),
        (
            "truncated.epub",
            b"PK\x03\x04broken zip central directory".to_vec(),
        ),
        ("random.epub", (0..=255u8).cycle().take(4096).collect()),
    ];
    for (name, bytes) in cases {
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        assert!(BookDocument::open(&path).is_err(), "{name}");
        let mut state = state_with_book(dir.path(), &format!("{name}.db"), &path);
        assert!(state.books[0].open_failed, "{name}");
        let text = state.books[0].document.chapters[0].paragraphs.join(" ");
        assert!(text.contains("could not open"), "{name}: {text}");
        state.jump_to_chapter(0);
        state.next_page();
        state.prev_page();
        state.book_search_query = "missing".into();
        state.run_book_search();
    }
}

#[test]
fn missing_or_invalid_epub_container_opf_and_ncx_do_not_panic() {
    let dir = tempfile::tempdir().unwrap();
    let bad: Vec<(&str, ZipFiles<'_>)> = vec![
        (
            "no_rootfile.epub",
            vec![("META-INF/container.xml", b"<container><rootfiles></rootfiles></container>")],
        ),
        (
            "invalid_container.epub",
            vec![("META-INF/container.xml", b"<container><rootfiles>")],
        ),
        (
            "missing_opf.epub",
            vec![(
                "META-INF/container.xml",
                br#"<container><rootfiles><rootfile full-path="missing.opf"/></rootfiles></container>"#,
            )],
        ),
    ];
    for (name, files) in bad {
        let path = dir.path().join(name);
        write_zip(&path, &files);
        assert!(BookDocument::open(&path).is_err(), "{name}");
        let state = state_with_book(dir.path(), &format!("{name}.db"), &path);
        assert!(state.books[0].open_failed, "{name}");
        assert!(state.books[0].document.chapters[0].paragraphs[0].contains("could not open"));
    }

    // Truncated OPF XML may parse enough to show its placeholder, or fail to
    // the error page; either way the book must open into a usable reader.
    let invalid_opf = dir.path().join("invalid_opf.epub");
    write_zip(
        &invalid_opf,
        &[
            (
                "META-INF/container.xml",
                br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
            ),
            ("content.opf", b"<package><metadata><title>Broken"),
        ],
    );
    let valid_xml_or_error = BookDocument::open(&invalid_opf);
    let state = state_with_book(dir.path(), "invalid_opf.db", &invalid_opf);
    match valid_xml_or_error {
        Ok(doc) => assert!(!doc.chapters.is_empty()),
        Err(_) => assert!(state.books[0].open_failed),
    }

    // Missing NCX/nav is normal: the chapters still open.
    let no_nav = dir.path().join("no_nav.epub");
    write_zip(
        &no_nav,
        &[
            (
                "META-INF/container.xml",
                br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
            ),
            (
                "content.opf",
                br#"<package><metadata><title>No Nav</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ),
            ("ch1.xhtml", b"<html><body><p>Readable chapter text.</p></body></html>"),
        ],
    );
    let doc = BookDocument::open(&no_nav).unwrap();
    assert_eq!(doc.title, "No Nav");
    assert_eq!(doc.chapters[0].paragraphs, vec!["Readable chapter text."]);
    let state = state_with_book(dir.path(), "no_nav.db", &no_nav);
    assert!(!state.books[0].open_failed);
}

#[test]
fn invalid_utf8_empty_chapters_and_odd_paths_are_safe() {
    let dir = tempfile::tempdir().unwrap();
    let invalid_utf8 = dir.path().join("invalid_utf8.epub");
    write_zip(
        &invalid_utf8,
        &[
            (
                "META-INF/container.xml",
                br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
            ),
            (
                "content.opf",
                br#"<package><metadata><title>Bad Utf8</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ),
            ("ch1.xhtml", b"<html><body><p>\xff\xfe bad</p></body></html>"),
        ],
    );
    let state = state_with_book(dir.path(), "invalid_utf8.db", &invalid_utf8);
    assert!(!state.books[0].open_failed);
    assert!(!state.books[0].document.chapters.is_empty());

    let empty = dir.path().join("empty_chapter.epub");
    simple_epub(&empty, b"<html><body><p></p></body></html>");
    let state = state_with_book(dir.path(), "empty.db", &empty);
    assert!(!state.books[0].open_failed);
    assert!(!state.books[0].pages.is_empty());

    let odd = dir.path().join("odd.epub");
    write_zip(
        &odd,
        &[
            (
                "META-INF/container.xml",
                br#"<container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#,
            ),
            (
                "content.opf",
                br#"<package><metadata><title>Odd</title></metadata><manifest><item id="c1" href="../../ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
            ),
            ("ch1.xhtml", b"<html><body><p>Odd path text.</p></body></html>"),
        ],
    );
    let doc = BookDocument::open(&odd).unwrap();
    assert_eq!(doc.chapters[0].paragraphs, vec!["Odd path text."]);
    let state = state_with_book(dir.path(), "odd.db", &odd);
    assert!(!state.books[0].open_failed);
}

#[test]
fn deeply_nested_xhtml_does_not_overflow_the_stack() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep.epub");
    let mut chapter = String::from("<html><body>");
    for _ in 0..10_000 {
        chapter.push_str("<div>");
    }
    chapter.push_str("<p>Deep text here.</p>");
    for _ in 0..10_000 {
        chapter.push_str("</div>");
    }
    chapter.push_str("</body></html>");
    simple_epub(&path, chapter.as_bytes());
    let doc = BookDocument::open(&path).unwrap();
    assert!(doc.chapters[0]
        .paragraphs
        .iter()
        .any(|p| p.contains("Deep text")));
    let pages = Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
    assert!(!pages.is_empty());
    let state = state_with_book(dir.path(), "deep.db", &path);
    assert!(!state.books[0].open_failed);
}

#[test]
fn broken_encrypted_and_zero_page_pdfs_are_safe() {
    use lopdf::{dictionary, Document, Object, StringFormat};
    let dir = tempfile::tempdir().unwrap();

    let broken = dir.path().join("broken.pdf");
    std::fs::write(&broken, b"%PDF-1.5\nthis is not a real pdf").unwrap();
    assert!(BookDocument::open(&broken).is_err());
    let state = state_with_book(dir.path(), "broken.db", &broken);
    assert!(state.books[0].open_failed);

    let empty = dir.path().join("empty.pdf");
    std::fs::write(&empty, b"").unwrap();
    assert!(BookDocument::open(&empty).is_err());

    let zero = dir.path().join("zero.pdf");
    {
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
        doc.save(&zero).unwrap();
    }
    let zero_doc = BookDocument::open(&zero).unwrap();
    assert_eq!(zero_doc.chapters.len(), 1);
    assert!(zero_doc.chapters[0].paragraphs[0].contains("Empty PDF"));
    let state = state_with_book(dir.path(), "zero.db", &zero);
    assert!(!state.books[0].open_failed);

    let encrypted = dir.path().join("encrypted.pdf");
    {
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
        let enc_id = doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 1,
            "R" => 2,
            "O" => Object::String(b"0123456789abcdef".to_vec(), StringFormat::Literal),
            "U" => Object::String(b"0123456789abcdef".to_vec(), StringFormat::Literal),
            "P" => -4,
        });
        doc.trailer.set("Root", catalog_id);
        doc.trailer.set("Encrypt", enc_id);
        doc.save(&encrypted).unwrap();
    }
    match BookDocument::open(&encrypted) {
        Ok(doc) => {
            assert!(!doc.chapters.is_empty());
            let pages = Paginator::paginate(&doc, 1072, 1448, &TypographySettings::default());
            assert!(!pages.is_empty());
            let state = state_with_book(dir.path(), "enc.db", &encrypted);
            assert!(!state.books[0].open_failed);
        }
        Err(_) => {
            // A rejected encrypted PDF must still give the normal error page.
            let state = state_with_book(dir.path(), "enc.db", &encrypted);
            assert!(state.books[0].open_failed);
        }
    }
}

#[test]
fn saved_reading_position_beyond_the_end_is_clamped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("book.epub");
    let chapter = format!("<html><body><p>{}</p></body></html>", "word ".repeat(2000));
    simple_epub(&path, chapter.as_bytes());
    let db = dir.path().join("state.db");
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Test Book".into(),
            author: "Author".into(),
            format: "epub".into(),
            file_path: Some(path.to_string_lossy().into_owned()),
            file_sha256: "sha".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-09T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state
        .store
        .save_progress(&StoredProgress {
            book_id: "b1".into(),
            locator: "epubcfi(/6/999999!/4/999999)".into(),
            chapter_index: 999_999,
            page_index: 999_999,
            total_pages: 999_999,
            percent: 0,
            updated_at: "2026-12-09T00:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    state.open_book(0);
    let book = &state.books[0];
    assert!(book.total_pages >= 1);
    assert!(book.current_page < book.pages.len());
    assert_eq!(book.current_page, book.pages.len() - 1);
    // Directly asking for an absurd progress object must clamp too.
    let mut book = book.clone();
    book.place_at_saved_progress(Some(&StoredProgress {
        book_id: "b1".into(),
        locator: "unknown".into(),
        chapter_index: usize::MAX,
        page_index: usize::MAX,
        total_pages: usize::MAX,
        percent: 100,
        updated_at: "2026-12-09T00:00:00Z".into(),
        remote_locator: None,
        remote_percent: None,
        remote_updated_at: None,
        dirty: false,
    }));
    assert!(book.current_page < book.pages.len());
}
