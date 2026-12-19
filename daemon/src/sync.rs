//! Nostos sync engine (`ruelled`), token security, resumable book download,
//! and strict Wi-Fi radio gating.

use chrono::Utc;
use ruelle_core::store::{RuelleStore, StoredAnnotation, StoredBook, StoredProgress, StoredTopic};
use ruelle_core::DownloadPolicy;
use ruelle_protocol::{
    AnnotationsSyncRequest, AnnotationsSyncResponse, LibraryBookDto, LibrarySyncResponse,
    PairPollResponse, PairStartRequest, PairStartResponse, ProgressEntryDto, ProgressSyncRequest,
    ProgressSyncResponse, SyncReason, SyncSummaryDto, TopicsSyncRequest, TopicsSyncResponse,
    SYNC_STEP_BOOKS, SYNC_STEP_LIBRARY, SYNC_STEP_NOTES, SYNC_STEP_PROGRESS, SYNC_STEP_TOPICS,
    SYNC_STEP_WIFI, SYNC_STEP_WIFI_OFF,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Free-space reserve kept on disk before each automatic book download (#82).
pub const MIN_FREE_SPACE_BYTES: u64 = 500 * 1024 * 1024;

#[derive(Debug)]
pub enum SyncError {
    Http(String),
    /// Nostos rejected the device token (401): the Kobo was removed in
    /// Nostos or its pairing expired.
    Unauthorized,
    /// Sync was cancelled by the user; finished files are kept.
    Cancelled,
    Io(std::io::Error),
    Store(ruelle_core::store::StoreError),
    Radio(String),
    NotPaired,
    IntegrityMismatch {
        expected: String,
        actual: String,
    },
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(e) => write!(f, "{e}"),
            Self::Unauthorized => write!(
                f,
                "Nostos no longer accepts this Kobo. Open Settings, unpair, and pair it again."
            ),
            Self::Cancelled => write!(f, "sync cancelled"),
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Store(e) => write!(f, "store error: {e}"),
            Self::Radio(e) => write!(f, "radio error: {e}"),
            Self::NotPaired => write!(f, "device is not paired with Nostos"),
            Self::IntegrityMismatch { expected, actual } => {
                write!(f, "sha256 mismatch (expected {expected}, got {actual})")
            }
        }
    }
}

impl std::error::Error for SyncError {}

impl From<ureq::Error> for SyncError {
    fn from(value: ureq::Error) -> Self {
        match value {
            ureq::Error::Status(401, _) => Self::Unauthorized,
            ureq::Error::Status(code, _) => {
                Self::Http(format!("Nostos answered with error {code}"))
            }
            ureq::Error::Transport(_) => Self::Http("no answer from Nostos".into()),
        }
    }
}

/// Pauses before the second and third attempt of a request.
const RETRY_PAUSES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(6)];

/// Sends a request again when the server fails for a moment (5xx), which
/// Nostos does while its database wakes up. All sync requests are idempotent.
fn with_retry(
    cancel: &AtomicBool,
    pauses: &[Duration],
    mut send: impl FnMut() -> std::result::Result<ureq::Response, Box<ureq::Error>>,
) -> Result<ureq::Response> {
    let mut pauses = pauses.iter();
    loop {
        let error = match send() {
            Ok(resp) => return Ok(resp),
            Err(e) => e,
        };
        eprintln!("ruelled: {error}");
        let pause = match *error {
            ureq::Error::Status(500..=599, _) => pauses.next(),
            _ => None,
        };
        let Some(pause) = pause else {
            return Err((*error).into());
        };
        let end = Instant::now() + *pause;
        while Instant::now() < end {
            if cancel.load(Ordering::SeqCst) {
                return Err(SyncError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(100).min(*pause));
        }
    }
}

impl From<std::io::Error> for SyncError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<ruelle_core::store::StoreError> for SyncError {
    fn from(value: ruelle_core::store::StoreError) -> Self {
        Self::Store(value)
    }
}

pub type Result<T> = std::result::Result<T, SyncError>;

/// Abstracts free-disk-space probing (`statvfs`) so sync space-reserve rules
/// can be verified deterministically in tests (#82).
pub trait DiskSpace {
    fn free_bytes(&self, path: &Path) -> Option<u64>;
}

#[derive(Default, Clone, Copy)]
pub struct StatvfsDiskSpace;

impl DiskSpace for StatvfsDiskSpace {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        ruelle_core::disk_space_bytes(path).map(|(free, _)| free)
    }
}

