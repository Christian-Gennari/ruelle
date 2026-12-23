//! Offline word definitions backed by a local read-only SQLite dictionary.
//!
//! Zero network I/O lives here. The shell only opens a local dictionary file
//! (`en.dict.sqlite`, also accepting `en.sqlite`, or `<lang>.dict.sqlite` for
//! other languages) in read-only mode, with no write-ahead log or temporary
//! file creation on the device.

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

const DICTIONARY_FORMAT_VERSION: &str = "1";
const ENGLISH_LANGUAGE: &str = "en";

/// Deliberately narrow suffix/punctuation stripping for dictionary lookups.
/// These are surrounding punctuation, brackets, dashes and quote marks, not
/// internal apostrophes or hyphens (so `don't` and `well-known` stay whole).
const SURROUNDING_PUNCTUATION: &[char] = &[
    ' ', '\t', '\n', '\r', '.', ',', ';', ':', '!', '?', '"', '\'', '“', '”', '‘', '’', '(', ')',
    '[', ']', '{', '}', '<', '>', '«', '»', '—', '–', '-', '…', '_', '*', '/', '\\', '|', '~', '`',
    '^', '=',
];

const WRAPPING_PAIRS: &[(char, char)] = &[
    ('(', ')'),
    ('[', ']'),
    ('{', '}'),
    ('<', '>'),
    ('«', '»'),
    ('“', '”'),
    ('‘', '’'),
];

/// Metadata stored in a dictionary database's `meta` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryMeta {
    pub language: String,
    pub name: String,
    pub license: String,
}

impl Default for DictionaryMeta {
    fn default() -> Self {
        Self {
            language: ENGLISH_LANGUAGE.to_string(),
            name: "English Dictionary".to_string(),
            license: "CC-BY-SA-4.0".to_string(),
        }
    }
}

impl DictionaryMeta {
    pub fn new(
        language: impl Into<String>,
        name: impl Into<String>,
        license: impl Into<String>,
    ) -> Self {
        Self {
            language: language.into(),
            name: name.into(),
            license: license.into(),
        }
    }

    pub fn english(name: impl Into<String>, license: impl Into<String>) -> Self {
        Self::new(ENGLISH_LANGUAGE, name, license)
    }
}

impl From<&DictionaryMeta> for DictionaryMeta {
    fn from(meta: &DictionaryMeta) -> Self {
        meta.clone()
    }
}

impl From<(&str, &str, &str)> for DictionaryMeta {
    fn from((language, name, license): (&str, &str, &str)) -> Self {
        Self::new(language, name, license)
    }
}

impl From<&[(&str, &str)]> for DictionaryMeta {
    fn from(values: &[(&str, &str)]) -> Self {
        let mut meta = Self::default();
        for &(key, value) in values {
            match key.trim().to_ascii_lowercase().as_str() {
                "language" => meta.language = value.trim().to_string(),
                "name" => meta.name = value.trim().to_string(),
                "license" => meta.license = value.trim().to_string(),
                _ => {}
            }
        }
        meta
    }
}

impl<const N: usize> From<[(&str, &str); N]> for DictionaryMeta {
    fn from(values: [(&str, &str); N]) -> Self {
        Self::from(values.as_slice())
    }
}

/// One definition row written into a dictionary SQLite file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDictionaryEntry {
    pub word: String,
    pub pos: String,
    pub sense_order: usize,
    pub definition: String,
}

impl NewDictionaryEntry {
    pub fn new(
        word: impl Into<String>,
        pos: impl Into<String>,
        sense_order: usize,
        definition: impl Into<String>,
    ) -> Self {
        Self {
            word: word.into(),
            pos: pos.into(),
            sense_order,
            definition: definition.into(),
        }
    }
}

impl From<&NewDictionaryEntry> for NewDictionaryEntry {
    fn from(entry: &NewDictionaryEntry) -> Self {
        entry.clone()
    }
}

impl From<(String, String, usize, String)> for NewDictionaryEntry {
    fn from((word, pos, sense_order, definition): (String, String, usize, String)) -> Self {
        Self {
            word,
            pos,
            sense_order,
            definition,
        }
    }
}

impl From<(&str, &str, &str)> for NewDictionaryEntry {
    fn from((word, pos, definition): (&str, &str, &str)) -> Self {
        Self::new(word, pos, 0, definition)
    }
}

impl From<(&str, &str, usize, &str)> for NewDictionaryEntry {
    fn from((word, pos, sense_order, definition): (&str, &str, usize, &str)) -> Self {
        Self::new(word, pos, sense_order, definition)
    }
}

/// One part-of-speech sense of a dictionary entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionarySense {
    pub pos: String,
    pub definition: String,
}

/// A successful word lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryEntry {
    pub queried: String,
    pub headword: String,
    pub inflected_from: Option<String>,
    pub senses: Vec<DictionarySense>,
    pub source_name: Option<String>,
}

/// Result of one offline word lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DictionaryLookup {
    Found(DictionaryEntry),
    NotFound { queried: String, normalized: String },
    NoDictionary,
}

/// Information about an installed local dictionary file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryInfo {
    pub language: String,
    pub name: String,
    pub path: PathBuf,
    pub entry_count: usize,
}

/// Errors from building or reading a dictionary SQLite file.
#[derive(Debug)]
pub enum DictionaryError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Invalid(String),
}

impl fmt::Display for DictionaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "dictionary I/O error: {err}"),
            Self::Sqlite(err) => write!(f, "dictionary SQLite error: {err}"),
            Self::Invalid(message) => write!(f, "invalid dictionary: {message}"),
        }
    }
}

impl std::error::Error for DictionaryError {}

impl From<std::io::Error> for DictionaryError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rusqlite::Error> for DictionaryError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

/// Normalize a word for dictionary lookup:
/// strip surrounding punctuation/brackets/quotes/dashes, strip trailing
/// possessive `'s`/`’s`/`s'`, trim, and Unicode lower-case. Returns `None`
/// when nothing lookup-able remains.
pub fn normalize_word(input: &str) -> Option<String> {
    let mut word = input.trim();
    if word.is_empty() {
        return None;
    }

    loop {
        let before = word;
        word = word.trim_matches(|c: char| SURROUNDING_PUNCTUATION.contains(&c));
        if word.is_empty() {
            return None;
        }
        // Strip a trailing possessive after punctuation is peeled:
        // James's / James’s -> James, dogs' -> dogs.
        let lower_tail = word;
        if let Some(stripped) = lower_tail
            .strip_suffix("'s")
            .or_else(|| lower_tail.strip_suffix("’s"))
        {
            word = stripped;
        } else if let Some(stripped) = lower_tail
            .strip_suffix("s'")
            .or_else(|| lower_tail.strip_suffix("s’"))
            .or_else(|| lower_tail.strip_suffix('\''))
            .or_else(|| lower_tail.strip_suffix('’'))
        {
            word = stripped;
        }
        if word == before {
            break;
        }
        if word.is_empty() {
            return None;
        }
    }

    // Remove only matching outer brackets/quotes if any survived trimming.
    loop {
        let before = word;
        for &(open, close) in WRAPPING_PAIRS {
            if let Some(rest) = word.strip_prefix(open) {
                if let Some(inner) = rest.strip_suffix(close) {
                    word = inner.trim();
                }
            }
        }
        word = word.trim_matches(|c: char| SURROUNDING_PUNCTUATION.contains(&c));
        if word == before || word.is_empty() {
            break;
        }
    }

    // Books print `o’clock`; dictionaries list `o'clock`.
    let normalized = word.to_lowercase().replace('’', "'");
    let normalized = normalized.trim();
    if normalized.is_empty() || !normalized.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }
    Some(normalized.to_string())
}

