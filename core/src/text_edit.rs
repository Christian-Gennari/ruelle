//! Caret and editing rules shared by every text field of the on-screen
//! keyboard.

use crate::{AppState, Screen, WifiEditField};

/// The text field that receives typed characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    LibrarySearch,
    BookSearch,
    TopicSearch,
    Note,
    PairUrl,
    WifiSsid,
    WifiPassword,
}

/// One edit at the caret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEdit<'a> {
    Insert(&'a str),
    Backspace,
    DeleteWord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretMove {
    Left,
    Right,
    WordLeft,
    WordRight,
    /// Byte index in the field's text.
    To(usize),
}

/// Caret position, kept as the number of bytes after it. A field whose text
/// is replaced or cleared by other code therefore keeps a caret at the end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Caret {
    field: Option<TextField>,
    after: usize,
}

impl Caret {
    /// Byte index of the caret in `text`, always on a character boundary.
    pub fn index(self, text: &str) -> usize {
        let mut i = text.len().saturating_sub(self.after);
        while !text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

fn word_left(text: &str, from: usize) -> usize {
    let trimmed = text[..from].trim_end();
    trimmed
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8())
}

fn word_right(text: &str, from: usize) -> usize {
    let rest = &text[from..];
    let start = rest.len() - rest.trim_start().len();
    rest[start..]
        .find(char::is_whitespace)
        .map_or(text.len(), |i| from + start + i)
}

impl AppState {
    pub fn active_text_field(&self) -> Option<TextField> {
        match self.screen {
            Screen::Library if self.library_search_open => Some(TextField::LibrarySearch),
            Screen::BookSearch => Some(TextField::BookSearch),
            Screen::TopicPicker => Some(TextField::TopicSearch),
            Screen::NoteComposer => Some(TextField::Note),
            Screen::Pair if self.pair_editing_url => Some(TextField::PairUrl),
            Screen::Wifi => match self.wifi_editing {
                WifiEditField::Ssid => Some(TextField::WifiSsid),
                WifiEditField::Password => Some(TextField::WifiPassword),
                WifiEditField::None => None,
            },
            _ => None,
        }
    }

    fn field_text(&mut self, field: TextField) -> &mut String {
        match field {
            TextField::LibrarySearch => &mut self.library_search_query,
            TextField::BookSearch => &mut self.book_search_query,
            TextField::TopicSearch => &mut self.topic_search_query,
            TextField::Note => &mut self.note_draft,
            TextField::PairUrl => &mut self.nostos_server_url,
            TextField::WifiSsid => &mut self.wifi_ssid_draft,
            TextField::WifiPassword => &mut self.wifi_password_draft,
        }
    }

    /// Put the caret at the end when another field became active. Returns
    /// whether that happened.
    pub fn sync_caret(&mut self) -> bool {
        let field = self.active_text_field();
        if self.caret.field == field {
            return false;
        }
        self.caret = Caret { field, after: 0 };
        true
    }

    /// Apply `edit` at the caret of the active field. Returns whether the
    /// text changed.
    pub fn edit_text(&mut self, edit: TextEdit<'_>) -> bool {
        self.sync_caret();
        let Some(field) = self.caret.field else {
            return false;
        };
        let caret = self.caret;
        let text = self.field_text(field);
        let at = caret.index(text);
        let after = text.len() - at;
        let changed = match edit {
            TextEdit::Insert(s) => {
                text.insert_str(at, s);
                !s.is_empty()
            }
            TextEdit::Backspace => text[..at].chars().next_back().is_some_and(|c| {
                text.remove(at - c.len_utf8());
                true
            }),
            TextEdit::DeleteWord => {
                let from = word_left(text, at);
                text.replace_range(from..at, "");
                from < at
            }
        };
        self.caret.after = after;
        if changed {
            match field {
                TextField::LibrarySearch => self.library_page = 0,
                TextField::BookSearch => self.run_book_search(),
                _ => {}
            }
        }
        changed
    }

