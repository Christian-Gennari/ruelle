use ruelle_core::store::{
    NewAnnotation, RuelleStore, StoredAnnotation, StoredBook, StoredProgress, StoredTopic,
};
use ruelle_protocol::{normalize_topic_name, HighlightColour, NoteKind, SourceAnchorKind};
use std::path::Path;
use std::time::Duration;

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
        updated_at: "2026-12-19T00:00:00Z".into(),
        deleted: false,
        work_id: None,
        has_file: true,
    }
}

fn progress(
    book_id: &str,
    locator: &str,
    percent: u8,
    updated_at: &str,
    dirty: bool,
) -> StoredProgress {
    StoredProgress {
        book_id: book_id.into(),
        locator: locator.into(),
        chapter_index: 0,
        page_index: percent as usize,
        total_pages: 100,
        percent,
        updated_at: updated_at.into(),
        remote_locator: None,
        remote_percent: None,
        remote_updated_at: None,
        dirty,
        reopen_pending: false,
    }
}

fn annotation(
    store: &RuelleStore,
    book_id: &str,
    content: &str,
    topic_ids: Vec<String>,
) -> StoredAnnotation {
    store
        .create_annotation(NewAnnotation {
            book_id: book_id.into(),
            kind: NoteKind::Note,
            selected_text: Some("quote".into()),
            content: content.into(),
            highlight_colour: HighlightColour::Sage,
            cfi_range: Some("epubcfi(/6/2!/4/2,/1:0,/1:4)".into()),
            source_anchor_kind: SourceAnchorKind::EpubCfi,
            source_anchor_value: Some("epubcfi(/6/2!/4/2)".into()),
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids,
        })
        .unwrap()
}

fn remote_copy(ann: &StoredAnnotation, content: &str, updated_at: &str) -> StoredAnnotation {
    StoredAnnotation {
        content: content.into(),
        updated_at: updated_at.into(),
        base_updated_at: Some(updated_at.into()),
        dirty: false,
        ..ann.clone()
    }
}

