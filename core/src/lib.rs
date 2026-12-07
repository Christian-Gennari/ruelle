//! Pure-Rust Ruelle domain state: library, reading state, highlights, margin
//! notes, and Nostos topics / topic kinds. Zero display or OS dependencies.

use ruelle_protocol::{
    extract_wikilink_topics, normalize_topic_name, HighlightColour, TopicKindDto,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    FirstRun,
    Library,
    Topics,
    Reader,
}

#[derive(Debug, Clone)]
pub struct Book {
    pub id: String,
    pub title: String,
    pub author: String,
    pub percent: u8,
    pub current_page: u32,
    pub total_pages: u32,
    pub chapter_title: String,
    pub paragraphs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Topic {
    pub id: String,
    pub name: String,
    pub normalized_name: String,
    pub kind_id: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Highlight {
    pub id: String,
    pub book_id: String,
    pub paragraph_index: usize,
    pub selected_text: String,
    pub note: String,
    pub colour: HighlightColour,
    pub topic_ids: Vec<String>,
    pub synced: bool,
}

#[derive(Debug, Clone)]
pub struct AppState {
    pub screen: Screen,
    pub books: Vec<Book>,
    pub active_book_index: usize,
    pub topic_kinds: Vec<TopicKindDto>,
    pub topics: Vec<Topic>,
    pub active_kind_filter: Option<String>,
    pub highlights: Vec<Highlight>,
    pub active_highlight_index: Option<usize>,
    pub battery_percent: u8,
    pub nostos_connected: bool,
}

impl AppState {
    /// Rich literary sample state used by the e-ink simulator and UI tests.
    pub fn sample() -> Self {
        let topic_kinds = TopicKindDto::built_in_seeds();
        let person_id = topic_kinds[0].kind_id.clone();
        let idea_id = topic_kinds[1].kind_id.clone();
        let place_id = topic_kinds[2].kind_id.clone();
        let work_id = topic_kinds[3].kind_id.clone();

        let topics = vec![
            Topic {
                id: "t-stoicism".into(),
                name: "Stoicism".into(),
                normalized_name: normalize_topic_name("Stoicism"),
                kind_id: Some(idea_id.clone()),
                description: Some(
                    "Attention to what lies within our own will, and equanimity toward what does not."
                        .into(),
                ),
            },
            Topic {
                id: "t-homecoming".into(),
                name: "Homecoming".into(),
                normalized_name: normalize_topic_name("Homecoming"),
                kind_id: Some(idea_id.clone()),
                description: Some(
                    "Nostos: returning to what endures after long wandering.".into(),
                ),
            },
            Topic {
                id: "t-marcus".into(),
                name: "Marcus Aurelius".into(),
                normalized_name: normalize_topic_name("Marcus Aurelius"),
                kind_id: Some(person_id),
                description: Some("Roman emperor and Stoic diarist (121–180 CE).".into()),
            },
            Topic {
                id: "t-solitude".into(),
                name: "Solitude".into(),
                normalized_name: normalize_topic_name("Solitude"),
                kind_id: Some(idea_id),
                description: Some(
                    "Montaigne's back shop of the mind: quiet space reserved for oneself.".into(),
                ),
            },
            Topic {
                id: "t-ithaca".into(),
                name: "Ithaca".into(),
                normalized_name: normalize_topic_name("Ithaca"),
                kind_id: Some(place_id),
                description: None,
            },
            Topic {
                id: "t-essays".into(),
                name: "Essais".into(),
                normalized_name: normalize_topic_name("Essais"),
                kind_id: Some(work_id),
                description: None,
            },
        ];

        let books = vec![
            Book {
                id: "b-meditations".into(),
                title: "Meditations".into(),
                author: "Marcus Aurelius".into(),
                percent: 42,
                current_page: 64,
                total_pages: 152,
                chapter_title: "Book IV — The Inner Citadel".into(),
                paragraphs: vec![
                    "Men seek retreats for themselves, houses in the country, sea-shores, and mountains; and thou too art wont to desire such things very much. But this is altogether a mark of the most common sort of men, for it is in thy power whenever thou shalt choose to retire into thyself.".into(),
                    "For nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul, particularly when he has within him such thoughts that by looking into them he is immediately in perfect tranquillity.".into(),
                    "Constantly then give to thyself this retreat, and renew thyself; and let thy principles be brief and fundamental, which, as soon as thou shalt recur to them, will be sufficient to cleanse the soul completely.".into(),
                ],
            },
            Book {
                id: "b-essays".into(),
                title: "Complete Essays".into(),
                author: "Michel de Montaigne".into(),
                percent: 18,
                current_page: 112,
                total_pages: 620,
                chapter_title: "I.39 — Of Solitude".into(),
                paragraphs: vec![
                    "We must reserve a back shop all our own, entirely free, in which to establish our real liberty and our principal retreat and solitude.".into(),
                ],
            },
            Book {
                id: "b-odyssey".into(),
                title: "The Odyssey".into(),
                author: "Homer".into(),
                percent: 76,
                current_page: 318,
                total_pages: 418,
                chapter_title: "Book XIII — Return to Ithaca".into(),
                paragraphs: vec![
                    "Tell me, Muse, of the man of many turns, who wandered far and wide after he had sacked the sacred citadel of Troy.".into(),
                ],
            },
            Book {
                id: "b-notes-on-craft".into(),
                title: "The Elements of Typographic Style".into(),
                author: "Robert Bringhurst".into(),
                percent: 100,
                current_page: 398,
                total_pages: 398,
                chapter_title: "Chapter 2 — Rhythm & Proportion".into(),
                paragraphs: vec![
                    "Typography exists to honor content.".into(),
                ],
            },
        ];

        let highlights = vec![
            Highlight {
                id: "h-1".into(),
                book_id: "b-meditations".into(),
                paragraph_index: 1,
                selected_text: "nowhere either with more quiet or more freedom from trouble does a man retire than into his own soul".into(),
                note: "Direct echo of Montaigne's back shop — compare with [[Solitude]] and [[Stoicism]].".into(),
                colour: HighlightColour::Amber,
                topic_ids: vec!["t-stoicism".into(), "t-solitude".into(), "t-marcus".into()],
                synced: false,
            },
            Highlight {
                id: "h-2".into(),
                book_id: "b-essays".into(),
                paragraph_index: 0,
                selected_text: "reserve a back shop all our own, entirely free".into(),
                note: "The exact metaphor behind a quiet reading alcove.".into(),
                colour: HighlightColour::Sage,
                topic_ids: vec!["t-solitude".into(), "t-essays".into()],
                synced: false,
            },
            Highlight {
                id: "h-3".into(),
                book_id: "b-odyssey".into(),
                paragraph_index: 0,
                selected_text: "the man of many turns, who wandered far and wide".into(),
                note: "Root of Nostos — returning home changed.".into(),
                colour: HighlightColour::Blue,
                topic_ids: vec!["t-homecoming".into(), "t-ithaca".into()],
                synced: true,
            },
        ];

        Self {
            screen: Screen::FirstRun,
            books,
            active_book_index: 0,
            topic_kinds,
            topics,
            active_kind_filter: None,
            highlights,
            active_highlight_index: Some(0),
            battery_percent: 84,
            nostos_connected: true,
        }
    }

    pub fn pending_sync_count(&self) -> usize {
        self.highlights.iter().filter(|h| !h.synced).count()
    }

    pub fn active_book(&self) -> &Book {
        &self.books[self.active_book_index]
    }

    pub fn highlights_for_book(&self, book_id: &str) -> usize {
        self.highlights
            .iter()
            .filter(|h| h.book_id == book_id)
            .count()
    }

    pub fn highlights_for_topic(&self, topic_id: &str) -> usize {
        self.highlights
            .iter()
            .filter(|h| h.topic_ids.iter().any(|id| id == topic_id))
            .count()
    }

    pub fn kind_name(&self, kind_id: Option<&str>) -> Option<&str> {
        let id = kind_id?;
        self.topic_kinds
            .iter()
            .find(|k| k.kind_id == id)
            .map(|k| k.name.as_str())
    }

    pub fn topic_name(&self, topic_id: &str) -> Option<&str> {
        self.topics
            .iter()
            .find(|t| t.id == topic_id)
            .map(|t| t.name.as_str())
    }

    pub fn filtered_topics(&self, query: &str) -> Vec<&Topic> {
        let norm_query = normalize_topic_name(query);
        self.topics
            .iter()
            .filter(|t| {
                if let Some(ref kind) = self.active_kind_filter {
                    if t.kind_id.as_deref() != Some(kind.as_str()) {
                        return false;
                    }
                }
                if norm_query.is_empty() {
                    true
                } else {
                    t.normalized_name.contains(&norm_query)
                }
            })
            .collect()
    }

    /// Ensure a topic exists by Nostos's normalized identity; returns its ID.
    pub fn ensure_topic(&mut self, name: &str, kind_id: Option<String>) -> String {
        let norm = normalize_topic_name(name);
        if let Some(existing) = self.topics.iter().find(|t| t.normalized_name == norm) {
            return existing.id.clone();
        }
        let id = format!("t-local-{}", self.topics.len() + 1);
        self.topics.push(Topic {
            id: id.clone(),
            name: name.trim().to_string(),
            normalized_name: norm,
            kind_id,
            description: None,
        });
        id
    }

    /// Add a highlight with optional margin note; automatically parses `[[Topic]]`
    /// wikilinks and attaches matching (or newly created) topics.
    pub fn add_highlight(
        &mut self,
        book_id: String,
        paragraph_index: usize,
        selected_text: String,
        note: String,
        colour: HighlightColour,
        mut topic_ids: Vec<String>,
    ) -> usize {
        for linked_name in extract_wikilink_topics(&note) {
            let tid = self.ensure_topic(&linked_name, None);
            if !topic_ids.contains(&tid) {
                topic_ids.push(tid);
            }
        }
        let id = format!("h-local-{}", self.highlights.len() + 1);
        self.highlights.push(Highlight {
            id,
            book_id,
            paragraph_index,
            selected_text,
            note,
            colour,
            topic_ids,
            synced: false,
        });
        let idx = self.highlights.len() - 1;
        self.active_highlight_index = Some(idx);
        idx
    }

    pub fn set_active_highlight_colour(&mut self, colour: HighlightColour) {
        if let Some(idx) = self.active_highlight_index {
            if let Some(h) = self.highlights.get_mut(idx) {
                h.colour = colour;
                h.synced = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_highlight_links_existing_and_new_wikilink_topics() {
        let mut state = AppState::sample();
        let initial_topics = state.topics.len();

        let idx = state.add_highlight(
            "b-meditations".into(),
            2,
            "renew thyself".into(),
            "Ties [[stoicism]] to [[Inner Citadel]]".into(),
            HighlightColour::Rose,
            vec![],
        );

        let h = &state.highlights[idx];
        assert!(!h.synced);
        assert_eq!(h.colour, HighlightColour::Rose);
        assert!(h.topic_ids.contains(&"t-stoicism".to_string()));
        assert_eq!(state.topics.len(), initial_topics + 1);
        assert!(state
            .topics
            .iter()
            .any(|t| t.normalized_name == "INNER CITADEL"));
    }

    #[test]
    fn topics_filter_by_kind_and_prefix() {
        let mut state = AppState::sample();
        let idea_id = state.topic_kinds[1].kind_id.clone();
        state.active_kind_filter = Some(idea_id);
        let ideas = state.filtered_topics("");
        assert_eq!(ideas.len(), 3);

        let matching = state.filtered_topics("sto");
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].name, "Stoicism");
    }
}
