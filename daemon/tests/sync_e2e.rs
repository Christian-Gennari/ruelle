//! End-to-end Nostos sync test suite for `ruelled` against an in-process mock
//! Nostos `/ruelle/v1` HTTP server.

use ruelle_core::store::{NewAnnotation, RuelleStore, StoredBook, StoredProgress};
use ruelle_protocol::{
    merge_annotation_conflict, normalize_topic_name, AnnotationDto, AnnotationsSyncRequest,
    AnnotationsSyncResponse, DaemonRequest, DaemonResponse, HighlightColour, LibraryBookDto,
    LibrarySyncResponse, NoteKind, PairPollResponse, PairStartRequest, PairStartResponse,
    ProgressEntryDto, ProgressSyncRequest, ProgressSyncResponse, SourceAnchorKind, SyncReason,
    TopicDto, TopicKindDto, TopicKindSource, TopicsSyncRequest, TopicsSyncResponse,
};
use ruelled::ipc::{send_request, serve_loop, serve_one};
use ruelled::sync::{DaemonPaths, RadioGate, SyncClient, SyncConfig};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::tempdir;

#[derive(Clone, Debug)]
enum Fault {
    Status(u16),
    StatusRetryAfter(u16, String),
    Garbage,
}

#[derive(Default)]
struct GateState {
    block_at: Option<String>,
    reached: Option<String>,
    released: bool,
    aborted: bool,
}

struct BlockGate {
    inner: Arc<(Mutex<GateState>, Condvar)>,
}

impl BlockGate {
    fn new(block_at: &str) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new((
                Mutex::new(GateState {
                    block_at: Some(block_at.to_string()),
                    reached: None,
                    released: false,
                    aborted: false,
                }),
                Condvar::new(),
            )),
        })
    }

    fn enter(&self, key: &str) -> bool {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().unwrap();
        if state.block_at.as_deref() == Some(key) {
            state.reached = Some(key.to_string());
            cv.notify_all();
            while !state.released {
                state = cv.wait(state).unwrap();
            }
            return !state.aborted;
        }
        true
    }

    fn blocks_at(&self, key: &str) -> bool {
        self.inner.0.lock().unwrap().block_at.as_deref() == Some(key)
    }

    fn wait_reached(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.inner;
        let deadline = Instant::now() + timeout;
        let mut state = lock.lock().unwrap();
        while state.reached.is_none() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, _) = cv.wait_timeout(state, remaining).unwrap();
            state = next;
        }
        true
    }

    #[allow(dead_code)]
    fn release(&self) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().unwrap();
        state.released = true;
        cv.notify_all();
    }

    fn abort(&self) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().unwrap();
        state.aborted = true;
        state.released = true;
        cv.notify_all();
    }
}

#[derive(Default)]
struct CountingRadio {
    on_calls: usize,
    off_calls: usize,
    is_on: bool,
    progress: Option<Arc<Mutex<Option<String>>>>,
    power_progress: Vec<(bool, Option<String>)>,
}

impl RadioGate for CountingRadio {
    fn power_on(&mut self) -> Result<(), String> {
        self.on_calls += 1;
        self.is_on = true;
        if let Some(p) = self.progress.clone() {
            let label = p.lock().unwrap().clone();
            self.power_progress.push((true, label));
        }
        Ok(())
    }

    fn power_off(&mut self) -> Result<(), String> {
        self.off_calls += 1;
        self.is_on = false;
        if let Some(p) = self.progress.clone() {
            let label = p.lock().unwrap().clone();
            self.power_progress.push((false, label));
        }
        Ok(())
    }
}

struct MockNostosState {
    expected_token: String,
    approved_pairs: HashMap<String, bool>,
    books: Vec<LibraryBookDto>,
    book_bytes: HashMap<String, Vec<u8>>,
    truncate_first_download: bool,
    topics: HashMap<String, TopicDto>,
    annotations: HashMap<String, AnnotationDto>,
    progress: HashMap<String, ProgressEntryDto>,
    download_order: Vec<String>,
    progress_probe: Option<Arc<Mutex<Option<String>>>>,
    observed_progress: Vec<(String, Option<String>)>,
    faults: HashMap<String, VecDeque<Fault>>,
    html_responses: bool,
    unknown_fields: bool,
    gate: Option<Arc<BlockGate>>,
    cancel_at: Option<(String, Arc<AtomicBool>)>,
    cancel_file_half: Option<Arc<AtomicBool>>,
    stall_download_once: Option<Duration>,
    oversized_download: bool,
    corrupt_download_once: bool,
    annotation_pushes: HashMap<String, usize>,
    progress_pushes: HashMap<String, usize>,
    delay_ms: u64,
    annotations_delta: bool,
}

impl MockNostosState {
    fn new(book_payload: Vec<u8>) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(&book_payload);
        let sha = format!("{:x}", hasher.finalize());

        let mut book_bytes = HashMap::new();
        book_bytes.insert("book-meditations".into(), book_payload.clone());

        let mut topics = HashMap::new();
        let kinds = TopicKindDto::built_in_seeds();
        topics.insert(
            "nostos-topic-stoicism".into(),
            TopicDto {
                topic_id: "nostos-topic-stoicism".into(),
                name: "Stoicism".into(),
                normalized_name: normalize_topic_name("Stoicism"),
                description: Some("Canonical Nostos topic".into()),
                kind_id: Some(kinds[1].kind_id.clone()),
                kind_source: Some(TopicKindSource::Reader),
                updated_at: "2026-12-06T10:00:00Z".into(),
                deleted: false,
            },
        );

        let mut progress = HashMap::new();
        progress.insert(
            "book-meditations".into(),
            ProgressEntryDto {
                book_id: "book-meditations".into(),
                locator: "epubcfi(/6/6!/4/12)".into(),
                percent: 58.0,
                reading_status: Some("reading".into()),
                updated_at: "2026-12-07T08:00:00Z".into(),

                reopen: None,
            },
        );

        Self {
            expected_token: "nostos-secret-bearer-token".into(),
            approved_pairs: HashMap::new(),
            books: vec![LibraryBookDto {
                book_id: "book-meditations".into(),
                title: "Meditations".into(),
                author: "Marcus Aurelius".into(),
                format: "epub".into(),
                file_sha256: sha,
                file_size: book_payload.len() as u64,
                cover_sha256: None,
                shelf_tags: vec!["kobo".into()],
                reading_status: "reading".into(),
                updated_at: "2026-12-06T12:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            }],
            book_bytes,
            truncate_first_download: true,
            topics,
            annotations: HashMap::new(),
            progress,
            download_order: Vec::new(),
            progress_probe: None,
            observed_progress: Vec::new(),
            faults: HashMap::new(),
            html_responses: false,
            unknown_fields: false,
            gate: None,
            cancel_at: None,
            cancel_file_half: None,
            stall_download_once: None,
            oversized_download: false,
            corrupt_download_once: false,
            annotation_pushes: HashMap::new(),
            progress_pushes: HashMap::new(),
            delay_ms: 0,
            annotations_delta: false,
        }
    }

    fn push_fault(&mut self, endpoint: &str, fault: Fault) {
        self.faults
            .entry(endpoint.into())
            .or_default()
            .push_back(fault);
    }
}

fn spawn_mock_nostos(state: Arc<Mutex<MockNostosState>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock nostos");
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let st = Arc::clone(&state);
            thread::spawn(move || handle_http(stream, st));
        }
    });
    format!("http://{addr}")
}

fn endpoint_name(method: &str, path: &str) -> &'static str {
    match (method, path) {
        ("POST", "/ruelle/v1/topics/sync") => "topics",
        ("POST", "/ruelle/v1/annotations/sync") => "annotations",
        ("POST", "/ruelle/v1/progress/sync") => "progress",
        ("GET", "/ruelle/v1/library") => "library",
        ("GET", p) if p.starts_with("/ruelle/v1/books/") && p.ends_with("/file") => "file",
        _ => "other",
    }
}

fn handle_http(mut stream: TcpStream, state: Arc<Mutex<MockNostosState>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let target = parts[1];
    let path = target.split('?').next().unwrap_or(target);
    let endpoint = endpoint_name(method, path);

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vl = v.trim().to_string();
            if kl == "content-length" {
                content_length = vl.parse().unwrap_or(0);
            }
            headers.insert(kl, vl);
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }

    let delay_ms = state.lock().unwrap().delay_ms;
    if delay_ms > 0 {
        thread::sleep(Duration::from_millis(delay_ms));
    }
    let mut st = state.lock().unwrap();

    // Unauthenticated pairing routes
    if method == "POST" && path == "/ruelle/v1/pair/start" {
        let _req: PairStartRequest = serde_json::from_slice(&body).unwrap();
        let pair_id = "pair-1001".to_string();
        st.approved_pairs.insert(pair_id.clone(), true);
        let resp = PairStartResponse {
            pair_id,
            code: "R4K-9MT".into(),
            expires_at: "2026-12-07T09:00:00Z".into(),
        };
        send_json_resp(&mut stream, 200, &resp, st.unknown_fields);
        return;
    }

    if method == "GET" && path.starts_with("/ruelle/v1/pair/") {
        let pair_id = path.trim_start_matches("/ruelle/v1/pair/");
        let approved = st.approved_pairs.get(pair_id).copied().unwrap_or(false);
        let resp = PairPollResponse {
            status: if approved { "approved" } else { "pending" }.into(),
            token: approved.then(|| st.expected_token.clone()),
            server_cert_sha256: approved.then(|| "sha256:mock-cert".into()),
        };
        send_json_resp(&mut stream, 200, &resp, st.unknown_fields);
        return;
    }

    if st.html_responses {
        send_raw(
            &mut stream,
            200,
            "text/html",
            b"<html><body>Sign in to Kobo Wi-Fi</body></html>",
        );
        return;
    }

    // Auth check for all other endpoints
    let expected_auth = format!("Bearer {}", st.expected_token);
    if headers.get("authorization").map(String::as_str) != Some(expected_auth.as_str()) {
        send_raw(
            &mut stream,
            401,
            "application/json",
            b"{\"error\":\"unauthorized\"}",
        );
        return;
    }
    if let Some(probe) = st.progress_probe.clone() {
        let label = probe.lock().unwrap().clone();
        st.observed_progress.push((path.to_string(), label));
    }

    if let Some((key, flag)) = st.cancel_at.clone() {
        if key == endpoint {
            flag.store(true, Ordering::SeqCst);
        }
    }
    let gate = st.gate.clone();
    if let Some(gate) = &gate {
        if !gate.enter(endpoint) {
            return;
        }
    }

    let fault = st.faults.get_mut(endpoint).and_then(VecDeque::pop_front);
    if let Some(fault) = fault {
        match fault {
            Fault::Status(code) => {
                send_raw(
                    &mut stream,
                    code,
                    "application/json",
                    b"{\"error\":\"fault\"}",
                );
                return;
            }
            Fault::StatusRetryAfter(code, value) => {
                send_raw_headers(
                    &mut stream,
                    code,
                    "application/json",
                    b"{\"error\":\"slow down\"}",
                    &[("Retry-After", &value)],
                );
                return;
            }
            Fault::Garbage => {
                send_raw(&mut stream, 200, "application/json", b"{not valid json");
                return;
            }
        }
    }

    if method == "POST" && path == "/ruelle/v1/topics/sync" {
        let req: TopicsSyncRequest = serde_json::from_slice(&body).unwrap();
        let mut remapped_ids = HashMap::new();
        for incoming in req.topics_upserted {
            let norm = normalize_topic_name(&incoming.name);
            if let Some(existing) = st
                .topics
                .values()
                .find(|t| t.normalized_name == norm)
                .cloned()
            {
                if existing.topic_id != incoming.topic_id {
                    remapped_ids.insert(incoming.topic_id, existing.topic_id);
                }
            } else {
                st.topics.insert(incoming.topic_id.clone(), incoming);
            }
        }
        let resp = TopicsSyncResponse {
            topic_kinds: TopicKindDto::built_in_seeds(),
            topics: st.topics.values().cloned().collect(),
            remapped_ids,
            cursor: "topics-c2".into(),
            kinds_cursor: Some("kinds-c1".into()),
        };
        send_json_resp(&mut stream, 200, &resp, st.unknown_fields);
        return;
    }

    if method == "POST" && path == "/ruelle/v1/annotations/sync" {
        let req: AnnotationsSyncRequest = serde_json::from_slice(&body).unwrap();
        let delta = st.annotations_delta;
        let mut changed_for_client = Vec::new();
        for incoming in req.annotations {
            *st.annotation_pushes
                .entry(incoming.note_id.clone())
                .or_default() += 1;
            let stored = if let Some(existing) = st.annotations.get(&incoming.note_id).cloned() {
                // Concurrent edit conflict if server changed since base_updated_at!
                let base = incoming.base_updated_at.as_deref();
                if incoming.deleted_at.is_none()
                    && base.is_some()
                    && base != Some(existing.updated_at.as_str())
                    && existing.content != incoming.content
                {
                    merge_annotation_conflict(&incoming, &existing, "2026-12-07T07:30:00Z")
                } else {
                    incoming.clone()
                }
            } else {
                incoming.clone()
            };
            if delta && stored != incoming {
                changed_for_client.push(stored.clone());
            }
            st.annotations.insert(incoming.note_id.clone(), stored);
        }
        let response_annotations = if delta {
            changed_for_client
        } else {
            st.annotations.values().cloned().collect()
        };
        let resp = AnnotationsSyncResponse {
            annotations: response_annotations,
            cursor: "anns-c2".into(),
        };
        send_json_resp(&mut stream, 200, &resp, st.unknown_fields);
        return;
    }

    if method == "POST" && path == "/ruelle/v1/progress/sync" {
        let req: ProgressSyncRequest = serde_json::from_slice(&body).unwrap();
        for entry in req.entries {
            *st.progress_pushes.entry(entry.book_id.clone()).or_default() += 1;
            let replace = match st.progress.get(&entry.book_id) {
                Some(existing) => entry.updated_at > existing.updated_at,
                None => true,
            };
            if replace {
                st.progress.insert(entry.book_id.clone(), entry);
            }
        }
        let resp = ProgressSyncResponse {
            entries: st.progress.values().cloned().collect(),
            cursor: "prog-c2".into(),
        };
        send_json_resp(&mut stream, 200, &resp, st.unknown_fields);
        return;
    }

    if method == "GET" && path == "/ruelle/v1/library" {
        let resp = LibrarySyncResponse {
            books: st.books.clone(),
            cursor: "lib-c2".into(),
        };
        send_json_resp(&mut stream, 200, &resp, st.unknown_fields);
        return;
    }

    if method == "GET" && path.starts_with("/ruelle/v1/books/") && path.ends_with("/file") {
        let book_id = path
            .trim_start_matches("/ruelle/v1/books/")
            .trim_end_matches("/file")
            .to_string();
        let Some(mut bytes) = st.book_bytes.get(&book_id).cloned() else {
            send_raw(
                &mut stream,
                404,
                "application/json",
                b"{\"error\":\"not_found\"}",
            );
            return;
        };
        st.download_order.push(book_id.clone());
        if st.corrupt_download_once {
            st.corrupt_download_once = false;
            if let Some(last) = bytes.last_mut() {
                *last ^= 0xFF;
            }
        }
        if st.oversized_download {
            let mut bigger = bytes.clone();
            bigger.extend_from_slice(&[b'X'; 128]);
            send_raw(&mut stream, 200, "application/epub+zip", &bigger);
            return;
        }
        if let Some(range) = headers.get("range") {
            let start: usize = range
                .trim_start_matches("bytes=")
                .trim_end_matches('-')
                .parse()
                .unwrap_or(0);
            if start >= bytes.len() {
                send_raw_headers(
                    &mut stream,
                    416,
                    "application/json",
                    b"{\"error\":\"range\"}",
                    &[("Content-Range", &format!("bytes */{}", bytes.len()))],
                );
                return;
            }
            let slice = &bytes[start..];
            send_raw_headers(
                &mut stream,
                206,
                "application/epub+zip",
                slice,
                &[(
                    "Content-Range",
                    &format!("bytes {start}-{}/{}", bytes.len() - 1, bytes.len()),
                )],
            );
            return;
        }
        if let Some(stall) = st.stall_download_once.take() {
            drop(st);
            let half = bytes.len() / 2;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/epub+zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&bytes[..half]);
            let _ = stream.flush();
            thread::sleep(stall);
            return;
        }
        if let Some(flag) = st.cancel_file_half.clone() {
            st.cancel_file_half = None;
            drop(st);
            let half = bytes.len() / 2;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/epub+zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&bytes[..half]);
            let _ = stream.flush();
            flag.store(true, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(80));
            let _ = stream.write_all(&bytes[half..]);
            let _ = stream.flush();
            return;
        }
        if let Some(gate) = &gate {
            if gate.blocks_at("file_body") {
                let half = bytes.len() / 2;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/epub+zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&bytes[..half]);
                let _ = stream.flush();
                let _ = gate.enter("file_body");
                return;
            }
        }
        if st.truncate_first_download {
            st.truncate_first_download = false;
            let half = bytes.len() / 2;
            send_raw(&mut stream, 200, "application/epub+zip", &bytes[..half]);
            return;
        }
        send_raw(&mut stream, 200, "application/epub+zip", &bytes);
        return;
    }

    send_raw(
        &mut stream,
        404,
        "application/json",
        b"{\"error\":\"not_found\"}",
    );
}