#[test]
fn migration_from_each_older_user_version_keeps_rows_and_adds_revision() {
    for version in [1i64, 2, 3] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            let books_cols = match version {
                1 => {
                    "id TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL,
                      format TEXT NOT NULL, file_path TEXT,
                      file_sha256 TEXT NOT NULL DEFAULT '', file_size INTEGER NOT NULL DEFAULT 0,
                      cover_sha256 TEXT, shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                      reading_status TEXT NOT NULL DEFAULT 'unread',
                      updated_at TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0"
                }
                2 => {
                    "id TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL,
                      format TEXT NOT NULL, file_path TEXT,
                      file_sha256 TEXT NOT NULL DEFAULT '', file_size INTEGER NOT NULL DEFAULT 0,
                      cover_sha256 TEXT, shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                      reading_status TEXT NOT NULL DEFAULT 'unread',
                      updated_at TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                      work_id TEXT, has_file INTEGER NOT NULL DEFAULT 1"
                }
                _ => {
                    "id TEXT PRIMARY KEY, title TEXT NOT NULL, author TEXT NOT NULL,
                      format TEXT NOT NULL, file_path TEXT,
                      file_sha256 TEXT NOT NULL DEFAULT '', file_size INTEGER NOT NULL DEFAULT 0,
                      cover_sha256 TEXT, shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                      reading_status TEXT NOT NULL DEFAULT 'unread',
                      updated_at TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                      work_id TEXT, has_file INTEGER NOT NULL DEFAULT 1,
                      removed_from_device INTEGER NOT NULL DEFAULT 0"
                }
            };
            conn.execute_batch(&format!(
                "CREATE TABLE books ({books_cols});
                 CREATE TABLE progress (
                    book_id TEXT PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
                    locator TEXT NOT NULL, chapter_index INTEGER NOT NULL DEFAULT 0,
                    page_index INTEGER NOT NULL DEFAULT 0, total_pages INTEGER NOT NULL DEFAULT 1,
                    percent INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL,
                    remote_locator TEXT, remote_percent INTEGER, remote_updated_at TEXT,
                    dirty INTEGER NOT NULL DEFAULT 1);
                 CREATE TABLE topic_kinds (
                    kind_id TEXT PRIMARY KEY, name TEXT NOT NULL,
                    normalized_name TEXT NOT NULL UNIQUE, color_key TEXT NOT NULL,
                    sort_order INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE topics (
                    topic_id TEXT PRIMARY KEY, name TEXT NOT NULL,
                    normalized_name TEXT NOT NULL UNIQUE, description TEXT,
                    kind_id TEXT REFERENCES topic_kinds(kind_id) ON DELETE SET NULL,
                    kind_source TEXT, updated_at TEXT NOT NULL,
                    deleted INTEGER NOT NULL DEFAULT 0, dirty INTEGER NOT NULL DEFAULT 1);
                 CREATE VIRTUAL TABLE topics_fts USING fts5(topic_id UNINDEXED, name, description);
                 CREATE TABLE annotations (
                    note_id TEXT PRIMARY KEY,
                    book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                    kind TEXT NOT NULL DEFAULT 'note', selected_text TEXT,
                    content TEXT NOT NULL DEFAULT '',
                    highlight_colour TEXT NOT NULL DEFAULT 'sage', cfi_range TEXT,
                    source_anchor_kind TEXT NOT NULL DEFAULT 'unknown',
                    source_anchor_value TEXT, context_before TEXT, context_after TEXT,
                    passage_title TEXT, passage_end TEXT, created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL, base_updated_at TEXT, deleted_at TEXT,
                    dirty INTEGER NOT NULL DEFAULT 1);
                 CREATE TABLE annotation_topics (
                    note_id TEXT NOT NULL REFERENCES annotations(note_id) ON DELETE CASCADE,
                    topic_id TEXT NOT NULL REFERENCES topics(topic_id) ON DELETE CASCADE,
                    PRIMARY KEY (note_id, topic_id));
                 CREATE TABLE sync_kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO books(id, title, author, format, updated_at)
                    VALUES ('b1', 'Book', 'Author', 'epub', '2026-12-18T00:00:00Z');
                 INSERT INTO annotations(note_id, book_id, content, created_at, updated_at)
                    VALUES ('n1', 'b1', 'kept note', '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z');
                 INSERT INTO progress(book_id, locator, percent, updated_at)
                    VALUES ('b1', 'loc', 42, '2026-12-18T00:00:00Z');
                 INSERT INTO topics(topic_id, name, normalized_name, updated_at)
                    VALUES ('t1', 'Stoicism', 'STOICISM', '2026-12-18T00:00:00Z');
                 INSERT INTO sync_kv(key, value) VALUES ('server_url', 'http://example.invalid');
                 PRAGMA user_version = {version};"
            ))
            .unwrap();
        }

        let store = RuelleStore::open(&db).unwrap();
        assert_eq!(
            store.get_annotation("n1").unwrap().unwrap().content,
            "kept note"
        );
        assert_eq!(store.get_progress("b1").unwrap().unwrap().percent, 42);
        assert_eq!(store.get_topic("t1").unwrap().unwrap().name, "Stoicism");
        assert_eq!(
            store.get_kv("server_url").unwrap().as_deref(),
            Some("http://example.invalid")
        );
        let dirty_anns = store.dirty_annotations_versions().unwrap();
        let before = dirty_anns
            .iter()
            .find(|d| d.row.note_id == "n1")
            .unwrap()
            .revision;
        store.update_annotation_note("n1", "edited").unwrap();
        let after = store
            .dirty_annotations_versions()
            .unwrap()
            .into_iter()
            .find(|d| d.row.note_id == "n1")
            .unwrap()
            .revision;
        assert!(after > before, "version {version}: revision must move");
        drop(store);
        let conn = rusqlite::Connection::open(&db).unwrap();
        let ver: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 4);
        let has_alias: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='topic_aliases'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_alias, 1);
    }
}

