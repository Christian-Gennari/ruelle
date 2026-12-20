//! Damaged and extreme EPUB/cover images must decode to `None` (or a bounded
//! pixmap) quickly and without large allocations.

use ruelle_shell::draw::decode_image_to_pixmap;
use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MB: usize = 1024 * 1024;

struct CountingAlloc;
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let size = layout.size();
            let live = ALLOCATED.fetch_add(size, Ordering::SeqCst) + size;
            PEAK.fetch_max(live, Ordering::SeqCst);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        ALLOCATED.fetch_sub(layout.size(), Ordering::SeqCst);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            if new_size >= layout.size() {
                let delta = new_size - layout.size();
                let live = ALLOCATED.fetch_add(delta, Ordering::SeqCst) + delta;
                PEAK.fetch_max(live, Ordering::SeqCst);
            } else {
                ALLOCATED.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
            }
        }
        new_ptr
    }
}

#[global_allocator]
static ALLOCATOR: CountingAlloc = CountingAlloc;

/// The allocation peak is per process, so the tests must not overlap.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct MemGuard {
    baseline: usize,
}

impl MemGuard {
    fn start() -> Self {
        let baseline = ALLOCATED.load(Ordering::SeqCst);
        PEAK.store(baseline, Ordering::SeqCst);
        Self { baseline }
    }

    fn peak_delta(&self) -> usize {
        PEAK.load(Ordering::SeqCst).saturating_sub(self.baseline)
    }
}

fn run_case(name: &str, max_ms: u64, max_bytes: usize, f: impl FnOnce()) {
    let mem = MemGuard::start();
    let start = Instant::now();
    f();
    let elapsed = start.elapsed();
    let peak = mem.peak_delta();
    assert!(
        elapsed < Duration::from_millis(max_ms),
        "{name} took {elapsed:?} (limit {max_ms} ms)"
    );
    assert!(
        peak <= max_bytes,
        "{name} peak allocation {peak} bytes exceeds {max_bytes} bytes"
    );
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_in = Vec::with_capacity(4 + data.len());
    crc_in.extend_from_slice(kind);
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
}

fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        out.push(if i + 1 == chunks.len() { 1 } else { 0 });
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn png_gray_1bit(width: u32, height: u32) -> Vec<u8> {
    let row_bytes = (width as usize).div_ceil(8);
    let mut raw = vec![0u8; row_bytes * height as usize + height as usize];
    for y in 0..height as usize {
        raw[y * (row_bytes + 1)] = 0;
    }
    let z = zlib_stored(&raw);
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[1, 0, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &z);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn png_rgba_1px() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&[0, 0, 0, 255]).unwrap();
    }
    bytes
}

fn patch_png_dims(bytes: &mut [u8], width: u32, height: u32) {
    bytes[16..20].copy_from_slice(&width.to_be_bytes());
    bytes[20..24].copy_from_slice(&height.to_be_bytes());
    let crc = crc32(&bytes[12..29]);
    bytes[29..33].copy_from_slice(&crc.to_be_bytes());
}

fn jpeg_rgb(width: u16, height: u16) -> Vec<u8> {
    let mut data = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            data.push(((x * 7 + y * 3) & 0xff) as u8);
            data.push(((x * 5 + y * 11) & 0xff) as u8);
            data.push(((x * 13 + y * 2) & 0xff) as u8);
        }
    }
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 85)
        .encode(&data, width, height, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    out
}

fn patch_jpeg_dims(bytes: &mut [u8], width: u16, height: u16) -> bool {
    let mut i = 2usize;
    while i + 9 <= bytes.len() {
        if bytes[i] == 0xFF && matches!(bytes[i + 1], 0xC0..=0xC2) {
            bytes[i + 5..i + 7].copy_from_slice(&height.to_be_bytes());
            bytes[i + 7..i + 9].copy_from_slice(&width.to_be_bytes());
            return true;
        }
        i += 1;
    }
    false
}

