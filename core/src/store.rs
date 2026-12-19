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
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    Io(std::io::Error),
    Integrity(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sql(e) => write!(f, "sqlite error: {e}"),
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Integrity(msg) => write!(f, "database integrity error: {msg}"),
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
    pub topic_ids: Vec<String>,
    pub dirty: bool,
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

pub struct RuelleStore {
    conn: Connection,
    path: Option<std::path::PathBuf>,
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
            Ok(store) => Ok(store),
            Err(err) if is_database_corruption(&err) || is_file_missing(&err) => {
                // ruelle-shell and ruelled open the database at the same time.
                // Only one may move the damaged file; the other must then use
                // the new one, not move it away too. A file that vanished while
                // it was being read is that move in progress.
                let mut lock_path = path_buf.as_os_str().to_os_string();
                lock_path.push(".recovery-lock");
                let lock = std::fs::File::create(lock_path)?;
                lock.lock()?;
                match Self::open_at(&path_buf) {
                    Err(err) if is_database_corruption(&err) => {
                        preserve_damaged_database(&path_buf)?;
                        Self::open_at(&path_buf)
                    }
                    result => result,
                }
            }
            Err(err) => Err(err),
        }
    }

    fn open_at(path: &Path) -> Result<Self> {
        let existing_nonempty = match std::fs::metadata(path) {
            Ok(meta) => meta.is_file() && meta.len() > 0,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if existing_nonempty && !has_sqlite_header(path)? {
            return Err(StoreError::Integrity(format!(
                "{} is not a SQLite database",
                path.display()
            )));
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
        if existing_nonempty {
            let status: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            if !status.eq_ignore_ascii_case("ok") {
                return Err(StoreError::Integrity(status));
            }
        }
        let store = Self {
            conn,
            path: Some(path.to_path_buf()),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn, path: None };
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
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
            PRAGMA busy_timeout = 5000;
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
                dirty INTEGER NOT NULL DEFAULT 1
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
                dirty INTEGER NOT NULL DEFAULT 1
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
                dirty INTEGER NOT NULL DEFAULT 1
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

            PRAGMA user_version = 3;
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
        self.conn.execute(
            "INSERT INTO sync_kv(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn delete_kv(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM sync_kv WHERE key = ?1", params![key])?;
        Ok(())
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
        let tx = self.conn.unchecked_transaction()?;
        for book in books {
            upsert_book_on(&tx, book)?;
        }
        for id in clear_files {
            tx.execute(
                "UPDATE books SET file_path = NULL WHERE id = ?1",
                params![id],
            )?;
        }
        tx.execute(
            "INSERT INTO sync_kv(key, value) VALUES ('library_cursor', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![cursor],
        )?;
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
        let tx = self.conn.unchecked_transaction()?;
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
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO progress(
                book_id, locator, chapter_index, page_index, total_pages, percent,
                updated_at, remote_locator, remote_percent, remote_updated_at, dirty
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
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
                dirty = excluded.dirty",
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
            ],
        )?;
        if let Some(reading_status) = reading_status {
            tx.execute(
                "UPDATE books SET reading_status = ?2 WHERE id = ?1 AND reading_status != 'finished'",
                params![progress.book_id, reading_status],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Sets a book's reading status by hand ("unread", "reading" or
    /// "finished") and marks its progress for the next sync. "unread" also
    /// moves the saved place back to the start.
    pub fn set_reading_status(&self, book_id: &str, status: &str, now: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE books SET reading_status = ?2 WHERE id = ?1",
            params![book_id, status],
        )?;
        tx.execute(
            "INSERT INTO progress(
                book_id, locator, chapter_index, page_index, total_pages, percent,
                updated_at, dirty
             ) VALUES (?1, '', 0, 0, 1, 0, ?2, 1)
             ON CONFLICT(book_id) DO UPDATE SET updated_at = ?2, dirty = 1",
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
        self.conn
            .query_row(
                "SELECT book_id, locator, chapter_index, page_index, total_pages, percent,
                        updated_at, remote_locator, remote_percent, remote_updated_at, dirty
                 FROM progress WHERE book_id = ?1",
                params![book_id],
                row_to_progress,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Every book's saved progress in one query, keyed by book ID.
    pub fn list_progress(&self) -> Result<HashMap<String, StoredProgress>> {
        let mut stmt = self.conn.prepare(
            "SELECT book_id, locator, chapter_index, page_index, total_pages, percent,
                    updated_at, remote_locator, remote_percent, remote_updated_at, dirty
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
        let mut stmt = self.conn.prepare(
            "SELECT book_id, locator, chapter_index, page_index, total_pages, percent,
                    updated_at, remote_locator, remote_percent, remote_updated_at, dirty
             FROM progress WHERE dirty = 1",
        )?;
        let rows = stmt.query_map([], row_to_progress)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn mark_progress_synced(&self, book_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE progress SET dirty = 0 WHERE book_id = ?1",
            params![book_id],
        )?;
        Ok(())
    }

    /// Record that a book was opened on this device so "Sort: Recent" reflects
    /// the last-opened order across restarts without marking progress dirty.
    pub fn touch_book_opened(&self, book_id: &str) -> Result<String> {
        let now = Utc::now().to_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE books SET updated_at = ?2 WHERE id = ?1",
            params![book_id, now],
        )?;
        tx.execute(
            "UPDATE progress SET updated_at = ?2 WHERE book_id = ?1",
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
        if let Some(existing) = self.get_progress(book_id)? {
            // Never read on this device (still on the first page): take the
            // Nostos position directly instead of offering it in a banner.
            if existing.percent == 0
                && existing.page_index == 0
                && !existing.dirty
                && remote_locator != existing.locator
            {
                self.conn.execute(
                    "UPDATE progress
                     SET locator = ?2, percent = ?3, page_index = 0, total_pages = 1,
                         updated_at = ?4, remote_locator = NULL, remote_percent = NULL,
                         remote_updated_at = NULL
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
            if remote_updated_at > existing.updated_at.as_str()
                && remote_locator != existing.locator
            {
                self.conn.execute(
                    "UPDATE progress
                     SET remote_locator = ?2, remote_percent = ?3, remote_updated_at = ?4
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
            self.save_progress(&StoredProgress {
                book_id: book_id.to_string(),
                locator: remote_locator.to_string(),
                chapter_index: 0,
                page_index: 0,
                total_pages: 1,
                percent: remote_percent,
                updated_at: remote_updated_at.to_string(),
                remote_locator: None,
                remote_percent: None,
                remote_updated_at: None,
                dirty: false,
            })?;
            Ok(true)
        }
    }

    pub fn accept_remote_progress(&self, book_id: &str) -> Result<Option<StoredProgress>> {
        let Some(mut prog) = self.get_progress(book_id)? else {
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
            self.conn.execute(
                "UPDATE progress
                 SET locator = ?2, percent = ?3, updated_at = ?4,
                     remote_locator = NULL, remote_percent = NULL, remote_updated_at = NULL, dirty = 0
                 WHERE book_id = ?1",
                params![book_id, prog.locator, prog.percent as i64, prog.updated_at],
            )?;
            return Ok(Some(prog));
        }
        Ok(Some(prog))
    }

    // ---- Topic Kinds & Topics ----

    pub fn upsert_topic_kinds(&self, kinds: &[TopicKindDto]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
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
        if let Some(existing) = self.get_topic_by_normalized_name(&norm)? {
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
        self.upsert_topic(&topic)?;
        Ok(topic)
    }

    pub fn upsert_topic(&self, topic: &StoredTopic) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        upsert_topic_tx(&tx, topic)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_topic(&self, topic_id: &str) -> Result<Option<StoredTopic>> {
        self.conn
            .query_row(
                "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                        updated_at, deleted, dirty
                 FROM topics WHERE topic_id = ?1",
                params![topic_id],
                row_to_topic,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_topic_by_normalized_name(&self, norm: &str) -> Result<Option<StoredTopic>> {
        self.conn
            .query_row(
                "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                        updated_at, deleted, dirty
                 FROM topics WHERE normalized_name = ?1",
                params![norm],
                row_to_topic,
            )
            .optional()
            .map_err(Into::into)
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
        let mut stmt = self.conn.prepare(
            "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                    updated_at, deleted, dirty
             FROM topics WHERE dirty = 1",
        )?;
        let mut out = Vec::new();
        for r in stmt.query_map([], row_to_topic)? {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn mark_topics_synced(&self, topic_ids: &[String]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for id in topic_ids {
            tx.execute(
                "UPDATE topics SET dirty = 0 WHERE topic_id = ?1",
                params![id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically remap a locally created topic UUID to Nostos's canonical UUID
    /// when `POST /topics/sync` returns `remapped_ids`.
    pub fn remap_topic_id(&self, local_id: &str, canonical_id: &str) -> Result<()> {
        if local_id == canonical_id {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;

        let local_topic: Option<StoredTopic> = tx
            .query_row(
                "SELECT topic_id, name, normalized_name, description, kind_id, kind_source,
                        updated_at, deleted, dirty
                 FROM topics WHERE topic_id = ?1",
                params![local_id],
                row_to_topic,
            )
            .optional()?;

        let Some(mut topic) = local_topic else {
            tx.commit()?;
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
            upsert_topic_tx(&tx, &topic)?;
        }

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
        tx.commit()?;
        Ok(())
    }

    // ---- Annotations (Highlights, Passages & Margin Notes) ----

    pub fn create_annotation(&self, input: NewAnnotation) -> Result<StoredAnnotation> {
        let now = now_rfc3339();
        let note_id = Uuid::now_v7().to_string();
        let tx = self.conn.unchecked_transaction()?;

        let mut topic_ids = input.topic_ids;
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
                base_updated_at, deleted_at, dirty
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, NULL, NULL, 1)",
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
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO annotations(
                note_id, book_id, kind, selected_text, content, highlight_colour,
                cfi_range, source_anchor_kind, source_anchor_value, context_before,
                context_after, passage_title, passage_end, created_at, updated_at,
                base_updated_at, deleted_at, dirty
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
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
                dirty = excluded.dirty",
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
            // Ignore links to topics this device does not know (yet); a FK
            // violation here would abort the whole sync.
            tx.execute(
                "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id)
                 SELECT ?1, ?2 WHERE EXISTS(SELECT 1 FROM topics WHERE topic_id = ?2)",
                params![ann.note_id, tid],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_annotation_colour(&self, note_id: &str, colour: HighlightColour) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "UPDATE annotations
             SET highlight_colour = ?2, updated_at = ?3, dirty = 1
             WHERE note_id = ?1",
            params![note_id, colour_to_str(colour), now],
        )?;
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
        self.conn.execute(
            "UPDATE annotations
             SET selected_text = ?2, cfi_range = ?3, source_anchor_kind = ?4,
                 source_anchor_value = ?5, context_before = ?6, context_after = ?7,
                 updated_at = ?8, dirty = 1
             WHERE note_id = ?1",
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
        Ok(())
    }

    pub fn update_annotation_note(&self, note_id: &str, content: &str) -> Result<Vec<String>> {
        let now = now_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE annotations
             SET content = ?2, updated_at = ?3, dirty = 1
             WHERE note_id = ?1",
            params![note_id, content, now],
        )?;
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
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id) VALUES (?1, ?2)",
            params![note_id, topic_id],
        )?;
        tx.execute(
            "UPDATE annotations SET updated_at = ?2, dirty = 1 WHERE note_id = ?1",
            params![note_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn detach_topic(&self, note_id: &str, topic_id: &str) -> Result<()> {
        let now = now_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM annotation_topics WHERE note_id = ?1 AND topic_id = ?2",
            params![note_id, topic_id],
        )?;
        tx.execute(
            "UPDATE annotations SET updated_at = ?2, dirty = 1 WHERE note_id = ?1",
            params![note_id, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn soft_delete_annotation(&self, note_id: &str) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "UPDATE annotations
             SET deleted_at = ?2, updated_at = ?2, dirty = 1
             WHERE note_id = ?1",
            params![note_id, now],
        )?;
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
            "SELECT note_id, book_id, selected_text, content, highlight_colour, cfi_range, dirty
             FROM annotations
             WHERE deleted_at IS NULL
             ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let colour: String = r.get(4)?;
            Ok(StoredHighlightRow {
                note_id: r.get(0)?,
                book_id: r.get(1)?,
                selected_text: r.get(2)?,
                content: r.get(3)?,
                highlight_colour: str_to_colour(&colour),
                cfi_range: r.get(5)?,
                topic_ids: Vec::new(),
                dirty: r.get::<_, i64>(6)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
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
        let mut stmt = self.conn.prepare(
            "SELECT note_id, book_id, kind, selected_text, content, highlight_colour,
                    cfi_range, source_anchor_kind, source_anchor_value, context_before,
                    context_after, passage_title, passage_end, created_at, updated_at,
                    base_updated_at, deleted_at, dirty
             FROM annotations WHERE dirty = 1",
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
             WHERE a.dirty = 1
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

    pub fn mark_annotations_synced(&self, note_ids: &[String]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for id in note_ids {
            tx.execute(
                "UPDATE annotations SET dirty = 0, base_updated_at = updated_at WHERE note_id = ?1",
                params![id],
            )?;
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
        let mut sidecar = candidate.as_os_str().to_os_string();
        sidecar.push("-wal");
        if !candidate.exists() && !Path::new(&sidecar).exists() {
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
    std::fs::rename(path, &backup)?;
    for suffix in ["-wal", "-shm"] {
        let mut src = path.as_os_str().to_os_string();
        src.push(suffix);
        let src = PathBuf::from(src);
        if src.exists() {
            let mut dst = backup.as_os_str().to_os_string();
            dst.push(suffix);
            match std::fs::rename(&src, PathBuf::from(dst)) {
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
            updated_at, deleted, dirty
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(topic_id) DO UPDATE SET
            name = excluded.name,
            normalized_name = excluded.normalized_name,
            description = excluded.description,
            kind_id = excluded.kind_id,
            kind_source = excluded.kind_source,
            updated_at = excluded.updated_at,
            deleted = excluded.deleted,
            dirty = excluded.dirty",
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
}
