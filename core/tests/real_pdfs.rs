//! Writes the reading text of real PDF files, so two versions can be compared.
//! Run with `RUELLE_PDF_DIR=<dir> RUELLE_PDF_OUT=<dir> cargo test --release
//! -p ruelle-core --test real_pdfs -- --ignored --nocapture`.
use ruelle_core::reader::BookDocument;
use std::sync::Mutex;

#[test]
#[ignore = "needs RUELLE_PDF_DIR and RUELLE_PDF_OUT"]
fn dump_real_pdf_text() {
    let dir = std::env::var("RUELLE_PDF_DIR").expect("RUELLE_PDF_DIR");
    let out = std::env::var("RUELLE_PDF_OUT").expect("RUELLE_PDF_OUT");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "pdf"))
        .collect();
    files.sort();
    let queue = Mutex::new(files);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let Some(path) = queue.lock().unwrap().pop() else {
                    break;
                };
                let name = path.file_stem().unwrap().to_string_lossy().into_owned();
                let started = std::time::Instant::now();
                let Ok(doc) = BookDocument::open(&path) else {
                    println!("{name}: does not open");
                    continue;
                };
                let mut text = String::new();
                for chapter in &doc.chapters {
                    text.push_str(&format!("\n# {}\n\n", chapter.title));
                    text.push_str(&chapter.paragraphs.join("\n"));
                }
                println!(
                    "{name}: {} chapters, {} chars, {} ms",
                    doc.chapters.len(),
                    text.chars().count(),
                    started.elapsed().as_millis()
                );
                std::fs::write(format!("{out}/{name}.txt"), text).unwrap();
            });
        }
    });
}
