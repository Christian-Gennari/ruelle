use ruelle_core::store::{RuelleStore, StoredBook};
use ruelle_core::AppState;

#[test]
fn huge_stored_file_sizes_do_not_overflow_storage_total() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let store = RuelleStore::open(&db).unwrap();
    for i in 0..3 {
        store
            .upsert_book(&StoredBook {
                id: format!("b{i}"),
                title: format!("Book {i}"),
                author: "Author".into(),
                format: "epub".into(),
                file_path: Some(format!("/nonexistent/{i}.epub")),
                file_sha256: format!("sha-{i}"),
                file_size: i64::MAX as u64,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "unread".into(),
                updated_at: "2026-12-09T00:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            })
            .unwrap();
    }
    let state = AppState::from_store(store, 1072, 1448).unwrap();
    assert_eq!(state.downloaded_books().len(), 3);
    assert_eq!(state.downloaded_bytes(), u64::MAX);
}
