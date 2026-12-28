use ruelle_core::store::{RuelleStore, StoredBook, StoredProgress};
use std::time::Instant;

#[test]
#[ignore]
fn save_progress_timing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let store = RuelleStore::open(&db).unwrap();
    store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "T".into(),
            author: "A".into(),
            format: "epub".into(),
            file_path: None,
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
    let now = "2026-12-19T00:00:00Z";
    // Warm-up.
    for i in 0..20 {
        store.save_progress(&progress(i, now)).unwrap();
    }
    let rounds = 500u32;
    let started = Instant::now();
    for i in 0..rounds as usize {
        store.save_progress(&progress(1000 + i, now)).unwrap();
    }
    let elapsed = started.elapsed();
    eprintln!(
        "save_progress: {} writes in {:?} ({:?}/write)",
        rounds,
        elapsed,
        elapsed / rounds
    );
}

fn progress(page: usize, now: &str) -> StoredProgress {
    StoredProgress {
        book_id: "b1".into(),
        locator: format!("epubcfi(/6/2!/4/{page})"),
        chapter_index: 0,
        page_index: page,
        total_pages: 1000,
        percent: (page % 100) as u8,
        updated_at: now.into(),
        remote_locator: None,
        remote_percent: None,
        remote_updated_at: None,
        dirty: true,
        reopen_pending: false,
    }
}
