//! End-to-end Nostos sync test suite for `ruelled` against an in-process mock
//! Nostos `/ruelle/v1` HTTP server.

use ruelle_core::store::{NewAnnotation, RuelleStore, StoredProgress};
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
}

impl RadioGate for CountingRadio {
    fn power_on(&mut self) -> Result<(), String> {
        self.on_calls += 1;
        self.is_on = true;
        Ok(())
    }

    fn power_off(&mut self) -> Result<(), String> {
        self.off_calls += 1;
        self.is_on = false;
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
            }],
            book_bytes,
            truncate_first_download: true,
            topics,
            annotations: HashMap::new(),
            progress,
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