/// True when `text` is a short lookup phrase (one or two words after
/// normalization) that the Definition action can look up.
pub fn is_lookup_word(text: &str) -> bool {
    let Some(normalized) = normalize_word(text) else {
        return false;
    };
    let words = normalized.split_whitespace().count();
    (1..=2).contains(&words)
}

/// Deterministic English inflection table: inflected form -> base form.
/// Kept static (no language model, no network) and tried before suffix rules.
const IRREGULAR_FORMS: &[(&str, &str)] = &[
    // Irregular verbs and participles.
    ("am", "be"),
    ("is", "be"),
    ("are", "be"),
    ("was", "be"),
    ("were", "be"),
    ("been", "be"),
    ("being", "be"),
    ("has", "have"),
    ("had", "have"),
    ("having", "have"),
    ("does", "do"),
    ("did", "do"),
    ("done", "do"),
    ("doing", "do"),
    ("said", "say"),
    ("made", "make"),
    ("took", "take"),
    ("taken", "take"),
    ("came", "come"),
    ("gave", "give"),
    ("given", "give"),
    ("found", "find"),
    ("told", "tell"),
    ("felt", "feel"),
    ("left", "leave"),
    ("kept", "keep"),
    ("held", "hold"),
    ("stood", "stand"),
    ("began", "begin"),
    ("begun", "begin"),
    ("knew", "know"),
    ("known", "know"),
    ("spoke", "speak"),
    ("spoken", "speak"),
    ("broke", "break"),
    ("broken", "break"),
    ("chose", "choose"),
    ("chosen", "choose"),
    ("fell", "fall"),
    ("fallen", "fall"),
    ("grew", "grow"),
    ("grown", "grow"),
    ("drew", "draw"),
    ("drawn", "draw"),
    ("flew", "fly"),
    ("flown", "fly"),
    ("drove", "drive"),
    ("driven", "drive"),
    ("rode", "ride"),
    ("ridden", "ride"),
    ("rose", "rise"),
    ("risen", "rise"),
    ("woke", "wake"),
    ("woken", "wake"),
    ("wore", "wear"),
    ("worn", "wear"),
    ("tore", "tear"),
    ("torn", "tear"),
    ("built", "build"),
    ("sent", "send"),
    ("spent", "spend"),
    ("lost", "lose"),
    ("met", "meet"),
    ("paid", "pay"),
    ("sold", "sell"),
    ("slept", "sleep"),
    ("meant", "mean"),
    ("heard", "hear"),
    ("understood", "understand"),
    ("led", "lead"),
    ("ate", "eat"),
    ("eaten", "eat"),
    ("drank", "drink"),
    ("drunk", "drink"),
    ("sang", "sing"),
    ("sung", "sing"),
    ("swam", "swim"),
    ("swum", "swim"),
    ("stole", "steal"),
    ("stolen", "steal"),
    ("froze", "freeze"),
    ("frozen", "freeze"),
    ("hid", "hide"),
    ("hidden", "hide"),
    ("bit", "bite"),
    ("bitten", "bite"),
    ("forgot", "forget"),
    ("forgotten", "forget"),
    ("shook", "shake"),
    ("shaken", "shake"),
    ("threw", "throw"),
    ("thrown", "throw"),
    ("blew", "blow"),
    ("blown", "blow"),
    ("thought", "think"),
    ("brought", "bring"),
    ("caught", "catch"),
    ("taught", "teach"),
    ("fought", "fight"),
    ("sought", "seek"),
    ("went", "go"),
    ("gone", "go"),
    ("ran", "run"),
    ("wrote", "write"),
    ("written", "write"),
    ("wore", "wear"),
    ("swore", "swear"),
    ("sworn", "swear"),
    ("arose", "arise"),
    ("arisen", "arise"),
    ("awoke", "awake"),
    ("awoken", "awake"),
    ("bore", "bear"),
    ("borne", "bear"),
    ("born", "bear"),
    ("beat", "beat"),
    ("beaten", "beat"),
    ("became", "become"),
    ("become", "become"),
    ("bent", "bend"),
    ("bet", "bet"),
    ("bound", "bind"),
    ("bled", "bleed"),
    ("bred", "breed"),
    ("burst", "burst"),
    ("bought", "buy"),
    ("cast", "cast"),
    ("clung", "cling"),
    ("crept", "creep"),
    ("cut", "cut"),
    ("dealt", "deal"),
    ("dug", "dig"),
    ("dove", "dive"),
    ("dreamt", "dream"),
    ("dwelt", "dwell"),
    ("fed", "feed"),
    ("fled", "flee"),
    ("flung", "fling"),
    ("forbade", "forbid"),
    ("forbidden", "forbid"),
    ("forecast", "forecast"),
    ("forgave", "forgive"),
    ("forgiven", "forgive"),
    ("got", "get"),
    ("gotten", "get"),
    ("ground", "grind"),
    ("hung", "hang"),
    ("hit", "hit"),
    ("hurt", "hurt"),
    ("knelt", "kneel"),
    ("laid", "lay"),
    ("lent", "lend"),
    ("lit", "light"),
    ("mislaid", "mislay"),
    ("mistook", "mistake"),
    ("mistaken", "mistake"),
    ("mown", "mow"),
    ("overcame", "overcome"),
    ("overheard", "overhear"),
    ("overtook", "overtake"),
    ("overtaken", "overtake"),
    ("proven", "prove"),
    ("quit", "quit"),
    ("rang", "ring"),
    ("rung", "ring"),
    ("repaid", "repay"),
    ("rid", "rid"),
    ("saw", "see"),
    ("seen", "see"),
    ("sawn", "saw"),
    ("set", "set"),
    ("sewn", "sew"),
    ("shed", "shed"),
    ("shone", "shine"),
    ("shot", "shoot"),
    ("shown", "show"),
    ("shrank", "shrink"),
    ("shrunk", "shrink"),
    ("shut", "shut"),
    ("sank", "sink"),
    ("sunk", "sink"),
    ("sat", "sit"),
    ("slain", "slay"),
    ("slid", "slide"),
    ("slung", "sling"),
    ("smelt", "smell"),
    ("sowed", "sow"),
    ("sown", "sow"),
    ("sped", "speed"),
    ("spelt", "spell"),
    ("spilt", "spill"),
    ("spun", "spin"),
    ("spat", "spit"),
    ("split", "split"),
    ("sprang", "spring"),
    ("sprung", "spring"),
    ("stuck", "stick"),
    ("stung", "sting"),
    ("stank", "stink"),
    ("stunk", "stink"),
    ("strode", "stride"),
    ("stridden", "stride"),
    ("struck", "strike"),
    ("strung", "string"),
    ("strove", "strive"),
    ("striven", "strive"),
    ("swept", "sweep"),
    ("swung", "swing"),
    ("thrust", "thrust"),
    ("trod", "tread"),
    ("trodden", "tread"),
    ("undid", "undo"),
    ("undone", "undo"),
    ("upset", "upset"),
    ("wove", "weave"),
    ("woven", "weave"),
    ("wed", "wed"),
    ("wept", "weep"),
    ("won", "win"),
    ("wound", "wind"),
    ("withdrew", "withdraw"),
    ("withdrawn", "withdraw"),
    ("withheld", "withhold"),
    ("withstood", "withstand"),
    ("wrung", "wring"),
    // Irregular nouns and adjectives/adverbs.
    ("children", "child"),
    ("mice", "mouse"),
    ("lice", "louse"),
    ("feet", "foot"),
    ("teeth", "tooth"),
    ("geese", "goose"),
    ("gentlemen", "gentleman"),
    ("women", "woman"),
    ("men", "man"),
    ("people", "person"),
    ("oxen", "ox"),
    ("leaves", "leaf"),
    ("lives", "life"),
    ("knives", "knife"),
    ("wives", "wife"),
    ("wolves", "wolf"),
    ("halves", "half"),
    ("calves", "calf"),
    ("shelves", "shelf"),
    ("loaves", "loaf"),
    ("thieves", "thief"),
    ("scarves", "scarf"),
    ("hooves", "hoof"),
    ("selves", "self"),
    ("elves", "elf"),
    ("better", "good"),
    ("best", "good"),
    ("worse", "bad"),
    ("worst", "bad"),
    ("farther", "far"),
    ("farthest", "far"),
    ("further", "far"),
    ("furthest", "far"),
    ("elder", "old"),
    ("eldest", "old"),
    ("analyses", "analysis"),
    ("basises", "basis"),
    ("bases", "basis"),
    ("crises", "crisis"),
    ("theses", "thesis"),
    ("axes", "axis"),
    ("appendices", "appendix"),
    ("indices", "index"),
    ("matrices", "matrix"),
    ("vertices", "vertex"),
    ("phenomena", "phenomenon"),
    ("criteria", "criterion"),
    ("data", "datum"),
    ("media", "medium"),
    ("bacteria", "bacterium"),
    ("curricula", "curriculum"),
    ("memoranda", "memorandum"),
    ("stimuli", "stimulus"),
    ("syllabi", "syllabus"),
    ("alumni", "alumnus"),
    ("nuclei", "nucleus"),
    ("cacti", "cactus"),
    ("fungi", "fungus"),
    ("radii", "radius"),
];