#[test]
fn stale_mark_synced_never_clears_a_newer_annotation_progress_or_topic_write() {
    let store = RuelleStore::open_in_memory().unwrap();
    store.upsert_book(&book("b1")).unwrap();
    let ann = annotation(&store, "b1", "first", vec![]);
    let sent_ann = store.dirty_annotations_versions().unwrap();
    assert_eq!(sent_ann.len(), 1);
    // Same-millisecond and clock-set-back writes still get a new revision.
    for content in ["second", "third"] {
        store.update_annotation_note(&ann.note_id, content).unwrap();
    }
    let revs: Vec<i64> = store
        .dirty_annotations_versions()
        .unwrap()
        .into_iter()
        .map(|d| d.revision)
        .collect();
    assert!(revs[0] > sent_ann[0].revision);
    store
        .apply_annotations_sync(&sent_ann, &[], "cursor-1")
        .unwrap();
    let ann_now = store.get_annotation(&ann.note_id).unwrap().unwrap();
    assert_eq!(ann_now.content, "third");
    assert!(ann_now.dirty, "newer local edit must stay dirty");
    assert_eq!(
        store.get_kv("annotations_cursor").unwrap().as_deref(),
        Some("cursor-1")
    );
    store
        .apply_annotations_sync(
            &store.dirty_annotations_versions().unwrap(),
            &[],
            "cursor-2",
        )
        .unwrap();
    assert!(!store.get_annotation(&ann.note_id).unwrap().unwrap().dirty);

    // Progress: explicit clock back/same timestamp still bumps the revision.
    store
        .save_progress(&progress("b1", "loc-1", 10, "2026-12-19T00:00:00Z", true))
        .unwrap();
    let sent_prog = store.dirty_progress_versions().unwrap();
    assert_eq!(sent_prog.len(), 1);
    store
        .save_progress(&progress("b1", "loc-2", 20, "1999-01-01T00:00:00Z", true))
        .unwrap();
    let newer_rev = store.dirty_progress_versions().unwrap()[0].revision;
    assert!(newer_rev > sent_prog[0].revision);
    store.apply_progress_sync(&sent_prog, &[], "p1").unwrap();
    let p = store.get_progress("b1").unwrap().unwrap();
    assert_eq!(p.locator, "loc-2");
    assert!(p.dirty);
    store
        .apply_progress_sync(&store.dirty_progress_versions().unwrap(), &[], "p2")
        .unwrap();
    assert!(!store.get_progress("b1").unwrap().unwrap().dirty);

    // Topics.
    let topic = store.ensure_topic("Stoicism", None, None).unwrap();
    let sent_topics = store.dirty_topics_versions().unwrap();
    assert_eq!(sent_topics.len(), 1);
    let mut edited = topic.clone();
    edited.description = Some("changed locally".into());
    edited.dirty = true;
    store.upsert_topic(&edited).unwrap();
    let rev_after = store.dirty_topics_versions().unwrap()[0].revision;
    assert!(rev_after > sent_topics[0].revision);
    store
        .apply_topics_sync(&sent_topics, &[], &[], &[], "t1", None)
        .unwrap();
    let t = store.get_topic(&topic.topic_id).unwrap().unwrap();
    assert_eq!(t.description.as_deref(), Some("changed locally"));
    assert!(t.dirty);
    store
        .apply_topics_sync(
            &store.dirty_topics_versions().unwrap(),
            &[],
            &[],
            &[],
            "t2",
            None,
        )
        .unwrap();
    assert!(!store.get_topic(&topic.topic_id).unwrap().unwrap().dirty);
}

#[test]
fn failed_note_update_is_reported_and_keeps_the_note_draft_in_memory() {
    use ruelle_core::AppState;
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
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_annotation_update BEFORE UPDATE ON annotations
             BEGIN SELECT RAISE(FAIL, 'disk full'); END;",
        )
        .unwrap();
    }
    state.note_draft = "a note that must not disappear".into();
    state.commit_note_draft();
    let banner = state.status_banner.clone().unwrap_or_default();
    assert!(banner.starts_with("Highlight not saved"), "{banner}");
    assert_eq!(state.highlights[idx].note, "a note that must not disappear");
    assert_eq!(state.note_draft, "a note that must not disappear");
}

#[test]
fn legacy_id_only_mark_methods_also_require_the_last_read_version() {
    let store = RuelleStore::open_in_memory().unwrap();
    store.upsert_book(&book("b1")).unwrap();
    let ann = annotation(&store, "b1", "v1", vec![]);
    let _read = store.dirty_annotations().unwrap();
    store.update_annotation_note(&ann.note_id, "v2").unwrap();
    store
        .mark_annotations_synced(std::slice::from_ref(&ann.note_id))
        .unwrap();
    assert!(store.get_annotation(&ann.note_id).unwrap().unwrap().dirty);
    let _read = store.dirty_annotations().unwrap();
    store
        .mark_annotations_synced(std::slice::from_ref(&ann.note_id))
        .unwrap();
    assert!(!store.get_annotation(&ann.note_id).unwrap().unwrap().dirty);

    let topic = store.ensure_topic("Stoicism", None, None).unwrap();
    let _read = store.dirty_topics().unwrap();
    let mut edit = topic.clone();
    edit.description = Some("edited".into());
    edit.dirty = true;
    store.upsert_topic(&edit).unwrap();
    store
        .mark_topics_synced(std::slice::from_ref(&topic.topic_id))
        .unwrap();
    assert!(store.get_topic(&topic.topic_id).unwrap().unwrap().dirty);
    let _read = store.dirty_topics().unwrap();
    store
        .mark_topics_synced(std::slice::from_ref(&topic.topic_id))
        .unwrap();
    assert!(!store.get_topic(&topic.topic_id).unwrap().unwrap().dirty);

    store
        .save_progress(&progress("b1", "loc1", 10, "2026-12-19T00:00:00Z", true))
        .unwrap();
    let _read = store.dirty_progress().unwrap();
    store
        .save_progress(&progress("b1", "loc2", 20, "2026-12-19T00:00:00Z", true))
        .unwrap();
    store.mark_progress_synced("b1").unwrap();
    assert!(store.get_progress("b1").unwrap().unwrap().dirty);
    let _read = store.dirty_progress().unwrap();
    store.mark_progress_synced("b1").unwrap();
    assert!(!store.get_progress("b1").unwrap().unwrap().dirty);
}

