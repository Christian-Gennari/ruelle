//! Durable SQLite WAL store for Ruelle OS.
//!
//! Stores books, reading progress (local + remote Nostos cursor), Nostos
//! TopicKinds, Topics (indexed with SQLite FTS5 for instant offline prefix
//! search), Annotations (highlights, passages, margin notes), many-to-many
//! Annotation↔Topic links, and sync state/cursors.

use chrono::Utc;
use ruelle_protocol::{
    extract_wikilink_topics, normalize_topic_name, AnnotationDto, HighlightColour, NoteKind,
    SourceAnchorKind, TopicDto, TopicKindDto, TopicKindSource,
};
pub use rusqlite as sqlite;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    Io(std::io::Error),
    Integrity(String),
    NotFound,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sql(e) => write!(f, "sqlite error: {e}"),
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Integrity(msg) => write!(f, "database integrity error: {msg}"),
            Self::NotFound => write!(f, "no longer exists"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sql(value)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Begin a write transaction that takes the database write lock before any
/// read, so a check-then-write cannot race another process and SQLite waits
/// through `busy_timeout` instead of failing on a read-to-write upgrade.
fn immediate_tx(conn: &Connection) -> Result<rusqlite::Transaction<'_>> {
    Ok(rusqlite::Transaction::new_unchecked(
        conn,
        rusqlite::TransactionBehavior::Immediate,
    )?)
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn set_kv_on(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO sync_kv(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBook {
    pub id: String,
    pub title: String,
    pub author: String,
    pub format: String,
    pub file_path: Option<String>,
    pub file_sha256: String,
    pub file_size: u64,
    pub cover_sha256: Option<String>,
    pub shelf_tags: Vec<String>,
    pub reading_status: String,
    pub updated_at: String,
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default = "stored_book_has_file_default")]
    pub has_file: bool,
}

fn stored_book_has_file_default() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredProgress {
    pub book_id: String,
    pub locator: String,
    pub chapter_index: usize,
    pub page_index: usize,
    pub total_pages: usize,
    pub percent: u8,
    pub updated_at: String,
    pub remote_locator: Option<String>,
    pub remote_percent: Option<u8>,
    pub remote_updated_at: Option<String>,
    pub dirty: bool,
    #[serde(default)]
    pub reopen_pending: bool,
}

/// A once-only local offer to resume a sustained lookup location the next
/// time the book opens, stored in the local `sync_kv` table (never synced and
/// never part of reading progress).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupResumeOffer {
    pub book_id: String,
    pub page_index: usize,
    pub percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTopic {
    pub topic_id: String,
    pub name: String,
    pub normalized_name: String,
    pub description: Option<String>,
    pub kind_id: Option<String>,
    pub kind_source: Option<TopicKindSource>,
    pub updated_at: String,
    pub deleted: bool,
    pub dirty: bool,
}

impl StoredTopic {
    pub fn to_dto(&self) -> TopicDto {
        TopicDto {
            topic_id: self.topic_id.clone(),
            name: self.name.clone(),
            normalized_name: self.normalized_name.clone(),
            description: self.description.clone(),
            kind_id: self.kind_id.clone(),
            kind_source: self.kind_source,
            updated_at: self.updated_at.clone(),
            deleted: self.deleted,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAnnotation {
    pub note_id: String,
    pub book_id: String,
    pub kind: NoteKind,
    pub selected_text: Option<String>,
    pub content: String,
    pub highlight_colour: HighlightColour,
    pub cfi_range: Option<String>,
    pub source_anchor_kind: SourceAnchorKind,
    pub source_anchor_value: Option<String>,
    pub context_before: Option<String>,
    pub context_after: Option<String>,
    pub passage_title: Option<String>,
    pub passage_end: Option<String>,
    pub topic_ids: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub base_updated_at: Option<String>,
    pub deleted_at: Option<String>,
    pub dirty: bool,
}

impl StoredAnnotation {
    pub fn to_dto(&self) -> AnnotationDto {
        AnnotationDto {
            note_id: self.note_id.clone(),
            book_id: self.book_id.clone(),
            kind: self.kind,
            selected_text: self.selected_text.clone(),
            content: self.content.clone(),
            highlight_colour: Some(self.highlight_colour),
            cfi_range: self.cfi_range.clone(),
            source_anchor_kind: self.source_anchor_kind,
            source_anchor_value: self.source_anchor_value.clone(),
            context_before: self.context_before.clone(),
            context_after: self.context_after.clone(),
            passage_title: self.passage_title.clone(),
            passage_end: self.passage_end.clone(),
            topic_ids: self.topic_ids.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            base_updated_at: self.base_updated_at.clone(),
            deleted_at: self.deleted_at.clone(),
        }
    }
}

/// Only the fields AppState hydrates for a highlight row.
#[derive(Debug, Clone)]
pub struct StoredHighlightRow {
    pub note_id: String,
    pub book_id: String,
    pub selected_text: Option<String>,
    pub content: String,
    pub highlight_colour: HighlightColour,
    pub cfi_range: Option<String>,
    pub source_anchor_kind: SourceAnchorKind,
    pub source_anchor_value: Option<String>,
    pub context_before: Option<String>,
    pub context_after: Option<String>,
    pub topic_ids: Vec<String>,
    pub dirty: bool,
}

#[derive(Debug, Clone)]
pub struct DirtyRow<T> {
    pub row: T,
    pub revision: i64,
}

#[derive(Debug, Clone)]
pub struct NewAnnotation {
    pub book_id: String,
    pub kind: NoteKind,
    pub selected_text: Option<String>,
    pub content: String,
    pub highlight_colour: HighlightColour,
    pub cfi_range: Option<String>,
    pub source_anchor_kind: SourceAnchorKind,
    pub source_anchor_value: Option<String>,
    pub context_before: Option<String>,
    pub context_after: Option<String>,
    pub passage_title: Option<String>,
    pub passage_end: Option<String>,
    pub topic_ids: Vec<String>,
}

#[derive(Default)]
struct SeenRevisions {
    progress: HashMap<String, i64>,
    topics: HashMap<String, i64>,
    annotations: HashMap<String, i64>,
}

pub struct RuelleStore {
    conn: Connection,
    path: Option<std::path::PathBuf>,
    seen: Mutex<SeenRevisions>,
}

impl RuelleStore {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        match Self::open_at(&path_buf) {
            Ok(store) => {
                store.maybe_create_backup();
                Ok(store)
            }
            Err(err) if is_recoverable_open_error(&err) => {
                // ruelle-shell and ruelled open the database at the same time.
                // Only one may move the damaged file; the other must then use
                // the new one, not move it away too. A file that vanished while
                // it was being read is that move in progress.
                let lock = open_recovery_lock(&path_buf)?;
                lock.lock()?;
                match Self::open_at(&path_buf) {
                    Ok(store) => Ok(store),
                    Err(err) if is_recoverable_open_error(&err) => Self::recover_damaged(&path_buf),
                    result => result,
                }
            }
            Err(err) => Err(err),
        }
    }

    fn open_at(path: &Path) -> Result<Self> {
        let existing = match std::fs::metadata(path) {
            Ok(meta) => {
                if !meta.is_file() {
                    return Err(StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "database path is not a file",
                    )));
                }
                // An empty file is a new database that another process is just
                // creating, unless there is data to bring back.
                if meta.len() == 0 && has_recoverable_data(path) {
                    return Err(StoreError::Integrity(format!(
                        "{} is an empty database file",
                        path.display()
                    )));
                }
                meta.len() > 0
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if existing {
            if !has_sqlite_header(path)? {
                return Err(StoreError::Integrity(format!(
                    "{} is not a SQLite database",
                    path.display()
                )));
            }
        } else if !path.exists() && has_recoverable_data(path) {
            return Err(StoreError::Integrity(format!(
                "{} is missing",
                path.display()
            )));
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA busy_timeout = 15000;")?;
        if existing {
            let status: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            if !status.eq_ignore_ascii_case("ok") {
                return Err(StoreError::Integrity(status));
            }
        }
        let store = Self {
            conn,
            path: Some(path.to_path_buf()),
            seen: Mutex::new(SeenRevisions::default()),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    fn recover_damaged(path: &Path) -> Result<Self> {
        let salvage = salvage_damaged_database(path);
        preserve_damaged_database(path)?;
        let restored = restore_latest_backup(path)?;
        let store = match Self::open_at(path) {
            Ok(store) => store,
            Err(err) if restored && is_recoverable_open_error(&err) => {
                preserve_damaged_database(path)?;
                Self::open_at(path)?
            }
            Err(err) => return Err(err),
        };
        if let Some(salvage) = salvage {
            if !salvage.is_empty() {
                let _ = store.import_salvaged(&salvage);
            }
        }
        store.clear_sync_cursors()?;
        Ok(store)
    }

    fn clear_sync_cursors(&self) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        clear_sync_cursors_tx(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn has_user_data(&self) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM books)
                  + (SELECT COUNT(*) FROM progress)
                  + (SELECT COUNT(*) FROM topics)
                  + (SELECT COUNT(*) FROM annotations)",
            [],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    fn maybe_create_backup(&self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        if !backup_due(path) || !self.has_user_data().unwrap_or(false) || backup_low_space(path) {
            return;
        }
        // The shell and ruelled start together; only one makes the copy.
        let Ok(lock) = open_recovery_lock(path) else {
            return;
        };
        if lock.try_lock().is_err() || !backup_due(path) {
            return;
        }
        let ok = self
            .conn
            .query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
            .is_ok_and(|s| s.eq_ignore_ascii_case("ok"));
        if !ok {
            return;
        }
        let _ = create_backup(&self.conn, path);
    }

    fn import_salvaged(&self, salvage: &SalvagedData) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        import_salvaged_tx(&tx, salvage)?;
        tx.commit()?;
        Ok(())
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn,
            path: None,
            seen: Mutex::new(SeenRevisions::default()),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    /// Checkpoint WAL and close the on-disk SQLite file descriptor so `/mnt/onboard`
    /// can be cleanly unmounted for USB Mass Storage without `EBUSY`.
    pub fn detach_for_usb(&mut self) -> Result<()> {
        if self.path.is_some() {
            self.checkpoint_and_integrity_check()?;
            let mem = Connection::open_in_memory()?;
            let old = std::mem::replace(&mut self.conn, mem);
            drop(old);
        }
        Ok(())
    }

    /// Reopen the on-disk SQLite database after USB Mass Storage remounts `/mnt/onboard`.
    pub fn reattach_after_usb(&mut self) -> Result<()> {
        if let Some(ref path_buf) = self.path {
            if let Some(parent) = path_buf.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            self.conn = Connection::open(path_buf)?;
            self.configure_and_migrate()?;
        }
        Ok(())
    }

    /// ruelle-shell and ruelled open the database at the same time. SQLite
    /// does not wait for the busy timeout when two connections switch to WAL
    /// together, so wait here instead.
    fn configure_and_migrate(&self) -> Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            match self.try_configure_and_migrate() {
                Err(err) if is_database_busy(&err) && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                result => return result,
            }
        }
    }

    fn try_configure_and_migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            PRAGMA busy_timeout = 15000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = FULL;
            PRAGMA foreign_keys = ON;
            ",
        )?;
        // One writer at a time: the column check below must not race with the
        // same migration in the other process.
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS books (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                author TEXT NOT NULL,
                format TEXT NOT NULL,
                file_path TEXT,
                file_sha256 TEXT NOT NULL DEFAULT '',
                file_size INTEGER NOT NULL DEFAULT 0,
                cover_sha256 TEXT,
                shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                reading_status TEXT NOT NULL DEFAULT 'unread',
                updated_at TEXT NOT NULL,
                deleted INTEGER NOT NULL DEFAULT 0,
                work_id TEXT,
                has_file INTEGER NOT NULL DEFAULT 1,
                removed_from_device INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_books_sha256 ON books(file_sha256);

            CREATE TABLE IF NOT EXISTS progress (
                book_id TEXT PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
                locator TEXT NOT NULL,
                chapter_index INTEGER NOT NULL DEFAULT 0,
                page_index INTEGER NOT NULL DEFAULT 0,
                total_pages INTEGER NOT NULL DEFAULT 1,
                percent INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL,
                remote_locator TEXT,
                remote_percent INTEGER,
                remote_updated_at TEXT,
                dirty INTEGER NOT NULL DEFAULT 1,
                reopen_pending INTEGER NOT NULL DEFAULT 0,
                revision INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS topic_kinds (
                kind_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                normalized_name TEXT NOT NULL UNIQUE,
                color_key TEXT NOT NULL,
                sort_order INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS topics (
                topic_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                normalized_name TEXT NOT NULL UNIQUE,
                description TEXT,
                kind_id TEXT REFERENCES topic_kinds(kind_id) ON DELETE SET NULL,
                kind_source TEXT,
                updated_at TEXT NOT NULL,
                deleted INTEGER NOT NULL DEFAULT 0,
                dirty INTEGER NOT NULL DEFAULT 1,
                revision INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS topic_aliases (
                local_id TEXT PRIMARY KEY,
                canonical_id TEXT NOT NULL
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS topics_fts USING fts5(
                topic_id UNINDEXED,
                name,
                description
            );

            CREATE TABLE IF NOT EXISTS annotations (
                note_id TEXT PRIMARY KEY,
                book_id TEXT NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                kind TEXT NOT NULL DEFAULT 'note',
                selected_text TEXT,
                content TEXT NOT NULL DEFAULT '',
                highlight_colour TEXT NOT NULL DEFAULT 'sage',
                cfi_range TEXT,
                source_anchor_kind TEXT NOT NULL DEFAULT 'unknown',
                source_anchor_value TEXT,
                context_before TEXT,
                context_after TEXT,
                passage_title TEXT,
                passage_end TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                base_updated_at TEXT,
                deleted_at TEXT,
                dirty INTEGER NOT NULL DEFAULT 1,
                revision INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_annotations_book ON annotations(book_id);
            CREATE INDEX IF NOT EXISTS idx_annotations_dirty ON annotations(dirty);

            CREATE TABLE IF NOT EXISTS annotation_topics (
                note_id TEXT NOT NULL REFERENCES annotations(note_id) ON DELETE CASCADE,
                topic_id TEXT NOT NULL REFERENCES topics(topic_id) ON DELETE CASCADE,
                PRIMARY KEY (note_id, topic_id)
            );

            CREATE INDEX IF NOT EXISTS idx_annotation_topics_topic ON annotation_topics(topic_id);

            CREATE TABLE IF NOT EXISTS sync_kv (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            ",
        )?;

        // Databases made before editions and device removals existed lack
        // these columns. Adding them keeps every existing row as its own
        // book with a file that the reader has not removed.
        let mut columns = Vec::new();
        {
            let mut stmt = tx.prepare("PRAGMA table_info(books)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for row in rows {
                columns.push(row?);
            }
        }
        if !columns.iter().any(|c| c == "work_id") {
            tx.execute_batch("ALTER TABLE books ADD COLUMN work_id TEXT;")?;
        }
        if !columns.iter().any(|c| c == "has_file") {
            tx.execute_batch("ALTER TABLE books ADD COLUMN has_file INTEGER NOT NULL DEFAULT 1;")?;
        }
        if !columns.iter().any(|c| c == "removed_from_device") {
            tx.execute_batch(
                "ALTER TABLE books ADD COLUMN removed_from_device INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        for table in ["progress", "topics", "annotations"] {
            if !table_has_column(&tx, table, "revision")? {
                tx.execute_batch(&format!(
                    "ALTER TABLE {table} ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;"
                ))?;
            }
        }
        if !table_has_column(&tx, "progress", "reopen_pending")? {
            tx.execute_batch(
                "ALTER TABLE progress ADD COLUMN reopen_pending INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        tx.execute_batch("PRAGMA user_version = 4;")?;
        tx.commit()?;

        // Seed Nostos's 6 built-in TopicKinds if the table is empty.
        let kind_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM topic_kinds", [], |r| r.get(0))?;
        if kind_count == 0 {
            self.upsert_topic_kinds(&TopicKindDto::built_in_seeds())?;
        }
        Ok(())
    }

    pub fn checkpoint_and_integrity_check(&self) -> Result<()> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        let status: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if status.eq_ignore_ascii_case("ok") {
            self.maybe_create_backup();
            Ok(())
        } else {
            Err(StoreError::Integrity(status))
        }
    }

    pub fn get_kv(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM sync_kv WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_kv(&self, key: &str, value: &str) -> Result<()> {
        set_kv_on(&self.conn, key, value)
    }

    pub fn delete_kv(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM sync_kv WHERE key = ?1", params![key])?;
        Ok(())
    }

    fn lookup_resume_key(book_id: &str) -> String {
        format!("lookup_resume_offer:{book_id}")
    }

    /// Store a once-only resume offer for a sustained lookup location.
    pub fn set_lookup_resume_offer(&self, offer: &LookupResumeOffer) -> Result<()> {
        let json = serde_json::to_string(offer)
            .map_err(|e| StoreError::Integrity(format!("encode resume offer: {e}")))?;
        set_kv_on(&self.conn, &Self::lookup_resume_key(&offer.book_id), &json)
    }

    /// Read and consume the resume offer for `book_id` (once-only).
    pub fn take_lookup_resume_offer(&self, book_id: &str) -> Result<Option<LookupResumeOffer>> {
        let key = Self::lookup_resume_key(book_id);
        let tx = immediate_tx(&self.conn)?;
        let raw: Option<String> = tx
            .query_row(
                "SELECT value FROM sync_kv WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            tx.commit()?;
            return Ok(None);
        };
        tx.execute("DELETE FROM sync_kv WHERE key = ?1", params![key])?;
        tx.commit()?;
        Ok(serde_json::from_str(&raw).ok())
    }

    /// Remove any pending resume offer for `book_id`.
    pub fn clear_lookup_resume_offer(&self, book_id: &str) -> Result<()> {
        self.delete_kv(&Self::lookup_resume_key(book_id))
    }

    // ---- Books ----

    pub fn upsert_book(&self, book: &StoredBook) -> Result<()> {
        upsert_book_on(&self.conn, book)
    }

    /// Applies a library sync batch and its cursor in one transaction so a
    /// power loss never leaves half of a 2000-book catalog written.
    pub fn apply_library_sync(
        &self,
        books: &[StoredBook],
        clear_files: &[String],
        cursor: &str,
    ) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        for book in books {
            // Local reading status wins while its progress change still waits
            // for the next push; library rows never carry a file path, so the
            // local file path is never overwritten here.
            let dirty_progress: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM progress WHERE book_id = ?1 AND dirty = 1)",
                    params![book.id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            let local_status: Option<String> = tx
                .query_row(
                    "SELECT reading_status FROM books WHERE id = ?1",
                    params![book.id],
                    |r| r.get(0),
                )
                .optional()?;
            let mut incoming = book.clone();
            incoming.file_path = None;
            if dirty_progress {
                if let Some(status) = local_status {
                    incoming.reading_status = status;
                }
            }
            upsert_book_on(&tx, &incoming)?;
        }
        for id in clear_files {
            tx.execute(
                "UPDATE books SET file_path = NULL WHERE id = ?1",
                params![id],
            )?;
        }
        set_kv_on(&tx, "library_cursor", cursor)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_book(&self, id: &str) -> Result<Option<StoredBook>> {
        self.conn
            .query_row(
                "SELECT id, title, author, format, file_path, file_sha256, file_size,
                        cover_sha256, shelf_tags_json, reading_status, updated_at, deleted,
                        work_id, has_file
                 FROM books WHERE id = ?1",
                params![id],
                row_to_book,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn find_book_by_sha256(&self, sha256: &str) -> Result<Option<StoredBook>> {
        if sha256.is_empty() {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT id, title, author, format, file_path, file_sha256, file_size,
                        cover_sha256, shelf_tags_json, reading_status, updated_at, deleted,
                        work_id, has_file
                 FROM books WHERE file_sha256 = ?1 AND deleted = 0 LIMIT 1",
                params![sha256],
                row_to_book,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Forget a book's local file (upsert_book keeps an existing path).
    pub fn clear_book_file(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET file_path = NULL WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Remember on this device that the reader removed a book, so automatic
    /// downloads leave it off the Kobo. The mark belongs to its work: every
    /// edition shares it. Clearing it is how an explicit download re-enables
    /// the book.
    pub fn set_book_removed_from_device(&self, id: &str, removed: bool) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        let work_id: Option<Option<String>> = tx
            .query_row(
                "SELECT work_id FROM books WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(work_id) = work_id else {
            tx.commit()?;
            return Ok(());
        };
        let flag = if removed { 1i64 } else { 0i64 };
        match work_id.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            Some(work) => {
                tx.execute(
                    "UPDATE books SET removed_from_device = ?2
                     WHERE id = ?1 OR work_id = ?3",
                    params![id, flag, work],
                )?;
            }
            None => {
                tx.execute(
                    "UPDATE books SET removed_from_device = ?2 WHERE id = ?1",
                    params![id, flag],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// True when this book, or another edition of the same work, was removed
    /// from this device and has not been downloaded again.
    pub fn is_book_removed_from_device(&self, id: &str) -> Result<bool> {
        let exists: i64 = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM books b
                WHERE b.removed_from_device = 1
                  AND (b.id = ?1 OR (
                      b.work_id IS NOT NULL AND trim(b.work_id) != ''
                      AND b.work_id = (SELECT work_id FROM books WHERE id = ?1)
                  ))
            )",
            params![id],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// Every book row with a file, deleted ones included.
    pub fn list_book_files(&self) -> Result<Vec<StoredBook>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, author, format, file_path, file_sha256, file_size,
                    cover_sha256, shelf_tags_json, reading_status, updated_at, deleted,
                    work_id, has_file
             FROM books WHERE file_path IS NOT NULL",
        )?;
        let rows = stmt.query_map([], row_to_book)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_books(&self) -> Result<Vec<StoredBook>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, author, format, file_path, file_sha256, file_size,
                    cover_sha256, shelf_tags_json, reading_status, updated_at, deleted,
                    work_id, has_file
             FROM books WHERE deleted = 0
             ORDER BY updated_at DESC, title ASC",
        )?;
        let rows = stmt.query_map([], row_to_book)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    // ---- Progress ----

    pub fn save_progress(&self, progress: &StoredProgress) -> Result<()> {
        // Reading never sets "unread": going back to the first page keeps
        // the status. Only the library menu marks a book Not started.
        let reading_status = if progress.percent >= 98 {
            Some("finished")
        } else if progress.percent > 0 || progress.page_index > 0 {
            Some("reading")
        } else {
            None
        };
        let tx = immediate_tx(&self.conn)?;
        save_progress_tx(&tx, progress)?;
        if let Some(reading_status) = reading_status {
            tx.execute(
                "UPDATE books SET reading_status = ?2 WHERE id = ?1 AND reading_status != 'finished'",
                params![progress.book_id, reading_status],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Commit a new reading place and atomically clear a book's finished
    /// state ("Read again") while marking the change for sync with
    /// `reopen_pending = 1`.
    pub fn reopen_book_progress(&self, progress: &StoredProgress) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        let mut reopened = progress.clone();
        reopened.dirty = true;
        reopened.reopen_pending = true;
        save_progress_tx(&tx, &reopened)?;
        tx.execute(
            "UPDATE books SET reading_status = 'reading' WHERE id = ?1",
            params![progress.book_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Delete a book's saved progress row (used when undoing a Read from here
    /// on a book that had no saved place before).
    pub fn delete_progress(&self, book_id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM progress WHERE book_id = ?1", params![book_id])?;
        Ok(())
    }

    /// Update just the books row's reading status (no progress write).
    pub fn set_book_status_only(&self, book_id: &str, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET reading_status = ?2 WHERE id = ?1",
            params![book_id, status],
        )?;
        Ok(())
    }

    /// Sets a book's reading status by hand ("unread", "reading" or
    /// "finished") and marks its progress for the next sync. "unread" also
    /// moves the saved place back to the start.
    pub fn set_reading_status(&self, book_id: &str, status: &str, now: &str) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        tx.execute(
            "UPDATE books SET reading_status = ?2 WHERE id = ?1",
            params![book_id, status],
        )?;
        tx.execute(
            "INSERT INTO progress(
                book_id, locator, chapter_index, page_index, total_pages, percent,
                updated_at, dirty, revision
             ) VALUES (?1, '', 0, 0, 1, 0, ?2, 1, 1)
             ON CONFLICT(book_id) DO UPDATE SET
                updated_at = ?2, dirty = 1, reopen_pending = 0,
                revision = progress.revision + 1",
            params![book_id, now],
        )?;
        if status == "unread" {
            tx.execute(
                "UPDATE progress
                 SET locator = '', chapter_index = 0, page_index = 0, percent = 0,
                     remote_locator = NULL, remote_percent = NULL, remote_updated_at = NULL
                 WHERE book_id = ?1",
                params![book_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_progress(&self, book_id: &str) -> Result<Option<StoredProgress>> {
        get_progress_on(&self.conn, book_id)
    }

    /// Every book's saved progress in one query, keyed by book ID.
    pub fn list_progress(&self) -> Result<HashMap<String, StoredProgress>> {
        let mut stmt = self.conn.prepare(
            "SELECT book_id, locator, chapter_index, page_index, total_pages, percent,
                    updated_at, remote_locator, remote_percent, remote_updated_at, dirty,
                    reopen_pending
             FROM progress",
        )?;
        let rows = stmt.query_map([], row_to_progress)?;
        let mut out = HashMap::new();
        for row in rows {
            let progress = row?;
            out.insert(progress.book_id.clone(), progress);
        }
        Ok(out)
    }

    pub fn dirty_progress(&self) -> Result<Vec<StoredProgress>> {
        Ok(self
            .dirty_progress_versions()?
            .into_iter()
            .map(|d| d.row)
            .collect())
    }

    pub fn dirty_progress_versions(&self) -> Result<Vec<DirtyRow<StoredProgress>>> {
        let mut stmt = self.conn.prepare(
            "SELECT book_id, locator, chapter_index, page_index, total_pages, percent,
                    updated_at, remote_locator, remote_percent, remote_updated_at, dirty,
                    reopen_pending, revision
             FROM progress WHERE dirty = 1",
        )?;
        let rows = stmt.query_map([], |r| Ok((row_to_progress(r)?, r.get::<_, i64>(12)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (row, revision) = r?;
            out.push(DirtyRow { row, revision });
        }
        drop(stmt);
        if let Ok(mut seen) = self.seen.lock() {
            seen.progress.clear();
            for item in &out {
                seen.progress
                    .insert(item.row.book_id.clone(), item.revision);
            }
        }
        Ok(out)
    }

    pub fn mark_progress_synced(&self, book_id: &str) -> Result<()> {
        let revision = self
            .seen
            .lock()
            .ok()
            .and_then(|mut seen| seen.progress.remove(book_id));
        if let Some(revision) = revision {
            self.conn.execute(
                "UPDATE progress SET dirty = 0, reopen_pending = 0, revision = revision + 1
                 WHERE book_id = ?1 AND revision = ?2 AND dirty = 1",
                params![book_id, revision],
            )?;
        }
        Ok(())
    }

    /// Record that a book was opened on this device so "Sort: Recent" reflects
    /// the last-opened order across restarts without marking progress dirty.
    pub fn touch_book_opened(&self, book_id: &str) -> Result<String> {
        let now = Utc::now().to_rfc3339();
        let tx = immediate_tx(&self.conn)?;
        tx.execute(
            "UPDATE books SET updated_at = ?2 WHERE id = ?1",
            params![book_id, now],
        )?;
        tx.execute(
            "UPDATE progress SET updated_at = ?2, revision = revision + 1
             WHERE book_id = ?1
               AND EXISTS(SELECT 1 FROM books WHERE id = ?1 AND reading_status != 'finished')",
            params![book_id, now],
        )?;
        tx.commit()?;
        Ok(now)
    }

    /// Record a remote reading position from Nostos without silently teleporting
    /// the local reader if the local device already has a position. If no local
    /// progress exists yet, initializes local progress directly.
    pub fn record_remote_progress(
        &self,
        book_id: &str,
        remote_locator: &str,
        remote_percent: u8,
        remote_updated_at: &str,
    ) -> Result<bool> {
        let tx = immediate_tx(&self.conn)?;
        let changed = record_remote_progress_tx(
            &tx,
            book_id,
            remote_locator,
            remote_percent,
            remote_updated_at,
            false,
        )?;
        tx.commit()?;
        Ok(changed)
    }

    pub fn apply_progress_sync(
        &self,
        pushed: &[DirtyRow<StoredProgress>],
        remote: &[(String, String, u8, String)],
        cursor: &str,
    ) -> Result<usize> {
        let tx = immediate_tx(&self.conn)?;
        for item in pushed {
            tx.execute(
                "UPDATE progress SET dirty = 0, reopen_pending = 0, revision = revision + 1
                 WHERE book_id = ?1 AND revision = ?2 AND dirty = 1",
                params![item.row.book_id, item.revision],
            )?;
        }
        let mut pulled = 0usize;
        for (book_id, locator, percent, updated_at) in remote {
            let book_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM books WHERE id = ?1)",
                params![book_id],
                |r| r.get(0),
            )?;
            let server_chose_other = pushed
                .iter()
                .any(|p| p.row.book_id == *book_id && p.row.locator != *locator);
            if book_exists
                && record_remote_progress_tx(
                    &tx,
                    book_id,
                    locator,
                    *percent,
                    updated_at,
                    server_chose_other,
                )?
            {
                pulled += 1;
            }
        }
        set_kv_on(&tx, "progress_cursor", cursor)?;
        tx.commit()?;
        Ok(pulled)
    }

    pub fn accept_remote_progress(&self, book_id: &str) -> Result<Option<StoredProgress>> {
        let tx = immediate_tx(&self.conn)?;
        let Some(mut prog) = get_progress_on(&tx, book_id)? else {
            return Ok(None);
        };
        if let (Some(loc), Some(pct), Some(ts)) = (
            prog.remote_locator.take(),
            prog.remote_percent.take(),
            prog.remote_updated_at.take(),
        ) {
            prog.locator = loc;
            prog.percent = pct;
            prog.updated_at = ts;
            prog.dirty = false;
            tx.execute(
                "UPDATE progress
                 SET locator = ?2, percent = ?3, updated_at = ?4,
                     remote_locator = NULL, remote_percent = NULL, remote_updated_at = NULL,
                     dirty = 0, reopen_pending = 0, revision = revision + 1
                 WHERE book_id = ?1",
                params![book_id, prog.locator, prog.percent as i64, prog.updated_at],
            )?;
            tx.commit()?;
            return Ok(Some(prog));
        }
        tx.commit()?;
        Ok(Some(prog))
    }

    // ---- Topic Kinds & Topics ----

    pub fn upsert_topic_kinds(&self, kinds: &[TopicKindDto]) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        upsert_topic_kinds_tx(&tx, kinds)?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_topic_kinds(&self) -> Result<Vec<TopicKindDto>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind_id, name, normalized_name, color_key, sort_order
             FROM topic_kinds ORDER BY sort_order ASC, name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(TopicKindDto {
                kind_id: r.get(0)?,
                name: r.get(1)?,
                normalized_name: r.get(2)?,
                color_key: r.get(3)?,
                sort_order: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn ensure_topic(
        &self,
        name: &str,
        kind_id: Option<&str>,
        description: Option<&str>,
    ) -> Result<StoredTopic> {
        let trimmed = name.trim();
        let norm = normalize_topic_name(trimmed);
        let tx = immediate_tx(&self.conn)?;
        if let Some(existing) = get_topic_by_normalized_name_on(&tx, &norm)? {
            tx.commit()?;
            return Ok(existing);
        }
        let now = now_rfc3339();
        let topic = StoredTopic {
            topic_id: Uuid::now_v7().to_string(),
            name: trimmed.to_string(),
            normalized_name: norm,
            description: description.map(|s| s.to_string()),
            kind_id: kind_id.map(|s| s.to_string()),
            kind_source: kind_id.map(|_| TopicKindSource::Reader),
            updated_at: now,
            deleted: false,
            dirty: true,
        };
        upsert_topic_tx(&tx, &topic)?;
        tx.commit()?;
        Ok(topic)
    }

    pub fn upsert_topic(&self, topic: &StoredTopic) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        let existing: Option<(bool, i64)> = tx
            .query_row(
                "SELECT dirty, revision FROM topics WHERE topic_id = ?1",
                params![topic.topic_id],
                |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        // A remote pull never overwrites a dirty local topic.
        if !topic.dirty && existing.is_some_and(|(dirty, _)| dirty) {
            tx.commit()?;
            return Ok(());
        }
        upsert_topic_tx(&tx, topic)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_topic(&self, topic_id: &str) -> Result<Option<StoredTopic>> {
        get_topic_on(&self.conn, topic_id)
    }

    pub fn get_topic_by_normalized_name(&self, norm: &str) -> Result<Option<StoredTopic>> {
        get_topic_by_normalized_name_on(&self.conn, norm)
    }

    pub fn list_topics(&self, kind_id: Option<&str>) -> Result<Vec<StoredTopic>> {
        let mut out = Vec::new();
        if let Some(kid) = kind_id {
            let mut stmt = self.conn.prepare(
                "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                        updated_at, deleted, dirty
                 FROM topics WHERE deleted = 0 AND kind_id = ?1
                 ORDER BY normalized_name ASC",
            )?;
            for r in stmt.query_map(params![kid], row_to_topic)? {
                out.push(r?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                        updated_at, deleted, dirty
                 FROM topics WHERE deleted = 0
                 ORDER BY normalized_name ASC",
            )?;
            for r in stmt.query_map([], row_to_topic)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    /// Instant prefix search backed by SQLite FTS5, optionally narrowed by TopicKind.
    pub fn search_topics_fts(
        &self,
        query: &str,
        kind_id: Option<&str>,
    ) -> Result<Vec<StoredTopic>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_topics(kind_id);
        }

        // Build safe FTS5 prefix query from alphanumeric tokens.
        let tokens: Vec<String> = trimmed
            .split_whitespace()
            .map(|t| {
                let clean: String = t
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                clean
            })
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{t}\"*"))
            .collect();

        if tokens.is_empty() {
            return self.list_topics(kind_id);
        }
        let fts_expr = tokens.join(" ");

        let mut out = Vec::new();
        if let Some(kid) = kind_id {
            let mut stmt = self.conn.prepare(
                "SELECT t.topic_id, t.name, t.normalized_name, t.description, t.kind_id,
                        t.kind_source, t.updated_at, t.deleted, t.dirty
                 FROM topics_fts f
                 JOIN topics t ON t.topic_id = f.topic_id
                 WHERE f.topics_fts MATCH ?1 AND t.deleted = 0 AND t.kind_id = ?2
                 ORDER BY bm25(topics_fts), t.normalized_name ASC",
            )?;
            for r in stmt.query_map(params![fts_expr, kid], row_to_topic)? {
                out.push(r?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT t.topic_id, t.name, t.normalized_name, t.description, t.kind_id,
                        t.kind_source, t.updated_at, t.deleted, t.dirty
                 FROM topics_fts f
                 JOIN topics t ON t.topic_id = f.topic_id
                 WHERE f.topics_fts MATCH ?1 AND t.deleted = 0
                 ORDER BY bm25(topics_fts), t.normalized_name ASC",
            )?;
            for r in stmt.query_map(params![fts_expr], row_to_topic)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn dirty_topics(&self) -> Result<Vec<StoredTopic>> {
        Ok(self
            .dirty_topics_versions()?
            .into_iter()
            .map(|d| d.row)
            .collect())
    }

    pub fn dirty_topics_versions(&self) -> Result<Vec<DirtyRow<StoredTopic>>> {
        let mut stmt = self.conn.prepare(
            "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                    updated_at, deleted, dirty, revision
             FROM topics WHERE dirty = 1",
        )?;
        let rows = stmt.query_map([], |r| Ok((row_to_topic(r)?, r.get::<_, i64>(9)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (row, revision) = r?;
            out.push(DirtyRow { row, revision });
        }
        drop(stmt);
        if let Ok(mut seen) = self.seen.lock() {
            seen.topics.clear();
            for item in &out {
                seen.topics.insert(item.row.topic_id.clone(), item.revision);
            }
        }
        Ok(out)
    }

    pub fn mark_topics_synced(&self, topic_ids: &[String]) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        for id in topic_ids {
            let revision = self
                .seen
                .lock()
                .ok()
                .and_then(|mut seen| seen.topics.remove(id));
            if let Some(revision) = revision {
                tx.execute(
                    "UPDATE topics SET dirty = 0, revision = revision + 1
                     WHERE topic_id = ?1 AND revision = ?2 AND dirty = 1",
                    params![id, revision],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn apply_topics_sync(
        &self,
        pushed: &[DirtyRow<StoredTopic>],
        kinds: &[TopicKindDto],
        remapped_ids: &[(String, String)],
        remote_topics: &[StoredTopic],
        topics_cursor: &str,
        kinds_cursor: Option<&str>,
    ) -> Result<usize> {
        let tx = immediate_tx(&self.conn)?;
        upsert_topic_kinds_tx(&tx, kinds)?;
        for (local_id, canonical_id) in remapped_ids {
            let sent = pushed
                .iter()
                .find(|p| p.row.topic_id == *local_id)
                .map(|p| p.revision);
            let edited_since: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM topics
                 WHERE topic_id = ?1 AND dirty = 1 AND revision IS NOT ?2)",
                params![local_id, sent],
                |r| r.get(0),
            )?;
            remap_topic_id_tx(&tx, local_id, canonical_id)?;
            if edited_since && local_id != canonical_id {
                tx.execute(
                    "UPDATE topics SET dirty = 1, revision = revision + 1 WHERE topic_id = ?1",
                    params![canonical_id],
                )?;
            }
        }
        let mut topics_pulled = 0usize;
        for remote_topic in remote_topics {
            let existing = get_topic_on(&tx, &remote_topic.topic_id)?;
            let existing_rev: Option<(bool, i64)> = tx
                .query_row(
                    "SELECT dirty, revision FROM topics WHERE topic_id = ?1",
                    params![remote_topic.topic_id],
                    |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)?)),
                )
                .optional()?;
            let mut updated = remote_topic.clone();
            updated.dirty = false;
            if existing.as_ref() == Some(&updated) {
                continue;
            }
            if let Some((dirty, rev)) = existing_rev {
                if dirty {
                    let sent_same = pushed
                        .iter()
                        .find(|p| {
                            p.row.topic_id == remote_topic.topic_id
                                || remapped_ids.iter().any(|(l, c)| {
                                    l == &p.row.topic_id && c == &remote_topic.topic_id
                                })
                        })
                        .is_some_and(|p| p.revision == rev);
                    if !sent_same {
                        continue;
                    }
                }
            }
            let same_content = existing.as_ref().is_some_and(|e| {
                *e == StoredTopic {
                    updated_at: e.updated_at.clone(),
                    dirty: e.dirty,
                    ..updated.clone()
                }
            });
            upsert_topic_tx(&tx, &updated)?;
            if !same_content {
                topics_pulled += 1;
            }
        }
        for item in pushed {
            // A locally created topic renamed by remap is already clean under
            // its canonical id; clearing by old id is a harmless no-op.
            tx.execute(
                "UPDATE topics SET dirty = 0, revision = revision + 1
                 WHERE topic_id = ?1 AND revision = ?2 AND dirty = 1",
                params![item.row.topic_id, item.revision],
            )?;
        }
        set_kv_on(&tx, "topics_cursor", topics_cursor)?;
        if let Some(kc) = kinds_cursor {
            set_kv_on(&tx, "kinds_cursor", kc)?;
        }
        tx.commit()?;
        Ok(topics_pulled)
    }

    /// Atomically remap a locally created topic UUID to Nostos's canonical UUID
    /// when `POST /topics/sync` returns `remapped_ids`.
    pub fn remap_topic_id(&self, local_id: &str, canonical_id: &str) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        remap_topic_id_tx(&tx, local_id, canonical_id)?;
        tx.commit()?;
        Ok(())
    }

    // ---- Annotations (Highlights, Passages & Margin Notes) ----

    pub fn create_annotation(&self, input: NewAnnotation) -> Result<StoredAnnotation> {
        let now = now_rfc3339();
        let note_id = Uuid::now_v7().to_string();
        let tx = immediate_tx(&self.conn)?;

        let mut topic_ids: Vec<String> = Vec::new();
        for tid in input.topic_ids {
            let tid = resolve_topic_id_tx(&tx, &tid)?;
            if !topic_ids.contains(&tid) {
                topic_ids.push(tid);
            }
        }
        for name in extract_wikilink_topics(&input.content) {
            let tid = ensure_topic_tx(&tx, &name, None)?;
            if !topic_ids.contains(&tid) {
                topic_ids.push(tid);
            }
        }

        tx.execute(
            "INSERT INTO annotations(
                note_id, book_id, kind, selected_text, content, highlight_colour,
                cfi_range, source_anchor_kind, source_anchor_value, context_before,
                context_after, passage_title, passage_end, created_at, updated_at,
                base_updated_at, deleted_at, dirty, revision
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, NULL, NULL, 1, 1)",
            params![
                note_id,
                input.book_id,
                note_kind_to_str(input.kind),
                input.selected_text,
                input.content,
                colour_to_str(input.highlight_colour),
                input.cfi_range,
                anchor_kind_to_str(input.source_anchor_kind),
                input.source_anchor_value,
                input.context_before,
                input.context_after,
                input.passage_title,
                input.passage_end,
                now,
                now,
            ],
        )?;

        for tid in &topic_ids {
            tx.execute(
                "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id) VALUES (?1, ?2)",
                params![note_id, tid],
            )?;
        }

        tx.commit()?;

        Ok(StoredAnnotation {
            note_id,
            book_id: input.book_id,
            kind: input.kind,
            selected_text: input.selected_text,
            content: input.content,
            highlight_colour: input.highlight_colour,
            cfi_range: input.cfi_range,
            source_anchor_kind: input.source_anchor_kind,
            source_anchor_value: input.source_anchor_value,
            context_before: input.context_before,
            context_after: input.context_after,
            passage_title: input.passage_title,
            passage_end: input.passage_end,
            topic_ids,
            created_at: now.clone(),
            updated_at: now,
            base_updated_at: None,
            deleted_at: None,
            dirty: true,
        })
    }

    pub fn upsert_annotation(&self, ann: &StoredAnnotation) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        let existing_dirty: Option<bool> = tx
            .query_row(
                "SELECT dirty FROM annotations WHERE note_id = ?1",
                params![ann.note_id],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )
            .optional()?;
        // A remote pull never overwrites a dirty local highlight or note.
        if !ann.dirty && existing_dirty == Some(true) {
            tx.commit()?;
            return Ok(());
        }
        upsert_annotation_tx(&tx, ann)?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_annotation_colour(&self, note_id: &str, colour: HighlightColour) -> Result<()> {
        let now = now_rfc3339();
        let changed = self.conn.execute(
            "UPDATE annotations
             SET highlight_colour = ?2, updated_at = ?3, dirty = 1, revision = revision + 1
             WHERE note_id = ?1 AND deleted_at IS NULL",
            params![note_id, colour_to_str(colour), now],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_annotation_anchor(
        &self,
        note_id: &str,
        selected_text: &str,
        cfi_range: Option<&str>,
        source_anchor_kind: SourceAnchorKind,
        source_anchor_value: Option<&str>,
        context_before: Option<&str>,
        context_after: Option<&str>,
    ) -> Result<()> {
        let now = now_rfc3339();
        let changed = self.conn.execute(
            "UPDATE annotations
             SET selected_text = ?2, cfi_range = ?3, source_anchor_kind = ?4,
                 source_anchor_value = ?5, context_before = ?6, context_after = ?7,
                 updated_at = ?8, dirty = 1, revision = revision + 1
             WHERE note_id = ?1 AND deleted_at IS NULL",
            params![
                note_id,
                selected_text,
                cfi_range,
                anchor_kind_to_str(source_anchor_kind),
                source_anchor_value,
                context_before,
                context_after,
                now,
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    pub fn update_annotation_note(&self, note_id: &str, content: &str) -> Result<Vec<String>> {
        let now = now_rfc3339();
        let tx = immediate_tx(&self.conn)?;
        let changed = tx.execute(
            "UPDATE annotations
             SET content = ?2, updated_at = ?3, dirty = 1, revision = revision + 1
             WHERE note_id = ?1 AND deleted_at IS NULL",
            params![note_id, content, now],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        for name in extract_wikilink_topics(content) {
            let tid = ensure_topic_tx(&tx, &name, None)?;
            tx.execute(
                "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id) VALUES (?1, ?2)",
                params![note_id, tid],
            )?;
        }
        let topic_ids = fetch_topic_ids(&tx, note_id)?;
        tx.commit()?;
        Ok(topic_ids)
    }

    pub fn attach_topic(&self, note_id: &str, topic_id: &str) -> Result<()> {
        let now = now_rfc3339();
        let tx = immediate_tx(&self.conn)?;
        let topic_id = resolve_topic_id_tx(&tx, topic_id)?;
        tx.execute(
            "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id) VALUES (?1, ?2)",
            params![note_id, topic_id],
        )?;
        let changed = tx.execute(
            "UPDATE annotations
             SET updated_at = ?2, dirty = 1, revision = revision + 1
             WHERE note_id = ?1 AND deleted_at IS NULL",
            params![note_id, now],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn detach_topic(&self, note_id: &str, topic_id: &str) -> Result<()> {
        let now = now_rfc3339();
        let tx = immediate_tx(&self.conn)?;
        let topic_id = resolve_topic_id_tx(&tx, topic_id)?;
        tx.execute(
            "DELETE FROM annotation_topics WHERE note_id = ?1 AND topic_id = ?2",
            params![note_id, topic_id],
        )?;
        let changed = tx.execute(
            "UPDATE annotations
             SET updated_at = ?2, dirty = 1, revision = revision + 1
             WHERE note_id = ?1 AND deleted_at IS NULL",
            params![note_id, now],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn soft_delete_annotation(&self, note_id: &str) -> Result<()> {
        let now = now_rfc3339();
        let changed = self.conn.execute(
            "UPDATE annotations
             SET deleted_at = ?2, updated_at = ?2, dirty = 1, revision = revision + 1
             WHERE note_id = ?1 AND deleted_at IS NULL",
            params![note_id, now],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    pub fn get_annotation(&self, note_id: &str) -> Result<Option<StoredAnnotation>> {
        let row = self
            .conn
            .query_row(
                "SELECT note_id, book_id, kind, selected_text, content, highlight_colour,
                        cfi_range, source_anchor_kind, source_anchor_value, context_before,
                        context_after, passage_title, passage_end, created_at, updated_at,
                        base_updated_at, deleted_at, dirty
                 FROM annotations WHERE note_id = ?1",
                params![note_id],
                row_to_annotation_no_topics,
            )
            .optional()?;
        match row {
            Some(mut ann) => {
                ann.topic_ids = fetch_topic_ids(&self.conn, &ann.note_id)?;
                Ok(Some(ann))
            }
            None => Ok(None),
        }
    }

    pub fn list_annotations_for_book(&self, book_id: &str) -> Result<Vec<StoredAnnotation>> {
        let mut stmt = self.conn.prepare(
            "SELECT note_id, book_id, kind, selected_text, content, highlight_colour,
                    cfi_range, source_anchor_kind, source_anchor_value, context_before,
                    context_after, passage_title, passage_end, created_at, updated_at,
                    base_updated_at, deleted_at, dirty
             FROM annotations
             WHERE book_id = ?1 AND deleted_at IS NULL
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![book_id], row_to_annotation_no_topics)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        let mut links = self.conn.prepare(
            "SELECT at.note_id, at.topic_id
             FROM annotation_topics at
             JOIN annotations a ON a.note_id = at.note_id
             WHERE a.book_id = ?1 AND a.deleted_at IS NULL
             ORDER BY at.note_id ASC, at.topic_id ASC",
        )?;
        let mut topics: HashMap<String, Vec<String>> = HashMap::new();
        let rows = links.query_map(params![book_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (note_id, topic_id) = row?;
            topics.entry(note_id).or_default().push(topic_id);
        }
        attach_topic_ids(&mut out, topics);
        Ok(out)
    }

    pub fn list_annotations_for_topic(&self, topic_id: &str) -> Result<Vec<StoredAnnotation>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.note_id, a.book_id, a.kind, a.selected_text, a.content, a.highlight_colour,
                    a.cfi_range, a.source_anchor_kind, a.source_anchor_value, a.context_before,
                    a.context_after, a.passage_title, a.passage_end, a.created_at, a.updated_at,
                    a.base_updated_at, a.deleted_at, a.dirty
             FROM annotations a
             JOIN annotation_topics at ON at.note_id = a.note_id
             WHERE at.topic_id = ?1 AND a.deleted_at IS NULL
             ORDER BY a.updated_at DESC",
        )?;
        let rows = stmt.query_map(params![topic_id], row_to_annotation_no_topics)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        let mut links = self.conn.prepare(
            "SELECT at.note_id, at.topic_id
             FROM annotation_topics at
             JOIN annotations a ON a.note_id = at.note_id
             WHERE at.topic_id = ?1 AND a.deleted_at IS NULL
             ORDER BY at.note_id ASC, at.topic_id ASC",
        )?;
        let mut topics: HashMap<String, Vec<String>> = HashMap::new();
        let rows = links.query_map(params![topic_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (note_id, topic_id) = row?;
            topics.entry(note_id).or_default().push(topic_id);
        }
        attach_topic_ids(&mut out, topics);
        Ok(out)
    }

    /// Lean annotation list for AppState startup/reload: avoids reading and
    /// allocating the sync-only columns that the reader never uses.
    pub fn list_highlight_rows(&self) -> Result<Vec<StoredHighlightRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT note_id, book_id, selected_text, content, highlight_colour, cfi_range,
                    source_anchor_kind, source_anchor_value, context_before, context_after, dirty
             FROM annotations
             WHERE deleted_at IS NULL
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let colour: String = r.get(4)?;
            let anchor_kind: String = r.get(6)?;
            Ok(StoredHighlightRow {
                note_id: r.get(0)?,
                book_id: r.get(1)?,
                selected_text: r.get(2)?,
                content: r.get(3)?,
                highlight_colour: str_to_colour(&colour),
                cfi_range: r.get(5)?,
                source_anchor_kind: str_to_anchor_kind(&anchor_kind),
                source_anchor_value: r.get(7)?,
                context_before: r.get(8)?,
                context_after: r.get(9)?,
                topic_ids: Vec::new(),
                dirty: r.get::<_, i64>(10)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        drop(stmt);
        let mut links = self.conn.prepare(
            // Links of deleted notes are never picked up below, so no join.
            "SELECT note_id, topic_id FROM annotation_topics
             ORDER BY note_id ASC, topic_id ASC",
        )?;
        let mut topics: HashMap<String, Vec<String>> = HashMap::new();
        let rows = links.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (note_id, topic_id) = row?;
            topics.entry(note_id).or_default().push(topic_id);
        }
        for row in &mut out {
            row.topic_ids = topics.remove(&row.note_id).unwrap_or_default();
        }
        Ok(out)
    }

    pub fn list_all_annotations(&self) -> Result<Vec<StoredAnnotation>> {
        let mut stmt = self.conn.prepare(
            "SELECT note_id, book_id, kind, selected_text, content, highlight_colour,
                    cfi_range, source_anchor_kind, source_anchor_value, context_before,
                    context_after, passage_title, passage_end, created_at, updated_at,
                    base_updated_at, deleted_at, dirty
             FROM annotations
             WHERE deleted_at IS NULL
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], row_to_annotation_no_topics)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        drop(stmt);
        let mut links = self.conn.prepare(
            "SELECT at.note_id, at.topic_id
             FROM annotation_topics at
             JOIN annotations a ON a.note_id = at.note_id
             WHERE a.deleted_at IS NULL
             ORDER BY at.note_id ASC, at.topic_id ASC",
        )?;
        let mut topics: HashMap<String, Vec<String>> = HashMap::new();
        let rows = links.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (note_id, topic_id) = row?;
            topics.entry(note_id).or_default().push(topic_id);
        }
        attach_topic_ids(&mut out, topics);
        Ok(out)
    }

    pub fn dirty_annotations(&self) -> Result<Vec<StoredAnnotation>> {
        Ok(self
            .dirty_annotations_versions()?
            .into_iter()
            .map(|d| d.row)
            .collect())
    }

    pub fn dirty_annotations_versions(&self) -> Result<Vec<DirtyRow<StoredAnnotation>>> {
        let mut stmt = self.conn.prepare(
            "SELECT note_id, book_id, kind, selected_text, content, highlight_colour,
                    cfi_range, source_anchor_kind, source_anchor_value, context_before,
                    context_after, passage_title, passage_end, created_at, updated_at,
                    base_updated_at, deleted_at, dirty, revision
             FROM annotations WHERE dirty = 1",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((row_to_annotation_no_topics(r)?, r.get::<_, i64>(18)?))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (row, revision) = r?;
            out.push(DirtyRow { row, revision });
        }
        drop(stmt);
        let mut links = self.conn.prepare(
            "SELECT at.note_id, at.topic_id
             FROM annotation_topics at
             JOIN annotations a ON a.note_id = at.note_id
             WHERE a.dirty = 1
             ORDER BY at.note_id ASC, at.topic_id ASC",
        )?;
        let mut topic_map: HashMap<String, Vec<String>> = HashMap::new();
        let rows = links.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (note_id, topic_id) = row?;
            topic_map.entry(note_id).or_default().push(topic_id);
        }
        for item in &mut out {
            item.row.topic_ids = topic_map.remove(&item.row.note_id).unwrap_or_default();
        }
        if let Ok(mut seen) = self.seen.lock() {
            seen.annotations.clear();
            for item in &out {
                seen.annotations
                    .insert(item.row.note_id.clone(), item.revision);
            }
        }
        Ok(out)
    }

    pub fn apply_annotations_sync(
        &self,
        pushed: &[DirtyRow<StoredAnnotation>],
        pulled: &[StoredAnnotation],
        cursor: &str,
    ) -> Result<usize> {
        let tx = immediate_tx(&self.conn)?;
        let mut pulled_count = 0usize;
        for incoming in pulled {
            let book_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM books WHERE id = ?1)",
                params![incoming.book_id],
                |r| r.get(0),
            )?;
            if !book_exists {
                continue;
            }
            pulled_count += 1;
            let existing: Option<(bool, i64)> = tx
                .query_row(
                    "SELECT dirty, revision FROM annotations WHERE note_id = ?1",
                    params![incoming.note_id],
                    |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)?)),
                )
                .optional()?;
            if let Some((dirty, rev)) = existing {
                if dirty {
                    let sent_same = pushed
                        .iter()
                        .any(|p| p.row.note_id == incoming.note_id && p.revision == rev);
                    if !sent_same {
                        // The reader edited this row while sync was in flight.
                        // Keep the newer local row; it will be pushed next.
                        continue;
                    }
                }
            }
            upsert_annotation_tx(&tx, incoming)?;
        }
        for item in pushed {
            tx.execute(
                "UPDATE annotations
                 SET dirty = 0, base_updated_at = updated_at, revision = revision + 1
                 WHERE note_id = ?1 AND revision = ?2 AND dirty = 1",
                params![item.row.note_id, item.revision],
            )?;
        }
        set_kv_on(&tx, "annotations_cursor", cursor)?;
        tx.commit()?;
        Ok(pulled_count)
    }

    pub fn mark_annotations_synced(&self, note_ids: &[String]) -> Result<()> {
        let tx = immediate_tx(&self.conn)?;
        for id in note_ids {
            let revision = self
                .seen
                .lock()
                .ok()
                .and_then(|mut seen| seen.annotations.remove(id));
            if let Some(revision) = revision {
                tx.execute(
                    "UPDATE annotations
                     SET dirty = 0, base_updated_at = updated_at, revision = revision + 1
                     WHERE note_id = ?1 AND revision = ?2 AND dirty = 1",
                    params![id, revision],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Export all non-deleted highlights and margin notes grouped by book into
    /// clean Markdown (usable offline via Settings -> Storage & USB).
    pub fn export_highlights_markdown(&self) -> Result<String> {
        let books = self.list_books()?;
        let topics = self.list_topics(None)?;
        let mut md = String::from("# Ruelle Highlights & Notes\n\n");
        let mut total = 0usize;

        for book in &books {
            let anns = self.list_annotations_for_book(&book.id)?;
            if anns.is_empty() {
                continue;
            }
            md.push_str(&format!("## {} — {}\n\n", book.title, book.author));
            for ann in &anns {
                total += 1;
                if let Some(ref quote) = ann.selected_text {
                    md.push_str(&format!("> {quote}\n\n"));
                }
                if !ann.content.trim().is_empty() {
                    md.push_str(&format!("{}\n\n", ann.content.trim()));
                }
                let mut meta = vec![format!("Pen: {}", ann.highlight_colour.label())];
                if !ann.topic_ids.is_empty() {
                    let names: Vec<String> = ann
                        .topic_ids
                        .iter()
                        .filter_map(|id| topics.iter().find(|t| t.topic_id == *id))
                        .map(|t| format!("[[{}]]", t.name))
                        .collect();
                    if !names.is_empty() {
                        meta.push(format!("Topics: {}", names.join(", ")));
                    }
                }
                if let Some(ref loc) = ann.cfi_range.as_ref().or(ann.source_anchor_value.as_ref()) {
                    meta.push(format!("Anchor: `{loc}`"));
                }
                md.push_str(&format!("*{}*\n\n---\n\n", meta.join(" · ")));
            }
        }
        if total == 0 {
            md.push_str("_No highlights or margin notes recorded yet._\n");
        }
        Ok(md)
    }
}

fn upsert_book_on(conn: &Connection, book: &StoredBook) -> Result<()> {
    let tags_json = serde_json::to_string(&book.shelf_tags).unwrap_or_else(|_| "[]".into());
    conn.execute(
        "INSERT INTO books(
            id, title, author, format, file_path, file_sha256, file_size,
            cover_sha256, shelf_tags_json, reading_status, updated_at, deleted,
            work_id, has_file, removed_from_device
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
            CASE WHEN ?13 IS NOT NULL AND trim(?13) != '' AND EXISTS(
                SELECT 1 FROM books
                WHERE work_id = ?13 AND removed_from_device = 1
            ) THEN 1 ELSE 0 END)
         ON CONFLICT(id) DO UPDATE SET
            title = excluded.title,
            author = excluded.author,
            format = excluded.format,
            file_path = COALESCE(excluded.file_path, books.file_path),
            file_sha256 = CASE WHEN excluded.file_sha256 != '' THEN excluded.file_sha256 ELSE books.file_sha256 END,
            file_size = CASE WHEN excluded.file_size > 0 THEN excluded.file_size ELSE books.file_size END,
            cover_sha256 = COALESCE(excluded.cover_sha256, books.cover_sha256),
            shelf_tags_json = excluded.shelf_tags_json,
            reading_status = excluded.reading_status,
            updated_at = excluded.updated_at,
            deleted = excluded.deleted,
            work_id = COALESCE(excluded.work_id, books.work_id),
            has_file = excluded.has_file",
        params![
            book.id,
            book.title,
            book.author,
            book.format,
            book.file_path,
            book.file_sha256,
            book.file_size as i64,
            book.cover_sha256,
            tags_json,
            book.reading_status,
            book.updated_at,
            if book.deleted { 1 } else { 0 },
            book.work_id,
            if book.has_file { 1 } else { 0 },
        ],
    )?;
    Ok(())
}

const CURSOR_KEYS: [&str; 5] = [
    "library_cursor",
    "topics_cursor",
    "kinds_cursor",
    "annotations_cursor",
    "progress_cursor",
];

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut out = path.as_os_str().to_os_string();
    out.push(suffix);
    PathBuf::from(out)
}

fn backup_path(path: &Path) -> PathBuf {
    sidecar_path(path, ".backup")
}

fn backup_older_path(path: &Path) -> PathBuf {
    sidecar_path(path, ".backup.1")
}

fn is_recoverable_open_error(err: &StoreError) -> bool {
    is_database_corruption(err) || is_file_missing(err)
}

fn open_recovery_lock(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(sidecar_path(path, ".recovery-lock"))
}

fn backup_due(path: &Path) -> bool {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let Ok(modified) = std::fs::metadata(backup_path(path)).and_then(|m| m.modified()) else {
        return true;
    };
    // The clock of the device can jump, so a backup from the far future counts
    // as old too.
    let age = match std::time::SystemTime::now().duration_since(modified) {
        Ok(age) => age,
        Err(ahead) => ahead.duration(),
    };
    age >= DAY
}

/// True when a missing or empty database can be rebuilt from a backup or from
/// a write-ahead log. SQLite itself handles a stale or torn `-wal` / `-shm`
/// next to a healthy database, so those are no sign of damage.
fn has_recoverable_data(path: &Path) -> bool {
    let has_bytes = |p: PathBuf| std::fs::metadata(p).is_ok_and(|m| m.len() > 0);
    has_bytes(backup_path(path))
        || has_bytes(backup_older_path(path))
        || has_bytes(sidecar_path(path, "-wal"))
}

fn backup_low_space(path: &Path) -> bool {
    let db_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let reserve = db_len.saturating_mul(2).saturating_add(8 * 1024 * 1024);
    match crate::disk_space_bytes(path) {
        Some((free, _)) => free < reserve,
        None => true,
    }
}

fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

fn create_backup(src: &Connection, path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".ruelle-backup-{}.tmp", Uuid::now_v7()));
    let result = (|| -> Result<()> {
        if tmp.exists() {
            std::fs::remove_file(&tmp)?;
        }
        src.execute(
            "VACUUM INTO ?1",
            params![tmp.to_string_lossy().into_owned()],
        )?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&tmp)?;
        file.sync_all()?;
        drop(file);
        let newest = backup_path(path);
        let older = backup_older_path(path);
        if newest.exists() {
            if older.exists() {
                std::fs::remove_file(&older)?;
            }
            std::fs::rename(&newest, &older)?;
        }
        std::fs::rename(&tmp, &newest)?;
        sync_parent(path);
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn validate_sqlite_copy(path: &Path) -> bool {
    if !has_sqlite_header(path).unwrap_or(false) {
        return false;
    }
    let Ok(conn) = Connection::open(path) else {
        return false;
    };
    let ok = conn
        .execute_batch("PRAGMA busy_timeout = 1000;")
        .and_then(|_| conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)))
        .map(|s| s.eq_ignore_ascii_case("ok"))
        .unwrap_or(false);
    drop(conn);
    ok
}

fn restore_latest_backup(path: &Path) -> Result<bool> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> =
        [backup_path(path), backup_older_path(path)]
            .into_iter()
            .filter(|p| p.is_file())
            .filter_map(|p| {
                let modified = std::fs::metadata(&p).ok()?.modified().ok()?;
                Some((modified, p))
            })
            .collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, candidate) in candidates {
        let tmp = parent.join(format!(".ruelle-restore-{}.tmp", Uuid::now_v7()));
        let copied = std::fs::copy(&candidate, &tmp);
        if copied.is_err() {
            let _ = std::fs::remove_file(&tmp);
            continue;
        }
        if let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&tmp)
        {
            let _ = file.sync_all();
        }
        let valid = validate_sqlite_copy(&tmp);
        if !valid {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(sidecar_path(&tmp, suffix));
            }
            continue;
        }
        for suffix in ["-wal", "-shm"] {
            let side = sidecar_path(&tmp, suffix);
            if side.exists() {
                let _ = std::fs::remove_file(side);
            }
        }
        if let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&tmp)
        {
            let _ = file.sync_all();
        }
        std::fs::rename(&tmp, path)?;
        sync_parent(path);
        return Ok(true);
    }
    Ok(false)
}

struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Default)]
struct SalvagedData {
    books: Vec<SalvagedBook>,
    progress: Vec<StoredProgress>,
    topic_kinds: Vec<TopicKindDto>,
    topics: Vec<StoredTopic>,
    annotations: Vec<StoredAnnotation>,
    annotation_topics: Vec<(String, String)>,
    topic_aliases: Vec<(String, String)>,
    kv: Vec<(String, String)>,
}

#[derive(Debug)]
struct SalvagedBook {
    book: StoredBook,
    removed_from_device: bool,
}

impl SalvagedData {
    fn is_empty(&self) -> bool {
        self.books.is_empty()
            && self.progress.is_empty()
            && self.topics.is_empty()
            && self.annotations.is_empty()
            && self.kv.is_empty()
    }

    fn row_count(&self) -> usize {
        self.books.len()
            + self.progress.len()
            + self.topic_kinds.len()
            + self.topics.len()
            + self.annotations.len()
            + self.annotation_topics.len()
            + self.topic_aliases.len()
            + self.kv.len()
    }
}

fn salvage_value_string(value: Option<&rusqlite::types::Value>) -> Option<String> {
    use rusqlite::types::Value;
    match value? {
        Value::Text(s) => Some(s.clone()),
        Value::Integer(i) => Some(i.to_string()),
        Value::Real(f) => Some(f.to_string()),
        Value::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
        Value::Null => None,
    }
}

fn salvage_opt_string(map: &HashMap<String, rusqlite::types::Value>, key: &str) -> Option<String> {
    use rusqlite::types::Value;
    match map.get(key) {
        Some(Value::Null) | None => None,
        other => salvage_value_string(other),
    }
}

fn salvage_i64(map: &HashMap<String, rusqlite::types::Value>, key: &str, default: i64) -> i64 {
    use rusqlite::types::Value;
    match map.get(key) {
        Some(Value::Integer(i)) => *i,
        Some(Value::Real(f)) => *f as i64,
        Some(Value::Text(s)) => s.parse().unwrap_or(default),
        _ => default,
    }
}

fn salvage_bool(map: &HashMap<String, rusqlite::types::Value>, key: &str, default: bool) -> bool {
    salvage_i64(map, key, if default { 1 } else { 0 }) != 0
}

fn salvage_table(
    conn: &Connection,
    table: &str,
    bound_bytes: u64,
) -> Vec<HashMap<String, rusqlite::types::Value>> {
    if conn
        .prepare(&format!("SELECT * FROM {table} LIMIT 0"))
        .is_err()
    {
        return Vec::new();
    }
    let max_rowid: Option<i64> = conn
        .query_row(&format!("SELECT max(rowid) FROM {table}"), [], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .ok()
        .flatten();
    let bound = max_rowid.unwrap_or_else(|| (bound_bytes / 32).clamp(512, 50_000) as i64);
    if bound <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut lo = 1i64;
    let mut empty_streak = 0usize;
    while lo <= bound {
        let hi = (lo + 63).min(bound);
        match read_row_range(conn, table, lo, hi) {
            Ok(rows) => {
                if rows.is_empty() {
                    empty_streak += 1;
                    if max_rowid.is_none() && empty_streak >= 16 {
                        break;
                    }
                } else {
                    empty_streak = 0;
                    out.extend(rows);
                }
            }
            Err(_) => {
                let mut got_any = false;
                for rid in lo..=hi {
                    if let Ok(rows) = read_row_range(conn, table, rid, rid) {
                        if !rows.is_empty() {
                            got_any = true;
                            out.extend(rows);
                        }
                    }
                }
                if got_any {
                    empty_streak = 0;
                } else {
                    empty_streak += 1;
                    if max_rowid.is_none() && empty_streak >= 16 {
                        break;
                    }
                }
            }
        }
        lo = hi + 1;
    }
    out
}

fn read_row_range(
    conn: &Connection,
    table: &str,
    lo: i64,
    hi: i64,
) -> std::result::Result<Vec<HashMap<String, rusqlite::types::Value>>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT * FROM {table} WHERE rowid BETWEEN ?1 AND ?2"
    ))?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(params![lo, hi])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut map = HashMap::new();
        for (i, name) in names.iter().enumerate() {
            let value: rusqlite::types::Value = row.get(i)?;
            map.insert(name.clone(), value);
        }
        out.push(map);
    }
    Ok(out)
}

fn salvaged_book(map: &HashMap<String, rusqlite::types::Value>) -> Option<SalvagedBook> {
    let id = salvage_opt_string(map, "id")?;
    let shelf_tags = salvage_opt_string(map, "shelf_tags_json")
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let book = StoredBook {
        id,
        title: salvage_opt_string(map, "title").unwrap_or_default(),
        author: salvage_opt_string(map, "author").unwrap_or_default(),
        format: salvage_opt_string(map, "format").unwrap_or_else(|| "epub".into()),
        file_path: salvage_opt_string(map, "file_path"),
        file_sha256: salvage_opt_string(map, "file_sha256").unwrap_or_default(),
        file_size: salvage_i64(map, "file_size", 0).max(0) as u64,
        cover_sha256: salvage_opt_string(map, "cover_sha256"),
        shelf_tags,
        reading_status: salvage_opt_string(map, "reading_status")
            .unwrap_or_else(|| "unread".into()),
        updated_at: salvage_opt_string(map, "updated_at")
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".into()),
        deleted: salvage_bool(map, "deleted", false),
        work_id: salvage_opt_string(map, "work_id"),
        has_file: salvage_bool(map, "has_file", true),
    };
    Some(SalvagedBook {
        book,
        removed_from_device: salvage_bool(map, "removed_from_device", false),
    })
}

fn salvaged_progress(map: &HashMap<String, rusqlite::types::Value>) -> Option<StoredProgress> {
    let book_id = salvage_opt_string(map, "book_id")?;
    Some(StoredProgress {
        book_id,
        locator: salvage_opt_string(map, "locator").unwrap_or_default(),
        chapter_index: salvage_i64(map, "chapter_index", 0).max(0) as usize,
        page_index: salvage_i64(map, "page_index", 0).max(0) as usize,
        total_pages: salvage_i64(map, "total_pages", 1).max(1) as usize,
        percent: salvage_i64(map, "percent", 0).clamp(0, 100) as u8,
        updated_at: salvage_opt_string(map, "updated_at")
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".into()),
        remote_locator: salvage_opt_string(map, "remote_locator"),
        remote_percent: map.get("remote_percent").and_then(|v| match v {
            rusqlite::types::Value::Null => None,
            _ => Some(salvage_i64(map, "remote_percent", 0).clamp(0, 100) as u8),
        }),
        remote_updated_at: salvage_opt_string(map, "remote_updated_at"),
        dirty: salvage_bool(map, "dirty", true),
        reopen_pending: salvage_bool(map, "reopen_pending", false),
    })
}

fn salvaged_topic_kind(map: &HashMap<String, rusqlite::types::Value>) -> Option<TopicKindDto> {
    Some(TopicKindDto {
        kind_id: salvage_opt_string(map, "kind_id")?,
        name: salvage_opt_string(map, "name")?,
        normalized_name: salvage_opt_string(map, "normalized_name")?,
        color_key: salvage_opt_string(map, "color_key")?,
        sort_order: salvage_i64(map, "sort_order", 0).clamp(i32::MIN as i64, i32::MAX as i64)
            as i32,
    })
}

fn salvaged_topic(map: &HashMap<String, rusqlite::types::Value>) -> Option<StoredTopic> {
    let topic_id = salvage_opt_string(map, "topic_id")?;
    let name = salvage_opt_string(map, "name")?;
    let normalized_name =
        salvage_opt_string(map, "normalized_name").unwrap_or_else(|| normalize_topic_name(&name));
    let kind_source = salvage_opt_string(map, "kind_source");
    Some(StoredTopic {
        topic_id,
        name,
        normalized_name,
        description: salvage_opt_string(map, "description"),
        kind_id: salvage_opt_string(map, "kind_id"),
        kind_source: kind_source.as_deref().and_then(str_to_kind_source),
        updated_at: salvage_opt_string(map, "updated_at")
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".into()),
        deleted: salvage_bool(map, "deleted", false),
        dirty: salvage_bool(map, "dirty", true),
    })
}

fn salvaged_annotation(map: &HashMap<String, rusqlite::types::Value>) -> Option<StoredAnnotation> {
    let note_id = salvage_opt_string(map, "note_id")?;
    let book_id = salvage_opt_string(map, "book_id")?;
    let kind = salvage_opt_string(map, "kind").unwrap_or_else(|| "note".into());
    let colour = salvage_opt_string(map, "highlight_colour").unwrap_or_else(|| "sage".into());
    let anchor = salvage_opt_string(map, "source_anchor_kind").unwrap_or_else(|| "unknown".into());
    Some(StoredAnnotation {
        note_id,
        book_id,
        kind: str_to_note_kind(&kind),
        selected_text: salvage_opt_string(map, "selected_text"),
        content: salvage_opt_string(map, "content").unwrap_or_default(),
        highlight_colour: str_to_colour(&colour),
        cfi_range: salvage_opt_string(map, "cfi_range"),
        source_anchor_kind: str_to_anchor_kind(&anchor),
        source_anchor_value: salvage_opt_string(map, "source_anchor_value"),
        context_before: salvage_opt_string(map, "context_before"),
        context_after: salvage_opt_string(map, "context_after"),
        passage_title: salvage_opt_string(map, "passage_title"),
        passage_end: salvage_opt_string(map, "passage_end"),
        topic_ids: Vec::new(),
        created_at: salvage_opt_string(map, "created_at")
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".into()),
        updated_at: salvage_opt_string(map, "updated_at")
            .unwrap_or_else(|| "1970-01-01T00:00:00Z".into()),
        base_updated_at: salvage_opt_string(map, "base_updated_at"),
        deleted_at: salvage_opt_string(map, "deleted_at"),
        dirty: salvage_bool(map, "dirty", true),
    })
}

/// A truncated file still has a header claiming more pages than exist, which
/// makes SQLite refuse every read. On the private salvage copy only, trim the
/// partial tail and make the header page count match the existing pages.
fn patch_salvage_copy_page_count(path: &Path) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
    else {
        return;
    };
    let mut header = [0u8; 32];
    if file.read_exact(&mut header).is_err() {
        return;
    }
    if &header[0..16] != b"SQLite format 3\0" {
        return;
    }
    let raw_size = u16::from_be_bytes([header[16], header[17]]);
    let page_size = if raw_size == 1 {
        65_536u64
    } else {
        raw_size as u64
    };
    if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
        return;
    }
    let Ok(meta) = file.metadata() else {
        return;
    };
    let pages = meta.len() / page_size;
    if pages == 0 || pages > u32::MAX as u64 {
        return;
    }
    if meta.len() % page_size != 0 {
        let _ = file.set_len(pages * page_size);
    }
    let declared = u32::from_be_bytes([header[28], header[29], header[30], header[31]]);
    // A file that lost its end gets empty pages in place of the lost ones.
    // SQLite refuses the whole schema when one table starts past the end, but
    // an empty page costs only the table it belongs to.
    if u64::from(declared) > pages && u64::from(declared) <= pages.saturating_mul(64) {
        let _ = file.set_len(u64::from(declared) * page_size);
        let _ = file.sync_all();
        return;
    }
    if declared != pages as u32 {
        let _ = file.seek(SeekFrom::Start(28));
        let _ = file.write_all(&(pages as u32).to_be_bytes());
        let _ = file.sync_all();
    }
}

fn salvage_attempt(path: &Path, include_wal: bool) -> SalvagedData {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let dir = parent.join(format!(".ruelle-salvage-{}", Uuid::now_v7()));
    let _guard = RemoveDirOnDrop(dir.clone());
    if std::fs::create_dir_all(&dir).is_err() {
        return SalvagedData::default();
    }
    let copy = dir.join("ruelle.db");
    if std::fs::copy(path, &copy).is_err() {
        return SalvagedData::default();
    }
    let mut bound_bytes = std::fs::metadata(&copy).map(|m| m.len()).unwrap_or(0);
    let mut copied_wal = false;
    if include_wal {
        let wal = sidecar_path(path, "-wal");
        if wal.is_file() {
            if let Ok(meta) = std::fs::metadata(&wal) {
                bound_bytes = bound_bytes.saturating_add(meta.len());
            }
            if std::fs::copy(&wal, sidecar_path(&copy, "-wal")).is_ok() {
                copied_wal = true;
            }
        }
    }
    if !copied_wal {
        patch_salvage_copy_page_count(&copy);
    }
    let Ok(conn) = Connection::open(&copy) else {
        return SalvagedData::default();
    };
    let _ = conn.execute_batch("PRAGMA busy_timeout = 500;");
    let mut data = SalvagedData::default();
    // Force SQLite to recover a usable WAL index from the copied files.
    let _ = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    });

    for map in salvage_table(&conn, "books", bound_bytes) {
        if let Some(book) = salvaged_book(&map) {
            data.books.push(book);
        }
    }
    for map in salvage_table(&conn, "progress", bound_bytes) {
        if let Some(progress) = salvaged_progress(&map) {
            data.progress.push(progress);
        }
    }
    for map in salvage_table(&conn, "topic_kinds", bound_bytes) {
        if let Some(kind) = salvaged_topic_kind(&map) {
            data.topic_kinds.push(kind);
        }
    }
    for map in salvage_table(&conn, "topics", bound_bytes) {
        if let Some(topic) = salvaged_topic(&map) {
            data.topics.push(topic);
        }
    }
    for map in salvage_table(&conn, "annotations", bound_bytes) {
        if let Some(ann) = salvaged_annotation(&map) {
            data.annotations.push(ann);
        }
    }
    for map in salvage_table(&conn, "annotation_topics", bound_bytes) {
        if let (Some(note_id), Some(topic_id)) = (
            salvage_opt_string(&map, "note_id"),
            salvage_opt_string(&map, "topic_id"),
        ) {
            data.annotation_topics.push((note_id, topic_id));
        }
    }
    for map in salvage_table(&conn, "topic_aliases", bound_bytes) {
        if let (Some(local_id), Some(canonical_id)) = (
            salvage_opt_string(&map, "local_id"),
            salvage_opt_string(&map, "canonical_id"),
        ) {
            data.topic_aliases.push((local_id, canonical_id));
        }
    }
    for map in salvage_table(&conn, "sync_kv", bound_bytes) {
        if let (Some(key), Some(value)) = (
            salvage_opt_string(&map, "key"),
            salvage_opt_string(&map, "value"),
        ) {
            data.kv.push((key, value));
        }
    }

    let mut links: HashMap<String, Vec<String>> = HashMap::new();
    for (note_id, topic_id) in &data.annotation_topics {
        links
            .entry(note_id.clone())
            .or_default()
            .push(topic_id.clone());
    }
    for ann in &mut data.annotations {
        ann.topic_ids = links.remove(&ann.note_id).unwrap_or_default();
    }
    data
}

/// Read every table row that is still readable from the damaged database.
/// The original files are never opened for writing; a private copy is used.
fn salvage_damaged_database(path: &Path) -> Option<SalvagedData> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let wal = sidecar_path(path, "-wal");
    let has_wal = wal.is_file()
        && std::fs::metadata(&wal)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    let with_wal = if has_wal {
        salvage_attempt(path, true)
    } else {
        SalvagedData::default()
    };
    let main_only = salvage_attempt(path, false);
    let best = if with_wal.row_count() >= main_only.row_count() {
        with_wal
    } else {
        main_only
    };
    if best.row_count() == 0 {
        None
    } else {
        Some(best)
    }
}

fn clear_sync_cursors_tx(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    for key in CURSOR_KEYS {
        tx.execute("DELETE FROM sync_kv WHERE key = ?1", params![key])?;
    }
    Ok(())
}

fn ensure_recovered_book_tx(tx: &rusqlite::Transaction<'_>, book_id: &str) -> Result<()> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM books WHERE id = ?1)",
        params![book_id],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    let book = StoredBook {
        id: book_id.to_string(),
        title: book_id.to_string(),
        author: String::new(),
        format: "epub".into(),
        file_path: None,
        file_sha256: String::new(),
        file_size: 0,
        cover_sha256: None,
        shelf_tags: Vec::new(),
        reading_status: "unread".into(),
        updated_at: "1970-01-01T00:00:00Z".into(),
        deleted: false,
        work_id: None,
        has_file: true,
    };
    upsert_book_on(tx, &book)?;
    Ok(())
}

fn import_salvaged_tx(tx: &rusqlite::Transaction<'_>, salvage: &SalvagedData) -> Result<()> {
    if !salvage.topic_kinds.is_empty() {
        upsert_topic_kinds_tx(tx, &salvage.topic_kinds)?;
    }
    // Rows from the backup are whole. A row from the damaged file replaces one
    // only when it is newer.
    for sb in &salvage.books {
        let existing_updated: Option<String> = tx
            .query_row(
                "SELECT updated_at FROM books WHERE id = ?1",
                params![sb.book.id],
                |r| r.get(0),
            )
            .optional()?;
        let use_salvage = existing_updated
            .as_deref()
            .is_none_or(|existing| sb.book.updated_at.as_str() > existing);
        if use_salvage {
            let mut book = sb.book.clone();
            book.file_path = sb.book.file_path.clone();
            upsert_book_on(tx, &book)?;
            tx.execute(
                "UPDATE books SET removed_from_device = ?2 WHERE id = ?1",
                params![sb.book.id, if sb.removed_from_device { 1 } else { 0 }],
            )?;
        }
    }

    let mut topic_map: HashMap<String, String> = HashMap::new();
    for topic in &salvage.topics {
        let existing_norm = get_topic_by_normalized_name_on(tx, &topic.normalized_name)?;
        if let Some(existing) = existing_norm {
            topic_map.insert(topic.topic_id.clone(), existing.topic_id.clone());
            if existing.topic_id != topic.topic_id && topic.updated_at > existing.updated_at {
                let mut moved = topic.clone();
                moved.topic_id = existing.topic_id.clone();
                upsert_topic_tx(tx, &moved)?;
            }
            continue;
        }
        let existing_same = get_topic_on(tx, &topic.topic_id)?;
        if let Some(existing) = existing_same {
            topic_map.insert(topic.topic_id.clone(), topic.topic_id.clone());
            if topic.updated_at > existing.updated_at {
                upsert_topic_tx(tx, topic)?;
            }
        } else {
            upsert_topic_tx(tx, topic)?;
            topic_map.insert(topic.topic_id.clone(), topic.topic_id.clone());
        }
    }

    for progress in &salvage.progress {
        ensure_recovered_book_tx(tx, &progress.book_id)?;
        let existing = get_progress_on(tx, &progress.book_id)?;
        if existing
            .as_ref()
            .is_some_and(|e| e.updated_at >= progress.updated_at)
        {
            continue;
        }
        save_progress_salvage_tx(tx, progress)?;
    }

    for ann in &salvage.annotations {
        ensure_recovered_book_tx(tx, &ann.book_id)?;
        let existing_updated: Option<String> = tx
            .query_row(
                "SELECT updated_at FROM annotations WHERE note_id = ?1",
                params![ann.note_id],
                |r| r.get(0),
            )
            .optional()?;
        if existing_updated
            .as_deref()
            .is_some_and(|existing| existing >= ann.updated_at.as_str())
        {
            continue;
        }
        let mut incoming = ann.clone();
        incoming.topic_ids = ann
            .topic_ids
            .iter()
            .map(|tid| topic_map.get(tid).cloned().unwrap_or_else(|| tid.clone()))
            .collect();
        // The link table may be the damaged part, so a missing link is no
        // proof that the reader removed it.
        for tid in fetch_topic_ids(tx, &ann.note_id)? {
            if !incoming.topic_ids.contains(&tid) {
                incoming.topic_ids.push(tid);
            }
        }
        upsert_annotation_tx(tx, &incoming)?;
    }

    for (local_id, canonical_id) in &salvage.topic_aliases {
        tx.execute(
            "INSERT INTO topic_aliases(local_id, canonical_id) VALUES (?1, ?2)
             ON CONFLICT(local_id) DO UPDATE SET canonical_id = excluded.canonical_id",
            params![local_id, canonical_id],
        )?;
    }
    for (key, value) in &salvage.kv {
        set_kv_on(tx, key, value)?;
    }
    clear_sync_cursors_tx(tx)?;
    Ok(())
}

fn has_sqlite_header(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut header = [0u8; 16];
    let mut file = std::fs::File::open(path)?;
    let mut read = 0usize;
    while read < header.len() {
        let n = file.read(&mut header[read..])?;
        if n == 0 {
            break;
        }
        read += n;
    }
    Ok(read == header.len() && &header == b"SQLite format 3\0")
}

fn is_file_missing(err: &StoreError) -> bool {
    matches!(err, StoreError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn is_database_busy(err: &StoreError) -> bool {
    matches!(
        err,
        StoreError::Sql(rusqlite::Error::SqliteFailure(e, _))
            if matches!(
                e.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

fn is_database_corruption(err: &StoreError) -> bool {
    match err {
        StoreError::Integrity(_) => true,
        StoreError::Sql(rusqlite::Error::SqliteFailure(e, _)) => matches!(
            e.code,
            rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
        ),
        _ => false,
    }
}

/// Move a damaged database (and its WAL sidecars) next to the new one so no
/// user data is ever deleted. SQLite can still inspect the backup if needed.
fn preserve_damaged_database(path: &Path) -> Result<()> {
    let mut attempt = 0usize;
    let backup = loop {
        let mut candidate = path.as_os_str().to_os_string();
        if attempt == 0 {
            candidate.push(".corrupt");
        } else {
            candidate.push(format!(".corrupt.{attempt}"));
        }
        let candidate = PathBuf::from(candidate);
        let occupied = candidate.exists()
            || sidecar_path(&candidate, "-wal").exists()
            || sidecar_path(&candidate, "-shm").exists();
        if !occupied {
            break candidate;
        }
        attempt += 1;
        if attempt > 1000 {
            return Err(StoreError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "cannot choose a backup name for the damaged database",
            )));
        }
    };
    let had_any =
        path.exists() || sidecar_path(path, "-wal").exists() || sidecar_path(path, "-shm").exists();
    if !had_any {
        return Ok(());
    }
    if path.exists() {
        std::fs::rename(path, &backup)?;
    }
    for suffix in ["-wal", "-shm"] {
        let src = sidecar_path(path, suffix);
        if src.exists() {
            let dst = sidecar_path(&backup, suffix);
            match std::fs::rename(&src, dst) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

fn save_progress_tx(tx: &rusqlite::Transaction<'_>, progress: &StoredProgress) -> Result<()> {
    tx.execute(
        "INSERT INTO progress(
            book_id, locator, chapter_index, page_index, total_pages, percent,
            updated_at, remote_locator, remote_percent, remote_updated_at, dirty,
            reopen_pending, revision
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)
         ON CONFLICT(book_id) DO UPDATE SET
            locator = excluded.locator,
            chapter_index = excluded.chapter_index,
            page_index = excluded.page_index,
            total_pages = excluded.total_pages,
            percent = excluded.percent,
            updated_at = excluded.updated_at,
            remote_locator = COALESCE(excluded.remote_locator, progress.remote_locator),
            remote_percent = COALESCE(excluded.remote_percent, progress.remote_percent),
            remote_updated_at = COALESCE(excluded.remote_updated_at, progress.remote_updated_at),
            dirty = excluded.dirty,
            reopen_pending = MAX(progress.reopen_pending, excluded.reopen_pending),
            revision = progress.revision + 1",
        params![
            progress.book_id,
            progress.locator,
            progress.chapter_index as i64,
            progress.page_index as i64,
            progress.total_pages as i64,
            progress.percent as i64,
            progress.updated_at,
            progress.remote_locator,
            progress.remote_percent.map(|p| p as i64),
            progress.remote_updated_at,
            if progress.dirty { 1 } else { 0 },
            if progress.reopen_pending { 1 } else { 0 },
        ],
    )?;
    Ok(())
}

fn save_progress_salvage_tx(
    tx: &rusqlite::Transaction<'_>,
    progress: &StoredProgress,
) -> Result<()> {
    tx.execute(
        "INSERT INTO progress(
            book_id, locator, chapter_index, page_index, total_pages, percent,
            updated_at, remote_locator, remote_percent, remote_updated_at, dirty,
            reopen_pending, revision
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1)
         ON CONFLICT(book_id) DO UPDATE SET
            locator = excluded.locator,
            chapter_index = excluded.chapter_index,
            page_index = excluded.page_index,
            total_pages = excluded.total_pages,
            percent = excluded.percent,
            updated_at = excluded.updated_at,
            remote_locator = excluded.remote_locator,
            remote_percent = excluded.remote_percent,
            remote_updated_at = excluded.remote_updated_at,
            dirty = excluded.dirty,
            reopen_pending = excluded.reopen_pending,
            revision = progress.revision + 1",
        params![
            progress.book_id,
            progress.locator,
            progress.chapter_index as i64,
            progress.page_index as i64,
            progress.total_pages as i64,
            progress.percent as i64,
            progress.updated_at,
            progress.remote_locator,
            progress.remote_percent.map(|p| p as i64),
            progress.remote_updated_at,
            if progress.dirty { 1 } else { 0 },
            if progress.reopen_pending { 1 } else { 0 },
        ],
    )?;
    Ok(())
}

fn get_progress_on(conn: &Connection, book_id: &str) -> Result<Option<StoredProgress>> {
    conn.query_row(
        "SELECT book_id, locator, chapter_index, page_index, total_pages, percent,
                updated_at, remote_locator, remote_percent, remote_updated_at, dirty,
                reopen_pending
         FROM progress WHERE book_id = ?1",
        params![book_id],
        row_to_progress,
    )
    .optional()
    .map_err(Into::into)
}

fn record_remote_progress_tx(
    tx: &rusqlite::Transaction<'_>,
    book_id: &str,
    remote_locator: &str,
    remote_percent: u8,
    remote_updated_at: &str,
    force_offer: bool,
) -> Result<bool> {
    if let Some(existing) = get_progress_on(tx, book_id)? {
        // Never read on this device (still on the first page): take the
        // Nostos position directly instead of offering it in a banner. The
        // recheck in SQL is inside the same write transaction.
        if existing.percent == 0
            && existing.page_index == 0
            && !existing.dirty
            && remote_locator != existing.locator
        {
            let changed = tx.execute(
                "UPDATE progress
                 SET locator = ?2, percent = ?3, page_index = 0, total_pages = 1,
                     updated_at = ?4, remote_locator = NULL, remote_percent = NULL,
                     remote_updated_at = NULL, revision = revision + 1
                 WHERE book_id = ?1 AND dirty = 0 AND percent = 0 AND page_index = 0
                   AND locator = ?5",
                params![
                    book_id,
                    remote_locator,
                    remote_percent as i64,
                    remote_updated_at,
                    existing.locator
                ],
            )?;
            if changed > 0 {
                return Ok(true);
            }
        }
        let should_offer = remote_locator != existing.locator
            && (force_offer || !existing.dirty || remote_updated_at > existing.updated_at.as_str());
        if should_offer {
            if existing.remote_locator.as_deref() == Some(remote_locator)
                && existing.remote_updated_at.as_deref() == Some(remote_updated_at)
            {
                return Ok(false);
            }
            tx.execute(
                "UPDATE progress
                 SET remote_locator = ?2, remote_percent = ?3, remote_updated_at = ?4,
                     revision = revision + 1
                 WHERE book_id = ?1",
                params![
                    book_id,
                    remote_locator,
                    remote_percent as i64,
                    remote_updated_at
                ],
            )?;
            return Ok(true);
        }
        Ok(false)
    } else {
        tx.execute(
            "INSERT INTO progress(
                book_id, locator, chapter_index, page_index, total_pages, percent,
                updated_at, remote_locator, remote_percent, remote_updated_at, dirty, revision
             ) VALUES (?1, ?2, 0, 0, 1, ?3, ?4, NULL, NULL, NULL, 0, 1)",
            params![
                book_id,
                remote_locator,
                remote_percent as i64,
                remote_updated_at
            ],
        )?;
        if remote_percent >= 98 {
            tx.execute(
                "UPDATE books SET reading_status = 'finished'
                 WHERE id = ?1 AND reading_status != 'finished'",
                params![book_id],
            )?;
        } else if remote_percent > 0 {
            tx.execute(
                "UPDATE books SET reading_status = 'reading'
                 WHERE id = ?1 AND reading_status != 'finished'",
                params![book_id],
            )?;
        }
        Ok(true)
    }
}

fn get_topic_on(conn: &Connection, topic_id: &str) -> Result<Option<StoredTopic>> {
    conn.query_row(
        "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                updated_at, deleted, dirty
         FROM topics WHERE topic_id = ?1",
        params![topic_id],
        row_to_topic,
    )
    .optional()
    .map_err(Into::into)
}

fn get_topic_by_normalized_name_on(conn: &Connection, norm: &str) -> Result<Option<StoredTopic>> {
    conn.query_row(
        "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                updated_at, deleted, dirty
         FROM topics WHERE normalized_name = ?1",
        params![norm],
        row_to_topic,
    )
    .optional()
    .map_err(Into::into)
}

fn upsert_topic_kinds_tx(tx: &rusqlite::Transaction<'_>, kinds: &[TopicKindDto]) -> Result<()> {
    for kind in kinds {
        tx.execute(
            "INSERT INTO topic_kinds(kind_id, name, normalized_name, color_key, sort_order)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(kind_id) DO UPDATE SET
                name = excluded.name,
                normalized_name = excluded.normalized_name,
                color_key = excluded.color_key,
                sort_order = excluded.sort_order",
            params![
                kind.kind_id,
                kind.name,
                kind.normalized_name,
                kind.color_key,
                kind.sort_order,
            ],
        )?;
    }
    Ok(())
}

fn resolve_topic_id_tx(tx: &rusqlite::Transaction<'_>, topic_id: &str) -> Result<String> {
    let mut current = topic_id.to_string();
    for _ in 0..16 {
        let next: Option<String> = tx
            .query_row(
                "SELECT canonical_id FROM topic_aliases WHERE local_id = ?1",
                params![current],
                |r| r.get(0),
            )
            .optional()?;
        match next {
            Some(next) if next != current => current = next,
            _ => break,
        }
    }
    Ok(current)
}

fn remap_topic_id_tx(
    tx: &rusqlite::Transaction<'_>,
    local_id: &str,
    canonical_id: &str,
) -> Result<()> {
    if local_id == canonical_id {
        return Ok(());
    }
    let Some(mut topic) = get_topic_on(tx, local_id)? else {
        return Ok(());
    };

    let canonical_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM topics WHERE topic_id = ?1)",
        params![canonical_id],
        |r| r.get(0),
    )?;

    if !canonical_exists {
        // Temporarily clear unique normalized_name on the old row so we can
        // insert the canonical row without violating UNIQUE(normalized_name).
        tx.execute(
            "UPDATE topics SET normalized_name = ?2 WHERE topic_id = ?1",
            params![local_id, format!("__REMAP__{local_id}")],
        )?;
        topic.topic_id = canonical_id.to_string();
        topic.dirty = false;
        upsert_topic_tx(tx, &topic)?;
    }

    // Remember the old id so the shell, still holding it in memory, can link
    // or unlink notes with the old id after this transaction commits.
    tx.execute(
        "INSERT INTO topic_aliases(local_id, canonical_id) VALUES (?1, ?2)
         ON CONFLICT(local_id) DO UPDATE SET canonical_id = excluded.canonical_id",
        params![local_id, canonical_id],
    )?;

    // Annotations whose link moves must be offered to the next push.
    tx.execute(
        "UPDATE annotations
         SET dirty = 1, revision = revision + 1
         WHERE note_id IN (SELECT note_id FROM annotation_topics WHERE topic_id = ?1)",
        params![local_id],
    )?;

    // Re-point annotation links to canonical_id, deduplicating any overlap.
    tx.execute(
        "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id)
         SELECT note_id, ?2 FROM annotation_topics WHERE topic_id = ?1",
        params![local_id, canonical_id],
    )?;
    tx.execute(
        "DELETE FROM annotation_topics WHERE topic_id = ?1",
        params![local_id],
    )?;
    tx.execute(
        "DELETE FROM topics_fts WHERE topic_id = ?1",
        params![local_id],
    )?;
    tx.execute("DELETE FROM topics WHERE topic_id = ?1", params![local_id])?;
    Ok(())
}

fn upsert_annotation_tx(tx: &rusqlite::Transaction<'_>, ann: &StoredAnnotation) -> Result<()> {
    tx.execute(
        "INSERT INTO annotations(
            note_id, book_id, kind, selected_text, content, highlight_colour,
            cfi_range, source_anchor_kind, source_anchor_value, context_before,
            context_after, passage_title, passage_end, created_at, updated_at,
            base_updated_at, deleted_at, dirty, revision
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, 1)
         ON CONFLICT(note_id) DO UPDATE SET
            book_id = excluded.book_id,
            kind = excluded.kind,
            selected_text = excluded.selected_text,
            content = excluded.content,
            highlight_colour = excluded.highlight_colour,
            cfi_range = excluded.cfi_range,
            source_anchor_kind = excluded.source_anchor_kind,
            source_anchor_value = excluded.source_anchor_value,
            context_before = excluded.context_before,
            context_after = excluded.context_after,
            passage_title = excluded.passage_title,
            passage_end = excluded.passage_end,
            updated_at = excluded.updated_at,
            base_updated_at = excluded.base_updated_at,
            deleted_at = excluded.deleted_at,
            dirty = excluded.dirty,
            revision = annotations.revision + 1",
        params![
            ann.note_id,
            ann.book_id,
            note_kind_to_str(ann.kind),
            ann.selected_text,
            ann.content,
            colour_to_str(ann.highlight_colour),
            ann.cfi_range,
            anchor_kind_to_str(ann.source_anchor_kind),
            ann.source_anchor_value,
            ann.context_before,
            ann.context_after,
            ann.passage_title,
            ann.passage_end,
            ann.created_at,
            ann.updated_at,
            ann.base_updated_at,
            ann.deleted_at,
            if ann.dirty { 1 } else { 0 },
        ],
    )?;
    tx.execute(
        "DELETE FROM annotation_topics WHERE note_id = ?1",
        params![ann.note_id],
    )?;
    for tid in &ann.topic_ids {
        let tid = resolve_topic_id_tx(tx, tid)?;
        // Ignore links to topics this device does not know (yet); a FK
        // violation here would abort the whole sync.
        tx.execute(
            "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id)
             SELECT ?1, ?2 WHERE EXISTS(SELECT 1 FROM topics WHERE topic_id = ?2)",
            params![ann.note_id, tid],
        )?;
    }
    Ok(())
}

fn ensure_topic_tx(
    tx: &rusqlite::Transaction<'_>,
    name: &str,
    kind_id: Option<&str>,
) -> Result<String> {
    let trimmed = name.trim();
    let norm = normalize_topic_name(trimmed);
    if let Some(existing_id) = tx
        .query_row(
            "SELECT topic_id FROM topics WHERE normalized_name = ?1",
            params![norm],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(existing_id);
    }
    let id = Uuid::now_v7().to_string();
    let topic = StoredTopic {
        topic_id: id.clone(),
        name: trimmed.to_string(),
        normalized_name: norm,
        description: None,
        kind_id: kind_id.map(|s| s.to_string()),
        kind_source: kind_id.map(|_| TopicKindSource::Reader),
        updated_at: now_rfc3339(),
        deleted: false,
        dirty: true,
    };
    upsert_topic_tx(tx, &topic)?;
    Ok(id)
}

fn upsert_topic_tx(tx: &rusqlite::Transaction<'_>, topic: &StoredTopic) -> Result<()> {
    let kind_source = topic.kind_source.map(kind_source_to_str);
    // A kind this device has not seen would violate the topic_kinds FK; keep
    // the topic and drop the kind instead.
    let kind_id = match topic.kind_id.as_deref() {
        Some(k) => tx
            .query_row(
                "SELECT kind_id FROM topic_kinds WHERE kind_id = ?1",
                params![k],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
        None => None,
    };
    tx.execute(
        "INSERT INTO topics(
            topic_id, name, normalized_name, description, kind_id, kind_source,
            updated_at, deleted, dirty, revision
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)
         ON CONFLICT(topic_id) DO UPDATE SET
            name = excluded.name,
            normalized_name = excluded.normalized_name,
            description = excluded.description,
            kind_id = excluded.kind_id,
            kind_source = excluded.kind_source,
            updated_at = excluded.updated_at,
            deleted = excluded.deleted,
            dirty = excluded.dirty,
            revision = topics.revision + 1",
        params![
            topic.topic_id,
            topic.name,
            topic.normalized_name,
            topic.description,
            kind_id,
            kind_source,
            topic.updated_at,
            if topic.deleted { 1 } else { 0 },
            if topic.dirty { 1 } else { 0 },
        ],
    )?;
    tx.execute(
        "DELETE FROM topics_fts WHERE topic_id = ?1",
        params![topic.topic_id],
    )?;
    if !topic.deleted {
        tx.execute(
            "INSERT INTO topics_fts(topic_id, name, description) VALUES (?1, ?2, ?3)",
            params![
                topic.topic_id,
                topic.name,
                topic.description.as_deref().unwrap_or("")
            ],
        )?;
    }
    Ok(())
}

fn attach_topic_ids(
    annotations: &mut [StoredAnnotation],
    mut topics: HashMap<String, Vec<String>>,
) {
    for ann in annotations {
        ann.topic_ids = topics.remove(&ann.note_id).unwrap_or_default();
    }
}

fn fetch_topic_ids(conn: &Connection, note_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT topic_id FROM annotation_topics WHERE note_id = ?1 ORDER BY topic_id ASC",
    )?;
    let rows = stmt.query_map(params![note_id], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn row_to_book(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredBook> {
    let tags_json: String = r.get(8)?;
    let shelf_tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    Ok(StoredBook {
        id: r.get(0)?,
        title: r.get(1)?,
        author: r.get(2)?,
        format: r.get(3)?,
        file_path: r.get(4)?,
        file_sha256: r.get(5)?,
        file_size: r.get::<_, i64>(6)?.max(0) as u64,
        cover_sha256: r.get(7)?,
        shelf_tags,
        reading_status: r.get(9)?,
        updated_at: r.get(10)?,
        deleted: r.get::<_, i64>(11)? != 0,
        work_id: r.get(12)?,
        has_file: r.get::<_, i64>(13)? != 0,
    })
}

fn row_to_progress(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredProgress> {
    Ok(StoredProgress {
        book_id: r.get(0)?,
        locator: r.get(1)?,
        chapter_index: r.get::<_, i64>(2)?.max(0) as usize,
        page_index: r.get::<_, i64>(3)?.max(0) as usize,
        total_pages: r.get::<_, i64>(4)?.max(1) as usize,
        percent: r.get::<_, i64>(5)?.clamp(0, 100) as u8,
        updated_at: r.get(6)?,
        remote_locator: r.get(7)?,
        remote_percent: r.get::<_, Option<i64>>(8)?.map(|v| v.clamp(0, 100) as u8),
        remote_updated_at: r.get(9)?,
        dirty: r.get::<_, i64>(10)? != 0,
        reopen_pending: r.get::<_, i64>(11)? != 0,
    })
}

fn row_to_topic(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredTopic> {
    let kind_source: Option<String> = r.get(5)?;
    Ok(StoredTopic {
        topic_id: r.get(0)?,
        name: r.get(1)?,
        normalized_name: r.get(2)?,
        description: r.get(3)?,
        kind_id: r.get(4)?,
        kind_source: kind_source.as_deref().and_then(str_to_kind_source),
        updated_at: r.get(6)?,
        deleted: r.get::<_, i64>(7)? != 0,
        dirty: r.get::<_, i64>(8)? != 0,
    })
}

fn row_to_annotation_no_topics(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredAnnotation> {
    let kind_s: String = r.get(2)?;
    let colour_s: String = r.get(5)?;
    let anchor_s: String = r.get(7)?;
    Ok(StoredAnnotation {
        note_id: r.get(0)?,
        book_id: r.get(1)?,
        kind: str_to_note_kind(&kind_s),
        selected_text: r.get(3)?,
        content: r.get(4)?,
        highlight_colour: str_to_colour(&colour_s),
        cfi_range: r.get(6)?,
        source_anchor_kind: str_to_anchor_kind(&anchor_s),
        source_anchor_value: r.get(8)?,
        context_before: r.get(9)?,
        context_after: r.get(10)?,
        passage_title: r.get(11)?,
        passage_end: r.get(12)?,
        topic_ids: Vec::new(),
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        base_updated_at: r.get(15)?,
        deleted_at: r.get(16)?,
        dirty: r.get::<_, i64>(17)? != 0,
    })
}

fn colour_to_str(c: HighlightColour) -> &'static str {
    c.as_str()
}

fn str_to_colour(s: &str) -> HighlightColour {
    HighlightColour::from_name(s)
}

fn note_kind_to_str(k: NoteKind) -> &'static str {
    match k {
        NoteKind::Note => "note",
        NoteKind::Passage => "passage",
    }
}

fn str_to_note_kind(s: &str) -> NoteKind {
    match s {
        "passage" => NoteKind::Passage,
        _ => NoteKind::Note,
    }
}

fn anchor_kind_to_str(k: SourceAnchorKind) -> &'static str {
    match k {
        SourceAnchorKind::EpubCfi => "epub_cfi",
        SourceAnchorKind::PdfPage => "pdf_page",
        SourceAnchorKind::ExternalAudioTimestamp => "external_audio_timestamp",
        SourceAnchorKind::Unknown => "unknown",
    }
}

fn str_to_anchor_kind(s: &str) -> SourceAnchorKind {
    match s {
        "epub_cfi" => SourceAnchorKind::EpubCfi,
        "pdf_page" => SourceAnchorKind::PdfPage,
        "external_audio_timestamp" => SourceAnchorKind::ExternalAudioTimestamp,
        _ => SourceAnchorKind::Unknown,
    }
}

fn kind_source_to_str(s: TopicKindSource) -> &'static str {
    match s {
        TopicKindSource::Reader => "reader",
        TopicKindSource::Assistant => "assistant",
        TopicKindSource::ConnectedApp => "connected-app",
    }
}

fn str_to_kind_source(s: &str) -> Option<TopicKindSource> {
    match s {
        "reader" => Some(TopicKindSource::Reader),
        "assistant" => Some(TopicKindSource::Assistant),
        "connected-app" => Some(TopicKindSource::ConnectedApp),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_book(id: &str) -> StoredBook {
        StoredBook {
            id: id.into(),
            title: "Meditations".into(),
            author: "Marcus Aurelius".into(),
            format: "epub".into(),
            file_path: None,
            file_sha256: "abc123".into(),
            file_size: 4096,
            cover_sha256: None,
            shelf_tags: vec!["philosophy".into()],
            reading_status: "reading".into(),
            updated_at: "2026-12-06T12:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        }
    }

    #[test]
    fn remote_progress_is_adopted_for_a_book_not_yet_read_on_device() {
        let store = RuelleStore::open_in_memory().unwrap();
        store.upsert_book(&sample_book("book-1")).unwrap();
        // First pull creates the row with Nostos's position.
        assert!(store
            .record_remote_progress("book-1", "loc-a", 20, "2026-12-08T10:00:00Z")
            .unwrap());
        // A newer pull while still unread on the device (row not dirty, page 0)
        // must move the position too, not just offer a banner.
        let p = store.get_progress("book-1").unwrap().unwrap();
        assert_eq!(p.percent, 20);
        store
            .conn
            .execute("UPDATE progress SET percent = 0", [])
            .unwrap();
        assert!(store
            .record_remote_progress("book-1", "loc-b", 44, "2026-12-09T10:00:00Z")
            .unwrap());
        let p = store.get_progress("book-1").unwrap().unwrap();
        assert_eq!((p.locator.as_str(), p.percent), ("loc-b", 44));
        assert_eq!(p.remote_percent, None);
    }

    #[test]
    fn fts_search_and_remap_preserve_annotation_links() {
        let store = RuelleStore::open_in_memory().unwrap();
        store.upsert_book(&sample_book("book-1")).unwrap();

        let kinds = store.list_topic_kinds().unwrap();
        assert_eq!(kinds.len(), 6);
        let idea_kind = kinds[1].kind_id.clone();

        let local_topic = store
            .ensure_topic(
                "Stoicism",
                Some(&idea_kind),
                Some("Hellenistic ethics of virtue"),
            )
            .unwrap();
        let found = store.search_topics_fts("sto", Some(&idea_kind)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].topic_id, local_topic.topic_id);

        let ann = store
            .create_annotation(NewAnnotation {
                book_id: "book-1".into(),
                kind: NoteKind::Note,
                selected_text: Some("retire into his own soul".into()),
                content: "Echoes [[Stoicism]] and [[Inner Citadel]].".into(),
                highlight_colour: HighlightColour::Sage,
                cfi_range: Some("epubcfi(/6/4!/4/2,/1:0,/1:24)".into()),
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: Some("epubcfi(/6/4!/4/2,/1:0)".into()),
                context_before: None,
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: vec![],
            })
            .unwrap();
        assert_eq!(ann.topic_ids.len(), 2);

        // Remap local topic UUID to Nostos canonical UUID.
        store
            .remap_topic_id(&local_topic.topic_id, "nostos-stoicism-uuid")
            .unwrap();
        let reloaded = store.get_annotation(&ann.note_id).unwrap().unwrap();
        assert!(reloaded
            .topic_ids
            .contains(&"nostos-stoicism-uuid".to_string()));
        assert!(!reloaded.topic_ids.contains(&local_topic.topic_id));

        let md = store.export_highlights_markdown().unwrap();
        assert!(md.contains("Meditations"));
        assert!(md.contains("[[Stoicism]]"));
        assert!(md.contains("Pen: Sage"));
    }

    #[test]
    fn remote_progress_does_not_overwrite_local_silently() {
        let store = RuelleStore::open_in_memory().unwrap();
        store.upsert_book(&sample_book("book-1")).unwrap();
        store
            .save_progress(&StoredProgress {
                book_id: "book-1".into(),
                locator: "epubcfi(/6/4!/4/2)".into(),
                chapter_index: 1,
                page_index: 3,
                total_pages: 20,
                percent: 15,
                updated_at: "2026-12-06T12:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: true,

                reopen_pending: false,
            })
            .unwrap();

        let banner_set = store
            .record_remote_progress("book-1", "epubcfi(/6/8!/4/10)", 42, "2026-12-06T13:00:00Z")
            .unwrap();
        assert!(banner_set);
        let prog = store.get_progress("book-1").unwrap().unwrap();
        assert_eq!(prog.percent, 15);
        assert_eq!(prog.remote_percent, Some(42));

        let jumped = store.accept_remote_progress("book-1").unwrap().unwrap();
        assert_eq!(jumped.percent, 42);
        assert_eq!(jumped.locator, "epubcfi(/6/8!/4/10)");
        assert!(jumped.remote_locator.is_none());
    }

    #[test]
    fn old_database_without_work_columns_migrates_and_keeps_books() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE books (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    author TEXT NOT NULL,
                    format TEXT NOT NULL,
                    file_path TEXT,
                    file_sha256 TEXT NOT NULL DEFAULT '',
                    file_size INTEGER NOT NULL DEFAULT 0,
                    cover_sha256 TEXT,
                    shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                    reading_status TEXT NOT NULL DEFAULT 'unread',
                    updated_at TEXT NOT NULL,
                    deleted INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO books(id, title, author, format, file_path, updated_at)
                VALUES ('old-book', 'Old Book', 'An Author', 'epub', NULL, '2026-12-01T00:00:00Z');
                PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        let store = RuelleStore::open(&db).unwrap();
        let old = store.get_book("old-book").unwrap().unwrap();
        assert_eq!(old.work_id, None);
        assert!(old.has_file);

        let mut updated = old;
        updated.work_id = Some("work-42".into());
        updated.has_file = false;
        store.upsert_book(&updated).unwrap();
        let reloaded = store.get_book("old-book").unwrap().unwrap();
        assert_eq!(reloaded.work_id.as_deref(), Some("work-42"));
        assert!(!reloaded.has_file);
        // Re-opening an already migrated database keeps working.
        let reopened = RuelleStore::open(&db).unwrap();
        let again = reopened.get_book("old-book").unwrap().unwrap();
        assert_eq!(again.work_id.as_deref(), Some("work-42"));
        assert!(!again.has_file);
        assert!(!store.is_book_removed_from_device("old-book").unwrap());
    }

    #[test]
    fn old_database_migrates_removal_mark_and_mark_belongs_to_work() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE books (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    author TEXT NOT NULL,
                    format TEXT NOT NULL,
                    file_path TEXT,
                    file_sha256 TEXT NOT NULL DEFAULT '',
                    file_size INTEGER NOT NULL DEFAULT 0,
                    cover_sha256 TEXT,
                    shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                    reading_status TEXT NOT NULL DEFAULT 'unread',
                    updated_at TEXT NOT NULL,
                    deleted INTEGER NOT NULL DEFAULT 0,
                    work_id TEXT,
                    has_file INTEGER NOT NULL DEFAULT 1
                );
                INSERT INTO books(id, title, author, format, file_path, updated_at, work_id, has_file)
                VALUES ('old-edition', 'Old Book', 'An Author', 'epub', '/tmp/old.epub',
                        '2026-12-01T00:00:00Z', 'w-old', 1);
                PRAGMA user_version = 2;",
            )
            .unwrap();
        }

        let store = RuelleStore::open(&db).unwrap();
        let old = store.get_book("old-edition").unwrap().unwrap();
        assert_eq!(old.file_path.as_deref(), Some("/tmp/old.epub"));
        assert!(!store.is_book_removed_from_device("old-edition").unwrap());

        store.clear_book_file("old-edition").unwrap();
        store
            .set_book_removed_from_device("old-edition", true)
            .unwrap();
        assert!(store.is_book_removed_from_device("old-edition").unwrap());

        // A new edition of the same work inherits the work-level mark.
        let mut other = old.clone();
        other.id = "new-edition".into();
        other.format = "pdf".into();
        other.file_path = None;
        store.upsert_book(&other).unwrap();
        assert!(store.is_book_removed_from_device("new-edition").unwrap());

        // Reopening preserves the mark; an explicit download clears it for
        // every edition of the work.
        let reopened = RuelleStore::open(&db).unwrap();
        assert!(reopened.is_book_removed_from_device("old-edition").unwrap());
        reopened
            .set_book_removed_from_device("new-edition", false)
            .unwrap();
        assert!(!reopened.is_book_removed_from_device("old-edition").unwrap());
        assert!(!reopened.is_book_removed_from_device("new-edition").unwrap());
    }

    #[test]
    fn old_progress_table_gains_reopen_pending_without_losing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE books (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    author TEXT NOT NULL,
                    format TEXT NOT NULL,
                    file_path TEXT,
                    file_sha256 TEXT NOT NULL DEFAULT '',
                    file_size INTEGER NOT NULL DEFAULT 0,
                    cover_sha256 TEXT,
                    shelf_tags_json TEXT NOT NULL DEFAULT '[]',
                    reading_status TEXT NOT NULL DEFAULT 'unread',
                    updated_at TEXT NOT NULL,
                    deleted INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE progress (
                    book_id TEXT PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
                    locator TEXT NOT NULL,
                    chapter_index INTEGER NOT NULL DEFAULT 0,
                    page_index INTEGER NOT NULL DEFAULT 0,
                    total_pages INTEGER NOT NULL DEFAULT 1,
                    percent INTEGER NOT NULL DEFAULT 0,
                    updated_at TEXT NOT NULL,
                    remote_locator TEXT,
                    remote_percent INTEGER,
                    remote_updated_at TEXT,
                    dirty INTEGER NOT NULL DEFAULT 1
                );
                INSERT INTO books(id, title, author, format, updated_at, reading_status)
                VALUES ('old-book', 'Old Book', 'Author', 'epub', '2026-12-01T00:00:00Z', 'reading');
                INSERT INTO progress(book_id, locator, chapter_index, page_index, total_pages, percent, updated_at, dirty)
                VALUES ('old-book', 'loc-1', 1, 4, 20, 21, '2026-12-01T00:00:00Z', 0);
                PRAGMA user_version = 3;",
            )
            .unwrap();
        }
        let store = RuelleStore::open(&db).unwrap();
        let prog = store.get_progress("old-book").unwrap().unwrap();
        assert_eq!(prog.percent, 21);
        assert_eq!(prog.locator, "loc-1");
        assert!(!prog.reopen_pending);
        assert!(table_has_column(&store.conn, "progress", "reopen_pending").unwrap());
        // Existing rows remain usable after the column migration.
        let mut updated = prog;
        updated.reopen_pending = true;
        updated.dirty = true;
        store.save_progress(&updated).unwrap();
        assert!(
            store
                .get_progress("old-book")
                .unwrap()
                .unwrap()
                .reopen_pending
        );
    }

    #[test]
    fn save_and_sync_clear_reopen_pending_only_with_dirty() {
        let store = RuelleStore::open_in_memory().unwrap();
        store.upsert_book(&sample_book("b1")).unwrap();
        let mut prog = StoredProgress {
            book_id: "b1".into(),
            locator: "loc-2".into(),
            chapter_index: 1,
            page_index: 5,
            total_pages: 20,
            percent: 25,
            updated_at: "2026-12-20T10:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: true,
            reopen_pending: true,
        };
        store.save_progress(&prog).unwrap();
        let stored = store.get_progress("b1").unwrap().unwrap();
        assert!(stored.dirty && stored.reopen_pending);

        let sent = store.dirty_progress_versions().unwrap();
        assert!(sent[0].row.reopen_pending);
        store.mark_progress_synced("b1").unwrap();
        let stored = store.get_progress("b1").unwrap().unwrap();
        assert!(!stored.dirty);
        assert!(!stored.reopen_pending);

        prog.updated_at = "2026-12-20T11:00:00Z".into();
        store.save_progress(&prog).unwrap();
        let sent = store.dirty_progress_versions().unwrap();
        assert!(sent[0].row.reopen_pending);
        store.apply_progress_sync(&sent, &[], "cursor").unwrap();
        let stored = store.get_progress("b1").unwrap().unwrap();
        assert!(!stored.dirty);
        assert!(!stored.reopen_pending);
    }

    #[test]
    fn reopen_book_progress_clears_finished_atomically_but_save_progress_does_not() {
        let store = RuelleStore::open_in_memory().unwrap();
        let mut finished = sample_book("finished-book");
        finished.reading_status = "finished".into();
        store.upsert_book(&finished).unwrap();
        store
            .save_progress(&StoredProgress {
                book_id: "finished-book".into(),
                locator: "loc-end".into(),
                chapter_index: 3,
                page_index: 19,
                total_pages: 20,
                percent: 100,
                updated_at: "2026-12-20T10:00:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: false,
                reopen_pending: false,
            })
            .unwrap();
        assert_eq!(
            store
                .get_book("finished-book")
                .unwrap()
                .unwrap()
                .reading_status,
            "finished"
        );

        // Ordinary reading saves never clear a finished status.
        store
            .save_progress(&StoredProgress {
                book_id: "finished-book".into(),
                locator: "loc-mid".into(),
                chapter_index: 1,
                page_index: 3,
                total_pages: 20,
                percent: 15,
                updated_at: "2026-12-20T10:05:00Z".into(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: true,
                reopen_pending: false,
            })
            .unwrap();
        assert_eq!(
            store
                .get_book("finished-book")
                .unwrap()
                .unwrap()
                .reading_status,
            "finished"
        );

        // Read again clears finished and marks the reopen for sync.
        let again = StoredProgress {
            book_id: "finished-book".into(),
            locator: "loc-again".into(),
            chapter_index: 0,
            page_index: 2,
            total_pages: 20,
            percent: 10,
            updated_at: "2026-12-20T10:10:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,
            reopen_pending: false,
        };
        store.reopen_book_progress(&again).unwrap();
        assert_eq!(
            store
                .get_book("finished-book")
                .unwrap()
                .unwrap()
                .reading_status,
            "reading"
        );
        let stored = store.get_progress("finished-book").unwrap().unwrap();
        assert_eq!(stored.locator, "loc-again");
        assert_eq!(stored.percent, 10);
        assert!(stored.dirty);
        assert!(stored.reopen_pending);
    }

    #[test]
    fn lookup_resume_offer_is_local_kv_and_once_only() {
        let store = RuelleStore::open_in_memory().unwrap();
        store.upsert_book(&sample_book("b1")).unwrap();
        let offer = LookupResumeOffer {
            book_id: "b1".into(),
            page_index: 12,
            percent: 48,
            locator: Some("loc-12".into()),
        };
        store.set_lookup_resume_offer(&offer).unwrap();
        assert!(store.get_kv("lookup_resume_offer:b1").unwrap().is_some());
        assert!(store.get_progress("b1").unwrap().is_none());
        assert!(store.dirty_progress().unwrap().is_empty());
        let taken = store.take_lookup_resume_offer("b1").unwrap().unwrap();
        assert_eq!(taken, offer);
        assert!(store.get_kv("lookup_resume_offer:b1").unwrap().is_none());
        assert!(store.take_lookup_resume_offer("b1").unwrap().is_none());
        store.set_lookup_resume_offer(&offer).unwrap();
        store.clear_lookup_resume_offer("b1").unwrap();
        assert!(store.get_kv("lookup_resume_offer:b1").unwrap().is_none());
    }
}
