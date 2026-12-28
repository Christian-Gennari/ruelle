//! Cross-repository JSON wire contract tests pinning the exact payloads emitted
//! by Nostos's `/ruelle/v1` endpoints (`Nostos.Product/Services/Ruelle/RuelleWire.cs`,
//! Christian-Gennari/Nostos#1865) against `ruelle-protocol` deserializers.

use ruelle_protocol::{
    AnnotationsSyncResponse, HighlightColour, LibraryBookDto, LibrarySyncResponse, NoteKind,
    PairPollResponse, PairStartResponse, ProgressSyncResponse, SourceAnchorKind, TopicKindSource,
    TopicsSyncResponse,
};

#[test]
fn deserializes_nostos_pair_start_and_poll_payloads() {
    let start_json = r#"{
        "pair_id": "0194f000-1111-7222-8333-444444444444",
        "code": "K7Q-4MZ",
        "expires_at": "2026-12-07T06:55:00Z"
    }"#;
    let start: PairStartResponse = serde_json::from_str(start_json).unwrap();
    assert_eq!(start.code, "K7Q-4MZ");
    assert_eq!(start.expires_at, "2026-12-07T06:55:00Z");

    let pending_json = r#"{"status":"pending"}"#;
    let pending: PairPollResponse = serde_json::from_str(pending_json).unwrap();
    assert_eq!(pending.status, "pending");
    assert!(pending.token.is_none());

    let approved_json = r#"{"status":"approved","token":"crl_abc1234567890"}"#;
    let approved: PairPollResponse = serde_json::from_str(approved_json).unwrap();
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.token.as_deref(), Some("crl_abc1234567890"));
}

#[test]
fn library_book_work_and_has_file_round_trip_with_old_server_defaults() {
    let old_json = r#"{
        "_comment": "old server: neither work_id nor has_file",
        "book_id": "b-old",
        "title": "Old",
        "author": "Server",
        "format": "epub",
        "updated_at": "2026-12-07T06:00:00Z"
    }"#;
    let old: LibraryBookDto = serde_json::from_str(old_json).unwrap();
    assert_eq!(old.work_id, None);
    assert!(old.has_file);

    let new_json = r#"{
        "book_id": "b-pdf",
        "title": "Postmodern Ethics",
        "author": "Zygmunt Bauman",
        "format": "pdf",
        "updated_at": "2026-12-07T06:00:00Z",
        "work_id": "11111111-1111-7111-8111-111111111111",
        "has_file": false
    }"#;
    let parsed: LibraryBookDto = serde_json::from_str(new_json).unwrap();
    assert_eq!(
        parsed.work_id.as_deref(),
        Some("11111111-1111-7111-8111-111111111111")
    );
    assert!(!parsed.has_file);

    let round_tripped_json = serde_json::to_string(&parsed).unwrap();
    let round_tripped: LibraryBookDto = serde_json::from_str(&round_tripped_json).unwrap();
    assert_eq!(round_tripped, parsed);
}

#[test]
fn deserializes_nostos_library_topics_annotations_and_progress_payloads() {
    let library_json = r#"{
        "books": [{
            "book_id": "22222222-0000-0000-0000-000000000001",
            "title": "Meditations",
            "author": "Marcus Aurelius",
            "format": "epub",
            "file_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "file_size": 420192,
            "cover_sha256": "abcd1234ef567890",
            "shelf_tags": ["Philosophy", "Stoicism"],
            "reading_status": "reading",
            "updated_at": "2026-12-07T06:00:00Z",
            "deleted": false
        }],
        "cursor": "2026-12-07T06:00:01Z"
    }"#;
    let lib: LibrarySyncResponse = serde_json::from_str(library_json).unwrap();
    assert_eq!(lib.books.len(), 1);
    assert_eq!(lib.books[0].shelf_tags, vec!["Philosophy", "Stoicism"]);
    assert_eq!(lib.books[0].work_id, None);
    assert!(lib.books[0].has_file);

    let topics_json = r#"{
        "topic_kinds": [{
            "kind_id": "11111111-0000-0000-0000-000000000002",
            "name": "Idea",
            "normalized_name": "IDEA",
            "color_key": "kind-2",
            "sort_order": 2
        }],
        "topics": [{
            "topic_id": "33333333-0000-0000-0000-000000000001",
            "name": "Stoicism",
            "normalized_name": "STOICISM",
            "description": "Virtue ethics",
            "kind_id": "11111111-0000-0000-0000-000000000002",
            "kind_source": "reader",
            "updated_at": "2026-12-07T06:00:00Z",
            "deleted": false
        }],
        "remapped_ids": {
            "local-dup-id": "33333333-0000-0000-0000-000000000001"
        },
        "cursor": "2026-12-07T06:00:01Z",
        "kinds_cursor": "2026-12-07T06:00:01Z"
    }"#;
    let topics: TopicsSyncResponse = serde_json::from_str(topics_json).unwrap();
    assert_eq!(topics.topic_kinds.len(), 1);
    assert_eq!(topics.topics[0].kind_source, Some(TopicKindSource::Reader));
    assert_eq!(
        topics.remapped_ids.get("local-dup-id").map(String::as_str),
        Some("33333333-0000-0000-0000-000000000001")
    );

    let annotations_json = r#"{
        "annotations": [{
            "note_id": "44444444-0000-0000-0000-000000000001",
            "book_id": "22222222-0000-0000-0000-000000000001",
            "kind": "note",
            "selected_text": "Retire into thyself.",
            "content": "Inner calm [[Stoicism]]",
            "highlight_colour": "sage",
            "cfi_range": "epubcfi(/6/4!/4/2,/1:0,/1:20)",
            "source_anchor_kind": "epub_cfi",
            "source_anchor_value": "epubcfi(/6/4!/4/2,/1:0)",
            "topic_ids": ["33333333-0000-0000-0000-000000000001"],
            "created_at": "2026-12-07T05:30:00Z",
            "updated_at": "2026-12-07T05:35:00Z",
            "base_updated_at": "2026-12-07T05:35:00Z"
        }],
        "cursor": "2026-12-07T06:00:02Z"
    }"#;
    let anns: AnnotationsSyncResponse = serde_json::from_str(annotations_json).unwrap();
    assert_eq!(anns.annotations.len(), 1);
    assert_eq!(anns.annotations[0].kind, NoteKind::Note);
    assert_eq!(
        anns.annotations[0].highlight_colour,
        Some(HighlightColour::Sage)
    );
    assert_eq!(
        anns.annotations[0].source_anchor_kind,
        SourceAnchorKind::EpubCfi
    );

    let progress_json = r#"{
        "entries": [{
            "book_id": "22222222-0000-0000-0000-000000000001",
            "locator": "epubcfi(/6/10!/4/4,/1:0)",
            "percent": 41,
            "reading_status": "reading",
            "updated_at": "2026-12-07T06:00:00Z"
        }],
        "cursor": "2026-12-07T06:00:03Z"
    }"#;
    let prog: ProgressSyncResponse = serde_json::from_str(progress_json).unwrap();
    assert_eq!(prog.entries.len(), 1);
    assert_eq!(prog.entries[0].percent as i32, 41);
    assert_eq!(prog.entries[0].reading_status.as_deref(), Some("reading"));
}