fn is_consonant(ch: char) -> bool {
    ch.is_ascii_alphabetic() && !matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u')
}

fn doubled_consonant_stem(stem: &str) -> Option<String> {
    let mut chars = stem.chars().rev();
    let last = chars.next()?;
    let second = chars.next()?;
    (last == second && is_consonant(last)).then(|| {
        let mut out = stem.to_string();
        out.pop();
        out
    })
}

fn irregular_bases(normalized: &str) -> Vec<String> {
    IRREGULAR_FORMS
        .iter()
        .filter(|(form, base)| *form == normalized && form != base)
        .map(|(_, base)| base.to_string())
        .collect()
}

/// Deterministic base-form candidates for a normalized word, in priority
/// order. Exact matches are always tried before these candidates.
pub fn inflection_candidates(normalized: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |candidate: String| {
        if !candidate.is_empty() && candidate != normalized && !out.contains(&candidate) {
            out.push(candidate);
        }
    };

    for base in irregular_bases(normalized) {
        push(base);
    }

    // Multi-word phrases are looked up exactly (no inflection stripping).
    if normalized.chars().any(char::is_whitespace) {
        return out;
    }

    let len = normalized.chars().count();
    let strip = |suffix: &str| -> Option<&str> {
        normalized
            .strip_suffix(suffix)
            .filter(|stem| !stem.is_empty())
    };

    // Plurals / third-person singular.
    if len > 3 {
        if let Some(stem) = strip("ies") {
            push(format!("{stem}y"));
        }
    }
    // `proves` and `cures` only lose the `s`; `boxes` finds no `boxe`.
    if len > 3 {
        if let Some(stem) = strip("s").filter(|stem| stem.ends_with('e')) {
            push(stem.to_string());
        }
    }
    if len > 3 {
        if let Some(stem) = strip("ves") {
            push(format!("{stem}f"));
            push(format!("{stem}fe"));
        }
    }
    if len > 3 {
        if let Some(stem) = strip("es") {
            push(stem.to_string());
        }
    }
    if len > 2 && !normalized.ends_with("ss") {
        if let Some(stem) = strip("s") {
            push(stem.to_string());
        }
    }

    if len > 4 {
        if let Some(stem) = strip("men") {
            push(format!("{stem}man"));
        }
    }
    // Old third person: `goeth`, `maketh`.
    if len > 4 {
        if let Some(stem) = strip("eth") {
            push(stem.to_string());
            push(format!("{stem}e"));
        }
    }

    // Past tense / past participle.
    if len > 3 {
        if let Some(stem) = strip("ied") {
            push(format!("{stem}y"));
        }
    }
    if let Some(stem) = strip("ed") {
        let undoubled = doubled_consonant_stem(stem);
        // `called` keeps its double letter; `lived` keeps its `e`.
        push(if undoubled.is_some() {
            stem.to_string()
        } else {
            format!("{stem}e")
        });
        if let Some(base) = undoubled {
            if base.chars().count() >= 2 {
                push(base);
            }
        }
        push(stem.to_string());
    }
    if len > 2 {
        if let Some(stem) = strip("d") {
            push(stem.to_string());
        }
    }

    // Progressive `-ing`.
    if len > 4 {
        if let Some(stem) = strip("ying") {
            push(format!("{stem}ie"));
            push(format!("{stem}y"));
        }
    }
    if let Some(stem) = strip("ing") {
        // `calling` and `swinging` are not `cal` and `swinge`.
        if doubled_consonant_stem(stem).is_some() || stem.ends_with("ng") {
            push(stem.to_string());
        }
        if let Some(base) = doubled_consonant_stem(stem) {
            if base.chars().count() >= 2 {
                push(base);
            }
        }
        push(format!("{stem}e"));
        push(stem.to_string());
    }

    // Comparatives and superlatives.
    if len > 3 {
        if let Some(stem) = strip("ier") {
            push(format!("{stem}y"));
        }
    }
    if len > 4 {
        if let Some(stem) = strip("iest") {
            push(format!("{stem}y"));
        }
    }

    // Adverbs.
    if len > 3 {
        if let Some(stem) = strip("ily") {
            push(format!("{stem}y"));
        }
    }
    if len > 2 {
        if let Some(stem) = strip("ly") {
            push(stem.to_string());
        }
    }

    for suffix in ["er", "est"] {
        if let Some(stem) = strip(suffix) {
            if let Some(base) = doubled_consonant_stem(stem) {
                if base.chars().count() >= 2 {
                    push(base);
                }
            }
            push(format!("{stem}e"));
            push(stem.to_string());
        }
    }

    out
}

fn candidate_names(language: &str) -> Vec<String> {
    let language = language.trim().to_ascii_lowercase();
    if language.is_empty()
        || !language
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Vec::new();
    }
    if language == ENGLISH_LANGUAGE {
        vec!["en.dict.sqlite".to_string(), "en.sqlite".to_string()]
    } else {
        vec![
            format!("{language}.dict.sqlite"),
            format!("{language}.sqlite"),
        ]
    }
}

fn default_data_dir() -> PathBuf {
    match std::env::var_os("RUELLE_DATA_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from("/mnt/onboard/.adds/ruelle/data"),
    }
}

