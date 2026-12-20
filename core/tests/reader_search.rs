use ruelle_core::layout::parse::parse_chapter;
use ruelle_core::reader::{
    search_book, BookDocument, Chapter, Layout, LineMeasure, PageFrame, Paginator, RenderedPage,
    Typeface, TypographySettings,
};
use ruelle_core::{AppState, Screen};
use std::time::{Duration, Instant};

fn doc_with(text: &str) -> BookDocument {
    BookDocument::from_paragraphs("Book", "Author", "Chapter", vec![text.to_string()])
}

fn doc_from_html(body: &str) -> BookDocument {
    let parsed = parse_chapter(
        &format!("<?xml version=\"1.0\"?><html><body>{body}</body></html>"),
        "ch.xhtml",
        None,
        |_| None,
    );
    BookDocument::from_paragraphs("Book", "Author", "Chapter", parsed.paragraphs)
}

#[test]
fn searching_a_long_paragraph_builds_excerpts_without_scanning_the_tail() {
    let para = "a".repeat(600_000);
    let doc = BookDocument::from_paragraphs("T", "A", "C", vec![para]);
    let start = Instant::now();
    let res = search_book(&doc, &[], "a", 250);
    let elapsed = start.elapsed();
    assert_eq!(res.total_hits, 600_000);
    assert_eq!(res.hits.len(), 250);
    assert!(
        elapsed < Duration::from_millis(1500),
        "searching one long paragraph took {elapsed:?}"
    );
    for hit in &res.hits {
        assert!(hit.excerpt_after.chars().count() <= 73);
        assert!(hit.excerpt_before.chars().count() <= 43);
        assert!(hit.excerpt_match.chars().count() <= 81);
    }
}

/// Minimal fixed-width measurer so a single long paragraph spans many pages.
struct ThreeWords;

impl LineMeasure for ThreeWords {
    fn wrap(&self, text: &str, _typeface: Typeface, _font_px: f32, _max_w: f32) -> Vec<String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        words.chunks(3).map(|chunk| chunk.join(" ")).collect()
    }
}

#[test]
fn search_folds_accents_case_quotes_dashes_ligatures_and_soft_hyphens() {
    let cases: &[(&str, &str, &str, usize, usize)] = &[
        ("A café in Malmö", "cafe", "café", 2, 6),
        ("A café in Malmö", "Malmo", "Malmö", 10, 15),
        ("Friedrich Hölderlin", "HOLDERLIN", "Hölderlin", 10, 19),
        (
            "It’s “quoted” and ‘fine’",
            "it's \"quoted\" and 'fine'",
            "It’s “quoted” and ‘fine’",
            0,
            24,
        ),
        (
            "It's \"quoted\" and 'fine'",
            "it’s “quoted” and ‘fine’",
            "It's \"quoted\" and 'fine'",
            0,
            24,
        ),
        (
            "one—two–three−four-five",
            "one-two-three-four-five",
            "one—two–three−four-five",
            0,
            23,
        ),
        ("oﬃce", "office", "oﬃce", 0, 4),
        ("ﬁrst ﬆreet", "first street", "ﬁrst ﬆreet", 0, 10),
        ("read\u{ad}ing", "reading", "read\u{ad}ing", 0, 8),
        (
            "Page 42: 3.14 (yes!)",
            "42: 3.14 (yes!)",
            "42: 3.14 (yes!)",
            5,
            20,
        ),
    ];
    for &(text, query, matched, start, end) in cases {
        let doc = doc_with(text);
        let res = search_book(&doc, &[], query, 10);
        assert_eq!(
            res.total_hits, 1,
            "{query:?} in {text:?} gave {} hits",
            res.total_hits
        );
        let hit = &res.hits[0];
        assert_eq!(hit.excerpt_match, matched, "{query:?} in {text:?}");
        assert_eq!(hit.char_offset, start, "{query:?} start in {text:?}");
        assert_eq!(hit.char_end, end, "{query:?} end in {text:?}");
    }

    // Ligatures fold both when they are in the book text and in the query.
    let lig = doc_with("ﬁne ﬂow oﬃce ﬄoor ﬅart ﬆop");
    for (query, matched) in [
        ("fine", "ﬁne"),
        ("flow", "ﬂow"),
        ("office", "oﬃce"),
        ("ffloor", "ﬄoor"),
        ("start", "ﬅart"),
        ("stop", "ﬆop"),
    ] {
        let res = search_book(&lig, &[], query, 10);
        assert_eq!(res.total_hits, 1, "{query}");
        assert_eq!(res.hits[0].excerpt_match, matched, "{query}");
    }
    let plain = doc_with("fine flow office ffloor start stop");
    for query in ["ﬁne", "ﬂow", "oﬃce", "ﬄoor", "ﬅart", "ﬆop"] {
        let res = search_book(&plain, &[], query, 10);
        assert_eq!(res.total_hits, 1, "{query}");
    }
}