fn xorshift(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

fn assert_bounded_result(result: Option<tiny_skia::Pixmap>, label: &str) {
    if let Some(pixmap) = result {
        let pixels = u64::from(pixmap.width()) * u64::from(pixmap.height());
        assert!(
            pixmap.width() <= 6000 && pixmap.height() <= 6000 && pixels <= 4_000_000,
            "{label}: decoded an oversized pixmap {}x{}",
            pixmap.width(),
            pixmap.height()
        );
    }
}

#[test]
fn hostile_images_stay_bounded_and_fast() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // Empty input.
    run_case("empty image", 500, MB, || {
        assert!(decode_image_to_pixmap(b"").is_none());
    });

    // PNG and JPEG headers claiming 60000x60000, plus a valid 2100x2100 PNG
    // that comes back at half size.
    let mut huge_png = png_rgba_1px();
    patch_png_dims(&mut huge_png, 60_000, 60_000);
    let big_pixels_png = png_gray_1bit(2100, 2100);
    run_case("oversized png", 20_000, 14 * MB, || {
        assert!(decode_image_to_pixmap(&huge_png).is_none());
        let reduced = decode_image_to_pixmap(&big_pixels_png).unwrap();
        assert_eq!((reduced.width(), reduced.height()), (1050, 1050));
    });

    let base_jpeg = jpeg_rgb(24, 24);
    let mut huge_jpeg = base_jpeg.clone();
    assert!(patch_jpeg_dims(&mut huge_jpeg, 60_000, 60_000));
    let mut big_pixels_jpeg = base_jpeg.clone();
    assert!(patch_jpeg_dims(&mut big_pixels_jpeg, 3000, 3000));
    run_case("oversized jpeg headers", 10_000, 48 * MB, || {
        assert!(decode_image_to_pixmap(&huge_jpeg).is_none());
        assert_bounded_result(decode_image_to_pixmap(&big_pixels_jpeg), "jpeg");
    });

    // Truncated PNG and JPEG at many offsets.
    let mut small_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut small_png, 24, 24);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let raw: Vec<u8> = (0..24 * 24)
            .flat_map(|i| [(i % 255) as u8, (i % 251) as u8, 120, 255])
            .collect();
        writer.write_image_data(&raw).unwrap();
    }
    let small_jpeg = jpeg_rgb(24, 24);
    let png_cuts: Vec<usize> = (0..=20)
        .map(|i| small_png.len() * i / 20)
        .filter(|&cut| cut < small_png.len())
        .collect();
    let jpeg_cuts: Vec<usize> = (0..=20)
        .map(|i| small_jpeg.len() * i / 20)
        .filter(|&cut| cut < small_jpeg.len())
        .collect();
    run_case("truncated images", 1000, 8 * MB, || {
        for cut in &png_cuts {
            let result = decode_image_to_pixmap(&small_png[..*cut]);
            assert_bounded_result(result, "truncated png");
        }
        for cut in &jpeg_cuts {
            let result = decode_image_to_pixmap(&small_jpeg[..*cut]);
            assert_bounded_result(result, "truncated jpeg");
        }
    });

    // Random byte changes with a fixed seed.
    let mut state = 0x1234_ABCDu32;
    for _ in 0..30 {
        for src in [&small_png, &small_jpeg] {
            let mut bytes = src.clone();
            for _ in 0..4 {
                let value = xorshift(&mut state);
                let at = (value as usize) % bytes.len();
                bytes[at] ^= (value >> 8) as u8;
            }
            assert_bounded_result(decode_image_to_pixmap(&bytes), "mutated image");
        }
    }

    // SVG that references itself (use/image href loops) must not recurse.
    let self_ref = br##"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="120" height="180" viewBox="0 0 120 180"><defs><g id="loop"><use href="#loop"/><image href="cover.svg"/></g></defs><use href="#loop"/><rect x="0" y="0" width="120" height="180" fill="#2f4858"/><text x="60" y="120" font-size="20">Loop</text></svg>"##;
    run_case("self referencing svg", 1000, 4 * MB, || {
        let result = decode_image_to_pixmap(self_ref);
        assert_bounded_result(result, "self svg");
    });

    // Many unclosed <text> tags: the old scan was quadratic.
    let mut many_text = String::from("<svg width=\"100\" height=\"100\" viewBox=\"0 0 100 100\">");
    for _ in 0..20_000 {
        many_text.push_str("<text x=\"1\" y=\"1\">");
    }
    many_text.push_str("</svg>");
    run_case("many svg text tags", 1000, 16 * MB, || {
        let result = decode_image_to_pixmap(many_text.as_bytes());
        assert_bounded_result(result, "many text svg");
    });

    // Malformed or extreme SVG attributes.
    let svgs: &[&str] = &[
        r##"<svg width="100" height="100"><rect fill="#aébcd" width="10" height="10"/></svg>"##,
        r##"<svg viewBox="0 0" width="10" height="10"><rect fill="red" width="10" height="10"/></svg>"##,
        r#"<svg width="inf" height="1" viewBox="0 0 1 1"></svg>"#,
        r#"<svg width="1e30" height="1e30" viewBox="0 0 1 1"><rect width="1" height="1"/></svg>"#,
        r#"<svg width="100" height="100" viewBox="0 0 inf 100"><rect width="100" height="100"/></svg>"#,
        r#"<svg width="100" height="100" viewBox="0 0 NaN 100"><rect width="100" height="100"/></svg>"#,
        r#"<svg width="100" height="100" viewBox="0 0 1e-30 1e-30"><rect width="1" height="1" stroke="black" stroke-width="NaN"/></svg>"#,
    ];
    run_case("extreme svg attributes", 1000, 4 * MB, || {
        for svg in svgs {
            let result = decode_image_to_pixmap(svg.as_bytes());
            assert_bounded_result(result, "extreme svg");
        }
    });
}

/// Left half dark, right half light: a reduced image must keep both.
#[test]
fn large_pictures_are_shown_at_a_reduced_size() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (w, h) = (2601u32, 3301u32);
    let level = |x: u32| if x < w / 2 { 40u8 } else { 200 };
    let gray: Vec<u8> = (0..h).flat_map(|_| (0..w).map(level)).collect();
    let mut png = Vec::new();
    let mut enc = png::Encoder::new(&mut png, w, h);
    enc.set_color(png::ColorType::Grayscale);
    enc.write_header().unwrap().write_image_data(&gray).unwrap();
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(&gray, w as u16, h as u16, jpeg_encoder::ColorType::Luma)
        .unwrap();
    for bytes in [png, jpeg] {
        let pm = decode_image_to_pixmap(&bytes).unwrap();
        assert_eq!((pm.width(), pm.height()), (1301, 1651));
        for y in [0, 800, 1650] {
            let (dark, light) = (pm.pixel(300, y).unwrap(), pm.pixel(1300, y).unwrap());
            assert!(dark.red().abs_diff(40) < 4 && light.red().abs_diff(200) < 4);
            assert_eq!((dark.alpha(), light.alpha()), (255, 255));
        }
    }
}