fn send_json_resp<T: serde::Serialize>(
    stream: &mut TcpStream,
    status: u16,
    payload: &T,
    unknown_fields: bool,
) {
    let bytes = if unknown_fields {
        let mut value = serde_json::to_value(payload).unwrap();
        if let serde_json::Value::Object(map) = &mut value {
            map.insert(
                "future_top_level".into(),
                serde_json::json!({"nested": [1, 2, 3]}),
            );
            for key in ["books", "topics", "annotations", "entries", "topic_kinds"] {
                if let Some(serde_json::Value::Array(items)) = map.get_mut(key) {
                    for item in items {
                        if let serde_json::Value::Object(obj) = item {
                            obj.insert("future_item_field".into(), serde_json::json!("v2"));
                        }
                    }
                }
            }
        }
        serde_json::to_vec(&value).unwrap()
    } else {
        serde_json::to_vec(payload).unwrap()
    };
    send_raw(stream, status, "application/json", &bytes);
}

fn send_raw(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    send_raw_headers(stream, status, content_type, body, &[]);
}

fn send_raw_headers(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    extra: &[(&str, &str)],
) {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        401 => "Unauthorized",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Not Found",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[test]
fn end_to_end_nostos_sync_pairing_resume_topics_conflict_delete_progress_and_ipc() {
    let book_payload = vec![b'E'; 4096];
    let mock_state = Arc::new(Mutex::new(MockNostosState::new(book_payload.clone())));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));

    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();

    // 1. Pair start + poll -> saves token with 0600 permissions
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Libra", "ed25519:pub")
        .unwrap();
    assert_eq!(start.code, "R4K-9MT");
    assert!(!radio.is_on);

    let poll = client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Libra",
            &start.pair_id,
        )
        .unwrap();
    assert_eq!(poll.status, "approved");
    assert!(!radio.is_on);

    let mode = std::fs::metadata(paths.token_path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "bearer token must be mode 0600");

    // 2. First sync pulls library & triggers truncated book download -> fails safely
    // and guarantees radio powers off, preserving `.part` file!
    let first = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect("a failed download must not fail the whole sync");
    assert_eq!(
        first.books_downloaded, 0,
        "truncated download is not counted"
    );
    assert!(!radio.is_on, "radio MUST turn off even when sync errors");
    assert_eq!(radio.on_calls, radio.off_calls);

    let part_file = paths.books_dir.join("book-meditations.epub.part");
    assert_eq!(std::fs::metadata(&part_file).unwrap().len(), 2048);

    // 3. Second sync resumes via Range header, verifies SHA-256, and completes!
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert!(!part_file.exists());
    let final_book = paths.books_dir.join("book-meditations.epub");
    assert_eq!(std::fs::read(&final_book).unwrap(), book_payload);

    // 4. Create offline duplicate Topic ("Stoicism") with local UUID + highlight
    // referencing it, plus a brand-new offline topic ("Inner Citadel").
    // Also record older local reading progress so remote 58% sets non-blocking banner.
    let local_stoic = store.ensure_topic("Stoicism", None, None).unwrap();
    assert_eq!(local_stoic.topic_id, "nostos-topic-stoicism");

    // Simulate a second offline topic colliding with a remote topic added on Nostos:
    {
        let mut st = mock_state.lock().unwrap();
        st.topics.insert(
            "nostos-topic-citadel".into(),
            TopicDto {
                topic_id: "nostos-topic-citadel".into(),
                name: "Inner Citadel".into(),
                normalized_name: normalize_topic_name("Inner Citadel"),
                description: None,
                kind_id: None,
                kind_source: Some(TopicKindSource::Reader),
                updated_at: "2026-12-06T12:00:00Z".into(),
                deleted: false,
            },
        );
    }
    let local_citadel = store.ensure_topic("inner citadel", None, None).unwrap();
    assert_ne!(local_citadel.topic_id, "nostos-topic-citadel");

    let ann = store
        .create_annotation(NewAnnotation {
            book_id: "book-meditations".into(),
            kind: NoteKind::Note,
            selected_text: Some("retire into his own soul".into()),
            content: "Offline reflection linking [[Inner Citadel]].".into(),
            highlight_colour: HighlightColour::Sage,
            cfi_range: Some("epubcfi(/6/2!/4/4,/1:0,/1:24)".into()),
            source_anchor_kind: SourceAnchorKind::EpubCfi,
            source_anchor_value: Some("epubcfi(/6/2!/4/4,/1:0)".into()),
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec![local_citadel.topic_id.clone()],
        })
        .unwrap();

    store
        .save_progress(&StoredProgress {
            book_id: "book-meditations".into(),
            locator: "epubcfi(/6/2!/4/4)".into(),
            chapter_index: 0,
            page_index: 2,
            total_pages: 40,
            percent: 12,
            updated_at: "2026-12-06T15:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: true,

            reopen_pending: false,
        })
        .unwrap();

    // Sync via lightweight BookClosed auto-progress reason!
    let sync2 = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(sync2.topics_remapped, 1);
    assert_eq!(sync2.annotations_pushed, 1);
    assert_eq!(sync2.progress_pushed, 1);

    // Verify server received the highlight linked to the CANONICAL Nostos topic UUID!
    {
        let st = mock_state.lock().unwrap();
        let remote_ann = st.annotations.get(&ann.note_id).expect("pushed to nostos");
        assert!(remote_ann
            .topic_ids
            .contains(&"nostos-topic-citadel".to_string()));
        assert!(!remote_ann.topic_ids.contains(&local_citadel.topic_id));
    }

    // Verify automatic progress sync recorded Nostos's newer 58% as non-blocking remote banner!
    let prog = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(prog.percent, 12);
    assert_eq!(prog.remote_percent, Some(58));
    assert!(!prog.dirty);

    // 5. Concurrent lossless conflict edit: Nostos edits note while Ruelle also edits offline!
    {
        let mut st = mock_state.lock().unwrap();
        let server_ann = st.annotations.get_mut(&ann.note_id).unwrap();
        server_ann.content = "Edited on Nostos web app.".into();
        server_ann.topic_ids.push("nostos-topic-stoicism".into());
        server_ann.updated_at = "2026-12-07T07:15:00Z".into();
    }
    store
        .update_annotation_note(&ann.note_id, "Edited offline on Kobo.")
        .unwrap();

    client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    let merged = store.get_annotation(&ann.note_id).unwrap().unwrap();
    assert!(merged.content.contains("Edited on Nostos web app."));
    assert!(merged.content.contains("Edited offline on Kobo."));
    assert!(merged
        .topic_ids
        .contains(&"nostos-topic-stoicism".to_string()));
    assert!(merged
        .topic_ids
        .contains(&"nostos-topic-citadel".to_string()));

    // 6. Soft-delete tombstone propagation
    store.soft_delete_annotation(&ann.note_id).unwrap();
    client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    {
        let st = mock_state.lock().unwrap();
        assert!(st
            .annotations
            .get(&ann.note_id)
            .unwrap()
            .deleted_at
            .is_some());
    }

    // 7. Unix domain socket IPC test (ruelle-shell -> ruelled)
    let sock_path = dir.path().join("ruelled.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let client_paths = paths.clone();
    let sock_clone = sock_path.clone();
    let server_thread = thread::spawn(move || {
        let mut store = RuelleStore::open(client_paths.db_path()).unwrap();
        let client = SyncClient::new(client_paths.clone());
        let mut radio = CountingRadio::default();
        serve_one(&listener, &client, &mut radio, &mut store, &client_paths).unwrap();
    });
    let ipc_resp = send_request(
        &sock_clone,
        &DaemonRequest::SyncNow {
            reason: SyncReason::BookClosed,
        },
    )
    .unwrap();
    server_thread.join().unwrap();
    match ipc_resp {
        DaemonResponse::Ok { sync: Some(_), .. } => {}
        other => panic!("unexpected ipc response: {other:?}"),
    }

    assert_eq!(radio.on_calls, radio.off_calls);
    assert!(!radio.is_on);
}

/// Regression: the very first sync on a fresh device must not fail with
/// "FOREIGN KEY constraint failed" when Nostos already holds highlights.
/// Annotations reference `books(id)` and `topics(topic_id)`, so the catalog
/// has to land first and unknown books/topics/kinds must be tolerated.
#[test]
fn first_sync_with_existing_remote_highlights_does_not_violate_foreign_keys() {
    let book_payload = vec![b'E'; 1024];
    let mut state = MockNostosState::new(book_payload.clone());
    state.truncate_first_download = false;
    let ann = |note_id: &str, book_id: &str, topic_ids: Vec<String>| AnnotationDto {
        note_id: note_id.into(),
        book_id: book_id.into(),
        kind: NoteKind::Note,
        selected_text: Some("the universe is change".into()),
        content: String::new(),
        highlight_colour: Some(HighlightColour::Sage),
        cfi_range: None,
        source_anchor_kind: SourceAnchorKind::EpubCfi,
        source_anchor_value: None,
        context_before: None,
        context_after: None,
        passage_title: None,
        passage_end: None,
        topic_ids,
        created_at: "2026-12-05T10:00:00Z".into(),
        updated_at: "2026-12-05T10:00:00Z".into(),
        base_updated_at: None,
        deleted_at: None,
    };
    state.annotations.insert(
        "n-known".into(),
        ann(
            "n-known",
            "book-meditations",
            vec!["nostos-topic-stoicism".into(), "topic-not-on-device".into()],
        ),
    );
    state.annotations.insert(
        "n-orphan".into(),
        ann("n-orphan", "book-not-in-library", vec![]),
    );
    // A topic whose kind this device has never seen.
    state.topics.insert(
        "nostos-topic-odd-kind".into(),
        TopicDto {
            topic_id: "nostos-topic-odd-kind".into(),
            name: "Odd Kind".into(),
            normalized_name: normalize_topic_name("Odd Kind"),
            description: None,
            kind_id: Some("kind-unknown-to-device".into()),
            kind_source: Some(TopicKindSource::Reader),
            updated_at: "2026-12-06T10:00:00Z".into(),
            deleted: false,
        },
    );
    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));

    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();

    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect("first sync must succeed");
    assert_eq!(summary.annotations_pulled, 1);
    assert_eq!(summary.books_downloaded, 1);
    assert!(!radio.is_on);

    let known = store.get_annotation("n-known").unwrap().unwrap();
    assert_eq!(known.topic_ids, vec!["nostos-topic-stoicism".to_string()]);
    assert!(store.get_annotation("n-orphan").unwrap().is_none());
    let odd = store.get_topic("nostos-topic-odd-kind").unwrap().unwrap();
    assert_eq!(odd.kind_id, None);
}