    /// Move the caret of the active field. Returns whether it moved.
    pub fn move_caret(&mut self, to: CaretMove) -> bool {
        self.sync_caret();
        let Some(field) = self.caret.field else {
            return false;
        };
        let caret = self.caret;
        let text = self.field_text(field);
        let at = caret.index(text);
        let mut next = match to {
            CaretMove::Left => at - text[..at].chars().next_back().map_or(0, char::len_utf8),
            CaretMove::Right => at + text[at..].chars().next().map_or(0, char::len_utf8),
            CaretMove::WordLeft => word_left(text, at),
            CaretMove::WordRight => word_right(text, at),
            CaretMove::To(i) => i.min(text.len()),
        };
        while !text.is_char_boundary(next) {
            next -= 1;
        }
        self.caret.after = text.len() - next;
        next != at
    }

    /// Byte index of the caret in the note draft.
    pub(crate) fn note_caret(&self) -> usize {
        match self.caret.field {
            Some(TextField::Note) => self.caret.index(&self.note_draft),
            _ => self.note_draft.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(text: &str) -> AppState {
        let mut state = AppState::sample();
        state.screen = Screen::NoteComposer;
        state.note_draft = text.into();
        state.sync_caret();
        state
    }

    #[test]
    fn edits_happen_at_the_caret_without_losing_the_text_after_it() {
        let mut s = note("Größe är åtta");
        assert!(s.move_caret(CaretMove::To("Größe".len())));
        assert!(s.edit_text(TextEdit::Backspace));
        assert!(s.edit_text(TextEdit::Backspace));
        assert_eq!(s.note_draft, "Grö är åtta");
        assert!(s.edit_text(TextEdit::Insert("ß")));
        assert!(s.edit_text(TextEdit::Insert("e")));
        assert_eq!(s.note_draft, "Größe är åtta");
        assert!(s.move_caret(CaretMove::Left));
        assert!(s.move_caret(CaretMove::Left));
        assert!(s.edit_text(TextEdit::Insert("-")));
        assert_eq!(s.note_draft, "Grö-ße är åtta");
    }

    #[test]
    fn word_moves_and_word_delete_stop_at_word_edges() {
        let mut s = note("one two  three");
        assert!(s.move_caret(CaretMove::WordLeft));
        assert_eq!(s.note_caret(), 9);
        assert!(s.edit_text(TextEdit::DeleteWord));
        assert_eq!(s.note_draft, "one three");
        assert!(s.move_caret(CaretMove::WordLeft));
        assert!(!s.move_caret(CaretMove::Left));
        assert!(!s.edit_text(TextEdit::Backspace));
        assert!(!s.edit_text(TextEdit::DeleteWord));
        assert!(s.move_caret(CaretMove::WordRight));
        assert_eq!(s.note_caret(), 3);
        s.move_caret(CaretMove::To(usize::MAX));
        assert!(!s.move_caret(CaretMove::Right));
    }

    #[test]
    fn caret_goes_to_the_end_of_a_cleared_or_newly_opened_field() {
        let mut s = note("hello");
        s.move_caret(CaretMove::To(1));
        s.note_draft.clear();
        s.edit_text(TextEdit::Insert("a"));
        s.edit_text(TextEdit::Insert("b"));
        assert_eq!(s.note_draft, "ab");
        s.move_caret(CaretMove::To(0));
        s.screen = Screen::TopicPicker;
        s.topic_search_query = "sto".into();
        s.edit_text(TextEdit::Insert("i"));
        assert_eq!(s.topic_search_query, "stoi");
    }

    #[test]
    fn topic_links_complete_at_the_caret() {
        let mut s = note("See [[Sol for more, and [[Stoicism]].");
        s.move_caret(CaretMove::To("See [[Sol".len()));
        assert_eq!(s.wikilink_autocomplete().unwrap().0, "Sol");
        s.insert_wikilink_completion("Solitude");
        assert_eq!(s.note_draft, "See [[Solitude]] for more, and [[Stoicism]].");
        assert_eq!(s.note_caret(), "See [[Solitude]] ".len());
        assert!(s.wikilink_autocomplete().is_none());

        // Inside a finished link, the whole link is replaced.
        s.move_caret(CaretMove::To("See [[Sol".len()));
        s.insert_wikilink_completion("Attention");
        assert_eq!(
            s.note_draft,
            "See [[Attention]] for more, and [[Stoicism]]."
        );
    }
}
