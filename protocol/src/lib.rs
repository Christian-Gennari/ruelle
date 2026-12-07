//! Wire types for the Ruelle <-> Nostos sync protocol (MIT).
//!
//! Field names and semantics intentionally mirror Nostos's `NoteModel`,
//! `TopicModel`, `TopicKindModel`, and Carrel pairing endpoints.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Nostos highlighter pen name. Never a raw hex color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HighlightColour {
    #[default]
    Amber,
    Sage,
    Blue,
    Rose,
}

impl HighlightColour {
    pub const ALL: [Self; 4] = [Self::Amber, Self::Sage, Self::Blue, Self::Rose];

    pub fn label(self) -> &'static str {
        match self {
            Self::Amber => "Amber",
            Self::Sage => "Sage",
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
    #[default]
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
    let mut seen = std::collections::HashSet::new();
    let mut rest = content;

    while let Some(start) = rest.find("[[") {
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("]]") {
            let raw = after_open[..end].trim();
            if !raw.is_empty() && !raw.contains('|') && !raw.contains('\n') {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEntryDto {
    pub book_id: String,
    pub locator: String,
    pub percent: f32,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryBookDto {
    pub book_id: String,
    pub title: String,
    pub author: String,
    pub format: String,
    pub file_sha256: String,
    pub file_size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_sha256: Option<String>,
    #[serde(default)]
    pub shelf_tags: Vec<String>,
    pub reading_status: String,
    pub updated_at: String,
    #[serde(default)]
    pub deleted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_normalization_folds_unicode_and_whitespace() {
        assert_eq!(normalize_topic_name("  gulligt "), "GULLIGT");
        assert_eq!(normalize_topic_name("Gulligt"), "GULLIGT");
        // NFD e + combining acute vs NFC é
        let nfd = "cafe\u{0301}";
        let nfc = "caf\u{00e9}";
        assert_eq!(normalize_topic_name(nfd), normalize_topic_name(nfc));
        assert_eq!(normalize_topic_name("åäö"), "ÅÄÖ");
    }

    #[test]
    fn extracts_unique_wikilink_topics_case_insensitively() {
        let note =
            "Connects [[Stoicism]] to [[homecoming]] and again [[stoicism]] plus [[Återkomst]].";
        assert_eq!(
            extract_wikilink_topics(note),
            vec!["Stoicism", "homecoming", "Återkomst"]
        );
    }

    #[test]
    fn highlight_colour_serializes_as_nostos_pen_name() {
        assert_eq!(
            serde_json::to_string(&HighlightColour::Amber).unwrap(),
            "\"amber\""
        );
        assert_eq!(
            serde_json::to_string(&HighlightColour::Sage).unwrap(),
            "\"sage\""
        );
        assert_eq!(
            serde_json::to_string(&HighlightColour::Blue).unwrap(),
            "\"blue\""
        );
        assert_eq!(
            serde_json::to_string(&HighlightColour::Rose).unwrap(),
            "\"rose\""
        );
    }

    #[test]
    fn built_in_topic_kinds_match_nostos_seeds() {
        let kinds = TopicKindDto::built_in_seeds();
        assert_eq!(kinds.len(), 6);
        assert_eq!(kinds[0].name, "Person");
        assert_eq!(kinds[0].kind_id, "11111111-0000-0000-0000-000000000001");
        assert_eq!(kinds[5].name, "Field");
        assert_eq!(kinds[5].color_key, "kind-6");
    }
}
