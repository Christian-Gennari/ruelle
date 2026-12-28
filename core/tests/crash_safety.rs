//! Real crash-safety test: spawns a child process that commits books, reading
//! progress, Nostos topics, and 25 highlights with margin notes into a WAL
//! SQLite database and then terminates abruptly (`SIGKILL` / `abort`), then
//! reopens the DB in the parent and verifies `PRAGMA integrity_check = ok` and
//! zero lost data.

use ruelle_core::store::{NewAnnotation, RuelleStore, StoredBook, StoredProgress};
use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};
use std::path::PathBuf;
use std::process::Command;
use tempfile::tempdir;

#[test]
fn sigkill_crash_preserves_all_committed_highlights_notes_topics_and_progress() {
    if let Ok(db_path) = std::env::var("RUELLE_CRASH_CHILD_DB") {
        let store = RuelleStore::open(&db_path).expect("child open db");
        store
            .upsert_book(&StoredBook {
                id: "book-crash".into(),
                title: "Meditations".into(),
                author: "Marcus Aurelius".into(),
                format: "epub".into(),
                file_path: None,
                file_sha256: "deadbeef".into(),
                file_size: 4096,
                cover_sha256: None,
                shelf_tags: vec!["stoic".into()],
                reading_status: "reading".into(),
                updated_at: "2026-12-06T12:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            })
            .expect("upsert book");

        let kinds = store.list_topic_kinds().expect("kinds");
        let idea = kinds[1].kind_id.clone();
        let topic = store
            .ensure_topic("Inner Citadel", Some(&idea), Some("Quiet fortress"))
            .expect("ensure topic");

        for i in 0..25usize {
            let colour = HighlightColour::ALL[i % HighlightColour::ALL.len()];
            store
                .create_annotation(NewAnnotation {
                    book_id: "book-crash".into(),
                    kind: NoteKind::Note,
                    selected_text: Some(format!("Highlighted passage #{i}")),
                    content: format!(
                        "Margin note #{i} referencing [[Inner Citadel]] and [[Topic {i}]]"
                    ),
                    highlight_colour: colour,
                    cfi_range: Some(format!("epubcfi(/6/2!/4/{},/1:0,/1:20)", (i + 1) * 2)),
                    source_anchor_kind: SourceAnchorKind::EpubCfi,
                    source_anchor_value: Some(format!("epubcfi(/6/2!/4/{})", (i + 1) * 2)),
                    context_before: Some("before context".into()),
                    context_after: Some("after context".into()),
                    passage_title: None,
                    passage_end: None,
                    topic_ids: vec![topic.topic_id.clone()],
                })
                .expect("commit annotation");
        }

        store
            .save_progress(&StoredProgress {
                book_id: "book-crash".into(),
                locator: "epubcfi(/6/6!/4/18)".into(),
                chapter_index: 2,
                page_index: 42,
                total_pages: 100,
                percent: 42,
                updated_at: "2026-12-06T12:05:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: true,

                reopen_pending: false,
            })
            .expect("commit progress");

        // Crash immediately without running Drop or closing SQLite handles.
        std::process::abort();
    }

    let dir = tempdir().expect("tempdir");
    let db_path: PathBuf = dir.path().join("ruelle.db");
    let exe = std::env::current_exe().expect("current_exe");

    let status = Command::new(exe)
        .arg("--exact")
        .arg("sigkill_crash_preserves_all_committed_highlights_notes_topics_and_progress")
        .arg("--nocapture")
        .env("RUELLE_CRASH_CHILD_DB", &db_path)
        .status()
        .expect("spawn crash child");

    assert!(!status.success(), "child should have aborted abruptly");

    let reopened = RuelleStore::open(&db_path).expect("reopen after crash");
    reopened
        .checkpoint_and_integrity_check()
        .expect("sqlite integrity ok after crash");

    let anns = reopened
        .list_annotations_for_book("book-crash")
        .expect("list annotations");
    assert_eq!(anns.len(), 25);
    assert!(anns
        .iter()
        .all(|a| a.content.contains("[[Inner Citadel]]") && a.topic_ids.len() == 2));

    let prog = reopened
        .get_progress("book-crash")
        .expect("get progress")
        .expect("progress survived");
    assert_eq!(prog.percent, 42);
    assert_eq!(prog.page_index, 42);

    let fts_hits = reopened
        .search_topics_fts("Inner", None)
        .expect("fts survives crash");
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].name, "Inner Citadel");
}