pub type ForceOff = Box<dyn Fn() -> std::result::Result<(), String> + Send>;

/// Abstracts Kobo Wi-Fi power-on / power-off so every sync window is strictly
/// bounded and testable.
pub trait RadioGate {
    fn power_on(&mut self) -> std::result::Result<(), String>;
    fn power_off(&mut self) -> std::result::Result<(), String>;

    /// A handle that stops the radio at once, also while another thread uses
    /// this gate. Needed before sleep.
    fn force_off_handle(&self) -> ForceOff {
        Box::new(|| Ok(()))
    }

    fn saved_networks(&self) -> std::result::Result<Vec<ruelle_protocol::WifiNetworkDto>, String> {
        Ok(Vec::new())
    }

    fn scan_networks(
        &mut self,
    ) -> std::result::Result<Vec<ruelle_protocol::WifiNetworkDto>, String> {
        Ok(Vec::new())
    }

    fn connect_network(
        &mut self,
        _ssid: &str,
        _password: &str,
    ) -> std::result::Result<String, String> {
        Err("Wi-Fi setup requires a Kobo wireless backend".into())
    }
}

/// No-op radio gate used on desktop / tests / USBNet dev links.
#[derive(Default)]
pub struct NoopRadioGate;

impl RadioGate for NoopRadioGate {
    fn power_on(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }

    fn power_off(&mut self) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// RAII guard guaranteeing `RadioGate::power_off()` runs whenever a sync
/// session exits (normal return or error).
pub(crate) struct RadioGuard<'a, R: RadioGate> {
    gate: &'a mut R,
}

impl<'a, R: RadioGate> RadioGuard<'a, R> {
    pub(crate) fn acquire(gate: &'a mut R) -> Result<Self> {
        gate.power_on().map_err(SyncError::Radio)?;
        Ok(Self { gate })
    }
}

impl<R: RadioGate> Drop for RadioGuard<'_, R> {
    fn drop(&mut self) {
        let _ = self.gate.power_off();
    }
}

#[derive(Debug, Clone)]
pub struct DaemonPaths {
    pub data_dir: PathBuf,
    pub books_dir: PathBuf,
}

impl DaemonPaths {
    pub fn token_path(&self) -> PathBuf {
        self.data_dir.join("auth.token")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("ruelle.db")
    }
}

pub struct SyncClient {
    agent: ureq::Agent,
    paths: DaemonPaths,
    cancel_flag: Arc<AtomicBool>,
    progress_label: Arc<Mutex<Option<String>>>,
}

impl SyncClient {
    /// A file in the books folder that Ruelle downloaded for `book_id`.
    fn is_own_download(&self, path: &Path, book_id: &str) -> bool {
        path.parent() == Some(self.paths.books_dir.as_path())
            && path.file_stem().and_then(|s| s.to_str()) == Some(book_id)
    }