/// A Kobo removed in Nostos gets 401 on every call; the user must see what
/// to do, not a raw "status code 401".
#[test]
fn revoked_device_reports_pair_again_instead_of_http_401() {
    let mut state = MockNostosState::new(vec![b'E'; 64]);
    state.truncate_first_download = false;
    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));
    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();

    mock_state.lock().unwrap().expected_token = "revoked".into();
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("revoked token must fail");
    assert!(
        matches!(err, ruelled::sync::SyncError::Unauthorized),
        "{err}"
    );
    assert!(err.to_string().contains("pair it again"), "{err}");
    assert!(!radio.is_on);
}

/// A book deleted in Nostos: the copy Ruelle downloaded is removed, so a
/// later reindex cannot bring it back as a sideloaded book.
#[test]
fn book_deleted_in_nostos_removes_its_download() {
    let mut state = MockNostosState::new(vec![b'E'; 1024]);
    state.truncate_first_download = false;
    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));
    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();
    // A file the reader copied in by USB must survive.
    std::fs::create_dir_all(&paths.books_dir).unwrap();
    let mine = paths.books_dir.join("my-own.epub");
    std::fs::write(&mine, b"not touched").unwrap();

    client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    let file = store
        .get_book("book-meditations")
        .unwrap()
        .unwrap()
        .file_path
        .expect("downloaded");
    assert!(std::path::Path::new(&file).exists());

    mock_state.lock().unwrap().books[0].deleted = true;
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert!(!std::path::Path::new(&file).exists());
    let row = store.get_book("book-meditations").unwrap().unwrap();
    assert!(row.deleted && row.file_path.is_none());
    assert!(mine.exists());
}

#[test]
fn sync_reports_each_fixed_step_through_progress_ipc() {
    let book_payload = vec![b'E'; 2048];
    let mut state = MockNostosState::new(book_payload.clone());
    state.truncate_first_download = false;
    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));
    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    mock_state.lock().unwrap().progress_probe = Some(client.progress_handle());
    let mut radio = CountingRadio {
        progress: Some(client.progress_handle()),
        ..Default::default()
    };
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();

    radio.power_progress.clear();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.steps.len(), 7);
    let observed = mock_state.lock().unwrap().observed_progress.clone();
    let progress_at = |path: &str| {
        observed
            .iter()
            .find(|(p, _)| p == path)
            .unwrap_or_else(|| panic!("missing request {path}: {observed:?}"))
            .1
            .clone()
    };
    assert_eq!(progress_at("/ruelle/v1/library"), Some("library".into()));
    assert_eq!(progress_at("/ruelle/v1/topics/sync"), Some("topics".into()));
    assert_eq!(
        progress_at("/ruelle/v1/annotations/sync"),
        Some("notes".into())
    );
    assert_eq!(
        progress_at("/ruelle/v1/progress/sync"),
        Some("progress".into())
    );
    assert_eq!(
        progress_at("/ruelle/v1/books/book-meditations/file"),
        Some("books 1 of 1".into())
    );
    assert_eq!(
        radio.power_progress,
        vec![
            (true, Some("wifi".to_string())),
            (false, Some("wifi_off".to_string())),
        ]
    );

    // Nostos sends the same list again; nothing in it is new.
    assert_eq!(summary.books_updated, 1);
    let again = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!((again.books_updated, again.topics_pulled), (0, 0));
}

#[test]
fn removed_books_stay_off_after_all_books_sync_until_downloaded_again() {
    let p_epub = vec![b'E'; 512];
    let p_pdf = vec![b'P'; 512];
    let p_other = vec![b'O'; 512];
    let mut state = MockNostosState::new(p_epub.clone());
    state.truncate_first_download = false;
    state.books = vec![
        make_library_book_in_work(
            "w-a-epub",
            "Work A",
            "epub",
            &p_epub,
            "unread",
            vec![],
            "2026-12-05T10:00:00Z",
            Some("w-a"),
            true,
        ),
        make_library_book_in_work(
            "w-a-pdf",
            "Work A",
            "pdf",
            &p_pdf,
            "unread",
            vec![],
            "2026-12-04T10:00:00Z",
            Some("w-a"),
            true,
        ),
        make_library_book_in_work(
            "w-b-epub",
            "Work B",
            "epub",
            &p_other,
            "unread",
            vec![],
            "2026-12-03T10:00:00Z",
            Some("w-b"),
            true,
        ),
    ];
    state.book_bytes.clear();
    state.book_bytes.insert("w-a-epub".into(), p_epub);
    state.book_bytes.insert("w-a-pdf".into(), p_pdf);
    state.book_bytes.insert("w-b-epub".into(), p_other);
    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));
    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();

    let first = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(first.books_downloaded, 2, "one preferred edition per work");
    assert!(paths.books_dir.join("w-a-epub.epub").exists());
    assert!(paths.books_dir.join("w-b-epub.epub").exists());
    assert!(!paths.books_dir.join("w-a-pdf.pdf").exists());

    // Remove Work A on the device, as Storage does.
    let epub_path = store
        .get_book("w-a-epub")
        .unwrap()
        .unwrap()
        .file_path
        .unwrap();
    std::fs::remove_file(&epub_path).unwrap();
    store.clear_book_file("w-a-epub").unwrap();
    store
        .set_book_removed_from_device("w-a-epub", true)
        .unwrap();
    assert!(store.is_book_removed_from_device("w-a-pdf").unwrap());

    let order_before = mock_state.lock().unwrap().download_order.len();
    let second = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(second.books_downloaded, 0);
    assert_eq!(
        mock_state.lock().unwrap().download_order.len(),
        order_before,
        "no edition of the removed work is requested"
    );
    assert!(!paths.books_dir.join("w-a-epub.epub").exists());
    assert!(!paths.books_dir.join("w-a-pdf.pdf").exists());

    // Downloading another edition from the book menu clears the work mark.
    let saved = client.download_book(&mut radio, &store, "w-a-pdf").unwrap();
    assert!(saved.exists());
    assert!(!store.is_book_removed_from_device("w-a-pdf").unwrap());
    assert!(!store.is_book_removed_from_device("w-a-epub").unwrap());
}

fn make_library_book(
    id: &str,
    title: &str,
    payload: &[u8],
    reading_status: &str,
    shelf_tags: Vec<&str>,
    updated_at: &str,
) -> LibraryBookDto {
    make_library_book_in_work(
        id,
        title,
        "epub",
        payload,
        reading_status,
        shelf_tags,
        updated_at,
        None,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn make_library_book_in_work(
    id: &str,
    title: &str,
    format: &str,
    payload: &[u8],
    reading_status: &str,
    shelf_tags: Vec<&str>,
    updated_at: &str,
    work_id: Option<&str>,
    has_file: bool,
) -> LibraryBookDto {
    let mut hasher = Sha256::new();
    hasher.update(payload);
    let sha = format!("{:x}", hasher.finalize());
    LibraryBookDto {
        book_id: id.into(),
        title: title.into(),
        author: "Author".into(),
        format: format.into(),
        file_sha256: sha,
        file_size: payload.len() as u64,
        cover_sha256: None,
        shelf_tags: shelf_tags.into_iter().map(str::to_string).collect(),
        reading_status: reading_status.into(),
        updated_at: updated_at.into(),
        deleted: false,
        work_id: work_id.map(str::to_string),
        has_file,
    }
}

#[test]
fn download_policy_all_downloads_newest_first_and_reading_only_filters() {
    let p1 = vec![b'A'; 512];
    let p2 = vec![b'B'; 512];
    let p3 = vec![b'C'; 512];
    let mut state = MockNostosState::new(p1.clone());
    state.truncate_first_download = false;
    state.books = vec![
        make_library_book(
            "b-old-unread",
            "Old Unread",
            &p1,
            "unread",
            vec![],
            "2026-10-01T10:00:00Z",
        ),
        make_library_book(
            "b-newest-unread",
            "Newest Unread",
            &p2,
            "unread",
            vec![],
            "2026-12-10T10:00:00Z",
        ),
        make_library_book(
            "b-mid-reading",
            "Mid Reading",
            &p3,
            "reading",
            vec![],
            "2026-11-15T10:00:00Z",
        ),
    ];
    state.book_bytes.clear();
    state.book_bytes.insert("b-old-unread".into(), p1);
    state.book_bytes.insert("b-newest-unread".into(), p2);
    state.book_bytes.insert("b-mid-reading".into(), p3);

    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));

    // 1. Default policy (All) downloads all 3 books newest-first.
    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(&mut radio, &store, &server_url, "Kobo", &start.pair_id)
        .unwrap();

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 3);
    assert_eq!(summary.books_skipped_space, 0);
    assert!(!summary.cancelled);
    assert_eq!(
        mock_state.lock().unwrap().download_order,
        vec![
            "b-newest-unread".to_string(),
            "b-mid-reading".to_string(),
            "b-old-unread".to_string(),
        ]
    );

    // 2. ReadingOnly policy downloads only reading / "kobo"-tagged books.
    mock_state.lock().unwrap().download_order.clear();
    let dir2 = tempdir().unwrap();
    let paths2 = DaemonPaths {
        data_dir: dir2.path().join("data"),
        books_dir: dir2.path().join("books"),
    };
    let store2 = RuelleStore::open(paths2.db_path()).unwrap();
    store2.set_kv("download_policy", "reading").unwrap();
    let client2 = SyncClient::new(paths2.clone());
    let start2 = client2
        .start_pair(&mut radio, &server_url, "Kobo2", "ed25519:pub")
        .unwrap();
    client2
        .poll_pair(&mut radio, &store2, &server_url, "Kobo2", &start2.pair_id)
        .unwrap();

    let summary2 = client2
        .sync_all(&mut radio, &store2, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary2.books_downloaded, 1);
    assert_eq!(
        mock_state.lock().unwrap().download_order,
        vec!["b-mid-reading".to_string()]
    );
    assert!(store2
        .get_book("b-mid-reading")
        .unwrap()
        .unwrap()
        .file_path
        .is_some());
    assert!(store2
        .get_book("b-newest-unread")
        .unwrap()
        .unwrap()
        .file_path
        .is_none());
}

struct SequenceDiskSpace {
    values: Mutex<Vec<u64>>,
}

impl ruelled::sync::DiskSpace for SequenceDiskSpace {
    fn free_bytes(&self, _path: &std::path::Path) -> Option<u64> {
        let mut g = self.values.lock().unwrap();
        if g.len() > 1 {
            Some(g.remove(0))
        } else {
            g.first().copied()
        }
    }
}

#[test]
fn sync_stops_before_dropping_below_500mb_reserve_and_reports_skipped() {
    use ruelled::sync::MIN_FREE_SPACE_BYTES;

    let p1 = vec![b'1'; 2000];
    let p2 = vec![b'2'; 2000];
    let p3 = vec![b'3'; 2000];
    let mut state = MockNostosState::new(p1.clone());
    state.truncate_first_download = false;
    state.books = vec![
        make_library_book(
            "b-1",
            "Newest",
            &p1,
            "unread",
            vec![],
            "2026-12-03T10:00:00Z",
        ),
        make_library_book(
            "b-2",
            "Middle",
            &p2,
            "unread",
            vec![],
            "2026-12-02T10:00:00Z",
        ),
        make_library_book(
            "b-3",
            "Oldest",
            &p3,
            "unread",
            vec![],
            "2026-12-01T10:00:00Z",
        ),
    ];
    state.book_bytes.clear();
    state.book_bytes.insert("b-1".into(), p1);
    state.book_bytes.insert("b-2".into(), p2);
    state.book_bytes.insert("b-3".into(), p3);

    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));

    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(&mut radio, &store, &server_url, "Kobo", &start.pair_id)
        .unwrap();

    // First book fits above the 500 MB reserve; second book would dip below reserve.
    let disk = SequenceDiskSpace {
        values: Mutex::new(vec![
            MIN_FREE_SPACE_BYTES + 2500,
            MIN_FREE_SPACE_BYTES + 500,
        ]),
    };

    let summary = client
        .sync_all_with_disk(&mut radio, &store, SyncReason::Manual, &disk)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_eq!(summary.books_skipped_space, 2);
    assert_eq!(
        summary.low_space_notice.as_deref(),
        Some("2 books not downloaded: not enough space")
    );
    assert!(paths.books_dir.join("b-1.epub").exists());
    assert!(!paths.books_dir.join("b-2.epub").exists());
    assert!(!paths.books_dir.join("b-3.epub").exists());
    assert!(!radio.is_on);
}

struct CancelAfterFirstDisk {
    calls: Mutex<usize>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl ruelled::sync::DiskSpace for CancelAfterFirstDisk {
    fn free_bytes(&self, _path: &std::path::Path) -> Option<u64> {
        let mut c = self.calls.lock().unwrap();
        *c += 1;
        if *c == 2 {
            // Simulate user tapping "Cancel sync" right after the first book finishes.
            self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Some(ruelled::sync::MIN_FREE_SPACE_BYTES + 10_000_000)
    }
}

#[test]
fn cancel_sync_stops_mid_batch_and_keeps_finished_files() {
    let p1 = vec![b'X'; 1024];
    let p2 = vec![b'Y'; 1024];
    let p3 = vec![b'Z'; 1024];
    let mut state = MockNostosState::new(p1.clone());
    state.truncate_first_download = false;
    state.books = vec![
        make_library_book(
            "b-1",
            "First",
            &p1,
            "unread",
            vec![],
            "2026-12-03T10:00:00Z",
        ),
        make_library_book(
            "b-2",
            "Second",
            &p2,
            "unread",
            vec![],
            "2026-12-02T10:00:00Z",
        ),
        make_library_book(
            "b-3",
            "Third",
            &p3,
            "unread",
            vec![],
            "2026-12-01T10:00:00Z",
        ),
    ];
    state.book_bytes.clear();
    state.book_bytes.insert("b-1".into(), p1.clone());
    state.book_bytes.insert("b-2".into(), p2);
    state.book_bytes.insert("b-3".into(), p3);

    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));

    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(&mut radio, &store, &server_url, "Kobo", &start.pair_id)
        .unwrap();