#[test]
fn remote_rows_do_not_overwrite_newer_dirty_local_rows() {
    let store = RuelleStore::open_in_memory().unwrap();
    let mut b = book("b1");
    b.file_path = Some("/tmp/b1.epub".into());
    store.upsert_book(&b).unwrap();
    let ann = annotation(&store, "b1", "local v1", vec![]);
    let sent_v1 = store.dirty_annotations_versions().unwrap();
    store
        .update_annotation_note(&ann.note_id, "local v2")
        .unwrap();
    let remote = remote_copy(&ann, "server old", "2026-12-19T01:00:00Z");
    store.upsert_annotation(&remote).unwrap();
    assert_eq!(
        store.get_annotation(&ann.note_id).unwrap().unwrap().content,
        "local v2"
    );
    store
        .apply_annotations_sync(&sent_v1, std::slice::from_ref(&remote), "c1")
        .unwrap();
    let kept = store.get_annotation(&ann.note_id).unwrap().unwrap();
    assert_eq!(kept.content, "local v2");
    assert!(kept.dirty);
    // A response to the exact version that was sent is applied.
    let sent_v2 = store.dirty_annotations_versions().unwrap();
    let merged = remote_copy(&ann, "merged result", "2026-12-19T01:01:00Z");
    store
        .apply_annotations_sync(&sent_v2, &[merged], "c2")
        .unwrap();
    let applied = store.get_annotation(&ann.note_id).unwrap().unwrap();
    assert_eq!(applied.content, "merged result");
    assert!(!applied.dirty);

    // Topic pull does not overwrite a dirty local topic.
    let topic = store.ensure_topic("Stoicism", None, None).unwrap();
    let sent_topic = store.dirty_topics_versions().unwrap();
    let mut local_edit = topic.clone();
    local_edit.description = Some("local".into());
    local_edit.dirty = true;
    store.upsert_topic(&local_edit).unwrap();
    let remote_topic = StoredTopic {
        description: Some("remote".into()),
        dirty: false,
        ..topic.clone()
    };
    store.upsert_topic(&remote_topic).unwrap();
    store
        .apply_topics_sync(
            &sent_topic,
            &[],
            &[],
            std::slice::from_ref(&remote_topic),
            "t1",
            None,
        )
        .unwrap();
    let kept_topic = store.get_topic(&topic.topic_id).unwrap().unwrap();
    assert_eq!(kept_topic.description.as_deref(), Some("local"));
    assert!(kept_topic.dirty);

    // Remote progress must not overwrite a dirty local place.
    store
        .save_progress(&progress(
            "b1",
            "local-place",
            30,
            "2026-12-19T00:00:00Z",
            true,
        ))
        .unwrap();
    assert!(store
        .record_remote_progress("b1", "remote-place", 90, "2026-12-20T00:00:00Z")
        .unwrap());
    let p = store.get_progress("b1").unwrap().unwrap();
    assert_eq!(p.locator, "local-place");
    assert_eq!(p.percent, 30);
    assert!(p.dirty);
    assert_eq!(p.remote_locator.as_deref(), Some("remote-place"));
    assert_eq!(p.remote_percent, Some(90));

    // Library sync keeps a local status change and a cleared file path.
    store.clear_book_file("b1").unwrap();
    store
        .set_reading_status("b1", "finished", "2026-12-19T02:00:00Z")
        .unwrap();
    let mut server_book = book("b1");
    server_book.reading_status = "reading".into();
    server_book.file_path = Some("/tmp/stale.epub".into());
    store
        .apply_library_sync(&[server_book], &[], "lib1")
        .unwrap();
    let kept_book = store.get_book("b1").unwrap().unwrap();
    assert_eq!(kept_book.reading_status, "finished");
    assert!(kept_book.file_path.is_none());
    // Once the local change has been pushed, the server status is accepted.
    store
        .apply_progress_sync(&store.dirty_progress_versions().unwrap(), &[], "p2")
        .unwrap();
    let mut server_book = book("b1");
    server_book.reading_status = "reading".into();
    store
        .apply_library_sync(&[server_book], &[], "lib2")
        .unwrap();
    assert_eq!(
        store.get_book("b1").unwrap().unwrap().reading_status,
        "reading"
    );
}