/// Nostos sends audiobook notes with `external_audio_timestamp` anchors; a
/// single such note used to fail the whole annotations sync. Unknown future
/// anchor kinds must also parse (as `Unknown`) instead of aborting sync.
#[test]
fn annotations_accept_audio_and_unknown_anchor_kinds() {
    let json = r#"{
        "annotations": [
            {
                "note_id": "44444444-0000-0000-0000-000000000001",
                "book_id": "22222222-0000-0000-0000-000000000001",
                "kind": "note",
                "text": "Listened note",
                "note": null,
                "highlight_colour": null,
                "source_anchor_kind": "external_audio_timestamp",
                "source_anchor_value": "1234",
                "topic_ids": [],
                "created_at": "2026-12-07T05:30:00Z",
                "updated_at": "2026-12-07T05:35:00Z",
                "base_updated_at": "2026-12-07T05:35:00Z"
            },
            {
                "note_id": "44444444-0000-0000-0000-000000000002",
                "book_id": "22222222-0000-0000-0000-000000000001",
                "kind": "passage",
                "text": "Future anchor",
                "note": null,
                "highlight_colour": "rose",
                "source_anchor_kind": "some_future_anchor",
                "source_anchor_value": "x",
                "topic_ids": [],
                "created_at": "2026-12-07T05:30:00Z",
                "updated_at": "2026-12-07T05:35:00Z",
                "base_updated_at": "2026-12-07T05:35:00Z"
            }
        ],
        "cursor": "2026-12-07T06:00:02Z"
    }"#;
    let anns: AnnotationsSyncResponse = serde_json::from_str(json).unwrap();
    assert_eq!(
        anns.annotations[0].source_anchor_kind,
        SourceAnchorKind::ExternalAudioTimestamp
    );
    assert_eq!(
        serde_json::to_value(anns.annotations[0].source_anchor_kind).unwrap(),
        "external_audio_timestamp"
    );
    assert_eq!(
        anns.annotations[1].source_anchor_kind,
        SourceAnchorKind::Unknown
    );
}

#[test]
fn progress_reopen_is_omitted_when_none_and_round_trips_when_true() {
    use ruelle_protocol::ProgressEntryDto;

    let preserved = ProgressEntryDto {
        book_id: "book-1".into(),
        locator: "epubcfi(/6/10!/4/4,/1:0)".into(),
        percent: 56.0,
        reading_status: Some("finished".into()),
        reopen: None,
        updated_at: "2026-12-28T10:00:00Z".into(),
    };
    let json = serde_json::to_string(&preserved).unwrap();
    assert!(
        !json.contains("\"reopen\""),
        "None must be omitted from JSON: {json}"
    );
    let parsed: ProgressEntryDto = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.reopen, None);

    let old_server_true = r#"{
        "book_id": "book-1",
        "locator": "epubcfi(/6/10!/4/4,/1:0)",
        "percent": 12,
        "reading_status": "reading",
        "reopen": true,
        "updated_at": "2026-12-28T10:05:00Z"
    }"#;
    let parsed: ProgressEntryDto = serde_json::from_str(old_server_true).unwrap();
    assert_eq!(parsed.reopen, Some(true));
    let round_trip = serde_json::to_string(&parsed).unwrap();
    assert!(round_trip.contains("\"reopen\":true"), "{round_trip}");
    let again: ProgressEntryDto = serde_json::from_str(&round_trip).unwrap();
    assert_eq!(again, parsed);

    let old_server_omitted = r#"{
        "book_id": "book-1",
        "locator": "epubcfi(/6/10!/4/4,/1:0)",
        "percent": 56,
        "reading_status": "finished",
        "updated_at": "2026-12-07T10:05:00Z"
    }"#;
    let parsed: ProgressEntryDto = serde_json::from_str(old_server_omitted).unwrap();
    assert_eq!(parsed.reopen, None);
    assert_eq!(parsed.reading_status.as_deref(), Some("finished"));
}
