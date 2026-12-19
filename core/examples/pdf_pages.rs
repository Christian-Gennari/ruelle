//! Renders N pages of a PDF through the real page worker and prints ms per
//! page and peak memory. Usage:
//!   cargo run --release -p ruelle-core --example pdf_pages -- [--pages N] [--width W] [--height H] file.pdf
use ruelle_core::pdf_page::{PdfBook, PdfZoom};
use std::time::{Duration, Instant};

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let mut pages: Option<usize> = None;
    let mut width = 1072u32;
    let mut height = 1448u32;
    let mut path = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pages" => {
                pages = args
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|&n| n > 0);
            }
            "--width" => {
                width = args.next().and_then(|v| v.parse().ok()).unwrap_or(width);
            }
            "--height" => {
                height = args.next().and_then(|v| v.parse().ok()).unwrap_or(height);
            }
            other => path = Some(other.to_string()),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: pdf_pages [--pages N] [--width W] [--height H] file.pdf");
        std::process::exit(2);
    };
    let pdf = match PdfBook::open(&path) {
        Ok(pdf) => pdf,
        Err(e) => {
            println!("ERROR\t{e}");
            std::process::exit(1);
        }
    };
    let count = pages.unwrap_or(5).min(pdf.page_count);
    println!(
        "file={path}\tpages={}\trendering={count}\tviewport={width}x{height}",
        pdf.page_count
    );
    let mut total_ms = 0u128;
    for page in 0..count {
        let key = pdf.key_for(page, 0, width, height, PdfZoom::FitPage);
        let start = Instant::now();
        pdf.request_page(page, 0, width, height, PdfZoom::FitPage);
        let mut error = false;
        loop {
            pdf.poll_page(&key);
            if pdf.displayed_page().is_some_and(|(k, _)| k == key) {
                break;
            }
            if pdf.failed_for(&key) {
                error = true;
                break;
            }
            if start.elapsed() > Duration::from_secs(60) {
                error = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let ms = start.elapsed().as_millis();
        total_ms += ms;
        if error {
            println!("page {}: error", page + 1);
        } else {
            println!("page {}: {ms} ms", page + 1);
        }
    }
    let peak = std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:").map(|v| v.trim().to_string()))
        .unwrap_or_default();
    let stats = pdf.stats();
    println!(
        "total={total_ms} ms\tavg={} ms\tpeak={peak}\tcache_max={}\trendered={}\tdropped={}\terrors={}",
        total_ms / count.max(1) as u128,
        stats.max_cache_len,
        stats.rendered,
        stats.dropped,
        stats.errors
    );
}