#[test]
fn remap_keeps_working_for_shell_using_the_old_topic_id() {
    let store = RuelleStore::open_in_memory().unwrap();
    store.upsert_book(&book("b1")).unwrap();
    let local = store.ensure_topic("Inner Citadel", None, None).unwrap();
    let ann = annotation(&store, "b1", "note", vec![local.topic_id.clone()]);
    store
        .remap_topic_id(&local.topic_id, "nostos-inner-citadel")
        .unwrap();
    assert!(store.get_topic(&local.topic_id).unwrap().is_none());
    assert!(store.get_topic("nostos-inner-citadel").unwrap().is_some());

    // The shell still holds the old id in memory.
    let ann2 = annotation(&store, "b1", "another", vec![]);
    store.attach_topic(&ann2.note_id, &local.topic_id).unwrap();
    assert_eq!(
        store
            .get_annotation(&ann2.note_id)
            .unwrap()
            .unwrap()
            .topic_ids,
        vec!["nostos-inner-citadel".to_string()]
    );
    let ann3 = annotation(&store, "b1", "third", vec![local.topic_id.clone()]);
    assert_eq!(ann3.topic_ids, vec!["nostos-inner-citadel".to_string()]);
    store.detach_topic(&ann2.note_id, &local.topic_id).unwrap();
    assert!(store
        .get_annotation(&ann2.note_id)
        .unwrap()
        .unwrap()
        .topic_ids
        .is_empty());
    // The remapped link of the first annotation survived.
    assert_eq!(
        store
            .get_annotation(&ann.note_id)
            .unwrap()
            .unwrap()
            .topic_ids,
        vec!["nostos-inner-citadel".to_string()]
    );
    assert_eq!(store.search_topics_fts("Inner", None).unwrap().len(), 1);
}

#[test]
fn wrong_clock_does_not_let_a_clean_row_win_forever_or_lose_a_dirty_edit() {
    let store = RuelleStore::open_in_memory().unwrap();
    store.upsert_book(&book("b1")).unwrap();
    // A clean annotation stamped far in the future still accepts a remote pull.
    let ann = annotation(&store, "b1", "local", vec![]);
    let sent = store.dirty_annotations_versions().unwrap();
    let future = remote_copy(&ann, "local", "2099-01-01T00:00:00Z");
    store
        .apply_annotations_sync(&sent, std::slice::from_ref(&future), "c1")
        .unwrap();
    let server_edit = remote_copy(&ann, "edited elsewhere", "2026-12-19T03:00:00Z");
    store
        .apply_annotations_sync(&[], &[server_edit], "c2")
        .unwrap();
    assert_eq!(
        store.get_annotation(&ann.note_id).unwrap().unwrap().content,
        "edited elsewhere"
    );

    // Progress: a clean row with a future local clock still sees a different
    // server position instead of silently winning forever.
    store
        .save_progress(&progress(
            "b1",
            "future-place",
            50,
            "2099-01-01T00:00:00Z",
            true,
        ))
        .unwrap();
    store
        .apply_progress_sync(&store.dirty_progress_versions().unwrap(), &[], "p1")
        .unwrap();
    let p0 = store.get_progress("b1").unwrap().unwrap();
    assert_eq!(p0.locator, "future-place");
    assert!(!p0.dirty);
    assert!(store
        .record_remote_progress("b1", "remote-place", 70, "2026-12-19T03:00:00Z")
        .unwrap());
    let p = store.get_progress("b1").unwrap().unwrap();
    assert_eq!(p.locator, "future-place");
    assert_eq!(p.remote_locator.as_deref(), Some("remote-place"));

    // A dirty edit with a 1970 timestamp is still kept dirty when a sync
    // snapshot from an older revision is acknowledged.
    let topic = store.ensure_topic("Clock", None, None).unwrap();
    let sent_topic = store.dirty_topics_versions().unwrap();
    let mut old_clock = topic.clone();
    old_clock.updated_at = "1970-01-01T00:00:00Z".into();
    old_clock.dirty = true;
    store.upsert_topic(&old_clock).unwrap();
    store
        .apply_topics_sync(&sent_topic, &[], &[], &[], "t1", None)
        .unwrap();
    assert!(store.get_topic(&topic.topic_id).unwrap().unwrap().dirty);
}

fn seed_data(store: &RuelleStore) -> (String, StoredTopic) {
    store.upsert_book(&book("b1")).unwrap();
    let topic = store.ensure_topic("Stoicism", None, None).unwrap();
    let ann = annotation(
        store,
        "b1",
        "important margin note",
        vec![topic.topic_id.clone()],
    );
    store
        .save_progress(&progress(
            "b1",
            "epubcfi(/6/2!/4/2)",
            40,
            "2026-12-19T00:00:00Z",
            true,
        ))
        .unwrap();
    store.set_kv("server_url", "http://localhost:9").unwrap();
    for key in [
        "library_cursor",
        "topics_cursor",
        "kinds_cursor",
        "annotations_cursor",
        "progress_cursor",
    ] {
        store.set_kv(key, "old-cursor").unwrap();
    }
    (ann.note_id, topic)
}