    let disk = CancelAfterFirstDisk {
        calls: Mutex::new(0),
        cancel: client.cancel_handle(),
    };

    let summary = client
        .sync_all_with_disk(&mut radio, &store, SyncReason::Manual, &disk)
        .unwrap();
    assert!(summary.cancelled, "sync must report cancelled");
    assert_eq!(summary.books_downloaded, 1);
    assert_eq!(
        std::fs::read(paths.books_dir.join("b-1.epub")).unwrap(),
        p1,
        "finished file must be kept on disk after cancel"
    );
    assert!(!paths.books_dir.join("b-2.epub").exists());
    assert!(!paths.books_dir.join("b-3.epub").exists());
    assert!(!radio.is_on);
}

#[test]
fn reading_status_set_on_kobo_reaches_nostos_and_nostos_changes_come_back() {
    let mut state = MockNostosState::new(vec![b'E'; 1024]);
    state.truncate_first_download = false;
    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));
    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();
    client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    let id = "book-meditations";
    let status = |store: &RuelleStore| store.get_book(id).unwrap().unwrap().reading_status;
    assert_eq!(status(&store), "reading");

    // Finished on the Kobo: Nostos gets "finished" at 100 %, even though the
    // library feed (read first in the same sync) still says "reading".
    store
        .set_reading_status(id, "finished", "2026-12-12T10:00:00Z")
        .unwrap();
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    {
        let st = mock_state.lock().unwrap();
        let pushed = &st.progress[id];
        assert_eq!(pushed.reading_status.as_deref(), Some("finished"));
        assert_eq!(pushed.percent, 100.0);
    }
    assert_eq!(status(&store), "finished");

    // Back to Reading: below 100 %, which Nostos would count as finished.
    store
        .set_reading_status(id, "reading", "2026-12-12T11:00:00Z")
        .unwrap();
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    {
        let st = mock_state.lock().unwrap();
        let pushed = &st.progress[id];
        assert_eq!(pushed.reading_status.as_deref(), Some("reading"));
        assert!(pushed.percent < 100.0);
    }

    // Not started on the Kobo: the place goes back to the start.
    store
        .set_reading_status(id, "unread", "2026-12-12T12:00:00Z")
        .unwrap();
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    {
        let st = mock_state.lock().unwrap();
        let pushed = &st.progress[id];
        assert_eq!(pushed.reading_status.as_deref(), Some("unread"));
        assert_eq!(pushed.percent, 0.0);
    }

    // Marked finished in Nostos (no new change time): a manual sync reads
    // the whole catalog and picks it up.
    mock_state.lock().unwrap().books[0].reading_status = "finished".into();
    client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(status(&store), "finished");
}

#[test]
fn automatic_downloads_use_one_preferred_edition_per_work_and_keep_existing_files() {
    let p_a_pdf = vec![b'A'; 512];
    let p_a_epub = vec![b'B'; 512];
    let p_b_pdf = vec![b'C'; 512];
    let p_b_epub = vec![b'D'; 512];
    let p_c_paper = vec![b'E'; 512];
    let p_d_pdf = vec![b'F'; 512];

    let mut state = MockNostosState::new(p_a_pdf.clone());
    state.truncate_first_download = false;
    state.books = vec![
        make_library_book_in_work(
            "w-a-pdf",
            "Work A",
            "pdf",
            &p_a_pdf,
            "unread",
            vec![],
            "2026-12-05T10:00:00Z",
            Some("w-a"),
            true,
        ),
        make_library_book_in_work(
            "w-a-epub",
            "Work A",
            "epub",
            &p_a_epub,
            "unread",
            vec![],
            "2026-12-04T10:00:00Z",
            Some("w-a"),
            true,
        ),
        make_library_book_in_work(
            "w-b-pdf",
            "Work B",
            "pdf",
            &p_b_pdf,
            "reading",
            vec![],
            "2026-12-06T10:00:00Z",
            Some("w-b"),
            true,
        ),
        make_library_book_in_work(
            "w-b-epub",
            "Work B",
            "epub",
            &p_b_epub,
            "unread",
            vec![],
            "2026-12-03T10:00:00Z",
            Some("w-b"),
            true,
        ),
        make_library_book_in_work(
            "w-c-paper",
            "Work C",
            "pdf",
            &p_c_paper,
            "unread",
            vec![],
            "2026-12-02T10:00:00Z",
            Some("w-c"),
            false,
        ),
        make_library_book_in_work(
            "w-d-pdf",
            "Work D",
            "pdf",
            &p_d_pdf,
            "unread",
            vec![],
            "2026-12-01T10:00:00Z",
            Some("w-d"),
            true,
        ),
    ];
    state.book_bytes.clear();
    state.book_bytes.insert("w-a-pdf".into(), p_a_pdf);
    state.book_bytes.insert("w-a-epub".into(), p_a_epub);
    state.book_bytes.insert("w-b-pdf".into(), p_b_pdf);
    state.book_bytes.insert("w-b-epub".into(), p_b_epub);
    state.book_bytes.insert("w-c-paper".into(), p_c_paper);
    state.book_bytes.insert("w-d-pdf".into(), p_d_pdf);

    let mock_state = Arc::new(Mutex::new(state));
    let server_url = spawn_mock_nostos(Arc::clone(&mock_state));

    let dir = tempdir().unwrap();
    let paths = DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    };
    std::fs::create_dir_all(&paths.books_dir).unwrap();
    let existing_file = paths.books_dir.join("w-b-pdf.pdf");
    std::fs::write(&existing_file, b"already on kobo").unwrap();

    let store = RuelleStore::open(paths.db_path()).unwrap();
    store
        .upsert_book(&StoredBook {
            id: "w-b-pdf".into(),
            title: "Work B".into(),
            author: "Author".into(),
            format: "pdf".into(),
            file_path: Some(existing_file.to_string_lossy().into_owned()),
            file_sha256: "sha-old".into(),
            file_size: 16,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-02T10:00:00Z".into(),
            deleted: false,
            work_id: Some("w-b".into()),
            has_file: true,
        })
        .unwrap();
    store
        .save_progress(&StoredProgress {
            book_id: "w-b-pdf".into(),
            locator: "pdf:5".into(),
            chapter_index: 0,
            page_index: 4,
            total_pages: 10,
            percent: 50,
            updated_at: "2026-12-02T10:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: false,

            reopen_pending: false,
        })
        .unwrap();
    store
        .create_annotation(NewAnnotation {
            book_id: "w-b-pdf".into(),
            kind: NoteKind::Note,
            selected_text: Some("kept note".into()),
            content: "keep me".into(),
            highlight_colour: HighlightColour::Sage,
            cfi_range: None,
            source_anchor_kind: SourceAnchorKind::PdfPage,
            source_anchor_value: Some("5".into()),
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec![],
        })
        .unwrap();

    let client = SyncClient::new(paths.clone());
    let mut radio = CountingRadio::default();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 2);
    let order = mock_state.lock().unwrap().download_order.clone();
    assert_eq!(order.len(), 2, "{order:?}");
    assert!(order.contains(&"w-a-epub".to_string()), "{order:?}");
    assert!(order.contains(&"w-d-pdf".to_string()), "{order:?}");
    assert!(!order.contains(&"w-a-pdf".to_string()), "{order:?}");
    assert!(!order.contains(&"w-b-pdf".to_string()), "{order:?}");
    assert!(!order.contains(&"w-b-epub".to_string()), "{order:?}");
    assert!(!order.contains(&"w-c-paper".to_string()), "{order:?}");

    assert!(paths.books_dir.join("w-a-epub.epub").exists());
    assert!(!paths.books_dir.join("w-a-pdf.pdf").exists());
    assert!(!paths.books_dir.join("w-b-epub.epub").exists());
    assert!(!paths.books_dir.join("w-c-paper.pdf").exists());
    assert!(paths.books_dir.join("w-d-pdf.pdf").exists());
    assert_eq!(std::fs::read(&existing_file).unwrap(), b"already on kobo");

    let kept_book = store.get_book("w-b-pdf").unwrap().unwrap();
    assert_eq!(
        kept_book.file_path.as_deref(),
        Some(existing_file.to_string_lossy().as_ref())
    );
    assert_eq!(kept_book.work_id.as_deref(), Some("w-b"));
    let kept_progress = store.get_progress("w-b-pdf").unwrap().unwrap();
    assert_eq!(kept_progress.percent, 50);
    assert_eq!(kept_progress.locator, "pdf:5");
    assert_eq!(store.list_annotations_for_book("w-b-pdf").unwrap().len(), 1);

    let synced_a = store.get_book("w-a-epub").unwrap().unwrap();
    assert_eq!(synced_a.work_id.as_deref(), Some("w-a"));
    assert!(synced_a.has_file);
    let paper = store.get_book("w-c-paper").unwrap().unwrap();
    assert!(!paper.has_file);
    assert!(paper.file_path.is_none());
}

// ---- Failure resilience suite ----

const MOCK_TOKEN: &str = "nostos-secret-bearer-token";

fn fast_config() -> SyncConfig {
    SyncConfig {
        connect_timeout: Duration::from_millis(800),
        read_timeout: Duration::from_millis(800),
        write_timeout: Duration::from_millis(800),
        retry_pauses: vec![Duration::from_millis(20), Duration::from_millis(20)],
    }
}

fn fast_client(paths: &DaemonPaths) -> SyncClient {
    SyncClient::with_config(paths.clone(), fast_config())
}

fn env_paths(dir: &tempfile::TempDir) -> DaemonPaths {
    DaemonPaths {
        data_dir: dir.path().join("data"),
        books_dir: dir.path().join("books"),
    }
}

fn pair_fast(
    client: &SyncClient,
    radio: &mut CountingRadio,
    store: &RuelleStore,
    server_url: &str,
) {
    let start = client
        .start_pair(radio, server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(radio, store, server_url, "Kobo Clara", &start.pair_id)
        .unwrap();
    radio.on_calls = 0;
    radio.off_calls = 0;
}

fn seed_offline_work(store: &RuelleStore, book_id: &str) -> String {
    if store.get_book(book_id).unwrap().is_none() {
        store
            .upsert_book(&StoredBook {
                id: book_id.into(),
                title: "Meditations".into(),
                author: "Marcus Aurelius".into(),
                format: "epub".into(),
                file_path: None,
                file_sha256: String::new(),
                file_size: 0,
                cover_sha256: None,
                shelf_tags: vec!["kobo".into()],
                reading_status: "reading".into(),
                updated_at: "2026-12-18T10:00:00Z".into(),
                deleted: false,
                work_id: None,
                has_file: true,
            })
            .unwrap();
    }
    store
        .save_progress(&StoredProgress {
            book_id: book_id.into(),
            locator: "epubcfi(/6/8!/4/2)".into(),
            chapter_index: 1,
            page_index: 4,
            total_pages: 40,
            percent: 37,
            updated_at: "2026-12-18T12:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: true,

            reopen_pending: false,
        })
        .unwrap();
    store
        .create_annotation(NewAnnotation {
            book_id: book_id.into(),
            kind: NoteKind::Note,
            selected_text: Some("retire into his own soul".into()),
            content: "Offline note written on Kobo.".into(),
            highlight_colour: HighlightColour::Sage,
            cfi_range: Some("epubcfi(/6/2!/4/4,/1:0,/1:24)".into()),
            source_anchor_kind: SourceAnchorKind::EpubCfi,
            source_anchor_value: Some("epubcfi(/6/2!/4/4,/1:0)".into()),
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec![],
        })
        .unwrap()
        .note_id
}

fn assert_offline_work_kept(store: &RuelleStore, note_id: &str, book_id: &str) {
    let ann = store
        .get_annotation(note_id)
        .unwrap()
        .expect("offline highlight must survive");
    assert_eq!(ann.content, "Offline note written on Kobo.");
    let prog = store
        .get_progress(book_id)
        .unwrap()
        .expect("offline reading place must survive");
    assert_eq!(prog.percent, 37);
    assert_eq!(prog.locator, "epubcfi(/6/8!/4/2)");
}

fn assert_radio_off(radio: &CountingRadio) {
    assert!(!radio.is_on, "radio must be off after every sync");
    assert_eq!(radio.on_calls, radio.off_calls);
}

fn assert_short_error(message: &str) {
    assert!(!message.trim().is_empty(), "error must say something");
    assert!(
        message.len() <= 96 && !message.contains('\n'),
        "error must be short and true: {message:?}"
    );
}

fn assert_no_half_book(paths: &DaemonPaths, store: &RuelleStore, book_id: &str) {
    let final_path = paths.books_dir.join(format!("{book_id}.epub"));
    assert!(!final_path.exists(), "no finished book may exist yet");
    let row = store.get_book(book_id).unwrap().unwrap();
    assert!(
        row.file_path.is_none(),
        "a half download must never be stored as a book: {:?}",
        row.file_path
    );
    ruelled::usb::reindex_books_dir(store, &paths.books_dir).unwrap();
    assert!(store.list_book_files().unwrap().iter().all(|b| !b
        .file_path
        .as_deref()
        .unwrap_or("")
        .ends_with(".part")));
}

fn assert_synced_once(state: &Arc<Mutex<MockNostosState>>, note_id: &str, book_id: &str) {
    let st = state.lock().unwrap();
    let ann = st
        .annotations
        .get(note_id)
        .expect("highlight reached Nostos");
    assert_eq!(ann.content, "Offline note written on Kobo.");
    assert_eq!(
        st.annotation_pushes.get(note_id).copied().unwrap_or(0),
        1,
        "highlight must be sent once"
    );
    assert!(
        st.progress_pushes.get(book_id).copied().unwrap_or(0) <= 1,
        "reading place must be sent once"
    );
}

#[test]
fn connection_refused_and_dns_failure_report_short_errors_keep_work_and_recover() {
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    let note_id = seed_offline_work(&store, "book-meditations");
    client.save_token(MOCK_TOKEN).unwrap();
    store.set_kv("paired", "1").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let refused_url = format!("http://{addr}");
    drop(listener);
    store.set_kv("server_url", &refused_url).unwrap();
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("connection refused must fail the sync");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(
        msg.contains("refused") || msg.contains("reach") || msg.contains("connect"),
        "{msg}"
    );
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");
    assert_eq!(store.dirty_annotations().unwrap().len(), 1);
    assert_eq!(store.dirty_progress().unwrap().len(), 1);

    store
        .set_kv("server_url", "http://ruelle-no-such-host.invalid")
        .unwrap();
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("DNS failure must fail the sync");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(
        msg.contains("find") || msg.contains("Nostos") || msg.contains("reach"),
        "{msg}"
    );
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");

    let payload = vec![b'E'; 4096];
    let state = Arc::new(Mutex::new(MockNostosState::new(payload.clone())));
    state.lock().unwrap().truncate_first_download = false;
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    store.set_kv("server_url", &server_url).unwrap();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_eq!(summary.annotations_pushed, 1);
    assert_eq!(summary.progress_pushed, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );
    let again = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(again.annotations_pushed, 0);
    assert_eq!(again.progress_pushed, 0);
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );
}

