use ruelle_core::reader::{search_book, BookDocument};
use std::time::{Duration, Instant};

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
    }
}
