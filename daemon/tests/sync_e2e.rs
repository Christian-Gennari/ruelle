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
use ruelled::ipc::{send_request, serve_one};
use ruelled::sync::{DaemonPaths, RadioGate, SyncClient};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::thread;
use tempfile::tempdir;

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
        }
    }
}

fn spawn_mock_nostos(state: Arc<Mutex<MockNostosState>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock nostos");
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let st = Arc::clone(&state);
            handle_http(stream, st);
        }
    });
    format!("http://{addr}")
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
        send_json(&mut stream, 200, &resp);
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
        send_json(&mut stream, 200, &resp);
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
        send_json(&mut stream, 200, &resp);
        return;
    }

    if method == "POST" && path == "/ruelle/v1/annotations/sync" {
        let req: AnnotationsSyncRequest = serde_json::from_slice(&body).unwrap();
        for incoming in req.annotations {
            if let Some(existing) = st.annotations.get(&incoming.note_id).cloned() {
                // Concurrent edit conflict if server changed since base_updated_at!
                let base = incoming.base_updated_at.as_deref();
                if incoming.deleted_at.is_none()
                    && base.is_some()
                    && base != Some(existing.updated_at.as_str())
                    && existing.content != incoming.content
                {
                    let merged =
                        merge_annotation_conflict(&incoming, &existing, "2026-12-07T07:30:00Z");
                    st.annotations.insert(merged.note_id.clone(), merged);
                } else {
                    st.annotations.insert(incoming.note_id.clone(), incoming);
                }
            } else {
                st.annotations.insert(incoming.note_id.clone(), incoming);
            }
        }
        let resp = AnnotationsSyncResponse {
            annotations: st.annotations.values().cloned().collect(),
            cursor: "anns-c2".into(),
        };
        send_json(&mut stream, 200, &resp);
        return;
    }

    if method == "POST" && path == "/ruelle/v1/progress/sync" {
        let req: ProgressSyncRequest = serde_json::from_slice(&body).unwrap();
        for entry in req.entries {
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
        send_json(&mut stream, 200, &resp);
        return;
    }

    if method == "GET" && path == "/ruelle/v1/library" {
        let resp = LibrarySyncResponse {
            books: st.books.clone(),
            cursor: "lib-c2".into(),
        };
        send_json(&mut stream, 200, &resp);
        return;
    }

    if method == "GET" && path.starts_with("/ruelle/v1/books/") && path.ends_with("/file") {
        let book_id = path
            .trim_start_matches("/ruelle/v1/books/")
            .trim_end_matches("/file");
        if let Some(bytes) = st.book_bytes.get(book_id).cloned() {
            st.download_order.push(book_id.to_string());
            if let Some(range) = headers.get("range") {
                let start: usize = range
                    .trim_start_matches("bytes=")
                    .trim_end_matches('-')
                    .parse()
                    .unwrap_or(0);
                let slice = &bytes[start.min(bytes.len())..];
                send_raw(&mut stream, 206, "application/epub+zip", slice);
                return;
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
    }

    send_raw(
        &mut stream,
        404,
        "application/json",
        b"{\"error\":\"not_found\"}",
    );
}

fn send_json<T: serde::Serialize>(stream: &mut TcpStream, status: u16, payload: &T) {
    let bytes = serde_json::to_vec(payload).unwrap();
    send_raw(stream, status, "application/json", &bytes);
}

fn send_raw(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        401 => "Unauthorized",
        _ => "Not Found",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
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
