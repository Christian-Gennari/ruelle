//! Compares the words of real EPUB files between the old and new extraction.
//! Run with `RUELLE_EPUB_DIR=<dir> cargo test -p ruelle-core --test real_books -- --ignored --nocapture`.
use ruelle_core::reader::BookDocument;

fn words(doc: &BookDocument) -> String {
    doc.chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .flat_map(|p| p.chars())
        .filter(|c| !c.is_whitespace() && *c != '\u{ad}')
        .collect()
}

#[test]
#[ignore = "needs RUELLE_EPUB_DIR"]
fn real_books_keep_every_word() {
    let dir = std::env::var("RUELLE_EPUB_DIR").expect("RUELLE_EPUB_DIR");
    let mut failed = 0;
    for (n, entry) in std::fs::read_dir(dir).unwrap().flatten().enumerate() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("epub") {
            continue;
        }
        let old = BookDocument::open_epub_legacy_for_migration(&path);
        let new = BookDocument::open(&path);
        let (Ok(old), Ok(new)) = (old, new) else {
            println!("{n}: does not open");
            failed += 1;
            continue;
        };
        let (a, b) = (words(&old), words(&new));
        let count = |d: &BookDocument| d.chapters.iter().map(|c| c.paragraphs.len()).sum::<usize>();
        let (ca, cb) = (a.chars().count(), b.chars().count());
        println!(
            "{n}: chars {ca} -> {cb}, chapters {} -> {}, paragraphs {} -> {}",
            old.chapters.len(),
            new.chapters.len(),
            count(&old),
            count(&new)
        );
        if cb * 1000 < ca * 995 {
            let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
            let show = |s: &str| {
                s.chars()
                    .skip(at.saturating_sub(20))
                    .take(120)
                    .collect::<String>()
            };
            println!(
                "   LOST TEXT at {at}\n   old {}\n   new {}",
                show(&a),
                show(&b)
            );
            failed += 1;
        }
    }
    assert_eq!(failed, 0, "{failed} books lost text or do not open");
}
