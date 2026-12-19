use ruelle_core::reader::BookDocument;
use ruelle_core::store::StoredBook;
use ruelle_core::AppState;
use std::io::Write;
use std::time::{Duration, Instant};

#[test]
fn oversized_zip_entry_shows_the_book_error_page_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bomb.epub");
    {
        let file = std::fs::File::create(&path).unwrap();
        let mut z = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        z.start_file("META-INF/container.xml", opts).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#).unwrap();
        z.start_file("content.opf", opts).unwrap();
        z.write_all(br#"<?xml version="1.0"?><package><metadata><title>Bomb</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#).unwrap();
        z.start_file("ch1.xhtml", opts).unwrap();
        z.write_all(b"<html><body><p>").unwrap();
        let chunk = vec![b'A'; 1024 * 1024];
        for _ in 0..24 {
            z.write_all(&chunk).unwrap();
        }
        z.write_all(b"</p></body></html>").unwrap();
        z.finish().unwrap();
    }

    let start = Instant::now();
    let result = BookDocument::open(&path);
    assert!(result.is_err(), "a zip bomb must be rejected, not loaded");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "zip bomb rejection took {:?}",
        start.elapsed()
    );

    let db = dir.path().join("ruelle.db");
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Bomb".into(),
            author: "? ".into(),
            format: "epub".into(),
            file_path: Some(path.to_string_lossy().into_owned()),
            file_sha256: "bomb".into(),
            file_size: 24 * 1024 * 1024,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "unread".into(),
            updated_at: "2026-12-09T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    state.open_book(0);
    assert!(state.books[0].open_failed);
    let text = state.books[0].document.chapters[0].paragraphs.join(" ");
    assert!(text.contains("could not open"), "{text}");
    assert!(state.books[0].total_pages >= 1);
    assert_eq!(state.active_book().unwrap().id, "b1");
}

#[test]
fn a_five_megabyte_paragraph_without_spaces_still_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.epub");
    {
        let file = std::fs::File::create(&path).unwrap();
        let mut z = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        z.start_file("META-INF/container.xml", opts).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#).unwrap();
        z.start_file("content.opf", opts).unwrap();
        z.write_all(br#"<?xml version="1.0"?><package><metadata><title>Long</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#).unwrap();
        z.start_file("ch1.xhtml", opts).unwrap();
        z.write_all(b"<html><body><p>").unwrap();
        z.write_all(&vec![b'a'; 5_000_000]).unwrap();
        z.write_all(b"</p></body></html>").unwrap();
        z.finish().unwrap();
    }
    let start = Instant::now();
    let doc = BookDocument::open(&path).unwrap();
    let pages = ruelle_core::reader::Paginator::paginate(
        &doc,
        1072,
        1448,
        &ruelle_core::reader::TypographySettings::default(),
    );
    assert_eq!(doc.chapters[0].paragraphs[0].len(), 5_000_000);
    assert!(!pages.is_empty());
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "took {:?}",
        start.elapsed()
    );
}