#[test]
fn captive_portal_garbage_and_tls_errors_are_short_and_never_lose_work() {
    let payload = vec![b'C'; 2048];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    state.lock().unwrap().html_responses = true;
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("HTML instead of JSON must fail");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(msg.contains("unexpected answer"), "{msg}");
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");

    state.lock().unwrap().html_responses = false;
    state.lock().unwrap().push_fault("library", Fault::Garbage);
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("garbage JSON must fail");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert_eq!(msg, "Nostos sent an unexpected answer");
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");

    // A plain TCP server that closes during the TLS handshake proves a TLS
    // failure is reported briefly and leaves everything untouched.
    let tls_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let tls_addr = tls_listener.local_addr().unwrap();
    let tls_thread = thread::spawn(move || {
        if let Ok((stream, _)) = tls_listener.accept() {
            drop(stream);
        }
    });
    store
        .set_kv("server_url", &format!("https://{tls_addr}"))
        .unwrap();
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("TLS failure must fail the sync");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(
        msg.contains("secure")
            || msg.contains("connect")
            || msg.contains("timed out")
            || msg.contains("failed"),
        "{msg}"
    );
    let _ = tls_thread.join();
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");

    store.set_kv("server_url", &server_url).unwrap();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_synced_once(&state, &note_id, "book-meditations");
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
}

#[test]
fn timeout_mid_download_keeps_partial_file_and_resumes_on_next_sync() {
    let payload = vec![b'T'; 4096];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    initial.stall_download_once = Some(Duration::from_millis(300));
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let mut config = fast_config();
    config.read_timeout = Duration::from_millis(120);
    let client = SyncClient::with_config(paths.clone(), config);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 0);
    assert_eq!(summary.books_failed, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");
    let part = paths.books_dir.join("book-meditations.epub.part");
    let part_len = std::fs::metadata(&part).unwrap().len();
    assert!(
        part_len > 0 && part_len < payload.len() as u64,
        "partial download should stay for resume, got {part_len}"
    );
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );

    let next = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(next.books_downloaded, 1);
    assert!(!part.exists());
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_synced_once(&state, &note_id, "book-meditations");
}

#[test]
fn truncated_oversized_checksum_and_size_failures_never_install_and_recover() {
    let payload = vec![b'R'; 4096];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = true;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    // Truncated body: partial file stays for resume, no book is shown.
    let first = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(first.books_downloaded, 0);
    assert_eq!(first.books_failed, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");
    assert_eq!(
        std::fs::metadata(paths.books_dir.join("book-meditations.epub.part"))
            .unwrap()
            .len(),
        2048
    );
    let second = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(second.books_downloaded, 1);
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
    assert_synced_once(&state, &note_id, "book-meditations");

    // Oversized body: rejected and removed, then a clean download succeeds.
    let file_path = paths.books_dir.join("book-meditations.epub");
    std::fs::remove_file(&file_path).unwrap();
    store.clear_book_file("book-meditations").unwrap();
    state.lock().unwrap().oversized_download = true;
    let err = client
        .download_book(&mut radio, &store, "book-meditations")
        .expect_err("oversized download must be refused");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(msg.contains("larger than expected"), "{msg}");
    assert_radio_off(&radio);
    assert_no_half_book(&paths, &store, "book-meditations");
    state.lock().unwrap().oversized_download = false;
    client
        .download_book(&mut radio, &store, "book-meditations")
        .unwrap();
    assert_eq!(std::fs::read(&file_path).unwrap(), payload);

    // Wrong checksum: removed, then the next sync repairs the book.
    std::fs::remove_file(&file_path).unwrap();
    store.clear_book_file("book-meditations").unwrap();
    state.lock().unwrap().corrupt_download_once = true;
    let err = client
        .download_book(&mut radio, &store, "book-meditations")
        .expect_err("bad checksum must be refused");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(msg.contains("sha256 mismatch"), "{msg}");
    assert_radio_off(&radio);
    assert!(!file_path.exists());
    assert!(!paths.books_dir.join("book-meditations.epub.part").exists());
    client
        .download_book(&mut radio, &store, "book-meditations")
        .unwrap();
    assert_eq!(std::fs::read(&file_path).unwrap(), payload);

    // Metadata size larger than the real body: truncated, then fixed and the
    // kept partial file is verified and renamed without another download.
    std::fs::remove_file(&file_path).unwrap();
    store.clear_book_file("book-meditations").unwrap();
    let mut wrong = store.get_book("book-meditations").unwrap().unwrap();
    wrong.file_size = payload.len() as u64 + 10;
    store.upsert_book(&wrong).unwrap();
    let err = client
        .download_book(&mut radio, &store, "book-meditations")
        .expect_err("wrong metadata size must be refused");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(msg.contains("truncated"), "{msg}");
    assert_radio_off(&radio);
    assert!(!file_path.exists());
    wrong.file_size = payload.len() as u64;
    store.upsert_book(&wrong).unwrap();
    client
        .download_book(&mut radio, &store, "book-meditations")
        .unwrap();
    assert_eq!(std::fs::read(&file_path).unwrap(), payload);
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );
}

#[test]
fn retry_after_429_500_and_persistent_errors_report_short_and_recover() {
    let payload = vec![b'5'; 1024];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    state
        .lock()
        .unwrap()
        .push_fault("library", Fault::StatusRetryAfter(429, "1".into()));
    let started = Instant::now();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(850),
        "Retry-After: 1 must be honoured"
    );
    assert_eq!(summary.books_downloaded, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_synced_once(&state, &note_id, "book-meditations");

    // One transient 500 is retried and succeeds.
    state
        .lock()
        .unwrap()
        .push_fault("library", Fault::Status(500));
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_radio_off(&radio);

    // A new offline note written while sync is down must survive and be sent once.
    let second_note = store
        .create_annotation(NewAnnotation {
            book_id: "book-meditations".into(),
            kind: NoteKind::Note,
            selected_text: Some("the obstacle is the way".into()),
            content: "Second offline note.".into(),
            highlight_colour: HighlightColour::Amber,
            cfi_range: None,
            source_anchor_kind: SourceAnchorKind::EpubCfi,
            source_anchor_value: None,
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec![],
        })
        .unwrap()
        .note_id;

    for _ in 0..3 {
        state
            .lock()
            .unwrap()
            .push_fault("library", Fault::Status(500));
    }
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("persistent 500 must fail");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert_eq!(msg, "Nostos answered with error 500");
    assert_radio_off(&radio);
    assert!(store.get_annotation(&second_note).unwrap().is_some());
    assert!(store.get_annotation(&second_note).unwrap().unwrap().dirty);

    let recovered = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(recovered.annotations_pushed, 1);
    assert_radio_off(&radio);
    assert_eq!(
        state
            .lock()
            .unwrap()
            .annotation_pushes
            .get(&second_note)
            .copied(),
        Some(1)
    );
    assert!(!store.get_annotation(&second_note).unwrap().unwrap().dirty);

    // Persistent 429 also ends with a short, true error and radio off.
    for _ in 0..3 {
        state
            .lock()
            .unwrap()
            .push_fault("library", Fault::StatusRetryAfter(429, "0".into()));
    }
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("persistent 429 must fail");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(msg.contains("slow down"), "{msg}");
    assert_radio_off(&radio);
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_radio_off(&radio);
}

#[test]
fn unknown_schema_fields_and_a_far_off_server_clock_do_not_lose_local_work() {
    let payload = vec![b'S'; 2048];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    initial.unknown_fields = true;
    initial.progress.insert(
        "book-meditations".into(),
        ProgressEntryDto {
            book_id: "book-meditations".into(),
            locator: "epubcfi(/6/99!/4/1)".into(),
            percent: 58.0,
            reading_status: Some("reading".into()),
            updated_at: "2099-01-01T00:00:00Z".into(),

            reopen: None,
        },
    );
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_eq!(summary.annotations_pushed, 1);
    assert_eq!(summary.progress_pushed, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    let prog = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(prog.percent, 37, "local reading place must stay");
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );
    let again = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(again.annotations_pushed, 0);
    assert_eq!(again.progress_pushed, 0);
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );
    assert_radio_off(&radio);
}

#[test]
fn cancel_at_each_sync_step_keeps_offline_work_radio_off_and_next_sync_succeeds() {
    let payload = vec![b'X'; 4096];
    for step in ["library", "topics", "annotations", "progress"] {
        let mut initial = MockNostosState::new(payload.clone());
        initial.truncate_first_download = false;
        let state = Arc::new(Mutex::new(initial));
        let server_url = spawn_mock_nostos(Arc::clone(&state));
        let dir = tempdir().unwrap();
        let paths = env_paths(&dir);
        let store = RuelleStore::open(paths.db_path()).unwrap();
        let client = fast_client(&paths);
        let mut radio = CountingRadio::default();
        pair_fast(&client, &mut radio, &store, &server_url);
        let note_id = seed_offline_work(&store, "book-meditations");
        state.lock().unwrap().cancel_at = Some((step.into(), client.cancel_handle()));

        let result = client.sync_all(&mut radio, &store, SyncReason::Manual);
        assert!(
            matches!(result, Err(ruelled::sync::SyncError::Cancelled)),
            "{step}: expected cancellation, got {result:?}"
        );
        assert_radio_off(&radio);
        assert_offline_work_kept(&store, &note_id, "book-meditations");
        assert_no_half_book(&paths, &store, "book-meditations");
        state.lock().unwrap().cancel_at = None;

        let summary = client
            .sync_all(&mut radio, &store, SyncReason::Manual)
            .unwrap();
        assert_eq!(summary.books_downloaded, 1, "{step}: next sync must finish");
        assert_radio_off(&radio);
        assert_offline_work_kept(&store, &note_id, "book-meditations");
        assert_eq!(
            std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
            payload
        );
        assert_synced_once(&state, &note_id, "book-meditations");
        assert_eq!(
            state
                .lock()
                .unwrap()
                .progress_pushes
                .get("book-meditations")
                .copied()
                .unwrap_or(0),
            1,
            "{step}: progress must be sent exactly once"
        );
    }

    // Cancel halfway through a book body: partial file stays, no book shows.
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");
    state.lock().unwrap().cancel_file_half = Some(client.cancel_handle());
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert!(summary.cancelled);
    assert_eq!(summary.books_downloaded, 0);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
    assert_radio_off(&radio);
    assert_synced_once(&state, &note_id, "book-meditations");
}

#[test]
fn power_loss_kill_9_at_each_sync_step_recovers_without_losing_work() {
    use std::process::{Command, Stdio};
    let payload = vec![b'K'; 4096];
    for step in [
        "library",
        "topics",
        "annotations",
        "progress",
        "file",
        "file_body",
    ] {
        let mut initial = MockNostosState::new(payload.clone());
        initial.truncate_first_download = false;
        initial.gate = Some(BlockGate::new(step));
        let state = Arc::new(Mutex::new(initial));
        let server_url = spawn_mock_nostos(Arc::clone(&state));
        let dir = tempdir().unwrap();
        let paths = env_paths(&dir);
        let store = RuelleStore::open(paths.db_path()).unwrap();
        let client = fast_client(&paths);
        let mut radio = CountingRadio::default();
        pair_fast(&client, &mut radio, &store, &server_url);
        let note_id = seed_offline_work(&store, "book-meditations");
        drop(store);

        let mut child = Command::new(env!("CARGO_BIN_EXE_ruelled"))
            .arg("--sync-once")
            .arg("--no-wifi-gate")
            .arg("--data-dir")
            .arg(&paths.data_dir)
            .arg("--books-dir")
            .arg(&paths.books_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ruelled --sync-once");
        let gate = state.lock().unwrap().gate.clone().unwrap();
        if !gate.wait_reached(Duration::from_secs(10)) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ruelled never reached sync step {step}");
        }
        let _ = child.kill();
        let _ = child.wait();
        gate.abort();
        state.lock().unwrap().gate = None;

        let store = RuelleStore::open(paths.db_path()).unwrap();
        assert_offline_work_kept(&store, &note_id, "book-meditations");
        assert_no_half_book(&paths, &store, "book-meditations");
        assert!(
            state
                .lock()
                .unwrap()
                .annotation_pushes
                .get(&note_id)
                .copied()
                .unwrap_or(0)
                <= 1,
            "{step}: annotation was pushed more than once before recovery"
        );

        let mut radio = CountingRadio::default();
        let summary = client
            .sync_all(&mut radio, &store, SyncReason::Manual)
            .expect("sync after power loss must succeed");
        assert_eq!(summary.books_downloaded, 1, "{step}: book must download");
        assert_radio_off(&radio);
        assert_offline_work_kept(&store, &note_id, "book-meditations");
        assert_eq!(
            std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
            payload
        );
        assert!(!paths.books_dir.join("book-meditations.epub.part").exists());
        assert_synced_once(&state, &note_id, "book-meditations");
        assert_eq!(
            state
                .lock()
                .unwrap()
                .progress_pushes
                .get("book-meditations")
                .copied()
                .unwrap_or(0),
            1,
            "{step}: progress must be sent once"
        );
    }
}