#[test]
fn search_matches_across_styles_line_breaks_and_whitespace_runs() {
    // An inline style change and an HTML soft hyphen stay inside one paragraph.
    let doc =
        doc_from_html("<p>quiet <em>words</em> across <b>style</b> change and soft&shy;hyphen</p>");
    assert_eq!(
        doc.chapters[0].paragraphs[0],
        "quiet words across style change and softhyphen"
    );
    for query in ["quiet words across style change", "softhyphen"] {
        let res = search_book(&doc, &[], query, 10);
        assert_eq!(res.total_hits, 1, "{query}");
    }

    // A phrase spanning a rendered line break still matches and lands on its page.
    let line_doc = BookDocument::from_paragraphs(
        "Book",
        "Author",
        "Chapter",
        vec!["one two three four five".into()],
    );
    let typo = TypographySettings {
        font_size_px: 10.0,
        line_height: 1.0,
        ..TypographySettings::default()
    };
    let frame = PageFrame {
        first_baseline: 10.0,
        last_baseline: 100.0,
        paragraph_gap: 5.0,
    };
    let layout = Layout {
        measure: &ThreeWords,
        frame,
    };
    let pages = Paginator::paginate_with(&line_doc, 600, 800, &typo, Some(layout));
    let wrapped_text = pages[0].paragraphs[0].text.clone();
    assert!(wrapped_text.contains("three\nfour") || wrapped_text.contains("three four"));
    let res = search_book(&line_doc, &pages, "three four", 10);
    assert_eq!(res.total_hits, 1);
    assert_eq!(res.hits[0].char_offset, 8);
    assert_eq!(res.hits[0].page_index, 0);

    // A hard line break inside a text run and repeated spaces fold to one space.
    let doc = doc_with("quiet\nwords across\t style  change");
    for (query, matched) in [
        ("quiet words", "quiet\nwords"),
        (
            "quiet   words across style change",
            "quiet\nwords across\t style  change",
        ),
        ("words\nacross", "words across"),
    ] {
        let res = search_book(&doc, &[], query, 10);
        assert_eq!(res.total_hits, 1, "{query}");
        assert_eq!(res.hits[0].excerpt_match, matched, "{query}");
    }
}

#[test]
fn search_maps_exact_offsets_and_pages_after_length_changing_folds() {
    // `ß` folds to two ASCII bytes and `é` to one; positions after these
    // expansions must still name the original char offsets and the right page.
    let repeated = "Straße café Größe ".repeat(360);
    let target = "Brücke";
    let para = format!("{repeated}quiet words lead to the {target} on a later page {repeated}");
    let doc = BookDocument::from_paragraphs(
        "Essays",
        "Author",
        "Chapter I",
        vec![
            "Nothing to see on the first paragraph.".into(),
            para.clone(),
        ],
    );
    let typo = TypographySettings {
        font_size_px: 10.0,
        line_height: 1.0,
        ..TypographySettings::default()
    };
    let frame = PageFrame {
        first_baseline: 10.0,
        last_baseline: 100.0,
        paragraph_gap: 5.0,
    };
    let layout = Layout {
        measure: &ThreeWords,
        frame,
    };
    let pages = Paginator::paginate_with(&doc, 600, 800, &typo, Some(layout));

    let res = search_book(&doc, &pages, "brucke", 10);
    assert_eq!(res.total_hits, 1);
    let hit = &res.hits[0];
    let char_start = para[..para.find(target).unwrap()].chars().count();
    assert_eq!(hit.char_offset, char_start);
    assert_eq!(hit.char_end, char_start + target.chars().count());
    assert_eq!(hit.excerpt_match, target);
    assert!(hit.page_index >= 10, "hit page {}", hit.page_index);
    let page = &pages[hit.page_index];
    assert!(page.chapter_index == 0);
    assert!(
        page.paragraphs.iter().any(|pp| {
            pp.paragraph_index == 1
                && pp.start_char <= hit.char_offset
                && hit.char_offset < pp.start_char + pp.text.chars().count().max(1)
        }),
        "page {} does not hold the match at char {}: {:?}",
        hit.page_index,
        hit.char_offset,
        page.paragraphs
    );

    // Length-changing fold at the start of a match keeps the exact range.
    let res = search_book(&doc, &[], "strasse", 100);
    assert!(res.total_hits > 1);
    let first = &res.hits[0];
    assert_eq!(first.char_offset, 0);
    assert_eq!(first.char_end, "Straße".chars().count());
    assert_eq!(first.excerpt_match, "Straße");
    let second = &res.hits[1];
    let second_byte = para.match_indices("Straße").nth(1).unwrap().0;
    let second_start = para[..second_byte].chars().count();
    assert_eq!(second.char_offset, second_start);
    assert_eq!(second.char_end, second_start + "Straße".chars().count());
}