/// Local dictionary lookup without any network access. By default it looks
/// in the user's USB-visible dictionaries folders; tests and the simulator
/// can supply an explicit override directory or exact search paths.
#[derive(Debug, Clone, Default)]
pub struct DictionaryStore {
    override_dir: Option<PathBuf>,
    search_paths: Option<Vec<PathBuf>>,
}

impl DictionaryStore {
    pub fn new() -> Self {
        match std::env::var_os("RUELLE_DICTIONARY_DIR") {
            Some(dir) if !dir.is_empty() => Self::with_override_dir(PathBuf::from(dir)),
            _ => Self::default(),
        }
    }

    pub fn with_override_dir<P: Into<PathBuf>>(dir: P) -> Self {
        Self {
            override_dir: Some(dir.into()),
            search_paths: None,
        }
    }

    pub fn with_override<P: Into<PathBuf>>(dir: P) -> Self {
        Self::with_override_dir(dir)
    }

    /// Exact search-path list (useful for tests and the simulator), without
    /// the default `/mnt/onboard` paths.
    pub fn from_search_paths<I, P>(dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            override_dir: None,
            search_paths: Some(dirs.into_iter().map(Into::into).collect()),
        }
    }

    /// Standard offline dictionary folders in priority order.
    pub fn standard_search_dirs() -> Vec<PathBuf> {
        vec![
            default_data_dir().join("dictionaries"),
            PathBuf::from("/mnt/onboard/dictionaries"),
            PathBuf::from("/mnt/onboard/.adds/ruelle/dictionaries"),
            // The dictionary that comes with Ruelle. The reader's own
            // dictionary in one of the folders above wins.
            default_data_dir().join("share"),
            PathBuf::from("/mnt/onboard/.adds/ruelle/share"),
        ]
    }

    pub fn search_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(paths) = &self.search_paths {
            for path in paths {
                if !dirs.contains(path) {
                    dirs.push(path.clone());
                }
            }
            return dirs;
        }
        if let Some(dir) = &self.override_dir {
            dirs.push(dir.clone());
        }
        for dir in Self::standard_search_dirs() {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// Discover a valid dictionary for `language`, returning its metadata.
    pub fn info(&self, language: &str) -> Option<DictionaryInfo> {
        let names = candidate_names(language);
        if names.is_empty() {
            return None;
        }
        for dir in self.search_dirs() {
            for name in &names {
                let path = dir.join(name);
                if !path.is_file() {
                    continue;
                }
                if let Ok(info) = read_dictionary_info(&path) {
                    return Some(info);
                }
            }
        }
        None
    }

    pub fn english_info(&self) -> Option<DictionaryInfo> {
        self.info(ENGLISH_LANGUAGE)
    }

    /// Look up a word in the offline English dictionary.
    pub fn lookup(&self, word: &str) -> DictionaryLookup {
        self.lookup_in_language(ENGLISH_LANGUAGE, word)
    }

    pub fn lookup_english(&self, word: &str) -> DictionaryLookup {
        self.lookup(word)
    }

    /// Look up a word in `<language>.dict.sqlite` (or `<language>.sqlite`).
    pub fn lookup_in_language(&self, language: &str, word: &str) -> DictionaryLookup {
        let queried = word.trim().to_string();
        let Some(info) = self.info(language) else {
            return DictionaryLookup::NoDictionary;
        };
        match lookup_in_dictionary(&info, &queried) {
            Ok(result) => result,
            Err(_) => DictionaryLookup::NoDictionary,
        }
    }
}

fn open_read_only(path: &Path) -> Result<Connection, DictionaryError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(path, flags).map_err(DictionaryError::Sqlite)
}

fn read_meta_value(conn: &Connection, key: &str) -> Result<Option<String>, rusqlite::Error> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get::<_, String>(0)
    })
    .optional()
}

fn read_dictionary_info(path: &Path) -> Result<DictionaryInfo, DictionaryError> {
    let conn = open_read_only(path)?;
    let version = read_meta_value(&conn, "format_version")?
        .ok_or_else(|| DictionaryError::Invalid("missing format_version".into()))?;
    if version != DICTIONARY_FORMAT_VERSION {
        return Err(DictionaryError::Invalid(format!(
            "unsupported format_version {version}"
        )));
    }
    let language = read_meta_value(&conn, "language")?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| DictionaryError::Invalid("missing language".into()))?;
    let name = read_meta_value(&conn, "name")?
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Offline Dictionary".to_string());
    // Counting the rows reads the whole index, which takes long on a Kobo.
    // The builders store the count; this also checks that `entries` exists.
    conn.prepare("SELECT word, pos, sense_order, definition FROM entries")?;
    let entry_count: i64 = match read_meta_value(&conn, "entry_count")?.map(|v| v.trim().parse()) {
        Some(Ok(count)) => count,
        _ => conn.query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0))?,
    };
    Ok(DictionaryInfo {
        language,
        name,
        path: path.to_path_buf(),
        entry_count: entry_count.max(0) as usize,
    })
}

fn lookup_in_dictionary(
    info: &DictionaryInfo,
    queried: &str,
) -> Result<DictionaryLookup, DictionaryError> {
    let Some(normalized) = normalize_word(queried) else {
        return Ok(DictionaryLookup::NotFound {
            queried: queried.to_string(),
            normalized: String::new(),
        });
    };
    let conn = open_read_only(&info.path)?;

    let exact = lookup_senses(&conn, &normalized)?;
    if !exact.is_empty() {
        return Ok(DictionaryLookup::Found(DictionaryEntry {
            queried: queried.to_string(),
            headword: normalized,
            inflected_from: None,
            senses: exact,
            source_name: Some(info.name.clone()),
        }));
    }

    // The word as printed, then other spellings of a hyphenated compound:
    // `to-day` is listed as `today`, `mast-head` as `masthead`.
    let mut spellings = vec![normalized.clone()];
    if normalized.contains('-') {
        spellings.push(normalized.replace('-', ""));
        spellings.push(normalized.replace('-', " "));
    }
    let mut candidates = Vec::new();
    for (index, spelling) in spellings.iter().enumerate() {
        if index > 0 {
            candidates.push((spelling.clone(), false));
        }
        let mut listed = irregular_bases(spelling);
        listed.extend(listed_bases(&conn, spelling)?);
        candidates.extend(listed.into_iter().map(|base| (base, false)));
        let guessed = inflection_candidates(spelling);
        // `-ed` and `-ing` come from verbs, so a verb wins over a chance match
        // with another word (`lived` is not `Liv`, `called` is not `cal`).
        if ["ed", "ing"].iter().any(|end| spelling.ends_with(end)) {
            candidates.extend(guessed.iter().map(|base| (base.clone(), true)));
        }
        candidates.extend(guessed.into_iter().map(|base| (base, false)));
    }
    for (candidate, verb_only) in candidates {
        let senses = lookup_senses(&conn, &candidate)?;
        if verb_only && !senses.iter().any(|sense| sense.pos == "verb") {
            continue;
        }
        if !senses.is_empty() {
            return Ok(DictionaryLookup::Found(DictionaryEntry {
                queried: queried.to_string(),
                headword: candidate,
                inflected_from: Some(normalized),
                senses,
                source_name: Some(info.name.clone()),
            }));
        }
    }

    Ok(DictionaryLookup::NotFound {
        queried: queried.to_string(),
        normalized,
    })
}