#[test]
fn disk_full_and_read_only_storage_fail_short_and_next_sync_recovers() {
    let payload = vec![b'D'; 1024];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");
    // Populate the catalog without downloading books yet.
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_radio_off(&radio);
    assert_eq!(
        state.lock().unwrap().annotation_pushes.get(&note_id),
        Some(&1)
    );
    let final_path = paths.books_dir.join("book-meditations.epub");
    let part_path = paths.books_dir.join("book-meditations.epub.part");

    // Disk full: /dev/full turns every write into ENOSPC.
    std::fs::create_dir_all(&paths.books_dir).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("/dev/full", &part_path).unwrap();
    let err = client
        .download_book(&mut radio, &store, "book-meditations")
        .expect_err("disk full must fail the download");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert_eq!(msg, "not enough space on the Kobo");
    assert_radio_off(&radio);
    assert!(!final_path.exists());
    let _ = std::fs::remove_file(&part_path);

    // Read-only books folder: writes fail with EACCES.
    let mode_before = std::fs::metadata(&paths.books_dir)
        .unwrap()
        .permissions()
        .mode();
    std::fs::set_permissions(&paths.books_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let err = client
        .download_book(&mut radio, &store, "book-meditations")
        .expect_err("read-only storage must fail the download");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert_eq!(msg, "Kobo storage is read-only");
    assert_radio_off(&radio);
    assert!(!final_path.exists());
    std::fs::set_permissions(
        &paths.books_dir,
        std::fs::Permissions::from_mode(mode_before & 0o777),
    )
    .unwrap();

    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_eq!(std::fs::read(&final_path).unwrap(), payload);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_synced_once(&state, &note_id, "book-meditations");
}

#[test]
fn two_syncs_started_together_serialize_without_corrupting_or_losing_work() {
    let payload: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = Arc::new(fast_client(&paths));
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let client = Arc::clone(&client);
        let paths = paths.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let store = RuelleStore::open(paths.db_path()).unwrap();
            let mut radio = CountingRadio::default();
            barrier.wait();
            let summary = client
                .sync_all(&mut radio, &store, SyncReason::Manual)
                .expect("both syncs must finish");
            assert_radio_off(&radio);
            summary
        }));
    }
    let summaries: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        summaries.iter().map(|s| s.books_downloaded).sum::<usize>(),
        1
    );
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
    assert_eq!(
        state.lock().unwrap().download_order.len(),
        1,
        "the second sync reuses the verified file"
    );
    let store = RuelleStore::open(paths.db_path()).unwrap();
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_synced_once(&state, &note_id, "book-meditations");
    assert_eq!(
        state
            .lock()
            .unwrap()
            .progress_pushes
            .get("book-meditations")
            .copied()
            .unwrap_or(0),
        1
    );
}

#[test]
fn two_thousand_books_sync_in_one_batch_without_partial_files() {
    let payload = vec![b'L'; 512];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let mut books = Vec::new();
    let mut book_bytes = HashMap::new();
    for i in 0..2000u32 {
        let id = format!("book-{i:04}");
        let has_file = i == 1999;
        let mut book = make_library_book(
            &id,
            &format!("Volume {i}"),
            &payload,
            "unread",
            vec![],
            "2026-12-01T00:00:00Z",
        );
        book.has_file = has_file;
        if has_file {
            book_bytes.insert(id.clone(), payload.clone());
        }
        books.push(book);
    }
    initial.books = books;
    initial.book_bytes = book_bytes;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);

    let started = Instant::now();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(store.list_books().unwrap().len(), 2000);
    assert_eq!(summary.books_downloaded, 1);
    assert_radio_off(&radio);
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "2000-book catalog took {:?}",
        started.elapsed()
    );
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-1999.epub")).unwrap(),
        payload
    );
    let rows = store.list_books().unwrap();
    assert!(rows
        .iter()
        .all(|b| b.file_path.as_deref().is_none_or(|p| !p.ends_with(".part"))));
    let again = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(again.books_updated, 0);
    assert_radio_off(&radio);
}

#[test]
fn revoked_401_keeps_offline_work_and_recovers_after_pairing_again() {
    let payload = vec![b'A'; 1024];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    state.lock().unwrap().expected_token = "the-revoked-token".into();
    let err = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .expect_err("401 must fail the sync");
    let msg = err.to_string();
    assert_short_error(&msg);
    assert!(msg.contains("pair it again"), "{msg}");
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_no_half_book(&paths, &store, "book-meditations");
    assert_eq!(store.dirty_annotations().unwrap().len(), 1);
    assert_eq!(store.dirty_progress().unwrap().len(), 1);

    // The user pairs again in Settings, and the kept offline work goes up once.
    state.lock().unwrap().expected_token = MOCK_TOKEN.into();
    let start = client
        .start_pair(&mut radio, &server_url, "Kobo Clara", "ed25519:pub")
        .unwrap();
    client
        .poll_pair(
            &mut radio,
            &store,
            &server_url,
            "Kobo Clara",
            &start.pair_id,
        )
        .unwrap();
    radio.on_calls = 0;
    radio.off_calls = 0;
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::Manual)
        .unwrap();
    assert_eq!(summary.books_downloaded, 1);
    assert_radio_off(&radio);
    assert_offline_work_kept(&store, &note_id, "book-meditations");
    assert_synced_once(&state, &note_id, "book-meditations");
    assert_eq!(
        std::fs::read(paths.books_dir.join("book-meditations.epub")).unwrap(),
        payload
    );
}