#[test]
fn search_limits_stored_snippets_and_counts_five_thousand_in_reading_order() {
    let text = "quiet words in the garden ".repeat(5000);
    let doc = BookDocument::from_paragraphs(
        "Many",
        "Author",
        "Chapter",
        vec![
            "quiet first paragraph".into(),
            text,
            "the last quiet word".into(),
        ],
    );
    let res = search_book(&doc, &[], "quiet", 250);
    assert_eq!(res.hits.len(), 250);
    assert_eq!(res.total_hits, 5002);
    assert_eq!(res.hits[0].paragraph_index, 0);
    assert_eq!(res.hits[0].char_offset, 0);
    let second_para_first = &res.hits[1];
    assert_eq!(second_para_first.paragraph_index, 1);
    assert_eq!(second_para_first.char_offset, 0);
    for pair in res.hits.windows(2) {
        assert!(
            (pair[0].paragraph_index, pair[0].char_offset)
                < (pair[1].paragraph_index, pair[1].char_offset)
        );
    }
    for hit in &res.hits {
        assert!(hit.excerpt_before.chars().count() <= 43);
        assert!(hit.excerpt_after.chars().count() <= 73);
        assert!(hit.excerpt_match.chars().count() <= 81);
    }

    // Empty query, no results, one and five result cases.
    let blank = search_book(&doc, &[], "   ", 250);
    assert_eq!(blank.total_hits, 0);
    assert!(blank.hits.is_empty());
    let empty = search_book(&doc, &[], "zzzz", 250);
    assert_eq!(empty.total_hits, 0);
    assert!(empty.hits.is_empty());
    let one = search_book(&doc, &[], "last", 250);
    assert_eq!(one.total_hits, 1);
    assert_eq!(one.hits.len(), 1);
    let five_doc = doc_with("mark one mark two mark three mark four mark five");
    let five = search_book(&five_doc, &[], "mark", 250);
    assert_eq!(five.total_hits, 5);
    assert_eq!(five.hits.len(), 5);
}

#[test]
fn search_handles_very_long_queries_with_bounded_snippets() {
    let doc = doc_with("short text");
    let long_query = "a".repeat(100_000);
    let start = Instant::now();
    let res = search_book(&doc, &[], &long_query, 250);
    assert_eq!(res.total_hits, 0);
    assert!(start.elapsed() < Duration::from_millis(500));

    // A long query that matches a long repeated run still stores bounded
    // excerpt text, and matching stays linear.
    let repeated = "a".repeat(100_000);
    let doc = doc_with(&repeated);
    let query = "a".repeat(10_000);
    let start = Instant::now();
    let res = search_book(&doc, &[], &query, 250);
    assert_eq!(res.total_hits, 10);
    assert_eq!(res.hits.len(), 10);
    assert!(start.elapsed() < Duration::from_millis(500));
    for hit in &res.hits {
        assert_eq!(hit.excerpt_match.chars().count(), 81);
        assert!(hit.excerpt_match.ends_with('…'));
        assert!(hit.excerpt_after.is_empty());
    }
}

#[test]
fn large_book_search_runs_in_background_and_cancels_cleanly() {
    let para = "Prince Andrei looked up at the lofty infinite sky above Austerlitz and reflected on the vanity of earthly ambition while the smoke drifted quietly over the field. ".repeat(150);
    let mut chapters = Vec::new();
    let mut total = 0usize;
    for ch in 0..25 {
        let mut paragraphs = Vec::new();
        for p in 0..50 {
            let text = if ch == 20 && p == 25 {
                "Natasha stood by the window listening to Friedrich Hölderlin in the moonlight."
                    .to_string()
            } else {
                para.clone()
            };
            total += text.len();
            paragraphs.push(text);
        }
        chapters.push(Chapter {
            index: ch,
            spine_index: ch,
            title: format!("Book {}", ch + 1),
            href: format!("ch{ch}.xhtml"),
            paragraphs,
        });
    }
    assert!(total > 4_000_000, "fixture is {total} bytes");
    let doc = BookDocument::from_paragraphs("Large", "Author", "Chapter", Vec::new());
    let large = BookDocument { chapters, ..doc };
    let mut state = AppState::sample();
    state.books[0].document = std::sync::Arc::new(large);
    state.books[0].pages = std::sync::Arc::new(Vec::<RenderedPage>::new());
    state.open_book_search();

    state.book_search_query = "Holderlin".into();
    let start = Instant::now();
    state.run_book_search();
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "starting search blocked for {:?}",
        start.elapsed()
    );
    assert!(state.has_pending_search());
    assert!(state.book_search_pending);

    // A new query cancels the old one and only the latest result is applied.
    state.book_search_query = "quietly".into();
    state.run_book_search();
    let wait = Instant::now();
    while state.has_pending_search() {
        state.poll_background();
        if wait.elapsed() > Duration::from_secs(20) {
            panic!("background search timed out");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!state.book_search_pending);
    assert_eq!(state.book_search_results.query, "quietly");
    assert!(state.book_search_results.total_hits > 1000);
    assert_eq!(state.book_search_results.hits.len(), 250);
    assert!(state.book_search_results.hits.windows(2).all(|p| (
        p[0].chapter_index,
        p[0].paragraph_index,
        p[0].char_offset
    ) < (
        p[1].chapter_index,
        p[1].paragraph_index,
        p[1].char_offset
    )));

    // Leaving the screen cancels the work and ignores any late result.
    state.book_search_query = "Holderlin".into();
    state.run_book_search();
    state.screen = Screen::Library;
    state.poll_background();
    assert!(!state.has_pending_search());
    assert!(!state.book_search_pending);
}