/// Base forms from the dictionary's optional `forms` table, which lists the
/// irregular forms of its words (`smote` is a form of `smite`).
fn listed_bases(conn: &Connection, form: &str) -> Result<Vec<String>, rusqlite::Error> {
    let has_forms: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'forms')",
        [],
        |row| row.get(0),
    )?;
    if !has_forms {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare("SELECT word FROM forms WHERE form = ?1 ORDER BY word")?;
    let bases = stmt.query_map([form], |row| row.get(0))?.collect();
    bases
}

fn lookup_senses(conn: &Connection, word: &str) -> Result<Vec<DictionarySense>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT pos, definition FROM entries
         WHERE word = ?1
         ORDER BY sense_order ASC, id ASC",
    )?;
    let rows = stmt.query_map([word], |row| {
        Ok(DictionarySense {
            pos: row.get::<_, String>(0)?,
            definition: row.get::<_, String>(1)?,
        })
    })?;
    let mut senses = Vec::new();
    for sense in rows {
        senses.push(sense?);
    }
    // `sense_order` counts within a word class. Keep each class together, in
    // the order in which the classes first appear.
    let mut classes: Vec<String> = Vec::new();
    for sense in &senses {
        if !classes.contains(&sense.pos) {
            classes.push(sense.pos.clone());
        }
    }
    senses.sort_by_key(|sense| classes.iter().position(|pos| *pos == sense.pos));
    Ok(senses)
}

/// Create a fresh dictionary SQLite file with the schema used by Ruelle:
/// `meta(key, value)` and `entries(id, word, pos, sense_order, definition)`,
/// plus `idx_entries_word`.
///
/// Words are normalized to lower-case lookup form before insertion. Existing
/// files at `path` are replaced (this is a host/test builder, never used by
/// `ruelle-shell` on a live dictionary).
pub fn create_dictionary_db<P, M, I, E>(
    path: P,
    meta: M,
    entries: I,
) -> Result<usize, DictionaryError>
where
    P: AsRef<Path>,
    M: Into<DictionaryMeta>,
    I: IntoIterator<Item = E>,
    E: Into<NewDictionaryEntry>,
{
    let path = path.as_ref();
    let meta = meta.into();
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
        if sidecar.exists() {
            let _ = std::fs::remove_file(sidecar);
        }
    }
    let mut conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE;
         PRAGMA synchronous = FULL;
         CREATE TABLE meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE entries (
             id INTEGER PRIMARY KEY,
             word TEXT NOT NULL,
             pos TEXT NOT NULL,
             sense_order INTEGER NOT NULL,
             definition TEXT NOT NULL
         );
         CREATE INDEX idx_entries_word ON entries(word);",
    )?;
    let tx = conn.transaction()?;
    let mut inserted = 0usize;
    {
        let mut insert = tx.prepare(
            "INSERT INTO entries(word, pos, sense_order, definition)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for raw in entries {
            let entry: NewDictionaryEntry = raw.into();
            let Some(word) = normalize_word(&entry.word) else {
                continue;
            };
            let pos = entry.pos.trim().to_lowercase();
            let definition = entry.definition.trim().to_string();
            insert.execute(rusqlite::params![
                word,
                pos,
                entry.sense_order as i64,
                definition
            ])?;
            inserted += 1;
        }
    }
    {
        let mut set_meta = tx.prepare("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)")?;
        set_meta.execute(rusqlite::params![
            "format_version",
            DICTIONARY_FORMAT_VERSION
        ])?;
        set_meta.execute(rusqlite::params![
            "language",
            meta.language.trim().to_lowercase()
        ])?;
        set_meta.execute(rusqlite::params!["name", meta.name.trim()])?;
        set_meta.execute(rusqlite::params!["license", meta.license.trim()])?;
        set_meta.execute(rusqlite::params!["entry_count", inserted.to_string()])?;
    }
    tx.commit()?;
    Ok(inserted)
}

/// Parse a simple TSV dictionary interchange format:
/// `word<TAB>pos<TAB>definition` per line. Blank lines and lines starting
/// with `#` are ignored, as is a single leading `word<TAB>pos<TAB>definition`
/// header. Duplicate word+pos lines receive increasing `sense_order` values.
pub fn parse_tsv_entries(input: &str) -> Result<Vec<NewDictionaryEntry>, DictionaryError> {
    let mut entries = Vec::new();
    let mut orders: HashMap<(String, String), usize> = HashMap::new();
    for (line_no, raw) in input.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let word_raw = parts.next().unwrap_or("").trim();
        let pos_raw = parts.next().unwrap_or("").trim();
        let definition = parts.next().unwrap_or("").trim();
        if entries.is_empty()
            && word_raw.eq_ignore_ascii_case("word")
            && pos_raw.eq_ignore_ascii_case("pos")
            && definition.eq_ignore_ascii_case("definition")
        {
            continue;
        }
        if word_raw.is_empty() || definition.is_empty() {
            return Err(DictionaryError::Invalid(format!(
                "line {}: expected word<TAB>pos<TAB>definition",
                line_no + 1
            )));
        }
        let Some(word) = normalize_word(word_raw) else {
            continue;
        };
        let pos = if pos_raw.is_empty() {
            "unknown".to_string()
        } else {
            pos_raw.to_lowercase()
        };
        let key = (word.clone(), pos.clone());
        let sense_order = {
            let next = orders.entry(key).or_insert(0);
            let current = *next;
            *next += 1;
            current
        };
        entries.push(NewDictionaryEntry {
            word,
            pos,
            sense_order,
            definition: definition.to_string(),
        });
    }
    Ok(entries)
}

/// Parse Kaikki/Wiktionary JSONL lines: `word`, `pos`, and `senses[].glosses`.
/// Each non-empty first gloss becomes one sense in file order.
pub fn parse_kaikki_jsonl(input: &str) -> Result<Vec<NewDictionaryEntry>, DictionaryError> {
    let mut entries = Vec::new();
    let mut orders: HashMap<(String, String), usize> = HashMap::new();
    for (line_no, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(line).map_err(|err| {
            DictionaryError::Invalid(format!("line {}: invalid JSON: {err}", line_no + 1))
        })?;
        let Some(word_raw) = value.get("word").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(word) = normalize_word(word_raw) else {
            continue;
        };
        let pos = value
            .get("pos")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .trim()
            .to_lowercase();
        if let Some(senses) = value.get("senses").and_then(|v| v.as_array()) {
            for sense in senses {
                let gloss = sense
                    .get("glosses")
                    .and_then(|v| v.as_array())
                    .and_then(|glosses| glosses.first())
                    .and_then(|v| v.as_str())
                    .or_else(|| sense.get("gloss").and_then(|v| v.as_str()))
                    .map(str::trim)
                    .filter(|gloss| !gloss.is_empty());
                let Some(gloss) = gloss else {
                    continue;
                };
                let key = (word.clone(), pos.clone());
                let sense_order = {
                    let next = orders.entry(key).or_insert(0);
                    let current = *next;
                    *next += 1;
                    current
                };
                entries.push(NewDictionaryEntry {
                    word: word.clone(),
                    pos: pos.clone(),
                    sense_order,
                    definition: gloss.to_string(),
                });
            }
        } else if let Some(definition) = value
            .get("definition")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|definition| !definition.is_empty())
        {
            let key = (word.clone(), pos.clone());
            let sense_order = {
                let next = orders.entry(key).or_insert(0);
                let current = *next;
                *next += 1;
                current
            };
            entries.push(NewDictionaryEntry {
                word,
                pos,
                sense_order,
                definition: definition.to_string(),
            });
        }
    }
    Ok(entries)
}

