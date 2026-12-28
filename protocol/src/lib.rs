//! Wire types for the Ruelle <-> Nostos sync protocol (MIT).
//!
//! Field names and semantics intentionally mirror Nostos's `NoteModel`,
//! `TopicModel`, `TopicKindModel`, `BookModel` reading progress, and Carrel
//! pairing endpoints.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

/// Nostos highlighter pen name. Never a raw hex color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HighlightColour {
    #[default]
    Sage,
    Amber,
    Blue,
    Rose,
}

impl HighlightColour {
    pub const ALL: [Self; 4] = [Self::Sage, Self::Amber, Self::Blue, Self::Rose];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sage => "sage",
            Self::Amber => "amber",
            Self::Blue => "blue",
            Self::Rose => "rose",
        }
    }

    pub fn from_name(s: &str) -> Self {
        match s {
            "amber" => Self::Amber,
            "blue" => Self::Blue,
            "rose" => Self::Rose,
            _ => Self::Sage,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sage => "Sage",
            Self::Amber => "Amber",
            Self::Blue => "Blue",
            Self::Rose => "Rose",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    #[default]
    Note,
    Passage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceAnchorKind {
    EpubCfi,
    PdfPage,
    /// Audiobook position (Nostos audiobook notes). Ruelle cannot open these,
    /// but keeps the kind so a round-trip never rewrites the anchor.
    ExternalAudioTimestamp,
    /// Any anchor kind this build does not know yet (forward compatible).
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TopicKindSource {
    Reader,
    Assistant,
    ConnectedApp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicKindDto {
    pub kind_id: String,
    pub name: String,
    pub normalized_name: String,
    pub color_key: String,
    pub sort_order: i32,
}

impl TopicKindDto {
    /// Nostos's six built-in TopicKind seed definitions.
    pub fn built_in_seeds() -> Vec<Self> {
        let seeds = [
            (
                "11111111-0000-0000-0000-000000000001",
                "Person",
                "kind-1",
                1,
            ),
            ("11111111-0000-0000-0000-000000000002", "Idea", "kind-2", 2),
            ("11111111-0000-0000-0000-000000000003", "Place", "kind-3", 3),
            ("11111111-0000-0000-0000-000000000004", "Work", "kind-4", 4),
            ("11111111-0000-0000-0000-000000000005", "Event", "kind-5", 5),
            ("11111111-0000-0000-0000-000000000006", "Field", "kind-6", 6),
        ];
        seeds
            .into_iter()
            .map(|(id, name, color_key, sort_order)| Self {
                kind_id: id.to_string(),
                name: name.to_string(),
                normalized_name: normalize_topic_name(name),
                color_key: color_key.to_string(),
                sort_order,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicDto {
    pub topic_id: String,
    pub name: String,
    pub normalized_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_source: Option<TopicKindSource>,
    pub updated_at: String,
    #[serde(default)]
    pub deleted: bool,
}

/// Nostos's exact topic normalization: trim, Unicode NFC, uppercase.
pub fn normalize_topic_name(name: &str) -> String {
    name.trim().nfc().collect::<String>().to_uppercase()
}

/// Extract unique `[[Topic]]` wikilink names from a margin note, preserving
/// first-seen order and deduplicating by `normalize_topic_name`.
pub fn extract_wikilink_topics(content: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = content;

    while let Some(start) = rest.find("[[") {
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("]]") {
            let raw = after_open[..end].trim();
            if !raw.is_empty() && !raw.contains('[') && !raw.contains(']') {
                let norm = normalize_topic_name(raw);
                if seen.insert(norm) {
                    found.push(raw.to_string());
                }
            }
            rest = &after_open[end + 2..];
        } else {
            break;
        }
    }

    found
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationDto {
    pub note_id: String,
    pub book_id: String,
    #[serde(default)]
    pub kind: NoteKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_colour: Option<HighlightColour>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfi_range: Option<String>,
    #[serde(default)]
    pub source_anchor_kind: SourceAnchorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_anchor_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passage_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passage_end: Option<String>,
    #[serde(default)]
    pub topic_ids: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
}

/// Lossless conflict merge when both Ruelle and Nostos modified `content` since
/// `base_updated_at`: preserves both texts under a dated separator and unions
/// `topic_ids` without losing either side's edits.
pub fn merge_annotation_conflict(
    local: &AnnotationDto,
    remote: &AnnotationDto,
    merged_at: &str,
) -> AnnotationDto {
    let local_text = local.content.trim();
    let remote_text = remote.content.trim();

    let merged_content = if local_text == remote_text || local_text.is_empty() {
        remote_text.to_string()
    } else if remote_text.is_empty() {
        local_text.to_string()
    } else {
        let day = merged_at.get(0..10).unwrap_or(merged_at);
        format!("{remote_text}\n\n--- Merged from Ruelle ({day}) ---\n{local_text}")
    };

    let mut topic_set: BTreeSet<String> = remote.topic_ids.iter().cloned().collect();
    for tid in &local.topic_ids {
        topic_set.insert(tid.clone());
    }

    AnnotationDto {
        note_id: remote.note_id.clone(),
        book_id: remote.book_id.clone(),
        kind: remote.kind,
        selected_text: remote
            .selected_text
            .clone()
            .or_else(|| local.selected_text.clone()),
        content: merged_content,
        highlight_colour: local.highlight_colour.or(remote.highlight_colour),
        cfi_range: remote.cfi_range.clone().or_else(|| local.cfi_range.clone()),
        source_anchor_kind: remote.source_anchor_kind,
        source_anchor_value: remote
            .source_anchor_value
            .clone()
            .or_else(|| local.source_anchor_value.clone()),
        context_before: remote
            .context_before
            .clone()
            .or_else(|| local.context_before.clone()),
        context_after: remote
            .context_after
            .clone()
            .or_else(|| local.context_after.clone()),
        passage_title: remote
            .passage_title
            .clone()
            .or_else(|| local.passage_title.clone()),
        passage_end: remote
            .passage_end
            .clone()
            .or_else(|| local.passage_end.clone()),
        topic_ids: topic_set.into_iter().collect(),
        created_at: remote.created_at.clone(),
        updated_at: merged_at.to_string(),
        base_updated_at: Some(merged_at.to_string()),
        deleted_at: None,
    }
}

// ---- Pairing ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStartRequest {
    pub device_name: String,
    pub device_pubkey: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStartResponse {
    pub pair_id: String,
    pub code: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairPollResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_cert_sha256: Option<String>,
}

// ---- Library ----

fn default_has_file() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryBookDto {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub format: String,
    #[serde(default)]
    pub file_sha256: String,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_sha256: Option<String>,
    #[serde(default)]
    pub shelf_tags: Vec<String>,
    #[serde(default)]
    pub reading_status: String,
    pub updated_at: String,
    #[serde(default)]
    pub deleted: bool,
    /// Shared by every edition of one work; omitted when the server does not
    /// know the work (then each book is its own work).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    /// False for a book Ruelle cannot open (for example a paper book); older
    /// servers omit the field and books count as having a file.
    #[serde(default = "default_has_file")]
    pub has_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySyncResponse {
    pub books: Vec<LibraryBookDto>,
    pub cursor: String,
}

// ---- Topics Sync ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicsSyncRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds_cursor: Option<String>,
    #[serde(default)]
    pub topics_upserted: Vec<TopicDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicsSyncResponse {
    #[serde(default)]
    pub topic_kinds: Vec<TopicKindDto>,
    #[serde(default)]
    pub topics: Vec<TopicDto>,
    #[serde(default)]
    pub remapped_ids: HashMap<String, String>,
    pub cursor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds_cursor: Option<String>,
}

// ---- Annotations Sync ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationsSyncRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default)]
    pub annotations: Vec<AnnotationDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationsSyncResponse {
    #[serde(default)]
    pub annotations: Vec<AnnotationDto>,
    pub cursor: String,
}

// ---- Reading Progress Sync ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEntryDto {
    pub book_id: String,
    pub locator: String,
    pub percent: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_status: Option<String>,
    /// `Some(true)` clears the book's finished state atomically on Nostos
    /// ("Read again"). `None` preserves it on finished books.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen: Option<bool>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressSyncRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    #[serde(default)]
    pub entries: Vec<ProgressEntryDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressSyncResponse {
    #[serde(default)]
    pub entries: Vec<ProgressEntryDto>,
    pub cursor: String,
}

// ---- Local Shell <-> Daemon IPC (Unix domain socket) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncReason {
    Manual,
    BookClosed,
    PreSleep,
    DownloadBook,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum DaemonRequest {
    Status,
    StartPair {
        server_url: String,
        device_name: String,
    },
    PollPair {
        server_url: String,
        pair_id: String,
    },
    SyncNow {
        reason: SyncReason,
    },
    CancelSync,
    /// Stop all network work and power Wi-Fi off now (before sleep).
    RadioOff,
    DownloadBook {
        book_id: String,
    },
    ExportMarkdown {
        output_path: String,
    },
    Unpair,
    UsbConnect,
    ReindexBooks,
    RevertToNickel,
    WifiListSaved,
    WifiScan,
    WifiConnect {
        ssid: String,
        password: String,
    },
    /// Ask the Ruelle website whether a newer Ruelle exists (explicit tap).
    CheckUpdate,
    /// Download, verify and install this Ruelle version (explicit tap).
    InstallUpdate {
        version: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfoDto {
    pub current: String,
    pub latest: String,
    pub available: bool,
    #[serde(default)]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetworkDto {
    pub ssid: String,
    pub signal: i32,
    pub secured: bool,
    pub saved: bool,
}

/// Error text of a sync that the user stopped.
pub const SYNC_CANCELLED: &str = "sync cancelled";

/// Step keys `ruelled` reports over the existing `sync_progress` IPC field
/// while a sync runs, in the same order as the shell's fixed Sync steps.
/// A key can be followed by a space and a count, such as `books 2 of 10`.
pub const SYNC_STEP_WIFI: &str = "wifi";
pub const SYNC_STEP_LIBRARY: &str = "library";
pub const SYNC_STEP_TOPICS: &str = "topics";
pub const SYNC_STEP_NOTES: &str = "notes";
pub const SYNC_STEP_PROGRESS: &str = "progress";
pub const SYNC_STEP_BOOKS: &str = "books";
pub const SYNC_STEP_WIFI_OFF: &str = "wifi_off";

pub const SYNC_STEP_KEYS: [&str; 7] = [
    SYNC_STEP_WIFI,
    SYNC_STEP_LIBRARY,
    SYNC_STEP_TOPICS,
    SYNC_STEP_NOTES,
    SYNC_STEP_PROGRESS,
    SYNC_STEP_BOOKS,
    SYNC_STEP_WIFI_OFF,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSummaryDto {
    #[serde(default)]
    pub topics_pushed: usize,
    pub topics_pulled: usize,
    pub topics_remapped: usize,
    pub annotations_pushed: usize,
    pub annotations_pulled: usize,
    pub progress_pushed: usize,
    pub progress_pulled: usize,
    pub books_updated: usize,
    pub books_downloaded: usize,
    #[serde(default)]
    pub books_skipped_space: usize,
    #[serde(default)]
    pub books_failed: usize,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_space_notice: Option<String>,
    #[serde(default)]
    pub steps: Vec<String>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DaemonResponse {
    Ok {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pair: Option<PairStartResponse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pair_poll: Option<PairPollResponse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sync: Option<SyncSummaryDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sync_progress: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        wifi_networks: Vec<WifiNetworkDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update: Option<UpdateInfoDto>,
    },
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_normalization_folds_unicode_and_whitespace() {
        assert_eq!(normalize_topic_name("  Stoicism "), "STOICISM");
        assert_eq!(normalize_topic_name("Cafe\u{0301}"), "CAFÉ");
        assert_eq!(
            normalize_topic_name("café"),
            normalize_topic_name("Cafe\u{0301}")
        );
    }

    #[test]
    fn extracts_unique_wikilink_topics_case_insensitively() {
        let note = "Connects [[Stoicism]] with [[Inner Citadel]] and [[stoicism]] again.";
        assert_eq!(
            extract_wikilink_topics(note),
            vec!["Stoicism".to_string(), "Inner Citadel".to_string()]
        );
    }

    #[test]
    fn built_in_topic_kinds_match_nostos_seeds() {
        let seeds = TopicKindDto::built_in_seeds();
        assert_eq!(seeds.len(), 6);
        assert_eq!(seeds[0].name, "Person");
        assert_eq!(seeds[0].color_key, "kind-1");
        assert_eq!(seeds[5].name, "Field");
        assert_eq!(seeds[5].color_key, "kind-6");
    }

    #[test]
    fn highlight_colour_defaults_to_sage_matching_nostos() {
        assert_eq!(HighlightColour::default(), HighlightColour::Sage);
        assert_eq!(HighlightColour::ALL[0], HighlightColour::Sage);
        assert_eq!(HighlightColour::from_name("sage"), HighlightColour::Sage);
        assert_eq!(HighlightColour::from_name("amber"), HighlightColour::Amber);
        assert_eq!(HighlightColour::from_name("unknown"), HighlightColour::Sage);
    }

    #[test]
    fn highlight_colour_serializes_as_nostos_pen_name() {
        let dto = AnnotationDto {
            note_id: "0194-test".into(),
            book_id: "book-1".into(),
            kind: NoteKind::Note,
            selected_text: Some("The soul becomes dyed with the color of its thoughts.".into()),
            content: "Compare with [[Stoicism]]".into(),
            highlight_colour: Some(HighlightColour::Sage),
            cfi_range: Some("epubcfi(/6/4!/4/2,/1:0,/1:52)".into()),
            source_anchor_kind: SourceAnchorKind::EpubCfi,
            source_anchor_value: Some("epubcfi(/6/4!/4/2,/1:0)".into()),
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec!["topic-1".into()],
            created_at: "2026-12-06T20:00:00Z".into(),
            updated_at: "2026-12-06T20:00:00Z".into(),
            base_updated_at: None,
            deleted_at: None,
        };
        let json = serde_json::to_string(&dto).unwrap();
        assert!(json.contains("\"highlight_colour\":\"sage\""));
        assert!(json.contains("\"source_anchor_kind\":\"epub_cfi\""));
    }

    #[test]
    fn conflict_merge_preserves_both_margin_notes_and_unions_topics() {
        let base = AnnotationDto {
            note_id: "n-1".into(),
            book_id: "b-1".into(),
            kind: NoteKind::Note,
            selected_text: Some("retire into thyself".into()),
            content: "From Ruelle offline".into(),
            highlight_colour: Some(HighlightColour::Amber),
            cfi_range: Some("epubcfi(/6/2!/4/2,/1:0,/1:19)".into()),
            source_anchor_kind: SourceAnchorKind::EpubCfi,
            source_anchor_value: None,
            context_before: None,
            context_after: None,
            passage_title: None,
            passage_end: None,
            topic_ids: vec!["t-a".into(), "t-b".into()],
            created_at: "2026-12-06T10:00:00Z".into(),
            updated_at: "2026-12-06T12:00:00Z".into(),
            base_updated_at: Some("2026-12-06T10:00:00Z".into()),
            deleted_at: None,
        };
        let mut remote = base.clone();
        remote.content = "Edited on Nostos web".into();
        remote.topic_ids = vec!["t-b".into(), "t-c".into()];
        remote.updated_at = "2026-12-06T11:30:00Z".into();

        let merged = merge_annotation_conflict(&base, &remote, "2026-12-06T12:05:00Z");
        assert!(merged.content.contains("Edited on Nostos web"));
        assert!(merged.content.contains("From Ruelle offline"));
        assert!(merged.content.contains("2026-12-06"));
        assert_eq!(merged.topic_ids, vec!["t-a", "t-b", "t-c"]);
    }
}