#[test]
fn daemon_ipc_survives_slow_garbage_and_disconnected_clients() {
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let sock = dir.path().join("ruelled.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let client = Arc::new(fast_client(&paths));
    thread::spawn(move || {
        serve_loop(listener, client, CountingRadio::default(), store, paths);
    });

    // A client that opens the socket and never finishes its line must not
    // block another client.
    let mut slow = UnixStream::connect(&sock).unwrap();
    slow.write_all(b"{\"cmd\":").unwrap();
    slow.flush().unwrap();
    let started = Instant::now();
    let resp = send_request(&sock, &DaemonRequest::Status).unwrap();
    assert!(matches!(resp, DaemonResponse::Ok { .. }));
    assert!(started.elapsed() < Duration::from_secs(2));

    // Garbage gets an error, and the daemon keeps serving.
    let mut garbage = UnixStream::connect(&sock).unwrap();
    garbage.write_all(b"this is not json\n").unwrap();
    garbage.flush().unwrap();
    let mut line = String::new();
    BufReader::new(garbage).read_line(&mut line).unwrap();
    let resp: DaemonResponse = serde_json::from_str(line.trim()).unwrap();
    assert!(matches!(resp, DaemonResponse::Error { .. }));

    // A client that disconnects at once is harmless.
    drop(UnixStream::connect(&sock).unwrap());

    let resp = send_request(&sock, &DaemonRequest::ReindexBooks).unwrap();
    assert!(matches!(resp, DaemonResponse::Ok { .. }));
    drop(slow);
    let resp = send_request(&sock, &DaemonRequest::Status).unwrap();
    assert!(matches!(resp, DaemonResponse::Ok { .. }));
}

#[test]
fn edit_during_blocked_annotation_sync_is_not_lost_and_is_pushed_next() {
    let mut initial = MockNostosState::new(vec![b'E'; 1024]);
    initial.truncate_first_download = false;
    let gate = BlockGate::new("annotations");
    initial.gate = Some(gate.clone());
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    let sync_paths = paths.clone();
    let handle = thread::spawn(move || {
        let sync_store = RuelleStore::open(sync_paths.db_path()).unwrap();
        let client = fast_client(&sync_paths);
        let mut radio = CountingRadio::default();
        let result = client.sync_all(&mut radio, &sync_store, SyncReason::BookClosed);
        assert_radio_off(&radio);
        result
    });
    assert!(gate.wait_reached(Duration::from_secs(10)));
    // The daemon already read and sent the old row. The reader edits it now.
    store
        .update_annotation_note(&note_id, "Edited while sync ran.")
        .unwrap();
    store
        .update_annotation_colour(&note_id, HighlightColour::Rose)
        .unwrap();
    gate.release();
    let first = handle.join().unwrap().unwrap();
    assert_eq!(first.annotations_pushed, 1);
    let local = store.get_annotation(&note_id).unwrap().unwrap();
    assert_eq!(local.content, "Edited while sync ran.");
    assert_eq!(local.highlight_colour, HighlightColour::Rose);
    assert!(local.dirty, "the newer local edit must stay dirty");
    state.lock().unwrap().gate = None;

    let second = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(second.annotations_pushed, 1);
    let remote = state
        .lock()
        .unwrap()
        .annotations
        .get(&note_id)
        .cloned()
        .unwrap();
    assert_eq!(remote.content, "Edited while sync ran.");
    assert_eq!(remote.highlight_colour, Some(HighlightColour::Rose));
    assert!(!store.get_annotation(&note_id).unwrap().unwrap().dirty);
}

#[test]
fn progress_edit_during_blocked_sync_stays_local_and_is_pushed_next() {
    let mut initial = MockNostosState::new(vec![b'E'; 1024]);
    initial.truncate_first_download = false;
    let gate = BlockGate::new("progress");
    initial.gate = Some(gate.clone());
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let _note = seed_offline_work(&store, "book-meditations");

    let sync_paths = paths.clone();
    let handle = thread::spawn(move || {
        let sync_store = RuelleStore::open(sync_paths.db_path()).unwrap();
        let client = fast_client(&sync_paths);
        let mut radio = CountingRadio::default();
        let result = client.sync_all(&mut radio, &sync_store, SyncReason::BookClosed);
        assert_radio_off(&radio);
        result
    });
    assert!(gate.wait_reached(Duration::from_secs(10)));
    store
        .save_progress(&StoredProgress {
            book_id: "book-meditations".into(),
            locator: "epubcfi(/6/8!/4/8)".into(),
            chapter_index: 1,
            page_index: 7,
            total_pages: 40,
            percent: 61,
            updated_at: "2026-12-19T05:00:00Z".into(),
            remote_locator: None,
            remote_percent: None,
            remote_updated_at: None,
            dirty: true,

            reopen_pending: false,
        })
        .unwrap();
    gate.release();
    let _first = handle.join().unwrap().unwrap();
    let local = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(local.locator, "epubcfi(/6/8!/4/8)");
    assert_eq!(local.percent, 61);
    assert!(local.dirty, "newer page turn must stay dirty");
    state.lock().unwrap().gate = None;

    let second = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(second.progress_pushed, 1);
    let local = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(local.locator, "epubcfi(/6/8!/4/8)");
    assert!(!local.dirty);
    let remote = state.lock().unwrap().progress["book-meditations"].clone();
    assert_eq!(remote.locator, "epubcfi(/6/8!/4/8)");
    assert_eq!(remote.percent.round() as u8, 61);
}

#[test]
fn library_pull_does_not_override_reading_status_set_during_sync() {
    let mut initial = MockNostosState::new(vec![b'E'; 1024]);
    initial.truncate_first_download = false;
    let gate = BlockGate::new("library");
    initial.gate = Some(gate.clone());
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let _note = seed_offline_work(&store, "book-meditations");

    let sync_paths = paths.clone();
    let handle = thread::spawn(move || {
        let sync_store = RuelleStore::open(sync_paths.db_path()).unwrap();
        let client = fast_client(&sync_paths);
        let mut radio = CountingRadio::default();
        let result = client.sync_all(&mut radio, &sync_store, SyncReason::BookClosed);
        assert_radio_off(&radio);
        result
    });
    assert!(gate.wait_reached(Duration::from_secs(10)));
    store
        .set_reading_status("book-meditations", "finished", "2026-12-19T09:00:00Z")
        .unwrap();
    gate.release();
    let _first = handle.join().unwrap().unwrap();
    state.lock().unwrap().gate = None;
    assert_eq!(
        store
            .get_book("book-meditations")
            .unwrap()
            .unwrap()
            .reading_status,
        "finished"
    );
    let pushed = state.lock().unwrap().progress["book-meditations"].clone();
    assert_eq!(pushed.reading_status.as_deref(), Some("finished"));
    assert_eq!(pushed.percent, 100.0);
}

#[test]
fn cursor_is_only_saved_with_all_rows_and_injected_failure_rolls_back() {
    for stream in ["library", "topics", "annotations", "progress"] {
        let payload = vec![b'E'; 1024];
        let mut initial = MockNostosState::new(payload.clone());
        initial.truncate_first_download = false;
        let state = Arc::new(Mutex::new(initial));
        let server_url = spawn_mock_nostos(Arc::clone(&state));
        let dir = tempdir().unwrap();
        let paths = env_paths(&dir);
        let store = RuelleStore::open(paths.db_path()).unwrap();
        let client = fast_client(&paths);
        let mut radio = CountingRadio::default();
        pair_fast(&client, &mut radio, &store, &server_url);
        let _ = client
            .sync_all(&mut radio, &store, SyncReason::BookClosed)
            .unwrap();

        let cursor_key = match stream {
            "library" => {
                let mut st = state.lock().unwrap();
                let _extra = make_library_book(
                    "remote-book-2",
                    "Remote Two",
                    &payload,
                    "unread",
                    vec![],
                    "2026-12-18T00:00:00Z",
                );
                st.books.push(_extra);
                "library_cursor"
            }
            "topics" => {
                state.lock().unwrap().topics.insert(
                    "remote-topic-1".into(),
                    TopicDto {
                        topic_id: "remote-topic-1".into(),
                        name: "Remote Topic".into(),
                        normalized_name: normalize_topic_name("Remote Topic"),
                        description: Some("pulled".into()),
                        kind_id: None,
                        kind_source: Some(TopicKindSource::Reader),
                        updated_at: "2026-12-18T00:00:00Z".into(),
                        deleted: false,
                    },
                );
                "topics_cursor"
            }
            "annotations" => {
                state.lock().unwrap().annotations.insert(
                    "remote-ann-1".into(),
                    AnnotationDto {
                        note_id: "remote-ann-1".into(),
                        book_id: "book-meditations".into(),
                        kind: NoteKind::Note,
                        selected_text: Some("from server".into()),
                        content: "remote note".into(),
                        highlight_colour: Some(HighlightColour::Blue),
                        cfi_range: None,
                        source_anchor_kind: SourceAnchorKind::EpubCfi,
                        source_anchor_value: None,
                        context_before: None,
                        context_after: None,
                        passage_title: None,
                        passage_end: None,
                        topic_ids: vec![],
                        created_at: "2026-12-18T00:00:00Z".into(),
                        updated_at: "2026-12-18T00:00:00Z".into(),
                        base_updated_at: None,
                        deleted_at: None,
                    },
                );
                "annotations_cursor"
            }
            _ => {
                state.lock().unwrap().progress.insert(
                    "book-meditations".into(),
                    ProgressEntryDto {
                        book_id: "book-meditations".into(),
                        locator: "remote-progress-locator".into(),
                        percent: 66.0,
                        reading_status: Some("reading".into()),
                        updated_at: "2026-12-20T00:00:00Z".into(),

                        reopen: None,
                    },
                );
                "progress_cursor"
            }
        };
        store.set_kv(cursor_key, "cursor-before").unwrap();
        let db = paths.db_path();
        {
            let conn = ruelle_core::store::sqlite::Connection::open(&db).unwrap();
            conn.execute_batch(&format!(
                "CREATE TRIGGER fail_cursor_insert BEFORE INSERT ON sync_kv
                   WHEN NEW.key = '{cursor_key}'
                   BEGIN SELECT RAISE(ABORT, 'injected cursor failure'); END;
                 CREATE TRIGGER fail_cursor_update BEFORE UPDATE ON sync_kv
                   WHEN NEW.key = '{cursor_key}'
                   BEGIN SELECT RAISE(ABORT, 'injected cursor failure'); END;"
            ))
            .unwrap();
        }
        let failed = client.sync_all(&mut radio, &store, SyncReason::BookClosed);
        assert!(failed.is_err(), "{stream}: injected failure must fail sync");
        assert_radio_off(&radio);
        assert_eq!(
            store.get_kv(cursor_key).unwrap().as_deref(),
            Some("cursor-before"),
            "{stream}: cursor must not move on failure"
        );
        match stream {
            "library" => assert!(store.get_book("remote-book-2").unwrap().is_none()),
            "topics" => assert!(store.get_topic("remote-topic-1").unwrap().is_none()),
            "annotations" => assert!(store.get_annotation("remote-ann-1").unwrap().is_none()),
            _ => assert_eq!(
                store
                    .get_progress("book-meditations")
                    .unwrap()
                    .unwrap()
                    .remote_locator,
                None
            ),
        }
        {
            let conn = ruelle_core::store::sqlite::Connection::open(&db).unwrap();
            conn.execute_batch("DROP TRIGGER fail_cursor_insert; DROP TRIGGER fail_cursor_update;")
                .unwrap();
        }
        client
            .sync_all(&mut radio, &store, SyncReason::BookClosed)
            .unwrap();
        assert_radio_off(&radio);
        assert_ne!(
            store.get_kv(cursor_key).unwrap().as_deref(),
            Some("cursor-before"),
            "{stream}: next clean sync repairs the cursor"
        );
        match stream {
            "library" => assert!(store.get_book("remote-book-2").unwrap().is_some()),
            "topics" => assert!(store.get_topic("remote-topic-1").unwrap().is_some()),
            "annotations" => assert!(store.get_annotation("remote-ann-1").unwrap().is_some()),
            _ => assert_eq!(
                store
                    .get_progress("book-meditations")
                    .unwrap()
                    .unwrap()
                    .remote_locator
                    .as_deref(),
                Some("remote-progress-locator")
            ),
        }
    }
}

#[test]
fn sync_and_writes_survive_a_write_lock_held_by_the_other_process() {
    let mut initial = MockNostosState::new(vec![b'E'; 1024]);
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");

    let locker_db = paths.db_path();
    let locker = thread::spawn(move || {
        let conn = ruelle_core::store::sqlite::Connection::open(&locker_db).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        thread::sleep(Duration::from_millis(1300));
        conn.execute_batch("ROLLBACK;").unwrap();
    });
    thread::sleep(Duration::from_millis(150));
    let started = Instant::now();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(summary.annotations_pushed, 1);
    assert!(started.elapsed() >= Duration::from_millis(900));
    locker.join().unwrap();
    assert_radio_off(&radio);
    store
        .update_annotation_note(&note_id, "saved after the lock")
        .unwrap();
    assert_eq!(
        store.get_annotation(&note_id).unwrap().unwrap().content,
        "saved after the lock"
    );
}

#[test]
fn wrong_clock_highlight_is_sent_and_local_reading_place_is_kept() {
    let payload = vec![b'E'; 1024];
    let mut initial = MockNostosState::new(payload.clone());
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    let note_id = seed_offline_work(&store, "book-meditations");
    {
        let conn = ruelle_core::store::sqlite::Connection::open(paths.db_path()).unwrap();
        conn.execute_batch(&format!(
            "UPDATE annotations
             SET created_at = '1970-01-01T00:00:01Z', updated_at = '1970-01-01T00:00:01Z'
             WHERE note_id = '{note_id}';
             UPDATE progress
             SET updated_at = '1970-01-01T00:00:01Z' WHERE book_id = 'book-meditations';"
        ))
        .unwrap();
    }
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(summary.annotations_pushed, 1);
    assert_radio_off(&radio);
    let remote = state
        .lock()
        .unwrap()
        .annotations
        .get(&note_id)
        .cloned()
        .expect("wrong-clock highlight must reach Nostos");
    assert_eq!(remote.content, "Offline note written on Kobo.");
    let local_ann = store.get_annotation(&note_id).unwrap().unwrap();
    assert_eq!(local_ann.content, "Offline note written on Kobo.");
    let local_progress = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(
        local_progress.locator, "epubcfi(/6/8!/4/2)",
        "the local reading place stays local despite the server clock"
    );
    assert_eq!(
        local_progress.remote_locator.as_deref(),
        Some("epubcfi(/6/6!/4/12)"),
        "the newer server clock is still offered instead of silently losing"
    );
    assert_eq!(
        state.lock().unwrap().progress["book-meditations"].percent,
        58.0,
        "the fake server keeps its later wall-clock progress"
    );
}

struct StressRng(u64);

impl StressRng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn two_connection_stress_with_random_edits_and_failed_syncs_converges_exactly() {
    let rounds: usize = std::env::var("RUELLE_STRESS_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let seed: u64 = std::env::var("RUELLE_STRESS_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x0005_eed4_u64);
    assert!(rounds > 0);

    let mut initial = MockNostosState::new(vec![b'S'; 512]);
    initial.truncate_first_download = false;
    initial.delay_ms = 2;
    initial.annotations_delta = true;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_radio_off(&radio);
    // A topic created on Nostos after the first sync, colliding with one the
    // user will create offline, exercises topic remapping under load.
    state.lock().unwrap().topics.insert(
        "server-remapped-topic".into(),
        TopicDto {
            topic_id: "server-remapped-topic".into(),
            name: "Remapped Topic".into(),
            normalized_name: normalize_topic_name("Remapped Topic"),
            description: Some("exists on server".into()),
            kind_id: None,
            kind_source: Some(TopicKindSource::Reader),
            updated_at: "2026-12-18T12:00:00Z".into(),
            deleted: false,
        },
    );

    let (user_go_tx, user_go_rx) = mpsc::channel::<()>();
    let (sync_go_tx, sync_go_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();

    let user_paths = paths.clone();
    let user_done = done_tx.clone();
    let user = thread::spawn(move || {
        let store = RuelleStore::open(user_paths.db_path()).unwrap();
        let mut rng = StressRng::new(seed ^ 0x00a1_1ce5);
        let mut notes: Vec<String> = Vec::new();
        let mut topics: Vec<String> = store
            .list_topics(None)
            .unwrap()
            .into_iter()
            .map(|t| t.topic_id)
            .collect();
        let topic_names = ["Stress Topic 1", "Stress Topic 2", "Remapped Topic"];
        let colours = HighlightColour::ALL;
        let mut counter = 0u64;

        for round in 0..rounds {
            user_go_rx.recv().expect("user round start channel closed");
            if round == 0 {
                let t = store
                    .ensure_topic("Remapped Topic", None, Some("local"))
                    .unwrap();
                if !topics.contains(&t.topic_id) {
                    topics.push(t.topic_id);
                }
            }
            let ops = 3 + (rng.next() as usize % 5);
            for _ in 0..ops {
                counter += 1;
                let op = rng.next() % 7;
                match op {
                    0 | 1 => {
                        let colour = colours[(rng.next() as usize) % colours.len()];
                        let mut tids = Vec::new();
                        if !topics.is_empty() && rng.next().is_multiple_of(2) {
                            tids.push(topics[(rng.next() as usize) % topics.len()].clone());
                        }
                        let ann = store
                            .create_annotation(NewAnnotation {
                                book_id: "book-meditations".into(),
                                kind: NoteKind::Note,
                                selected_text: Some(format!("quote {round}-{counter}")),
                                content: format!("stress note {round}-{counter}"),
                                highlight_colour: colour,
                                cfi_range: Some(format!(
                                    "epubcfi(/6/2!/4/{},/1:0,/1:5)",
                                    (counter % 40) + 2
                                )),
                                source_anchor_kind: SourceAnchorKind::EpubCfi,
                                source_anchor_value: Some(format!(
                                    "epubcfi(/6/2!/4/{})",
                                    (counter % 40) + 2
                                )),
                                context_before: None,
                                context_after: None,
                                passage_title: None,
                                passage_end: None,
                                topic_ids: tids,
                            })
                            .unwrap();
                        notes.push(ann.note_id);
                    }
                    2 => {
                        if !notes.is_empty() {
                            let id = notes[(rng.next() as usize) % notes.len()].clone();
                            if let Some(ann) = store.get_annotation(&id).unwrap() {
                                if ann.deleted_at.is_none() {
                                    store
                                        .update_annotation_note(
                                            &id,
                                            &format!("edited note {round}-{counter}"),
                                        )
                                        .unwrap();
                                }
                            }
                        }
                    }
                    3 => {
                        if !notes.is_empty() {
                            let id = notes[(rng.next() as usize) % notes.len()].clone();
                            if let Some(ann) = store.get_annotation(&id).unwrap() {
                                if ann.deleted_at.is_none() {
                                    let colour = colours[(rng.next() as usize) % colours.len()];
                                    store.update_annotation_colour(&id, colour).unwrap();
                                }
                            }
                        }
                    }
                    4 => {
                        if !topics.is_empty() && !notes.is_empty() {
                            let id = notes[(rng.next() as usize) % notes.len()].clone();
                            if let Some(ann) = store.get_annotation(&id).unwrap() {
                                if ann.deleted_at.is_none() {
                                    let tid = topics[(rng.next() as usize) % topics.len()].clone();
                                    if rng.next().is_multiple_of(2) {
                                        store.attach_topic(&id, &tid).unwrap();
                                    } else {
                                        store.detach_topic(&id, &tid).unwrap();
                                    }
                                }
                            }
                        }
                    }
                    5 => {
                        if !notes.is_empty() {
                            let id = notes[(rng.next() as usize) % notes.len()].clone();
                            if let Some(ann) = store.get_annotation(&id).unwrap() {
                                if ann.deleted_at.is_none() {
                                    store.soft_delete_annotation(&id).unwrap();
                                }
                            }
                        }
                    }
                    _ => {
                        let percent = (rng.next() % 90 + 5) as u8;
                        let locator = format!("epubcfi(/6/8!/4/{})", (rng.next() % 60) + 2);
                        let updated_at = format!(
                            "2026-12-19T00:00:{:02}.{:09}Z",
                            (counter / 1_000_000_000) % 60,
                            counter % 1_000_000_000
                        );
                        store
                            .save_progress(&StoredProgress {
                                book_id: "book-meditations".into(),
                                locator,
                                chapter_index: 0,
                                page_index: percent as usize,
                                total_pages: 100,
                                percent,
                                updated_at,
                                remote_locator: None,
                                remote_percent: None,
                                remote_updated_at: None,
                                dirty: true,

                                reopen_pending: false,
                            })
                            .unwrap();
                    }
                }
            }
            if round % 5 == 4 {
                let name = topic_names[(round / 5) % topic_names.len()];
                let topic = store
                    .ensure_topic(name, None, Some(&format!("topic {round}")))
                    .unwrap();
                if !topics.contains(&topic.topic_id) {
                    topics.push(topic.topic_id);
                }
            }
            user_done.send(()).expect("user round done channel closed");
        }
        notes
    });

    let sync_state = Arc::clone(&state);
    let sync_paths = paths.clone();
    let sync_thread = thread::spawn(move || {
        let store = RuelleStore::open(sync_paths.db_path()).unwrap();
        let client = fast_client(&sync_paths);
        let mut radio = CountingRadio::default();
        let mut rng = StressRng::new(seed ^ 0x0005_c17c);
        let endpoints = ["library", "topics", "annotations", "progress"];
        for round in 0..rounds {
            sync_go_rx.recv().expect("sync round start channel closed");
            let mut expect_definite_fail = false;
            {
                let mut st = sync_state.lock().unwrap();
                st.faults.clear();
                st.cancel_at = None;
                let roll = rng.next() % 100;
                if roll < 8 {
                    let ep = endpoints[(rng.next() as usize) % endpoints.len()];
                    st.push_fault(ep, Fault::Garbage);
                    expect_definite_fail = true;
                } else if roll < 14 {
                    let ep = endpoints[(rng.next() as usize) % endpoints.len()];
                    for _ in 0..3 {
                        st.push_fault(ep, Fault::Status(500));
                    }
                    expect_definite_fail = true;
                } else if roll < 20 {
                    let ep = endpoints[(rng.next() as usize) % endpoints.len()];
                    st.push_fault(ep, Fault::Status(503));
                } else if roll < 23 {
                    let ep = endpoints[(rng.next() as usize) % endpoints.len()];
                    st.cancel_at = Some((ep.into(), client.cancel_handle()));
                }
            }
            let result = client.sync_all(&mut radio, &store, SyncReason::BookClosed);
            assert_radio_off(&radio);
            if expect_definite_fail {
                assert!(
                    result.is_err(),
                    "injected fault must fail sync round {round}: {result:?}"
                );
            }
            {
                let mut st = sync_state.lock().unwrap();
                st.faults.clear();
                st.cancel_at = None;
            }
            done_tx.send(()).expect("sync round done channel closed");
        }
    });

    for _ in 0..rounds {
        user_go_tx.send(()).expect("user worker stopped");
        sync_go_tx.send(()).expect("sync worker stopped");
        let mut finished = 0usize;
        while finished < 2 {
            match done_rx.recv_timeout(Duration::from_secs(30)) {
                Ok(()) => finished += 1,
                Err(err) => panic!("stress round did not finish: {err:?}"),
            }
        }
    }
    drop(user_go_tx);
    drop(sync_go_tx);
    let notes = user.join().expect("user thread");
    sync_thread.join().expect("sync thread");

    // One clean sync after both stop must settle everything.
    state.lock().unwrap().delay_ms = 0;
    let final_summary = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .expect("final clean sync");
    assert_radio_off(&radio);
    assert!(
        store.dirty_annotations().unwrap().is_empty(),
        "dirty annotations remain after final sync: {final_summary:?}"
    );
    assert!(store.dirty_topics().unwrap().is_empty());
    assert!(store.dirty_progress().unwrap().is_empty());

    let st = state.lock().unwrap();
    let tracked: BTreeSet<String> = notes.into_iter().collect();
    let remote_ids: BTreeSet<String> = st.annotations.keys().cloned().collect();
    assert_eq!(tracked, remote_ids, "every note reached the server");
    for (note_id, remote) in &st.annotations {
        let local = store
            .get_annotation(note_id)
            .unwrap()
            .unwrap_or_else(|| panic!("{note_id} missing from local store"));
        assert_eq!(local.book_id, remote.book_id, "{note_id} book");
        assert_eq!(local.kind, remote.kind, "{note_id} kind");
        assert_eq!(local.selected_text, remote.selected_text, "{note_id} quote");
        assert_eq!(local.content, remote.content, "{note_id} content");
        assert_eq!(
            local.highlight_colour,
            remote.highlight_colour.unwrap_or_default(),
            "{note_id} colour"
        );
        assert_eq!(local.cfi_range, remote.cfi_range, "{note_id} cfi");
        assert_eq!(
            local.source_anchor_kind, remote.source_anchor_kind,
            "{note_id} anchor"
        );
        assert_eq!(
            local.source_anchor_value, remote.source_anchor_value,
            "{note_id} anchor value"
        );
        assert_eq!(local.created_at, remote.created_at, "{note_id} created");
        assert_eq!(local.updated_at, remote.updated_at, "{note_id} updated");
        assert_eq!(local.deleted_at, remote.deleted_at, "{note_id} deleted");
        let mut local_topics = local.topic_ids.clone();
        let mut remote_topics = remote.topic_ids.clone();
        local_topics.sort();
        remote_topics.sort();
        assert_eq!(local_topics, remote_topics, "{note_id} topics");
    }

    let local_topics = store.list_topics(None).unwrap();
    assert_eq!(
        local_topics.len(),
        st.topics.len(),
        "local topics: {:?}, server topics: {:?}",
        local_topics.iter().map(|t| &t.name).collect::<Vec<_>>(),
        st.topics.values().map(|t| &t.name).collect::<Vec<_>>()
    );
    for local in &local_topics {
        let remote = st
            .topics
            .get(&local.topic_id)
            .unwrap_or_else(|| panic!("topic {} missing on server", local.name));
        assert_eq!(local.name, remote.name);
        assert_eq!(local.normalized_name, remote.normalized_name);
        assert_eq!(local.description, remote.description);
        assert_eq!(local.kind_id, remote.kind_id);
        assert_eq!(local.kind_source, remote.kind_source);
        assert_eq!(local.updated_at, remote.updated_at);
        assert_eq!(local.deleted, remote.deleted);
    }

    let local_progress = store.get_progress("book-meditations").unwrap().unwrap();
    let remote_progress = &st.progress["book-meditations"];
    assert_eq!(local_progress.locator, remote_progress.locator);
    assert_eq!(
        local_progress.percent,
        remote_progress.percent.round().clamp(0.0, 100.0) as u8
    );
    assert_eq!(local_progress.updated_at, remote_progress.updated_at);
    assert!(!local_progress.dirty);
    let local_book = store.get_book("book-meditations").unwrap().unwrap();
    assert_eq!(local_book.reading_status, st.books[0].reading_status);
    let _ = final_summary;
}

fn seed_lookup_sync_book(store: &RuelleStore, status: &str) {
    store
        .upsert_book(&StoredBook {
            id: "book-meditations".into(),
            title: "Meditations".into(),
            author: "Marcus Aurelius".into(),
            format: "epub".into(),
            file_path: None,
            file_sha256: String::new(),
            file_size: 0,
            cover_sha256: None,
            shelf_tags: vec!["kobo".into()],
            reading_status: status.into(),
            updated_at: "2026-12-18T10:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
}

fn prepare_lookup_sync_app(
    db: &std::path::Path,
    status: &str,
    saved_page: usize,
    finished: bool,
) -> (ruelle_core::AppState, usize, String, StoredProgress) {
    let mut app = ruelle_core::AppState::open(db, 1072, 1448).unwrap();
    let idx = app
        .books
        .iter()
        .position(|b| b.id == "book-meditations")
        .expect("seeded book");
    let paragraphs: Vec<String> = (0..90)
        .map(|i| {
            format!(
                "Lookup sync paragraph {i}: a calm page turn never loses the reading place in this book."
            )
        })
        .collect();
    let doc = ruelle_core::reader::BookDocument::from_paragraphs(
        "Meditations",
        "Marcus Aurelius",
        "Book IV",
        paragraphs,
    );
    let typo = app.typography.clone();
    {
        let book = &mut app.books[idx];
        book.document = Arc::new(doc);
        book.pages = Arc::new(Vec::new());
        book.loaded = true;
        book.needs_download = false;
        book.open_failed = false;
        book.file_path = Some("/lookup-sync.epub".into());
        book.repaginate(1072, 1448, &typo);
    }
    let total = app.books[idx].total_pages;
    assert!(total >= 12);
    let page = saved_page.min(total - 1);
    let rendered = app.books[idx].pages[page].clone();
    let percent = if finished {
        100
    } else {
        ((page * 100) / (total - 1)).min(100) as u8
    };
    let prog = StoredProgress {
        book_id: "book-meditations".into(),
        locator: rendered.locator.clone(),
        chapter_index: rendered.chapter_index,
        page_index: page,
        total_pages: total,
        percent,
        updated_at: "2026-12-18T12:00:00Z".into(),
        remote_locator: None,
        remote_percent: None,
        remote_updated_at: None,
        dirty: false,
        reopen_pending: false,
    };
    app.store.save_progress(&prog).unwrap();
    app.store
        .set_book_status_only("book-meditations", status)
        .unwrap();
    {
        let book = &mut app.books[idx];
        book.current_page = page;
        book.percent = percent;
        book.chapter_title = rendered.chapter_title;
        book.saved_progress = Some(prog.clone());
        book.reading_status = status.into();
    }
    (app, idx, rendered.locator, prog)
}

#[test]
fn offline_lookup_jumping_and_closing_sends_zero_progress_entries() {
    let mut initial = MockNostosState::new(vec![b'L'; 2048]);
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    seed_lookup_sync_book(&store, "reading");
    drop(store);

    let (mut app, idx, saved_locator, saved_prog) =
        prepare_lookup_sync_app(&paths.db_path(), "reading", 5, false);
    app.open_book(idx);
    assert!(!app.lookup.active, "direct library open is normal reading");
    let page_after_open = app.books[idx].current_page;
    let before = app.store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(before.page_index, saved_prog.page_index);
    assert_eq!(before.locator, saved_prog.locator);
    assert_eq!(before.percent, saved_prog.percent);
    assert!(!before.dirty);
    assert!(!before.reopen_pending);

    // Offline lookup: jump, turn pages, then close the book from the library.
    assert!(app.jump_to_page(page_after_open + 4));
    assert!(app.lookup.active);
    assert!(app.next_page());
    assert!(app.prev_page());
    assert_eq!(
        app.store.get_progress("book-meditations").unwrap().unwrap(),
        before
    );
    assert!(app.store.dirty_progress().unwrap().is_empty());
    app.close_active_book();
    assert!(!app.lookup.active);
    assert_eq!(app.books[idx].current_page, page_after_open);
    assert_eq!(
        app.store.get_progress("book-meditations").unwrap().unwrap(),
        before
    );
    assert!(app.store.dirty_progress().unwrap().is_empty());
    drop(app);

    let store = RuelleStore::open(paths.db_path()).unwrap();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(
        summary.progress_pushed, 0,
        "offline lookup must push zero progress entries"
    );
    let pushed = state
        .lock()
        .unwrap()
        .progress_pushes
        .get("book-meditations")
        .copied()
        .unwrap_or(0);
    assert_eq!(pushed, 0, "no /progress/sync entry for lookup-only book");
    assert_eq!(
        state.lock().unwrap().progress["book-meditations"].locator,
        "epubcfi(/6/6!/4/12)",
        "server position is untouched by offline lookup"
    );
    let local = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(local.locator, saved_locator);
    assert_eq!(local.page_index, saved_prog.page_index);
    assert!(!local.dirty);
    assert!(!local.reopen_pending);
}

#[test]
fn read_again_syncs_reopen_true_and_clears_reopen_pending_after_sync() {
    let mut initial = MockNostosState::new(vec![b'R'; 2048]);
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    seed_lookup_sync_book(&store, "finished");
    drop(store);

    let (mut app, idx, _saved_locator, saved_prog) =
        prepare_lookup_sync_app(&paths.db_path(), "finished", 5, true);
    app.open_book(idx);
    assert!(app.lookup.active && app.lookup.finished);
    assert!(app.jump_to_page(10));
    assert!(app.lookup_request_read_again());
    assert!(app.lookup_confirm_read_again());
    assert!(!app.lookup.active);
    let expected = app.store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(expected.page_index, 10);
    assert_ne!(expected.locator, saved_prog.locator);
    assert!(expected.dirty);
    assert!(expected.reopen_pending);
    assert_eq!(
        app.store
            .get_book("book-meditations")
            .unwrap()
            .unwrap()
            .reading_status,
        "reading"
    );
    assert_eq!(app.books[idx].reading_status, "reading");
    drop(app);

    let store = RuelleStore::open(paths.db_path()).unwrap();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(summary.progress_pushed, 1);
    {
        let st = state.lock().unwrap();
        let pushed = &st.progress["book-meditations"];
        assert_eq!(pushed.reopen, Some(true));
        assert_eq!(pushed.reading_status.as_deref(), Some("reading"));
        assert_eq!(pushed.locator, expected.locator);
        assert!((pushed.percent - expected.percent as f32).abs() < 0.01);
    }
    let local = store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(local.locator, expected.locator);
    assert_eq!(local.page_index, expected.page_index);
    assert!(!local.dirty);
    assert!(
        !local.reopen_pending,
        "sync clears reopen_pending with dirty"
    );

    // A following sync has nothing more to push for this book.
    let again = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(again.progress_pushed, 0);
}

#[test]
fn read_again_followed_by_page_turn_still_syncs_reopen_true() {
    let mut initial = MockNostosState::new(vec![b'R'; 2048]);
    initial.truncate_first_download = false;
    let state = Arc::new(Mutex::new(initial));
    let server_url = spawn_mock_nostos(Arc::clone(&state));
    let dir = tempdir().unwrap();
    let paths = env_paths(&dir);
    let store = RuelleStore::open(paths.db_path()).unwrap();
    let client = fast_client(&paths);
    let mut radio = CountingRadio::default();
    pair_fast(&client, &mut radio, &store, &server_url);
    seed_lookup_sync_book(&store, "finished");
    drop(store);

    let (mut app, idx, _saved_locator, _saved_prog) =
        prepare_lookup_sync_app(&paths.db_path(), "finished", 5, true);
    app.open_book(idx);
    assert!(app.lookup.active && app.lookup.finished);
    assert!(app.jump_to_page(10));
    assert!(app.lookup_request_read_again());
    assert!(app.lookup_confirm_read_again());
    assert!(!app.lookup.active);

    // Turning a page before the next sync must preserve reopen_pending = true.
    app.next_page();
    let expected = app.store.get_progress("book-meditations").unwrap().unwrap();
    assert_eq!(expected.page_index, 11);
    assert!(expected.dirty);
    assert!(
        expected.reopen_pending,
        "ordinary page turn after Read again must preserve reopen_pending until sync"
    );
    drop(app);

    let store = RuelleStore::open(paths.db_path()).unwrap();
    let summary = client
        .sync_all(&mut radio, &store, SyncReason::BookClosed)
        .unwrap();
    assert_eq!(summary.progress_pushed, 1);
    {
        let st = state.lock().unwrap();
        let pushed = &st.progress["book-meditations"];
        assert_eq!(pushed.reopen, Some(true));
        assert_eq!(pushed.reading_status.as_deref(), Some("reading"));
        assert_eq!(pushed.locator, expected.locator);
    }
    let local = store.get_progress("book-meditations").unwrap().unwrap();
    assert!(!local.dirty);
    assert!(!local.reopen_pending);
}