/// A small built-in English sample dictionary for the simulator and tests.
/// It is intentionally tiny; real dictionaries are built by
/// `scripts/build-en-dict.py`.
pub fn sample_english_entries() -> Vec<NewDictionaryEntry> {
    let raw = [
        ("mind", "noun", "The element of a person that enables them to be aware of the world and their experiences, to think, and to feel."),
        ("mind", "verb", "Be distressed, annoyed, or worried by something."),
        ("retreat", "noun", "An act of moving back or withdrawing, especially to a quiet or sheltered place."),
        ("retreat", "verb", "Withdraw from a difficult or dangerous situation."),
        ("quiet", "adjective", "Making little or no noise; calm and undisturbed."),
        ("quiet", "noun", "A state of calm, silence, or freedom from disturbance."),
        ("solitude", "noun", "The state or situation of being alone, especially peacefully."),
        ("freedom", "noun", "The power or right to act, speak, or think as one wants without hindrance."),
        ("good", "adjective", "To be desired or approved of; having the right qualities."),
        ("run", "verb", "Move at a speed faster than a walk, never having both or all feet on the ground at the same time."),
        ("write", "verb", "Mark letters, words, or other symbols on a surface."),
        ("be", "verb", "Exist; have a specified state or quality."),
    ];
    let mut orders: HashMap<(String, String), usize> = HashMap::new();
    raw.into_iter()
        .map(|(word, pos, definition)| {
            let key = (word.to_string(), pos.to_string());
            let order = *orders.entry(key.clone()).or_insert(0);
            *orders.get_mut(&key).expect("order") += 1;
            NewDictionaryEntry::new(word, pos, order, definition)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use tempfile::TempDir;

    fn entry(word: &str, pos: &str, definition: &str) -> NewDictionaryEntry {
        NewDictionaryEntry::new(word, pos, 0, definition)
    }

    fn build_temp(
        language: &str,
        entries: Vec<NewDictionaryEntry>,
    ) -> (TempDir, DictionaryStore, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = if language == "en" {
            dir.path().join("en.dict.sqlite")
        } else {
            dir.path().join(format!("{language}.dict.sqlite"))
        };
        create_dictionary_db(
            &file,
            DictionaryMeta::new(language, format!("{language} Dictionary"), "CC0"),
            entries,
        )
        .expect("create dictionary");
        let store = DictionaryStore::from_search_paths([dir.path()]);
        (dir, store, file)
    }

    #[test]
    fn normalize_word_strips_punctuation_possessives_and_case() {
        assert_eq!(normalize_word("  Running, "), Some("running".into()));
        assert_eq!(normalize_word("“Quiet.”"), Some("quiet".into()));
        assert_eq!(normalize_word("(well-known)"), Some("well-known".into()));
        assert_eq!(normalize_word("«Solitude»"), Some("solitude".into()));
        assert_eq!(normalize_word("—Mind—"), Some("mind".into()));
        assert_eq!(normalize_word("James's"), Some("james".into()));
        assert_eq!(normalize_word("James’s"), Some("james".into()));
        assert_eq!(normalize_word("dogs'"), Some("dogs".into()));
        assert_eq!(normalize_word("dogs’"), Some("dogs".into()));
        assert_eq!(normalize_word("don't"), Some("don't".into()));
        assert_eq!(normalize_word("Straße"), Some("straße".into()));
        assert_eq!(normalize_word("   "), None);
        assert_eq!(normalize_word("...?!"), None);
        assert_eq!(normalize_word(""), None);
        assert_eq!(normalize_word("((—))"), None);
        assert!(is_lookup_word("Running,"));
        assert!(is_lookup_word("well-known"));
        assert!(is_lookup_word("New York"));
        assert!(!is_lookup_word("a whole long paragraph of words"));
        assert!(!is_lookup_word("..."));
    }

    #[test]
    fn regular_inflections_resolve_to_base_entries() {
        let bases = [
            "book", "box", "watch", "go", "story", "wolf", "knife", "carry", "stop", "walk",
            "love", "lie", "study", "run", "make", "read", "happy", "big", "large", "fast",
            "quiet", "good", "bad", "be", "have", "do", "say", "write", "retreat", "mind",
        ];
        let entries: Vec<_> = bases
            .iter()
            .map(|word| entry(word, "word", &format!("definition of {word}")))
            .collect();
        let (_dir, store, _file) = build_temp("en", entries);

        let cases = [
            ("books", "book"),
            ("boxes", "box"),
            ("watches", "watch"),
            ("goes", "go"),
            ("stories", "story"),
            ("wolves", "wolf"),
            ("knives", "knife"),
            ("carried", "carry"),
            ("stopped", "stop"),
            ("walked", "walk"),
            ("loved", "love"),
            ("lying", "lie"),
            ("studying", "study"),
            ("running", "run"),
            ("making", "make"),
            ("reading", "read"),
            ("happier", "happy"),
            ("happiest", "happy"),
            ("bigger", "big"),
            ("biggest", "big"),
            ("larger", "large"),
            ("largest", "large"),
            ("faster", "fast"),
            ("fastest", "fast"),
            ("happily", "happy"),
            ("quietly", "quiet"),
            ("retreats", "retreat"),
            ("minds", "mind"),
        ];
        for (form, base) in cases {
            match store.lookup(form) {
                DictionaryLookup::Found(found) => {
                    assert_eq!(found.headword, base, "query {form}");
                    assert_eq!(found.inflected_from.as_deref(), Some(form));
                    assert_eq!(found.senses.len(), 1);
                    assert_eq!(found.senses[0].definition, format!("definition of {base}"));
                    assert_eq!(found.source_name.as_deref(), Some("en Dictionary"));
                }
                other => panic!("{form} should resolve to {base}, got {other:?}"),
            }
        }

        // Exact match wins and has no inflected_from marker.
        match store.lookup("book") {
            DictionaryLookup::Found(found) => {
                assert_eq!(found.headword, "book");
                assert_eq!(found.inflected_from, None);
            }
            other => panic!("exact book lookup failed: {other:?}"),
        }
        // Case/punctuation is normalized before exact lookup.
        match store.lookup("  Running!  ") {
            DictionaryLookup::Found(found) => {
                assert_eq!(found.headword, "run");
                assert_eq!(found.inflected_from.as_deref(), Some("running"));
                assert_eq!(found.queried, "Running!");
            }
            other => panic!("normalized lookup failed: {other:?}"),
        }
    }

    #[test]
    fn irregular_inflections_resolve_deterministically() {
        let cases = [
            ("went", "go"),
            ("gone", "go"),
            ("ran", "run"),
            ("wrote", "write"),
            ("written", "write"),
            ("children", "child"),
            ("mice", "mouse"),
            ("feet", "foot"),
            ("teeth", "tooth"),
            ("women", "woman"),
            ("men", "man"),
            ("people", "person"),
            ("better", "good"),
            ("best", "good"),
            ("worse", "bad"),
            ("worst", "bad"),
            ("leaves", "leaf"),
            ("lives", "life"),
            ("knives", "knife"),
            ("was", "be"),
            ("were", "be"),
            ("been", "be"),
            ("had", "have"),
            ("did", "do"),
            ("done", "do"),
            ("said", "say"),
            ("made", "make"),
            ("took", "take"),
            ("taken", "take"),
            ("came", "come"),
            ("gave", "give"),
            ("given", "give"),
            ("found", "find"),
            ("told", "tell"),
            ("felt", "feel"),
            ("left", "leave"),
            ("kept", "keep"),
            ("held", "hold"),
            ("stood", "stand"),
            ("began", "begin"),
            ("begun", "begin"),
            ("knew", "know"),
            ("known", "know"),
            ("spoke", "speak"),
            ("spoken", "speak"),
            ("broke", "break"),
            ("broken", "break"),
            ("chose", "choose"),
            ("chosen", "choose"),
            ("fell", "fall"),
            ("fallen", "fall"),
            ("grew", "grow"),
            ("grown", "grow"),
            ("drew", "draw"),
            ("drawn", "draw"),
            ("flew", "fly"),
            ("flown", "fly"),
            ("drove", "drive"),
            ("driven", "drive"),
            ("rode", "ride"),
            ("ridden", "ride"),
            ("rose", "rise"),
            ("risen", "rise"),
            ("woke", "wake"),
            ("woken", "wake"),
            ("wore", "wear"),
            ("worn", "wear"),
            ("tore", "tear"),
            ("torn", "tear"),
            ("built", "build"),
            ("sent", "send"),
            ("spent", "spend"),
            ("lost", "lose"),
            ("met", "meet"),
            ("paid", "pay"),
            ("sold", "sell"),
            ("slept", "sleep"),
            ("meant", "mean"),
            ("heard", "hear"),
            ("understood", "understand"),
            ("led", "lead"),
            ("ate", "eat"),
            ("eaten", "eat"),
            ("drank", "drink"),
            ("drunk", "drink"),
            ("sang", "sing"),
            ("sung", "sing"),
            ("swam", "swim"),
            ("swum", "swim"),
            ("stole", "steal"),
            ("stolen", "steal"),
            ("froze", "freeze"),
            ("frozen", "freeze"),
            ("hid", "hide"),
            ("hidden", "hide"),
            ("bit", "bite"),
            ("bitten", "bite"),
            ("forgot", "forget"),
            ("forgotten", "forget"),
            ("shook", "shake"),
            ("shaken", "shake"),
            ("threw", "throw"),
            ("thrown", "throw"),
            ("blew", "blow"),
            ("blown", "blow"),
            ("thought", "think"),
            ("brought", "bring"),
            ("caught", "catch"),
            ("taught", "teach"),
            ("fought", "fight"),
            ("sought", "seek"),
        ];
        let bases: BTreeSet<&str> = cases.iter().map(|&(_, base)| base).collect();
        let entries: Vec<_> = bases
            .iter()
            .map(|word| entry(word, "verb", &format!("base {word}")))
            .collect();
        let (_dir, store, _file) = build_temp("en", entries);

        for (form, base) in cases {
            let candidates = inflection_candidates(form);
            assert!(
                candidates.contains(&base.to_string()),
                "{form} candidates should include {base}: {candidates:?}"
            );
            match store.lookup(form) {
                DictionaryLookup::Found(found) => {
                    assert_eq!(found.headword, base, "query {form}");
                    assert_eq!(found.inflected_from.as_deref(), Some(form));
                }
                other => panic!("{form} should resolve to {base}, got {other:?}"),
            }
        }

        // Need not invent a definition for a missing word.
        assert!(matches!(
            store.lookup("flibbertigibbet"),
            DictionaryLookup::NotFound { .. }
        ));
    }

    #[test]
    fn metadata_senses_and_read_only_lookup() {
        let entries = vec![
            NewDictionaryEntry::new("run", "noun", 1, "An act or spell of running."),
            NewDictionaryEntry::new("run", "verb", 0, "Move fast on foot."),
            NewDictionaryEntry::new("run", "noun", 0, "A continuous series or sequence."),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("en.dict.sqlite");
        let built = create_dictionary_db(
            &file,
            DictionaryMeta::english("Test English", "WordNet 3.0"),
            entries,
        )
        .expect("build");
        assert_eq!(built, 3);
        let store = DictionaryStore::from_search_paths([dir.path()]);
        let info = store.info("en").expect("dictionary info");
        assert_eq!(info.language, "en");
        assert_eq!(info.name, "Test English");
        assert_eq!(info.path, file);
        assert_eq!(info.entry_count, 3);

        // Read the meta table directly to verify the documented schema.
        let conn = Connection::open(&file).expect("open");
        let get = |key: &str| -> String {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .expect("meta key")
        };
        assert_eq!(get("format_version"), "1");
        assert_eq!(get("language"), "en");
        assert_eq!(get("name"), "Test English");
        assert_eq!(get("license"), "WordNet 3.0");
        assert_eq!(get("entry_count"), "3");
        drop(conn);

        match store.lookup("Running") {
            DictionaryLookup::Found(found) => {
                assert_eq!(found.headword, "run");
                assert_eq!(found.inflected_from.as_deref(), Some("running"));
                let summary: Vec<_> = found
                    .senses
                    .iter()
                    .map(|s| (s.pos.as_str(), s.definition.as_str()))
                    .collect();
                assert_eq!(
                    summary,
                    vec![
                        ("verb", "Move fast on foot."),
                        ("noun", "A continuous series or sequence."),
                        ("noun", "An act or spell of running."),
                    ]
                );
            }
            other => panic!("expected Found, got {other:?}"),
        }

        // A read-only lookup must not create WAL/SHM/journal sidecar files.
        assert!(matches!(
            store.lookup("unknownword"),
            DictionaryLookup::NotFound { .. }
        ));
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["en.dict.sqlite".to_string()]);
    }

    #[test]
    fn not_found_missing_and_corrupt_dictionaries_are_safe() {
        let (_dir, store, _file) =
            build_temp("en", vec![entry("mind", "noun", "The thinking part.")]);
        match store.lookup("Zzzz,") {
            DictionaryLookup::NotFound {
                queried,
                normalized,
            } => {
                assert_eq!(queried, "Zzzz,");
                assert_eq!(normalized, "zzzz");
            }
            other => panic!("expected NotFound, got {other:?}"),
        }
        match store.lookup("   ") {
            DictionaryLookup::NotFound { normalized, .. } => assert_eq!(normalized, ""),
            other => panic!("expected NotFound, got {other:?}"),
        }

        let empty = DictionaryStore::from_search_paths(Vec::<PathBuf>::new());
        assert_eq!(empty.lookup("mind"), DictionaryLookup::NoDictionary);
        assert!(empty.info("en").is_none());
        assert_eq!(
            empty.lookup_in_language("../en", "mind"),
            DictionaryLookup::NoDictionary
        );

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("en.dict.sqlite"), b"not a sqlite database")
            .expect("write corrupt");
        let store = DictionaryStore::from_search_paths([dir.path()]);
        assert_eq!(store.lookup("mind"), DictionaryLookup::NoDictionary);
        assert!(store.info("en").is_none());

        // An empty but valid SQLite database without the schema is also safe.
        let dir2 = tempfile::tempdir().expect("tempdir");
        let path = dir2.path().join("en.sqlite");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch("CREATE TABLE unrelated (id INTEGER)")
            .unwrap();
        drop(conn);
        let store2 = DictionaryStore::from_search_paths([dir2.path()]);
        assert_eq!(store2.lookup("mind"), DictionaryLookup::NoDictionary);
        assert!(store2.info("en").is_none());

        // A corrupt earlier path falls through to a valid later override path.
        let store3 = DictionaryStore::from_search_paths([dir.path(), dir2.path(), _dir.path()]);
        assert!(matches!(store3.lookup("mind"), DictionaryLookup::Found(_)));
    }

    #[test]
    fn english_override_and_other_languages_are_separate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let en_entries = vec![entry("quiet", "adjective", "Little noise.")];
        let fr_entries = vec![entry("château", "noun", "Building fortifié.")];
        create_dictionary_db(
            root.join("en.sqlite"),
            DictionaryMeta::english("English via en.sqlite", "CC0"),
            en_entries,
        )
        .unwrap();
        create_dictionary_db(
            root.join("fr.dict.sqlite"),
            DictionaryMeta::new("fr", "Dictionnaire français", "CC0"),
            fr_entries,
        )
        .unwrap();
        let store = DictionaryStore::with_override_dir(root);
        assert_eq!(
            store.english_info().map(|i| i.name).as_deref(),
            Some("English via en.sqlite")
        );
        assert_eq!(
            store.info("fr").map(|i| i.name).as_deref(),
            Some("Dictionnaire français")
        );
        assert!(matches!(store.lookup("quiet"), DictionaryLookup::Found(_)));
        assert!(matches!(
            store.lookup("château"),
            DictionaryLookup::NotFound { .. }
        ));
        match store.lookup_in_language("fr", "château") {
            DictionaryLookup::Found(found) => {
                assert_eq!(found.headword, "château");
                assert_eq!(found.senses[0].definition, "Building fortifié.");
            }
            other => panic!("expected French Found, got {other:?}"),
        }
    }

    #[test]
    fn hyphenated_compounds_lookup_exactly_without_nonsense_fallback() {
        let (_dir, store, _file) = build_temp(
            "en",
            vec![entry("well-known", "adjective", "Known by many people.")],
        );
        match store.lookup("well-known,") {
            DictionaryLookup::Found(found) => {
                assert_eq!(found.headword, "well-known");
                assert_eq!(found.inflected_from, None);
            }
            other => panic!("hyphenated lookup failed: {other:?}"),
        }
        assert!(matches!(
            store.lookup("well-knownish"),
            DictionaryLookup::NotFound { .. }
        ));
    }

    /// `(word, pos, definition)` rows, in dictionary order.
    fn store_with(dir: &Path, rows: &[(&str, &str, &str)]) -> DictionaryStore {
        let tsv: String = rows
            .iter()
            .map(|(word, pos, definition)| format!("{word}\t{pos}\t{definition}\n"))
            .collect();
        create_dictionary_db(
            dir.join("en.dict.sqlite"),
            DictionaryMeta::default(),
            parse_tsv_entries(&tsv).unwrap(),
        )
        .unwrap();
        DictionaryStore::from_search_paths([dir])
    }

    fn headword(store: &DictionaryStore, word: &str) -> Option<String> {
        match store.lookup(word) {
            DictionaryLookup::Found(entry) => Some(entry.headword),
            _ => None,
        }
    }

    #[test]
    fn guessed_base_forms_skip_chance_matches() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(
            dir.path(),
            &[
                ("live", "verb", "be alive"),
                ("liv", "noun", "a name"),
                ("call", "verb", "shout"),
                ("cal", "noun", "calorie"),
                ("plan", "verb", "make a plan"),
                ("attach", "verb", "fasten"),
                ("attache", "noun", "a diplomat"),
                ("swing", "verb", "move to and fro"),
                ("swinge", "verb", "singe"),
                ("cure", "verb", "heal"),
                ("cur", "noun", "a dog"),
                ("cave", "noun", "a hollow"),
                ("cafe", "noun", "a coffee house"),
                ("calf", "noun", "a young cow"),
                ("box", "noun", "a container"),
                ("today", "noun", "this day"),
                ("masthead", "noun", "the top of a mast"),
                ("drawing room", "noun", "a room for guests"),
                ("oarsman", "noun", "a rower"),
                ("make", "verb", "create"),
                ("o'clock", "adverb", "by the clock"),
            ],
        );
        for (word, base) in [
            ("lived", "live"),
            ("called", "call"),
            ("calling", "call"),
            ("planned", "plan"),
            ("attaching", "attach"),
            ("swinging", "swing"),
            ("cures", "cure"),
            ("caves", "cave"),
            ("calves", "calf"),
            ("boxes", "box"),
            ("to-day", "today"),
            ("mast-heads", "masthead"),
            ("drawing-room", "drawing room"),
            ("oarsmen", "oarsman"),
            ("maketh", "make"),
            ("o’clock", "o'clock"),
        ] {
            assert_eq!(headword(&store, word).as_deref(), Some(base), "{word}");
        }
    }

    #[test]
    fn listed_forms_find_their_word() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(dir.path(), &[("smite", "verb", "strike")]);
        assert_eq!(headword(&store, "smote"), None);
        let conn = Connection::open(dir.path().join("en.dict.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE forms (form TEXT NOT NULL, word TEXT NOT NULL);
             INSERT INTO forms VALUES ('smote', 'smite');",
        )
        .unwrap();
        assert_eq!(headword(&store, "smote").as_deref(), Some("smite"));
    }

    #[test]
    fn senses_of_one_word_class_stay_together() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(
            dir.path(),
            &[
                ("bear", "verb", "carry"),
                ("bear", "verb", "endure"),
                ("bear", "noun", "an animal"),
                ("bear", "noun", "a pessimistic investor"),
            ],
        );
        let DictionaryLookup::Found(entry) = store.lookup("bear") else {
            panic!("bear is in the dictionary");
        };
        let classes: Vec<&str> = entry.senses.iter().map(|s| s.pos.as_str()).collect();
        assert_eq!(classes, ["verb", "verb", "noun", "noun"]);
    }

    #[test]
    fn the_bundled_dictionary_comes_after_the_readers_own() {
        let dirs = DictionaryStore::standard_search_dirs();
        let place = |dir: &str| dirs.iter().position(|d| d == Path::new(dir)).unwrap();
        assert!(place("/mnt/onboard/dictionaries") < place("/mnt/onboard/.adds/ruelle/share"));
        assert!(
            place("/mnt/onboard/.adds/ruelle/dictionaries")
                < place("/mnt/onboard/.adds/ruelle/share")
        );
    }

    #[test]
    fn parsers_build_valid_dictionary_rows() {
        let tsv = "# comment\nword\tpos\tdefinition\nrun\tVERB\tMove fast.\nrun\tverb\tOperate.\nbook\tnoun\tA written work.\n\n";
        let entries = parse_tsv_entries(tsv).expect("parse tsv");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].word, "run");
        assert_eq!(entries[0].pos, "verb");
        assert_eq!(entries[0].sense_order, 0);
        assert_eq!(entries[1].sense_order, 1);
        assert_eq!(entries[2].word, "book");

        let jsonl = r#"{"word":"Run","pos":"verb","senses":[{"glosses":["Move fast."]},{"glosses":["Operate a machine."]}]}
{"word":"quiet","pos":"adjective","definition":"Making little noise."}"#;
        let parsed = parse_kaikki_jsonl(jsonl).expect("parse jsonl");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].word, "run");
        assert_eq!(parsed[0].sense_order, 0);
        assert_eq!(parsed[1].sense_order, 1);
        assert_eq!(parsed[2].definition, "Making little noise.");
        assert!(parse_kaikki_jsonl("{not json").is_err());
    }
}
