use ruelle_core::store::{RuelleStore, StoredBook};
use ruelle_core::AppState;

#[test]
fn absurd_stored_margins_do_not_overflow_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    {
        let store = RuelleStore::open(&db).unwrap();
        store
            .upsert_book(&StoredBook {
                id: "b1".into(),
                title: "Meditations".into(),
                author: "Marcus Aurelius".into(),
                format: "epub".into(),
                file_path: None,
                file_sha256: "sha".into(),
                file_size: 100,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "reading".into(),
                updated_at: "2026-12-09T00:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            })
            .unwrap();
        store
            .set_kv("typography", r#"{"margin_px":4294967295}"#)
            .unwrap();
    }
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    assert!(state.books[0].total_pages >= 1);
    assert!(state.books[0].pages[state.books[0].current_page]
        .paragraphs
        .iter()
        .any(|p| p.text.contains("Meditations")));
    state.set_viewport(1072, 1448);
}
