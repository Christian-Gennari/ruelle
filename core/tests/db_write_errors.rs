use ruelle_core::store::{RuelleStore, StoredBook};
use ruelle_core::{AppState, Screen};
use ruelle_protocol::HighlightColour;
use std::path::Path;

fn book(id: &str) -> StoredBook {
    StoredBook {
        id: id.into(),
        title: "Meditations".into(),
        author: "Marcus Aurelius".into(),
        format: "epub".into(),
        file_path: None,
        file_sha256: format!("sha-{id}"),
        file_size: 4096,
        cover_sha256: None,
        shelf_tags: vec![],
        reading_status: "reading".into(),
        updated_at: "2026-12-09T00:00:00Z".into(),
        deleted: false,
        work_id: None,
        has_file: true,
    }
}

fn add_write_failure_trigger(db: &Path, table: &str) {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.execute_batch(&format!(
        "CREATE TRIGGER fail_{table} BEFORE INSERT ON {table}
         BEGIN SELECT RAISE(FAIL, 'disk full'); END;"
    ))
    .unwrap();
}

#[test]
fn highlight_write_failure_does_not_panic_or_break_the_reader() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state.store.upsert_book(&book("b1")).unwrap();
    add_write_failure_trigger(&db, "annotations");

    let idx = state.add_highlight(
        "b1".into(),
        (0, 0),
        "retire into thyself".into(),
        "A note".into(),
        HighlightColour::Sage,
        vec![],
    );
    assert_eq!(
        state.highlights.get(idx).map(|h| h.book_id.as_str()),
        Some("b1")
    );
    assert_eq!(state.active_highlight_index, Some(idx));
    assert!(state.annotation_sheet_open);
    let banner = state.status_banner.clone().unwrap_or_default();
    assert!(banner.starts_with("Highlight not saved"), "{banner}");

    // A second highlight and a note commit still work in memory.
    let idx2 = state.add_highlight(
        "b1".into(),
        (0, 0),
        "another quote".into(),
        String::new(),
        HighlightColour::Rose,
        vec![],
    );
    assert_ne!(idx, idx2);
    state.note_draft = "Keep this note".into();
    state.commit_note_draft();
    assert_eq!(state.screen, Screen::Reader);
    assert_eq!(state.highlights[idx2].note, "Keep this note");
}

#[test]
fn topic_write_failure_does_not_panic_or_lose_the_note_draft() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state.store.upsert_book(&book("b1")).unwrap();
    let idx = state.add_highlight(
        "b1".into(),
        (0, 0),
        "quote".into(),
        String::new(),
        HighlightColour::Sage,
        vec![],
    );
    add_write_failure_trigger(&db, "topics");

    let tid = state.ensure_topic("Perseverance", None);
    assert!(!tid.is_empty());
    assert!(state
        .topics
        .iter()
        .any(|t| t.id == tid && t.name == "Perseverance"));

    state.note_draft = "Linked to [[Brand New Topic]]".into();
    state.commit_note_draft();
    let linked = &state.highlights[idx];
    assert_eq!(linked.note, "Linked to [[Brand New Topic]]");
    assert!(linked.topic_ids.iter().any(|id| state
        .topics
        .iter()
        .any(|t| &t.id == id && t.name == "Brand New Topic")));
}

#[test]
fn read_only_database_file_opens_only_when_writable_or_errors_cleanly() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ro_dir = dir.path().join("ro");
    std::fs::create_dir(&ro_dir).unwrap();
    let db = ro_dir.join("ruelle.db");
    {
        let store = RuelleStore::open(&db).unwrap();
        store.upsert_book(&book("b1")).unwrap();
    }
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let opened = AppState::open(&db, 1072, 1448);
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    // A read-only store must never panic; it either opens read-only or reports
    // a normal error.
    if let Ok(mut state) = opened {
        // If it opened, writing must also fail gracefully, not panic.
        state.add_highlight(
            "b1".into(),
            (0, 0),
            "quote".into(),
            "note".into(),
            HighlightColour::Sage,
            vec![],
        );
    }
}