fn set_old_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let then = std::time::SystemTime::now() - Duration::from_secs(secs);
    file.set_times(std::fs::FileTimes::new().set_modified(then))
        .unwrap();
}

fn cursor_values(store: &RuelleStore) -> Vec<Option<String>> {
    [
        "library_cursor",
        "topics_cursor",
        "kinds_cursor",
        "annotations_cursor",
        "progress_cursor",
    ]
    .into_iter()
    .map(|k| store.get_kv(k).unwrap())
    .collect()
}

#[test]
fn backup_is_rotated_kept_at_two_and_restores_a_zeroed_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let (note_id, topic) = {
        let store = RuelleStore::open(&db).unwrap();
        seed_data(&store)
    };
    // A fresh database has no backup yet; the next open of data creates one.
    assert!(!dir.path().join("ruelle.db.backup").exists());
    drop(RuelleStore::open(&db).unwrap());
    let newest = dir.path().join("ruelle.db.backup");
    assert!(newest.is_file(), "first open with data creates a backup");
    assert!(RuelleStore::open(&db)
        .unwrap()
        .get_kv("server_url")
        .unwrap()
        .is_some());

    // Within the same day, no new backup is made.
    drop(RuelleStore::open(&db).unwrap());
    assert!(!dir.path().join("ruelle.db.backup.1").exists());

    // After a day, rotation keeps at most two backups.
    set_old_mtime(&newest, 25 * 3600);
    drop(RuelleStore::open(&db).unwrap());
    let older = dir.path().join("ruelle.db.backup.1");
    assert!(newest.is_file() && older.is_file());
    set_old_mtime(&newest, 50 * 3600);
    set_old_mtime(&older, 50 * 3600);
    drop(RuelleStore::open(&db).unwrap());
    assert!(newest.is_file() && older.is_file());
    assert!(!dir.path().join("ruelle.db.backup.2").exists());

    // A backup from the far future (the clock jumped back) is out of date too.
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(90 * 24 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&newest)
        .unwrap()
        .set_modified(future)
        .unwrap();
    drop(RuelleStore::open(&db).unwrap());
    assert!(std::fs::metadata(&newest).unwrap().modified().unwrap() < future);

    // A missing database comes back from the backup.
    std::fs::remove_file(&db).unwrap();
    let recovered = RuelleStore::open(&db).unwrap();
    assert!(recovered.get_annotation(&note_id).unwrap().is_some());
    drop(recovered);

    // Zeroing the database restores the newest backup and clears cursors.
    std::fs::write(&db, b"").unwrap();
    let recovered = RuelleStore::open(&db).expect("zeroed database recovers from backup");
    assert_eq!(
        recovered.get_annotation(&note_id).unwrap().unwrap().content,
        "important margin note"
    );
    assert!(recovered.get_topic(&topic.topic_id).unwrap().is_some());
    assert_eq!(recovered.get_progress("b1").unwrap().unwrap().percent, 40);
    assert_eq!(
        recovered.get_kv("server_url").unwrap().as_deref(),
        Some("http://localhost:9")
    );
    assert!(cursor_values(&recovered).iter().all(Option::is_none));
    let corrupt = dir.path().join("ruelle.db.corrupt");
    assert!(corrupt.is_file(), "the empty damaged file is kept");
    recovered.checkpoint_and_integrity_check().unwrap();
}

#[test]
fn truncated_database_recovers_readable_rows_and_keeps_the_damaged_copy() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let note_ids = {
        let store = RuelleStore::open(&db).unwrap();
        store.upsert_book(&book("b1")).unwrap();
        let mut ids = Vec::new();
        for i in 0..60 {
            let ann = store
                .create_annotation(NewAnnotation {
                    book_id: "b1".into(),
                    kind: NoteKind::Note,
                    selected_text: Some(format!("quote number {i}")),
                    content: format!(
                        "margin note {i} with enough text to fill pages {}",
                        "x".repeat(80)
                    ),
                    highlight_colour: HighlightColour::Sage,
                    cfi_range: Some(format!("epubcfi(/6/2!/4/{},/1:0,/1:8)", i + 2)),
                    source_anchor_kind: SourceAnchorKind::EpubCfi,
                    source_anchor_value: Some(format!("epubcfi(/6/2!/4/{})", i + 2)),
                    context_before: None,
                    context_after: None,
                    passage_title: None,
                    passage_end: None,
                    topic_ids: vec![],
                })
                .unwrap();
            ids.push(ann.note_id);
        }
        store
            .save_progress(&progress("b1", "loc", 55, "2026-12-19T00:00:00Z", true))
            .unwrap();
        store.set_kv("annotations_cursor", "old").unwrap();
        store.set_kv("server_url", "http://localhost:9").unwrap();
        ids
    };
    let full = std::fs::read(&db).unwrap();
    assert!(full.len() > 8192);
    let truncated = full[..full.len() - 4096].to_vec();
    std::fs::write(&db, &truncated).unwrap();

    let store = RuelleStore::open(&db).expect("truncated database must open");
    let corrupt = dir.path().join("ruelle.db.corrupt");
    assert_eq!(std::fs::read(&corrupt).unwrap(), truncated);
    let recovered_anns = store.list_annotations_for_book("b1").unwrap();
    assert!(
        !recovered_anns.is_empty(),
        "readable annotations must be recovered"
    );
    assert!(recovered_anns.len() <= note_ids.len());
    assert_eq!(
        store.get_kv("server_url").unwrap().as_deref(),
        Some("http://localhost:9")
    );
    assert!(store.get_kv("annotations_cursor").unwrap().is_none());
    store.checkpoint_and_integrity_check().unwrap();
}

