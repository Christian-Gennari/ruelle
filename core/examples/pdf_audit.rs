//! Reports how well PDFs open: `cargo run --release -p ruelle-core --example
//! pdf_audit -- file.pdf`. Prints one tab-separated line of numbers, no text.
use ruelle_core::reader::BookDocument;
use std::time::Instant;

fn main() {
    for path in std::env::args().skip(1) {
        let start = Instant::now();
        let doc = match BookDocument::open(&path) {
            Ok(doc) => doc,
            Err(e) => {
                println!("ERROR\t{e}");
                continue;
            }
        };
        let ms = start.elapsed().as_millis();
        let empty = |p: &[String]| p.len() == 1 && p[0].starts_with("[PDF Page");
        let blank = doc.chapters.iter().filter(|c| empty(&c.paragraphs)).count();
        let text: String = doc
            .chapters
            .iter()
            .filter(|c| !empty(&c.paragraphs))
            .flat_map(|c| c.paragraphs.iter().map(|p| format!("{p}\n")))
            .collect();
        let chars = text.chars().filter(|c| !c.is_whitespace()).count();
        let bad = text
            .chars()
            .filter(|c| {
                *c == '\u{FFFD}'
                    || (c.is_control() && !c.is_whitespace())
                    || ('\u{E000}'..='\u{F8FF}').contains(c)
            })
            .count();
        let words = text.split_whitespace().count().max(1);
        let single = text
            .split_whitespace()
            .filter(|w| w.chars().count() == 1 && w.chars().all(char::is_alphabetic))
            .count();
        let peak = std::fs::read_to_string("/proc/self/status")
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("VmHWM:").map(|v| v.trim().to_string()))
            .unwrap_or_default();
        println!(
            "pages={}\tblank={blank}\tchars={chars}\tbad={bad}\twordlen={:.1}\tsingle%={:.0}\ttoc={}\tms={ms}\tpeak={peak}",
            doc.chapters.len(),
            chars as f64 / words as f64,
            100.0 * single as f64 / words as f64,
            doc.toc.len()
        );
    }
}
