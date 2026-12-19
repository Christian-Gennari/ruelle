//! Startup must not depend on how many books are downloaded: Ruelle once
//! parsed and paginated every EPUB before its first frame, which on a Kobo
//! with a synced library meant minutes on the boot screen (or an OOM loop).

use ruelle_core::store::{RuelleStore, StoredBook};
use ruelle_core::AppState;
use std::time::Instant;

fn store_with_books(paths: &[String]) -> RuelleStore {
    let store = RuelleStore::open_in_memory().unwrap();
    for (i, p) in paths.iter().enumerate() {
        store
            .upsert_book(&StoredBook {
                id: format!("book-{i}"),
                title: format!("Book {i}"),
                author: "Author".into(),
                format: if p.ends_with(".pdf") {
                    "pdf".into()
                } else {
                    "epub".into()
                },
                file_path: Some(p.clone()),
                file_sha256: format!("sha-{i}"),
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
    }
    store
}

#[test]
fn startup_does_not_open_downloaded_books() {
    // Paths that do not exist: if startup tried to open them it would show
    // the error text; lazily they stay unloaded until opened.
    let paths: Vec<String> = (0..200).map(|i| format!("/nonexistent/{i}.epub")).collect();
    let state = AppState::from_store(store_with_books(&paths), 1072, 1448).unwrap();
    assert_eq!(state.books.len(), 200);
    assert!(state.books.iter().all(|b| !b.loaded));
}

#[test]
fn only_the_open_book_is_loaded() {
    let paths: Vec<String> = (0..3).map(|i| format!("/nonexistent/{i}.epub")).collect();
    let mut state = AppState::from_store(store_with_books(&paths), 1072, 1448).unwrap();
    state.open_book(1);
    assert!(state.books[1].loaded);
    assert!(!state.books[0].loaded && !state.books[2].loaded);
    state.open_book(2);
    assert!(state.books[2].loaded && !state.books[1].loaded);
    // A missing file is shown as an error page instead of crashing.
    assert!(state.books[2].document.chapters[0].paragraphs[0].contains("could not open"));
}

/// `RUELLE_BENCH_BOOKS=/work/target/bench-books cargo test -p ruelle-core
/// --test startup_scale -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_startup_and_open_with_real_epubs() {
    let dir = std::env::var("RUELLE_BENCH_BOOKS").expect("RUELLE_BENCH_BOOKS");
    let mut paths: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path().to_string_lossy().into_owned())
        .filter(|p| p.ends_with(".epub") || p.ends_with(".pdf"))
        .collect();
    paths.sort();
    let t = Instant::now();
    let mut state = AppState::from_store(store_with_books(&paths), 1072, 1448).unwrap();
    println!("startup with {} books: {:?}", paths.len(), t.elapsed());
    for i in 0..paths.len() {
        let t = Instant::now();
        state.open_book(i);
        let b = &state.books[i];
        println!(
            "open {}: {:?}, {} pages",
            paths[i],
            t.elapsed(),
            b.total_pages
        );
        assert!(b.loaded);
    }
    println!("peak RSS: {}", rss_peak());
    // Old behaviour: every document and its pages held at once.
    let mut all = Vec::new();
    for p in &paths {
        let mut doc_book = ruelle_core::reader::BookDocument::open(p).unwrap();
        let pages = ruelle_core::reader::Paginator::paginate(
            &doc_book,
            1072,
            1448,
            &ruelle_core::reader::TypographySettings::default(),
        );
        doc_book.title.push(' ');
        all.push((doc_book, pages));
    }
    println!("peak RSS holding all {} books: {}", all.len(), rss_peak());
}

fn rss_peak() -> String {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find(|l| l.starts_with("VmHWM"))
        .unwrap_or("")
        .to_string()
}

#[test]
fn a_book_that_fails_to_open_never_saves_progress() {
    let paths = vec!["/nonexistent/broken.epub".to_string()];
    let mut state = AppState::from_store(store_with_books(&paths), 1072, 1448).unwrap();
    state.open_book(0);
    assert!(state.books[0].open_failed);
    state.next_page();
    state.prev_page();
    state.jump_to_chapter(0);
    let id = state.books[0].id.clone();
    assert!(state.store.get_progress(&id).unwrap().is_none());
}

#[test]
fn a_nostos_only_book_needs_a_download_until_its_file_arrives() {
    let store = store_with_books(&["/nonexistent/0.epub".into()]);
    let mut remote = store.get_book("book-0").unwrap().unwrap();
    remote.id = "remote".into();
    remote.file_path = None;
    store.upsert_book(&remote).unwrap();
    let mut state = AppState::from_store(store, 1072, 1448).unwrap();
    let find = |s: &AppState, id: &str| s.books.iter().find(|b| b.id == id).cloned().unwrap();
    assert!(find(&state, "remote").needs_download);
    assert!(!find(&state, "book-0").needs_download);
    // ruelled saved the file: after a reload the book opens normally.
    remote.file_path = Some("/nonexistent/remote.epub".into());
    state.store.upsert_book(&remote).unwrap();
    state.reload_from_store().unwrap();
    assert!(!find(&state, "remote").needs_download);
}
