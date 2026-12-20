//! One damaged file must not stop the import of other books, and an unchanged
//! damaged file must not be parsed again on every start.

use ruelle_core::store::RuelleStore;
use ruelled::usb::reindex_books_dir;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

fn write_minimal_epub(path: &Path, title: &str, author: &str, body: &str) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("META-INF/container.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    )
    .unwrap();
    zip.start_file("OEBPS/content.opf", opts).unwrap();
    zip.write_all(
        format!(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
    zip.write_all(
        format!(
            r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>{body}</p></body></html>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zip.finish().unwrap();
}

#[test]
fn bad_files_do_not_block_import_and_are_not_retried_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let books = dir.path().join("Books");
    fs::create_dir_all(books.join("nested")).unwrap();
    let store = RuelleStore::open_in_memory().unwrap();

    // Damaged files sort before the good books, so a stopping loop would drop them.
    fs::write(books.join("a_broken.epub"), b"PK\x03\x04not a real epub").unwrap();
    fs::write(books.join("b_broken.pdf"), b"%PDF-1.5\nthis is not a pdf").unwrap();
    write_minimal_epub(
        &books.join("c_good.epub"),
        "Good One",
        "Author",
        "Good readable text one.",
    );
    write_minimal_epub(
        &books.join("nested/d_good.epub"),
        "Good Two",
        "Author",
        "Good readable text two.",
    );

    let start = Instant::now();
    let report = reindex_books_dir(&store, &books).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "first reindex took {:?}",
        start.elapsed()
    );
    assert_eq!(report.scanned_files, 4);
    assert_eq!(report.new_books, 2);
    assert_eq!(report.updated_books, 0);
    assert_eq!(report.skipped_files, 2);
    let titles: Vec<String> = store
        .list_books()
        .unwrap()
        .into_iter()
        .map(|book| book.title)
        .collect();
    assert_eq!(titles.len(), 2);
    assert!(titles.iter().any(|title| title == "Good One"), "{titles:?}");
    assert!(titles.iter().any(|title| title == "Good Two"), "{titles:?}");

    // Both damaged paths are remembered, so the next start does not retry them.
    let cached = store
        .get_kv(concat!("reindex_failed_books_", env!("CARGO_PKG_VERSION")))
        .unwrap()
        .expect("failed files are tracked");
    assert!(cached.contains("a_broken.epub"), "{cached}");
    assert!(cached.contains("b_broken.pdf"), "{cached}");

    let second = reindex_books_dir(&store, &books).unwrap();
    assert_eq!(second.scanned_files, 4);
    assert_eq!(second.new_books, 0);
    assert_eq!(second.updated_books, 0);
    assert_eq!(second.skipped_files, 2);
    assert_eq!(store.list_books().unwrap().len(), 2);
    assert_eq!(
        store
            .get_kv(concat!("reindex_failed_books_", env!("CARGO_PKG_VERSION")))
            .unwrap()
            .as_deref(),
        Some(cached.as_str())
    );

    // Replacing a damaged file with a valid one retries it and imports it.
    write_minimal_epub(
        &books.join("a_broken.epub"),
        "Fixed Book",
        "Author",
        "Now this book is readable.",
    );
    let fixed = reindex_books_dir(&store, &books).unwrap();
    assert_eq!(fixed.new_books, 1);
    assert_eq!(fixed.skipped_files, 1);
    let titles: Vec<String> = store
        .list_books()
        .unwrap()
        .into_iter()
        .map(|book| book.title)
        .collect();
    assert!(
        titles.iter().any(|title| title == "Fixed Book"),
        "{titles:?}"
    );
    let cached = store
        .get_kv(concat!("reindex_failed_books_", env!("CARGO_PKG_VERSION")))
        .unwrap()
        .unwrap();
    assert!(!cached.contains("a_broken.epub"), "{cached}");
    assert!(cached.contains("b_broken.pdf"), "{cached}");

    // Removing the remaining damaged file clears its entry.
    fs::remove_file(books.join("b_broken.pdf")).unwrap();
    let cleaned = reindex_books_dir(&store, &books).unwrap();
    assert_eq!(cleaned.scanned_files, 3);
    assert_eq!(cleaned.skipped_files, 0);
    assert_eq!(
        store
            .get_kv(concat!("reindex_failed_books_", env!("CARGO_PKG_VERSION")))
            .unwrap()
            .as_deref(),
        Some("{}")
    );
}
