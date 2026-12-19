use ruelle_core::reader::BookDocument;
use std::io::Write;
use std::time::{Duration, Instant};

fn write_epub(path: &std::path::Path, chapter: &[u8]) {
    let file = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    z.start_file("content.opf", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><package><metadata><title>Amp</title></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#).unwrap();
    z.start_file("ch1.xhtml", opts).unwrap();
    z.write_all(chapter).unwrap();
    z.finish().unwrap();
}

#[test]
fn invalid_entities_without_semicolons_open_in_linear_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("amp.epub");
    let mut chapter = b"<html><body><p>".to_vec();
    chapter.extend(std::iter::repeat(b'&').take(300_000));
    chapter.extend_from_slice(b" &amp; ok</p></body></html>");
    write_epub(&path, &chapter);

    let start = Instant::now();
    let doc = BookDocument::open(&path).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "stray ampersands took {elapsed:?}"
    );
    let para = &doc.chapters[0].paragraphs[0];
    assert!(
        para.ends_with("& & ok"),
        "{:?}",
        &para[para.len().saturating_sub(10)..]
    );
    assert_eq!(para.len(), 300_000 + 5);
}