    pub fn new(paths: DaemonPaths) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(30))
            .user_agent(concat!("RuelleOS/", env!("CARGO_PKG_VERSION")))
            .build();
        Self {
            agent,
            paths,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            progress_label: Arc::new(Mutex::new(None)),
        }
    }

    pub fn request_cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }

    pub fn progress_handle(&self) -> Arc<Mutex<Option<String>>> {
        Arc::clone(&self.progress_label)
    }

    pub fn current_progress(&self) -> Option<String> {
        self.progress_label.lock().ok().and_then(|g| g.clone())
    }

    fn set_progress(&self, label: Option<String>) {
        if let Ok(mut g) = self.progress_label.lock() {
            *g = label;
        }
    }

    fn request(
        &self,
        mut send: impl FnMut(&ureq::Agent) -> std::result::Result<ureq::Response, Box<ureq::Error>>,
    ) -> Result<ureq::Response> {
        with_retry(&self.cancel_flag, &RETRY_PAUSES, || send(&self.agent))
    }

    fn api_url(server_url: &str, suffix: &str) -> String {
        let base = server_url.trim_end_matches('/');
        if base.ends_with("/ruelle/v1") {
            format!("{base}{suffix}")
        } else {
            format!("{base}/ruelle/v1{suffix}")
        }
    }

    pub fn save_token(&self, token: &str) -> Result<()> {
        fs::create_dir_all(&self.paths.data_dir)?;
        let path = self.paths.token_path();
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)?;
        f.write_all(token.as_bytes())?;
        f.sync_all()?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    pub fn load_token(&self) -> Result<Option<String>> {
        let path = self.paths.token_path();
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(path)?;
        let trimmed = raw.trim().to_string();
        Ok((!trimmed.is_empty()).then_some(trimmed))
    }

    pub fn unpair(&self, store: &RuelleStore) -> Result<()> {
        let path = self.paths.token_path();
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        store.set_kv("paired", "0")?;
        store.delete_kv("server_cert_sha256")?;
        Ok(())
    }

    /// Step 1 of Carrel/Ruelle pairing: request short pairing code.
    pub fn start_pair<R: RadioGate>(
        &self,
        radio: &mut R,
        server_url: &str,
        device_name: &str,
        device_pubkey: &str,
    ) -> Result<PairStartResponse> {
        let _guard = RadioGuard::acquire(radio)?;
        let url = Self::api_url(server_url, "/pair/start");
        let req = PairStartRequest {
            device_name: device_name.to_string(),
            device_pubkey: device_pubkey.to_string(),
        };
        let resp: PairStartResponse = self
            .agent
            .post(&url)
            .send_json(&req)
            .map_err(SyncError::from)?
            .into_json()
            .map_err(|e| SyncError::Http(e.to_string()))?;
        Ok(resp)
    }

    /// Step 2 of pairing: poll until approved, then save bearer token (`0600`)
    /// and server metadata into `RuelleStore`.
    pub fn poll_pair<R: RadioGate>(
        &self,
        radio: &mut R,
        store: &RuelleStore,
        server_url: &str,
        device_name: &str,
        pair_id: &str,
    ) -> Result<PairPollResponse> {
        let _guard = RadioGuard::acquire(radio)?;
        let url = Self::api_url(server_url, &format!("/pair/{pair_id}"));
        let resp: PairPollResponse = self
            .agent
            .get(&url)
            .call()
            .map_err(SyncError::from)?
            .into_json()
            .map_err(|e| SyncError::Http(e.to_string()))?;

        if resp.status == "approved" {
            if let Some(ref token) = resp.token {
                self.save_token(token)?;
                store.set_kv("server_url", server_url.trim_end_matches('/'))?;
                store.set_kv("device_name", device_name)?;
                store.set_kv("paired", "1")?;
                if let Some(ref cert) = resp.server_cert_sha256 {
                    store.set_kv("server_cert_sha256", cert)?;
                }
            }
        }
        Ok(resp)
    }

    /// Run a full or fast-path Nostos sync cycle inside a strict `RadioGuard`:
    /// 1. `POST /topics/sync` (remaps local UUIDs before annotations push)
    /// 2. `POST /annotations/sync` (highlights, passages, margin notes & topic links)
    /// 3. `POST /progress/sync` (automatic two-way reading progress)
    /// 4. `GET /library` + optional resumable book downloads (for `Manual` / `DownloadBook`)
    pub fn sync_all<R: RadioGate>(
        &self,
        radio: &mut R,
        store: &RuelleStore,
        reason: SyncReason,
    ) -> Result<SyncSummaryDto> {
        self.sync_all_with_disk(radio, store, reason, &StatvfsDiskSpace)
    }

    pub fn sync_all_with_disk<R: RadioGate, D: DiskSpace>(
        &self,
        radio: &mut R,
        store: &RuelleStore,
        reason: SyncReason,
        disk: &D,
    ) -> Result<SyncSummaryDto> {
        struct SyncCleanup<'a>(&'a SyncClient);
        impl Drop for SyncCleanup<'_> {
            fn drop(&mut self) {
                self.0.set_progress(None);
                self.0.cancel_flag.store(false, Ordering::SeqCst);
            }
        }
        let _cleanup = SyncCleanup(self);

        let token = self.load_token()?.ok_or(SyncError::NotPaired)?;
        let server_url = store.get_kv("server_url")?.ok_or(SyncError::NotPaired)?;
        let auth = format!("Bearer {token}");

        self.set_progress(Some(SYNC_STEP_WIFI.to_string()));
        let _guard = RadioGuard::acquire(radio)?;
        self.set_progress(Some(SYNC_STEP_LIBRARY.to_string()));

        // 0. Library catalog (metadata only). This runs first on every sync so
        // that annotations and progress pulled below always find their book row;
        // `annotations.book_id` is a foreign key to `books(id)`.
        // A manual sync asks for the whole catalog: Nostos has no change time
        // for a book marked finished, unfinished or not started there, so a
        // delta from the cursor would miss those status changes.
        let lib_cursor = if matches!(reason, SyncReason::Manual) {
            None
        } else {
            store.get_kv("library_cursor")?
        };
        let lib_url = match lib_cursor {
            Some(ref c) if !c.is_empty() => {
                Self::api_url(&server_url, &format!("/library?since={c}"))
            }
            _ => Self::api_url(&server_url, "/library"),
        };
        let lib_resp: LibrarySyncResponse = self
            .request(|agent| {
                agent
                    .get(&lib_url)
                    .set("Authorization", &auth)
                    .call()
                    .map_err(Box::new)
            })?
            .into_json()
            .map_err(|e| SyncError::Http(e.to_string()))?;
        // Nostos can send the whole list again: count and write only changes.
        let mut books_updated = 0;
        for b in &lib_resp.books {
            let existing = store.get_book(&b.book_id)?;
            // A status set on this Kobo and not pushed yet (step 3) wins over
            // the one Nostos still has.
            let local_status = existing.as_ref().map(|e| e.reading_status.clone());
            let status_pending = store.get_progress(&b.book_id)?.is_some_and(|p| p.dirty);
            let reading_status = match local_status {
                Some(s) if status_pending => s,
                _ => b.reading_status.clone(),
            };
            let mut existing_path = existing.as_ref().and_then(|e| e.file_path.clone());
            if b.deleted {
                // Remove the copy Ruelle downloaded (named after the book id);
                // left behind, a later reindex would bring it back as a
                // sideloaded book. Files the reader copied in are left alone.
                if let Some(p) = existing_path.as_deref().map(Path::new) {
                    if self.is_own_download(p, &b.book_id) {
                        let _ = fs::remove_file(p);
                        existing_path = None;
                    }
                }
                for ext in ["epub", "pdf"] {
                    let _ = fs::remove_file(
                        self.paths
                            .books_dir
                            .join(format!("{}.{ext}.part", b.book_id)),
                    );
                }
            }
            let forget_file = b.deleted && existing_path.is_none();
            let updated = StoredBook {
                id: b.book_id.clone(),
                title: b.title.clone(),
                author: b.author.clone(),
                format: b.format.clone(),
                file_path: existing_path,
                file_sha256: b.file_sha256.clone(),
                file_size: b.file_size,
                cover_sha256: b.cover_sha256.clone(),
                shelf_tags: b.shelf_tags.clone(),
                reading_status,
                updated_at: b.updated_at.clone(),
                deleted: b.deleted,
                work_id: b.work_id.clone(),
                has_file: b.has_file,
            };
            if existing.as_ref() != Some(&updated) {
                store.upsert_book(&updated)?;
                let same_content = existing.is_some_and(|e| {
                    e == StoredBook {
                        updated_at: e.updated_at.clone(),
                        ..updated
                    }
                });
                if !same_content {
                    books_updated += 1;
                }
            }
            if forget_file {
                store.clear_book_file(&b.book_id)?;
            }
        }
        store.set_kv("library_cursor", &lib_resp.cursor)?;
        self.set_progress(Some(SYNC_STEP_TOPICS.to_string()));

        // 1. Topics & TopicKinds
        let dirty_topics = store.dirty_topics()?;
        let topics_pushed = dirty_topics.len();
        let topics_req = TopicsSyncRequest {
            since: store.get_kv("topics_cursor")?,
            kinds_cursor: store.get_kv("kinds_cursor")?,
            topics_upserted: dirty_topics.iter().map(StoredTopic::to_dto).collect(),
        };
        let topics_resp: TopicsSyncResponse = self
            .request(|agent| {
                agent
                    .post(&Self::api_url(&server_url, "/topics/sync"))
                    .set("Authorization", &auth)
                    .send_json(&topics_req)
                    .map_err(Box::new)
            })?
            .into_json()
            .map_err(|e| SyncError::Http(e.to_string()))?;

        if !topics_resp.topic_kinds.is_empty() {
            store.upsert_topic_kinds(&topics_resp.topic_kinds)?;
        }

        // Apply remapped IDs FIRST so annotation_topics point to canonical Nostos UUIDs!
        for (local_id, canonical_id) in &topics_resp.remapped_ids {
            store.remap_topic_id(local_id, canonical_id)?;
        }
        let mut topics_pulled = 0;
        for remote_topic in &topics_resp.topics {
            let existing = store.get_topic(&remote_topic.topic_id)?;
            let updated = StoredTopic {
                topic_id: remote_topic.topic_id.clone(),
                name: remote_topic.name.clone(),
                normalized_name: remote_topic.normalized_name.clone(),
                description: remote_topic.description.clone(),
                kind_id: remote_topic.kind_id.clone(),
                kind_source: remote_topic.kind_source,
                updated_at: remote_topic.updated_at.clone(),
                deleted: remote_topic.deleted,
                dirty: false,
            };
            if existing.as_ref() != Some(&updated) {
                store.upsert_topic(&updated)?;
                let same_content = existing.is_some_and(|e| {
                    e == StoredTopic {
                        updated_at: e.updated_at.clone(),
                        dirty: e.dirty,
                        ..updated
                    }
                });
                if !same_content {
                    topics_pulled += 1;
                }
            }
        }
        let pushed_topic_ids: Vec<String> = dirty_topics
            .iter()
            .map(|t| {
                topics_resp
                    .remapped_ids
                    .get(&t.topic_id)
                    .cloned()
                    .unwrap_or_else(|| t.topic_id.clone())
            })
            .collect();
        store.mark_topics_synced(&pushed_topic_ids)?;
        store.set_kv("topics_cursor", &topics_resp.cursor)?;
        if let Some(ref kc) = topics_resp.kinds_cursor {
            store.set_kv("kinds_cursor", kc)?;
        }
        self.set_progress(Some(SYNC_STEP_NOTES.to_string()));

        // 2. Highlights, Passages & Margin Notes
        let dirty_anns = store.dirty_annotations()?;
        let anns_pushed = dirty_anns.len();
        let anns_req = AnnotationsSyncRequest {
            since: store.get_kv("annotations_cursor")?,
            annotations: dirty_anns.iter().map(StoredAnnotation::to_dto).collect(),
        };
        let anns_resp: AnnotationsSyncResponse = self
            .request(|agent| {
                agent
                    .post(&Self::api_url(&server_url, "/annotations/sync"))
                    .set("Authorization", &auth)
                    .send_json(&anns_req)
                    .map_err(Box::new)
            })?
            .into_json()
            .map_err(|e| SyncError::Http(e.to_string()))?;

        let mut anns_pulled = 0usize;
        for dto in &anns_resp.annotations {
            // Skip annotations for books Nostos no longer lists (hard-deleted or
            // not shared with this device) instead of failing the whole sync.
            if store.get_book(&dto.book_id)?.is_none() {
                continue;
            }
            anns_pulled += 1;
            store.upsert_annotation(&StoredAnnotation {
                note_id: dto.note_id.clone(),
                book_id: dto.book_id.clone(),
                kind: dto.kind,
                selected_text: dto.selected_text.clone(),
                content: dto.content.clone(),
                highlight_colour: dto.highlight_colour.unwrap_or_default(),
                cfi_range: dto.cfi_range.clone(),
                source_anchor_kind: dto.source_anchor_kind,
                source_anchor_value: dto.source_anchor_value.clone(),
                context_before: dto.context_before.clone(),
                context_after: dto.context_after.clone(),
                passage_title: dto.passage_title.clone(),
                passage_end: dto.passage_end.clone(),
                topic_ids: dto.topic_ids.clone(),
                created_at: dto.created_at.clone(),
                updated_at: dto.updated_at.clone(),
                base_updated_at: Some(dto.updated_at.clone()),
                deleted_at: dto.deleted_at.clone(),
                dirty: false,
            })?;
        }
        let pushed_note_ids: Vec<String> = dirty_anns.into_iter().map(|a| a.note_id).collect();
        store.mark_annotations_synced(&pushed_note_ids)?;
        store.set_kv("annotations_cursor", &anns_resp.cursor)?;
        self.set_progress(Some(SYNC_STEP_PROGRESS.to_string()));

        // 3. Automatic Two-Way Reading Progress
        let dirty_prog = store.dirty_progress()?;
        let progress_pushed = dirty_prog.len();
        let mut entries: Vec<ProgressEntryDto> = Vec::with_capacity(dirty_prog.len());
        for p in &dirty_prog {
            let status = progress_status(p, store.get_book(&p.book_id)?.as_ref());
            // Nostos counts a book as finished exactly when it is at 100 %.
            let percent = match status {
                "finished" => 100.0,
                _ => p.percent.min(99) as f32,
            };
            entries.push(ProgressEntryDto {
                book_id: p.book_id.clone(),
                locator: p.locator.clone(),
                percent,
                reading_status: Some(status.to_string()),
                updated_at: p.updated_at.clone(),
            });
        }
        let prog_req = ProgressSyncRequest {
            since: store.get_kv("progress_cursor")?,
            entries,
        };
        let prog_resp: ProgressSyncResponse = self
            .request(|agent| {
                agent
                    .post(&Self::api_url(&server_url, "/progress/sync"))
                    .set("Authorization", &auth)
                    .send_json(&prog_req)
                    .map_err(Box::new)
            })?
            .into_json()
            .map_err(|e| SyncError::Http(e.to_string()))?;

        for p in &dirty_prog {
            store.mark_progress_synced(&p.book_id)?;
        }
        let mut progress_pulled = 0usize;
        for remote in &prog_resp.entries {
            let pct = remote.percent.round().clamp(0.0, 100.0) as u8;
            if store.get_book(&remote.book_id)?.is_some()
                && store.record_remote_progress(
                    &remote.book_id,
                    &remote.locator,
                    pct,
                    &remote.updated_at,
                )?
            {
                progress_pulled += 1;
            }
        }
        store.set_kv("progress_cursor", &prog_resp.cursor)?;
        self.set_progress(Some(SYNC_STEP_BOOKS.to_string()));

        // 4. Book downloads (full sync only; skip heavy file transfers on quick
        // BookClosed / PreSleep auto-progress bursts). Downloads every Nostos
        // book not yet on Kobo by default (#82), newest first, checking free
        // space (500 MB reserve) before each download.
        let mut books_downloaded = 0usize;
        let mut books_skipped_space = 0usize;
        let mut cancelled = false;
        let mut low_space_notice: Option<String> = None;
        let mut books_failed: Vec<String> = Vec::new();
        if matches!(reason, SyncReason::Manual | SyncReason::DownloadBook) {
            let policy = store
                .get_kv("download_policy")?
                .as_deref()
                .map(DownloadPolicy::from_name)
                .unwrap_or_default();
            // Work-level removal marks keep every edition off the device
            // until the reader downloads the book explicitly.
            let mut available = Vec::new();
            for book in store.list_books()? {
                if !store.is_book_removed_from_device(&book.id)? {
                    available.push(book);
                }
            }
            let candidates = download_candidates(available, policy);

            let total = candidates.len();
            if total > 0 {
                let _ = fs::create_dir_all(&self.paths.books_dir);
            }
            for (idx, book) in candidates.into_iter().enumerate() {
                if self.cancel_flag.load(Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }

                // Check free space BEFORE EACH download, keeping a 500 MB reserve.
                if let Some(free) = disk.free_bytes(&self.paths.books_dir) {
                    let needed = MIN_FREE_SPACE_BYTES.saturating_add(book.file_size);
                    if free < needed {
                        books_skipped_space = total - idx;
                        let noun = if books_skipped_space == 1 {
                            "book"
                        } else {
                            "books"
                        };
                        low_space_notice = Some(format!(
                            "{books_skipped_space} {noun} not downloaded: not enough space"
                        ));
                        break;
                    }
                }

                self.set_progress(Some(format!("{SYNC_STEP_BOOKS} {} of {total}", idx + 1)));
                let dto = LibraryBookDto {
                    book_id: book.id.clone(),
                    title: book.title.clone(),
                    author: book.author.clone(),
                    format: book.format.clone(),
                    file_sha256: book.file_sha256.clone(),
                    file_size: book.file_size,
                    cover_sha256: book.cover_sha256.clone(),
                    shelf_tags: book.shelf_tags.clone(),
                    reading_status: book.reading_status.clone(),
                    updated_at: book.updated_at.clone(),
                    deleted: false,
                    work_id: book.work_id.clone(),
                    has_file: book.has_file,
                };
                // One bad file (404, checksum mismatch, dropped connection)
                // must not block every other book on every later sync. A
                // partial file is kept and resumed next time.
                match self.download_book_inner(&server_url, &auth, &dto) {
                    Ok(saved) => {
                        let mut updated = book;
                        updated.file_path = Some(saved.to_string_lossy().into_owned());
                        store.upsert_book(&updated)?;
                        store.set_book_removed_from_device(&updated.id, false)?;
                        books_downloaded += 1;
                    }
                    Err(SyncError::Cancelled) => {
                        cancelled = true;
                        break;
                    }
                    Err(SyncError::Unauthorized) => return Err(SyncError::Unauthorized),
                    Err(e) => {
                        eprintln!("ruelled: download of '{}' failed: {e}", book.title);
                        books_failed.push(book.title.clone());
                    }
                }
            }
        }

        store.set_kv("last_sync_at", &Utc::now().to_rfc3339())?;
        self.set_progress(Some(SYNC_STEP_WIFI_OFF.to_string()));

        let mut summary = SyncSummaryDto {
            topics_pushed,
            topics_pulled,
            topics_remapped: topics_resp.remapped_ids.len(),
            annotations_pushed: anns_pushed,
            annotations_pulled: anns_pulled,
            progress_pushed,
            progress_pulled,
            books_updated,
            books_downloaded,
            books_skipped_space,
            books_failed: books_failed.len(),
            cancelled,
            low_space_notice,
            steps: Vec::new(),
        };
        summary.steps = ruelle_core::sync_step_results(&summary);
        Ok(summary)
    }

    /// Download a single book by ID with HTTP `Range` resume and SHA-256 verification.
    pub fn download_book<R: RadioGate>(
        &self,
        radio: &mut R,
        store: &RuelleStore,
        book_id: &str,
    ) -> Result<PathBuf> {
        let token = self.load_token()?.ok_or(SyncError::NotPaired)?;
        let server_url = store.get_kv("server_url")?.ok_or(SyncError::NotPaired)?;
        let book = store
            .get_book(book_id)?
            .ok_or_else(|| SyncError::Http(format!("book {book_id} not in local catalog")))?;
        let auth = format!("Bearer {token}");

        let _guard = RadioGuard::acquire(radio)?;
        let dto = LibraryBookDto {
            book_id: book.id.clone(),
            title: book.title.clone(),
            author: book.author.clone(),
            format: book.format.clone(),
            file_sha256: book.file_sha256.clone(),
            file_size: book.file_size,
            cover_sha256: book.cover_sha256.clone(),
            shelf_tags: book.shelf_tags.clone(),
            reading_status: book.reading_status.clone(),
            updated_at: book.updated_at.clone(),
            deleted: book.deleted,
            work_id: book.work_id.clone(),
            has_file: book.has_file,
        };
        let saved = self.download_book_inner(&server_url, &auth, &dto)?;
        let mut updated = book;
        updated.file_path = Some(saved.to_string_lossy().into_owned());
        store.upsert_book(&updated)?;
        store.set_book_removed_from_device(book_id, false)?;
        Ok(saved)
    }

    fn download_book_inner(
        &self,
        server_url: &str,
        auth: &str,
        book: &LibraryBookDto,
    ) -> Result<PathBuf> {
        fs::create_dir_all(&self.paths.books_dir)?;
        let ext = if book.format.eq_ignore_ascii_case("pdf") {
            "pdf"
        } else {
            "epub"
        };
        let final_path = self.paths.books_dir.join(format!("{}.{ext}", book.book_id));
        let part_path = self
            .paths
            .books_dir
            .join(format!("{}.{ext}.part", book.book_id));

        let existing_len = part_path.metadata().map(|m| m.len()).unwrap_or(0);
        let url = Self::api_url(server_url, &format!("/books/{}/file", book.book_id));
        let mut req = self.agent.get(&url).set("Authorization", auth);
        if existing_len > 0 {
            req = req.set("Range", &format!("bytes={existing_len}-"));
        }

        let resp = self.request(|_| req.clone().call().map_err(Box::new))?;
        let status = resp.status();
        let append = status == 206 && existing_len > 0;

        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&part_path)?;

        let mut reader = resp.into_reader();
        let mut buf = [0u8; 16384];
        loop {
            if self.cancel_flag.load(Ordering::SeqCst) {
                let _ = file.sync_all();
                return Err(SyncError::Cancelled);
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
        }
        file.sync_all()?;
        drop(file);

        // Verify size & SHA-256 if specified by server before atomic rename.
        if book.file_size > 0 {
            let actual_len = part_path.metadata()?.len();
            if actual_len < book.file_size {
                return Err(SyncError::Http(format!(
                    "truncated download: got {actual_len} of {} bytes",
                    book.file_size
                )));
            }
        }
        if !book.file_sha256.is_empty() {
            let actual = sha256_file(&part_path)?;
            if !actual.eq_ignore_ascii_case(&book.file_sha256) {
                let _ = fs::remove_file(&part_path);
                return Err(SyncError::IntegrityMismatch {
                    expected: book.file_sha256.clone(),
                    actual,
                });
            }
        }

        fs::rename(&part_path, &final_path)?;
        Ok(final_path)
    }
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Pick at most one automatic download per work: the preferred edition (EPUB
/// before PDF) only when no edition of that work is already on the Kobo.
fn download_candidates(books: Vec<StoredBook>, policy: DownloadPolicy) -> Vec<StoredBook> {
    use std::collections::HashMap;
    let mut groups: Vec<Vec<StoredBook>> = Vec::new();
    let mut by_work: HashMap<String, usize> = HashMap::new();
    for book in books {
        if book.deleted {
            continue;
        }
        let key = book
            .work_id
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .map(|w| format!("w:{w}"))
            .unwrap_or_else(|| format!("b:{}", book.id));
        if let Some(&g) = by_work.get(&key) {
            groups[g].push(book);
        } else {
            by_work.insert(key, groups.len());
            groups.push(vec![book]);
        }
    }

    let eligible_for_policy = |book: &StoredBook| match policy {
        DownloadPolicy::All => true,
        DownloadPolicy::ReadingOnly => {
            book.reading_status == "reading"
                || book
                    .shelf_tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case("kobo"))
        }
    };

    let mut out = Vec::new();
    for group in groups {
        if group.iter().any(|b| b.file_path.is_some()) {
            continue;
        }
        let chosen = group
            .into_iter()
            .filter(|b| b.has_file && eligible_for_policy(b))
            .min_by(|a, b| {
                download_format_rank(a)
                    .cmp(&download_format_rank(b))
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
        if let Some(book) = chosen {
            out.push(book);
        }
    }
    // Newest first so recent additions arrive before backlist titles.
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn download_format_rank(book: &StoredBook) -> u8 {
    if book.format.eq_ignore_ascii_case("epub") {
        0
    } else if book.format.eq_ignore_ascii_case("pdf") {
        1
    } else {
        2
    }
}

/// The status pushed with a progress entry: the book's own status (set by
/// reading, or by hand from the library), else one derived from the place.
fn progress_status(p: &StoredProgress, book: Option<&StoredBook>) -> &'static str {
    match book.map(|b| b.reading_status.as_str()) {
        Some("finished") => "finished",
        Some("reading") => "reading",
        Some("unread") if p.percent == 0 && p.page_index == 0 => "unread",
        _ if p.percent >= 98 => "finished",
        _ if p.percent > 0 || p.page_index > 0 => "reading",
        _ => "unread",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(answers: &[u16], cancel: bool) -> (Result<u16>, usize) {
        let mut sent = 0;
        let result = with_retry(
            &AtomicBool::new(cancel),
            &[Duration::from_millis(1); 2],
            || {
                let resp = ureq::Response::new(answers[sent], "x", "").unwrap();
                sent += 1;
                if resp.status() < 400 {
                    Ok(resp)
                } else {
                    Err(Box::new(ureq::Error::Status(resp.status(), resp)))
                }
            },
        );
        (result.map(|r| r.status()), sent)
    }

    #[test]
    fn retries_server_errors_twice_and_nothing_else() {
        assert!(matches!(run(&[504, 500, 200], false), (Ok(200), 3)));
        let (failed, sent) = run(&[504, 500, 503, 200], false);
        assert_eq!(sent, 3);
        assert_eq!(
            failed.unwrap_err().to_string(),
            "Nostos answered with error 503"
        );
        assert!(matches!(
            run(&[401, 200], false),
            (Err(SyncError::Unauthorized), 1)
        ));
        assert!(matches!(
            run(&[404, 200], false),
            (Err(SyncError::Http(_)), 1)
        ));
        assert!(matches!(
            run(&[500, 200], true),
            (Err(SyncError::Cancelled), 1)
        ));
    }
}