#[test]
fn zero_bytes_without_backup_is_a_new_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    std::fs::write(&db, b"").unwrap();
    let store = RuelleStore::open(&db).expect("zero-byte database opens fresh");
    assert!(store.list_books().unwrap().is_empty());
    // The other process may just be creating the file, so it must stay.
    assert!(!dir.path().join("ruelle.db.corrupt").exists());
    store.set_kv("fresh", "1").unwrap();
    assert_eq!(
        RuelleStore::open(&db)
            .unwrap()
            .get_kv("fresh")
            .unwrap()
            .as_deref(),
        Some("1")
    );
}

#[test]
fn stale_wal_sidecars_do_not_condemn_a_healthy_database() {
    let dir = tempfile::tempdir().unwrap();
    let seed_db = dir.path().join("seed.db");
    {
        let store = RuelleStore::open(&seed_db).unwrap();
        seed_data(&store);
        store.checkpoint_and_integrity_check().unwrap();
    }
    let seed = std::fs::read(&seed_db).unwrap();

    // SQLite ignores a garbage -wal; the main rows stay in place.
    let wal_db = dir.path().join("wal.db");
    std::fs::write(&wal_db, &seed).unwrap();
    let garbage = b"not a sqlite wal file at all".to_vec();
    std::fs::write(dir.path().join("wal.db-wal"), &garbage).unwrap();
    let store = RuelleStore::open(&wal_db).unwrap();
    assert_eq!(store.get_annotation("n1").unwrap().map(|a| a.content), None);
    assert_eq!(store.list_annotations_for_book("b1").unwrap().len(), 1);
    assert!(!dir.path().join("wal.db.corrupt").exists());

    // An orphaned -shm (no -wal) is rebuilt and the main rows survive.
    let shm_db = dir.path().join("shm.db");
    std::fs::write(&shm_db, &seed).unwrap();
    std::fs::write(dir.path().join("shm.db-shm"), b"junk shm").unwrap();
    let store = RuelleStore::open(&shm_db).unwrap();
    assert_eq!(store.list_annotations_for_book("b1").unwrap().len(), 1);
    assert!(!dir.path().join("shm.db.corrupt").exists());

    // A valid WAL with its -shm missing is rebuilt by SQLite, keeping the
    // committed rows that live only in the WAL.
    let live_db = dir.path().join("live.db");
    let live = RuelleStore::open(&live_db).unwrap();
    live.upsert_book(&book("b-live")).unwrap();
    let ann = annotation(&live, "b-live", "in wal", vec![]);
    // Copy db+wal while the store keeps the WAL un-checkpointed.
    let copy_dir = tempfile::tempdir().unwrap();
    let db_copy = copy_dir.path().join("live.db");
    std::fs::copy(&live_db, &db_copy).unwrap();
    let wal_src = dir.path().join("live.db-wal");
    assert!(
        wal_src.is_file() && std::fs::metadata(&wal_src).unwrap().len() > 32,
        "the test must actually copy an un-checkpointed WAL"
    );
    std::fs::copy(&wal_src, copy_dir.path().join("live.db-wal")).unwrap();
    let reopened = RuelleStore::open(&db_copy).unwrap();
    let restored = reopened
        .get_annotation(&ann.note_id)
        .unwrap()
        .expect("row committed in the WAL survives a missing -shm");
    assert_eq!(restored.content, "in wal");
    assert!(reopened.get_book("b-live").unwrap().is_some());

    // A damaged -shm next to a valid WAL is rebuilt from the WAL on recovery.
    let bad_shm_dir = tempfile::tempdir().unwrap();
    let bad_shm_db = bad_shm_dir.path().join("live.db");
    std::fs::copy(&live_db, &bad_shm_db).unwrap();
    std::fs::copy(&wal_src, bad_shm_dir.path().join("live.db-wal")).unwrap();
    std::fs::write(bad_shm_dir.path().join("live.db-shm"), b"bad shared memory").unwrap();
    let recovered = RuelleStore::open(&bad_shm_db).unwrap();
    let ann2 = recovered
        .get_annotation(&ann.note_id)
        .unwrap()
        .expect("WAL row survives damaged -shm");
    assert_eq!(ann2.content, "in wal");
    assert!(recovered.get_book("b-live").unwrap().is_some());
    assert!(!bad_shm_dir.path().join("live.db.corrupt").exists());
    drop(live);
}

#[test]
fn writes_survive_another_connection_holding_the_write_lock_for_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let store = RuelleStore::open(&db).unwrap();
    store.upsert_book(&book("b1")).unwrap();
    let ann = annotation(&store, "b1", "before lock", vec![]);
    let topic = store.ensure_topic("Stoicism", None, None).unwrap();

    let locker_path = db.clone();
    let ready = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let ready_locker = ready.clone();
    let locker = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&locker_path).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        {
            let (lock, cv) = &*ready_locker;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        std::thread::sleep(Duration::from_millis(1500));
        conn.execute_batch("ROLLBACK;").unwrap();
    });
    {
        let (lock, cv) = &*ready;
        let mut started = lock.lock().unwrap();
        while !*started {
            started = cv.wait(started).unwrap();
        }
    }
    let started = std::time::Instant::now();
    store
        .update_annotation_note(&ann.note_id, "typed while locked")
        .unwrap();
    store
        .update_annotation_colour(&ann.note_id, HighlightColour::Rose)
        .unwrap();
    store.attach_topic(&ann.note_id, &topic.topic_id).unwrap();
    store
        .save_progress(&progress(
            "b1",
            "locked-place",
            77,
            "2026-12-19T00:00:00Z",
            true,
        ))
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1000));
    locker.join().unwrap();
    let saved = store.get_annotation(&ann.note_id).unwrap().unwrap();
    assert_eq!(saved.content, "typed while locked");
    assert_eq!(saved.highlight_colour, HighlightColour::Rose);
    assert_eq!(saved.topic_ids, vec![topic.topic_id]);
    assert_eq!(
        store.get_progress("b1").unwrap().unwrap().locator,
        "locked-place"
    );
    assert_eq!(
        normalize_topic_name(&saved.content),
        normalize_topic_name("typed while locked")
    );
    assert_eq!(saved.source_anchor_kind, SourceAnchorKind::EpubCfi);
}

#[test]
fn a_topic_edited_while_sync_renames_its_id_stays_dirty() {
    let store = RuelleStore::open_in_memory().unwrap();
    let topic = store.ensure_topic("Solitude", None, None).unwrap();
    let sent = store.dirty_topics_versions().unwrap();
    let mut edited = topic.clone();
    edited.description = Some("edited during sync".into());
    edited.dirty = true;
    store.upsert_topic(&edited).unwrap();
    let remap = [(topic.topic_id.clone(), "canonical".to_string())];
    store
        .apply_topics_sync(&sent, &[], &remap, &[], "c1", None)
        .unwrap();
    let dirty = store.dirty_topics_versions().unwrap();
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].row.topic_id, "canonical");
    assert_eq!(
        dirty[0].row.description.as_deref(),
        Some("edited during sync")
    );

    store
        .apply_topics_sync(&dirty, &[], &[], &[], "c2", None)
        .unwrap();
    assert!(store.dirty_topics().unwrap().is_empty());
}

#[test]
fn recovery_keeps_topic_links_that_only_the_backup_still_has() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let (note_id, topic) = {
        let store = RuelleStore::open(&db).unwrap();
        seed_data(&store)
    };
    drop(RuelleStore::open(&db).unwrap());
    {
        // The damaged file lost its link table, and one note is newer there.
        let store = RuelleStore::open(&db).unwrap();
        store
            .update_annotation_note(&note_id, "newer note")
            .unwrap();
        drop(store);
        let conn = ruelle_core::store::sqlite::Connection::open(&db).unwrap();
        conn.execute_batch("DELETE FROM annotation_topics; PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    let len = std::fs::metadata(&db).unwrap().len();
    std::fs::File::options()
        .write(true)
        .open(&db)
        .unwrap()
        .set_len(len - 4096)
        .unwrap();
    let store = RuelleStore::open(&db).unwrap();
    assert!(dir.path().join("ruelle.db.corrupt").is_file());
    let note = store.get_annotation(&note_id).unwrap().unwrap();
    assert_eq!(note.content, "newer note");
    assert_eq!(note.topic_ids, [topic.topic_id]);
}
