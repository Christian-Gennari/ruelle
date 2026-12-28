//! Generated-library tap-latency benchmark: `ruelle-sim measure`.
//!
//! Builds a cached dataset in a directory (500 books with covers, 5,000
//! highlights, 500 topics, a ~2 MB 60-chapter EPUB and an image-heavy EPUB),
//! then replays a scripted tour and prints the time per action and VmHWM.

use ruelle_core::store::{RuelleStore, StoredAnnotation, StoredBook, StoredProgress, StoredTopic};
use ruelle_core::{AppState, LibraryFilter, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
use ruelle_protocol::{normalize_topic_name, HighlightColour, NoteKind, SourceAnchorKind};
use ruelle_shell::{Action, FontPack, Shell};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use zip::write::SimpleFileOptions;

const DATA_VERSION: &str = "measure-data-v2";
const LARGE_ID: &str = "b-large";
const IMAGES_ID: &str = "b-images";
const TOPIC_ID: &str = "t-0000";

struct Config {
    profile: DeviceProfile,
    data_dir: PathBuf,
    generate_only: bool,
    render_epub: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    pages: usize,
    render_night: bool,
    render_font_size: Option<f32>,
}

fn parse_args(args: &[String]) -> Result<Config, String> {
    let mut cfg = Config {
        profile: DeviceProfile::ClaraBw,
        data_dir: PathBuf::from("target/measure-data"),
        generate_only: false,
        render_epub: None,
        out_dir: None,
        pages: 4,
        render_night: false,
        render_font_size: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                let slug = args.get(i).ok_or("--profile requires a value")?;
                cfg.profile = DeviceProfile::from_slug(slug)
                    .ok_or_else(|| format!("unknown profile '{slug}'"))?;
            }
            "--data-dir" => {
                i += 1;
                cfg.data_dir = PathBuf::from(args.get(i).ok_or("--data-dir requires a value")?);
            }
            "--generate-data" => cfg.generate_only = true,
            "--render-epub" => {
                i += 1;
                cfg.render_epub = Some(PathBuf::from(
                    args.get(i).ok_or("--render-epub requires a value")?,
                ));
            }
            "--out" => {
                i += 1;
                cfg.out_dir = Some(PathBuf::from(args.get(i).ok_or("--out requires a value")?));
            }
            "--pages" => {
                i += 1;
                cfg.pages = args
                    .get(i)
                    .ok_or("--pages requires a value")?
                    .parse()
                    .map_err(|_| "--pages must be a number")?;
            }
            "--night" => cfg.render_night = true,
            "--font-size" => {
                i += 1;
                let px: f32 = args
                    .get(i)
                    .ok_or("--font-size requires a value")?
                    .parse()
                    .map_err(|_| "--font-size must be a number")?;
                if !(12.0..=200.0).contains(&px) {
                    return Err("--font-size must be between 12 and 200".into());
                }
                cfg.render_font_size = Some(px);
            }
            other => return Err(format!("unknown measure argument '{other}'")),
        }
        i += 1;
    }
    Ok(cfg)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let cfg = parse_args(args)?;
    if let Some(epub) = cfg.render_epub.as_ref() {
        let out = cfg
            .out_dir
            .as_ref()
            .ok_or("--render-epub needs --out <dir>")?;
        return render_epub_pages(
            &cfg.profile,
            epub,
            out,
            cfg.pages,
            cfg.render_night,
            cfg.render_font_size,
        );
    }
    fs::create_dir_all(&cfg.data_dir)
        .map_err(|e| format!("create {}: {e}", cfg.data_dir.display()))?;
    let data_dir = fs::canonicalize(&cfg.data_dir).map_err(|e| e.to_string())?;
    if cfg.generate_only {
        return generate_dataset(&data_dir);
    }
    let marker = data_dir.join(DATA_VERSION);
    if !marker.is_file() {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let status = Command::new(exe)
            .arg("measure")
            .arg("--generate-data")
            .arg("--data-dir")
            .arg(&data_dir)
            .status()
            .map_err(|e| format!("spawn data generator: {e}"))?;
        if !status.success() {
            return Err("data generation failed".into());
        }
    }
    measure(&cfg.profile, &data_dir)
}

// ---------------------------------------------------------------------------
// Generated dataset
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const PRE: [&str; 12] = [
    "al", "be", "ca", "dor", "el", "fa", "gon", "har", "in", "jor", "ka", "lu",
];
const MID: [&str; 12] = [
    "an", "er", "il", "or", "en", "at", "is", "om", "ur", "al", "ea", "io",
];
const SUF: [&str; 12] = [
    "a", "en", "is", "or", "um", "la", "ne", "ra", "te", "vo", "ly", "ss",
];

fn pseudo_word(rng: &mut Rng) -> String {
    format!(
        "{}{}{}",
        PRE[rng.below(PRE.len())],
        MID[rng.below(MID.len())],
        SUF[rng.below(SUF.len())]
    )
}

fn pseudo_paragraph(rng: &mut Rng, words: usize) -> String {
    let mut out = String::with_capacity(words * 10);
    for w in 0..words {
        if w > 0 {
            out.push(' ');
        }
        let word = pseudo_word(rng);
        if w == 0 {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        } else {
            out.push_str(&word);
        }
        if w + 1 < words && rng.below(9) == 0 {
            out.push(',');
        }
    }
    out.push('.');
    out
}

fn cover_png(seed: u32) -> Vec<u8> {
    let (w, h) = (24u32, 36u32);
    let mut raw = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = (seed.wrapping_mul(29).wrapping_add(x * 5 + y * 2) & 0xff) as u8;
            let g = (seed.wrapping_mul(17).wrapping_add(x * 3 + y * 5) & 0xff) as u8;
            let b = (seed.wrapping_mul(43).wrapping_add(x + y * 3) & 0xff) as u8;
            raw.extend_from_slice(&[r, g, b]);
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(&raw).expect("png data");
    }
    out
}

fn plate_png(seed: u32) -> Vec<u8> {
    let (w, h) = (480u32, 720u32);
    let mut raw = Vec::with_capacity((w * h * 3) as usize);
    let mut rng = Rng(0x9e37_79b9_u64 ^ seed as u64);
    for y in 0..h {
        for x in 0..w {
            let noise = (rng.next() & 7) as u32;
            let r = ((x * 255 / w + seed * 31 + y / 4 + noise) & 0xff) as u8;
            let g = ((y * 255 / h + seed * 17 + noise) & 0xff) as u8;
            let b = (((x + y) * 255 / (w + h) + seed * 47) & 0xff) as u8;
            raw.extend_from_slice(&[r, g, b]);
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(&raw).expect("png data");
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn ncx_label(title: &str) -> String {
    xml_escape(title)
}

fn write_epub(
    path: &Path,
    title: &str,
    author: &str,
    chapters: &[(String, Vec<String>)],
    cover: Option<&[u8]>,
    extra_images: &[(String, Vec<u8>)],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    let container = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    zip.start_file("META-INF/container.xml", opts)
        .map_err(|e| e.to_string())?;
    zip.write_all(container.as_bytes())
        .map_err(|e| e.to_string())?;

    let mut manifest = String::new();
    manifest.push_str(r#"<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>"#);
    if cover.is_some() {
        manifest.push_str(
            r#"<item id="cover-image" href="images/cover.png" media-type="image/png" properties="cover-image"/>"#,
        );
    }
    for (name, _) in extra_images {
        manifest.push_str(&format!(
            r#"<item id="{}" href="images/{}" media-type="image/png"/>"#,
            name.trim_end_matches(".png"),
            name
        ));
    }
    let mut spine = String::new();
    for (i, _) in chapters.iter().enumerate() {
        manifest.push_str(&format!(
            r#"<item id="c{i}" href="ch{i}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="c{i}"/>"#));
    }
    let opf = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{}</dc:title>
    <dc:creator>{}</dc:creator>
  </metadata>
  <manifest>{manifest}</manifest>
  <spine toc="ncx">{spine}</spine>
</package>"#,
        xml_escape(title),
        xml_escape(author)
    );
    zip.start_file("OEBPS/content.opf", opts)
        .map_err(|e| e.to_string())?;
    zip.write_all(opf.as_bytes()).map_err(|e| e.to_string())?;

    let mut ncx = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>"#,
    );
    for (i, (title, _)) in chapters.iter().enumerate() {
        ncx.push_str(&format!(
            r#"<navPoint id="p{i}"><navLabel><text>{}</text></navLabel><content src="ch{i}.xhtml"/></navPoint>"#,
            ncx_label(title)
        ));
    }
    ncx.push_str("</navMap></ncx>");
    zip.start_file("OEBPS/toc.ncx", opts)
        .map_err(|e| e.to_string())?;
    zip.write_all(ncx.as_bytes()).map_err(|e| e.to_string())?;

    if let Some(bytes) = cover {
        zip.start_file("OEBPS/images/cover.png", opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(bytes).map_err(|e| e.to_string())?;
    }
    for (name, bytes) in extra_images {
        zip.start_file(format!("OEBPS/images/{name}"), opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(bytes).map_err(|e| e.to_string())?;
    }

    for (i, (chapter_title, paragraphs)) in chapters.iter().enumerate() {
        let mut xhtml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>{}</title></head><body><h1>{}</h1>"#,
            xml_escape(title),
            xml_escape(chapter_title)
        );
        for (pi, p) in paragraphs.iter().enumerate() {
            if extra_images.len() >= chapters.len() && pi == 0 {
                xhtml.push_str(&format!(
                    r#"<p><img src="images/{}.png" alt="plate"/></p>"#,
                    extra_images[i].0.trim_end_matches(".png")
                ));
            }
            xhtml.push_str(&format!("<p>{}</p>", xml_escape(p)));
        }
        xhtml.push_str("</body></html>");
        zip.start_file(format!("OEBPS/ch{i}.xhtml"), opts)
            .map_err(|e| e.to_string())?;
        zip.write_all(xhtml.as_bytes()).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

fn generate_dataset(dir: &Path) -> Result<(), String> {
    println!("generating measurement dataset in {}", dir.display());
    let marker = dir.join(DATA_VERSION);
    let _ = fs::remove_file(&marker);
    let books_dir = dir.join("books");
    fs::create_dir_all(&books_dir).map_err(|e| e.to_string())?;

    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(dir.join(format!("seed.db{suffix}")));
    }
    let seed_db = dir.join("seed.db");
    let store = RuelleStore::open(&seed_db).map_err(|e| e.to_string())?;
    let kinds = store.list_topic_kinds().map_err(|e| e.to_string())?;

    // 500 topics, the first one attached to one passage in every book.
    for i in 0..500usize {
        let name = if i == 0 {
            "Solitude".to_string()
        } else {
            let mut rng = Rng(0x51_0000 + i as u64);
            format!("Topic {i:03} {}", pseudo_word(&mut rng))
        };
        let kind_id = kinds.get(i % kinds.len()).map(|k| k.kind_id.clone());
        store
            .upsert_topic(&StoredTopic {
                topic_id: format!("t-{i:04}"),
                normalized_name: normalize_topic_name(&name),
                name,
                description: (i % 3 != 0).then(|| {
                    let mut rng = Rng(0x71_0000 + i as u64);
                    format!("Notes gathered around {}.", pseudo_paragraph(&mut rng, 9))
                }),
                kind_id,
                kind_source: Some(ruelle_protocol::TopicKindSource::Reader),
                updated_at: "2026-12-19T12:00:00Z".into(),
                deleted: false,
                dirty: false,
            })
            .map_err(|e| e.to_string())?;
    }

    // Covers: 16 small distinct PNGs cycled across the shelf.
    let covers: Vec<Vec<u8>> = (0..16u32).map(cover_png).collect();

    // Large ~2 MB EPUB: 60 chapters of pseudo-prose.
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let paras_per_chapter = 300usize;
    let words_per_para = 44usize;
    let mut large_chapters: Vec<(String, Vec<String>)> = Vec::with_capacity(60);
    let mut large_quotes: Vec<Option<(usize, usize, String, String)>> = vec![None; 10];
    for ch in 0..60usize {
        let mut paras = Vec::with_capacity(paras_per_chapter);
        for p in 0..paras_per_chapter {
            let text = pseudo_paragraph(&mut rng, words_per_para);
            // Ten real passages near the end of the book, to anchor highlights.
            for (h, slot) in large_quotes.iter_mut().enumerate() {
                if ch == 55 + h / 2 && p == 250 + (h % 2) * 30 {
                    let quote: String = text.chars().take(72).collect();
                    let cfi = format!(
                        "epubcfi(/6/{}!/4/{},/1:0,/1:{})",
                        (ch + 1) * 2,
                        (p + 1) * 2,
                        quote.chars().count()
                    );
                    *slot = Some((ch, p, quote, cfi));
                }
            }
            paras.push(text);
        }
        large_chapters.push((format!("Chapter {}", ch + 1), paras));
    }
    let large_path = books_dir.join("large.epub");
    let large_cover = cover_png(101);
    write_epub(
        &large_path,
        "The Large Volume",
        "Ada Writer",
        &large_chapters,
        Some(&large_cover),
        &[],
    )?;
    let large_size = fs::metadata(&large_path).map_err(|e| e.to_string())?.len();
    drop(large_chapters);

    // Image-heavy EPUB: 24 plates plus text.
    let mut images_chapters = Vec::with_capacity(24);
    let mut plates = Vec::with_capacity(24);
    for ch in 0..24usize {
        let name = format!("plate-{ch:02}.png");
        plates.push((name, plate_png(ch as u32)));
        let mut rng = Rng(0x88_0000 + ch as u64);
        let paras: Vec<String> = (0..4).map(|_| pseudo_paragraph(&mut rng, 20)).collect();
        images_chapters.push((format!("Plate {}", ch + 1), paras));
    }
    let images_path = books_dir.join("images.epub");
    write_epub(
        &images_path,
        "The Illustrated Album",
        "Clara Painter",
        &images_chapters,
        Some(&cover_png(202)),
        &plates,
    )?;
    let images_size = fs::metadata(&images_path).map_err(|e| e.to_string())?.len();

    // 498 small books, each with an embedded cover and one chapter.
    let mut book_rows: Vec<(String, String, String, String, u64, Option<String>)> =
        Vec::with_capacity(500);
    book_rows.push((
        LARGE_ID.into(),
        "The Large Volume".into(),
        "Ada Writer".into(),
        large_path.to_string_lossy().into_owned(),
        large_size,
        Some(format!("{:064x}", 0x1001u64)),
    ));
    book_rows.push((
        IMAGES_ID.into(),
        "The Illustrated Album".into(),
        "Clara Painter".into(),
        images_path.to_string_lossy().into_owned(),
        images_size,
        Some(format!("{:064x}", 0x1002u64)),
    ));
    let adjectives = ["Quiet", "Long", "Small", "Winter", "Hidden", "Open", "Late"];
    let nouns = [
        "Garden", "Harbor", "Letter", "Island", "River", "Archive", "Window",
    ];
    let authors = [
        "Mira Vale",
        "Jonas Reed",
        "Elsa Nord",
        "Tomas Hale",
        "Nora Wynn",
    ];
    for i in 0..498usize {
        let title = format!(
            "{} {} {}",
            adjectives[i % adjectives.len()],
            nouns[(i / 7) % nouns.len()],
            i + 1
        );
        let author = authors[i % authors.len()].to_string();
        let path = books_dir.join(format!("small-{i:03}.epub"));
        let mut rng = Rng(0x33_0000 + i as u64);
        let para = format!("{} {}", title, pseudo_paragraph(&mut rng, 34));
        write_epub(
            &path,
            &title,
            &author,
            &[(format!("Chapter {}", i + 1), vec![para])],
            Some(&covers[i % covers.len()]),
            &[],
        )?;
        let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
        book_rows.push((
            format!("b-{i:03}"),
            title,
            author,
            path.to_string_lossy().into_owned(),
            size,
            Some(format!("{:064x}", 0x1003u64 + i as u64)),
        ));
    }

    // Books sorted recently opened: large, images, then small books.
    let ts = |index: usize| -> String {
        if index == 0 {
            "2026-12-19T23:59:59Z".into()
        } else if index == 1 {
            "2026-12-19T23:59:58Z".into()
        } else {
            let k = index - 2;
            let min = 57 - (k / 60);
            let sec = 59 - (k % 60);
            format!("2026-12-19T23:{min:02}:{sec:02}Z")
        }
    };
    for (i, (id, title, author, path, size, cover_sha)) in book_rows.iter().enumerate() {
        let updated = ts(i);
        let reading_status = if i <= 1 || i % 3 == 0 {
            "reading"
        } else if i % 11 == 0 {
            "finished"
        } else {
            "unread"
        };
        store
            .upsert_book(&StoredBook {
                work_id: None,
                has_file: true,
                id: id.clone(),
                title: title.clone(),
                author: author.clone(),
                format: "epub".into(),
                file_path: Some(path.clone()),
                file_sha256: format!("{:064x}", i as u64 + 0x5000),
                file_size: *size,
                cover_sha256: cover_sha.clone(),
                shelf_tags: if i % 13 == 0 {
                    vec!["kobo".into()]
                } else {
                    vec![]
                },
                reading_status: reading_status.into(),
                updated_at: updated.clone(),
                deleted: false,
            })
            .map_err(|e| e.to_string())?;
        if i == 0 {
            store
                .save_progress(&StoredProgress {
                    book_id: id.clone(),
                    locator: "epubcfi(/6/2!/4/2)".into(),
                    chapter_index: 0,
                    page_index: 0,
                    total_pages: 1,
                    percent: 30,
                    updated_at: updated.clone(),
                    remote_locator: None,
                    remote_percent: None,
                    remote_updated_at: None,
                    dirty: false,

                    reopen_pending: false,
                })
                .map_err(|e| e.to_string())?;
        } else if i % 3 == 0 || i % 11 == 0 {
            let percent = if i % 11 == 0 && i % 3 != 0 {
                100
            } else {
                (12 + (i * 7) % 78) as u8
            };
            store
                .save_progress(&StoredProgress {
                    book_id: id.clone(),
                    locator: "epubcfi(/6/2!/4/2)".into(),
                    chapter_index: 0,
                    page_index: 0,
                    total_pages: 1,
                    percent,
                    updated_at: updated.clone(),
                    remote_locator: None,
                    remote_percent: None,
                    remote_updated_at: None,
                    dirty: false,

                    reopen_pending: false,
                })
                .map_err(|e| e.to_string())?;
        }
    }

    // 5,000 highlights: ten in every book. Topic t-0000 gets one per book.
    let note_fragments = [
        "A quiet thought worth keeping close.",
        "This echoes the earlier chapter; compare the image of the harbor at dusk.",
        "Note for the weekly reading group on how the argument turns here.",
        "Remember this line when talking about attention and calm.",
        "The same idea returns at the end of the volume, phrased more plainly.",
    ];
    for i in 0..5000usize {
        let book_pos = i % 500;
        let ordinal = i / 500;
        let (book_id, quote, cfi) = if book_pos == 0 {
            let (_, _, q, cfi) = large_quotes[ordinal]
                .clone()
                .expect("large book highlight seed");
            (LARGE_ID.to_string(), q, cfi)
        } else if book_pos == 1 {
            let mut rng = Rng(0x44_0000 + i as u64);
            let quote = pseudo_paragraph(&mut rng, 8);
            let cfi = format!("epubcfi(/6/2!/4/2,/1:0,/1:{})", quote.chars().count());
            (IMAGES_ID.to_string(), quote, cfi)
        } else {
            let small = book_pos - 2;
            let mut rng = Rng(0x55_0000 + i as u64);
            let quote = pseudo_paragraph(&mut rng, 6 + (i % 6));
            let cfi = format!("epubcfi(/6/2!/4/2,/1:0,/1:{})", quote.chars().count());
            (format!("b-{small:03}"), quote, cfi)
        };
        let mut rng = Rng(0x66_0000 + i as u64);
        let mut topics = vec![format!("t-{:04}", 1 + rng.below(499))];
        if ordinal == 0 {
            topics.push(TOPIC_ID.into());
        }
        let note = if i % 5 == 4 {
            String::new()
        } else {
            format!(
                "{} {}",
                note_fragments[i % note_fragments.len()],
                pseudo_paragraph(&mut rng, 4 + i % 9)
            )
        };
        let colour = HighlightColour::ALL[i % 4];
        let dirty = i % 7 == 0;
        let updated = "2026-12-19T12:00:00Z";
        store
            .upsert_annotation(&StoredAnnotation {
                note_id: format!("h-{i:05}"),
                book_id,
                kind: NoteKind::Note,
                selected_text: Some(quote.clone()),
                content: note,
                highlight_colour: colour,
                cfi_range: Some(cfi.clone()),
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: Some(cfi),
                context_before: None,
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: topics,
                created_at: updated.into(),
                updated_at: updated.into(),
                base_updated_at: (!dirty).then(|| updated.into()),
                deleted_at: None,
                dirty,
            })
            .map_err(|e| e.to_string())?;
    }
    store
        .checkpoint_and_integrity_check()
        .map_err(|e| e.to_string())?;
    drop(store);

    fs::write(
        &marker,
        format!(
            "large_bytes={large_size}\nimages_bytes={images_size}\nbooks=500\nhighlights=5000\ntopics=500\n"
        ),
    )
    .map_err(|e| e.to_string())?;
    println!(
        "dataset ready: large.epub {} bytes, images.epub {} bytes",
        large_size, images_size
    );
    Ok(())
}

fn render_epub_pages(
    profile: &DeviceProfile,
    epub: &Path,
    out_dir: &Path,
    pages: usize,
    night: bool,
    font_size: Option<f32>,
) -> Result<(), String> {
    fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let db = out_dir.join(".render.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(out_dir.join(format!(".render.db{suffix}")));
    }
    let size = fs::metadata(epub).map_err(|e| e.to_string())?.len();
    let path = fs::canonicalize(epub).map_err(|e| e.to_string())?;
    {
        let store = RuelleStore::open(&db).map_err(|e| e.to_string())?;
        store
            .upsert_book(&StoredBook {
                work_id: None,
                has_file: true,
                id: "fixture".into(),
                title: "Fixture".into(),
                author: "Author".into(),
                format: "epub".into(),
                file_path: Some(path.to_string_lossy().into_owned()),
                file_sha256: "fixture".into(),
                file_size: size,
                cover_sha256: None,
                shelf_tags: vec![],
                reading_status: "reading".into(),
                updated_at: "2026-12-19T12:00:00Z".into(),
                deleted: false,
            })
            .map_err(|e| e.to_string())?;
    }
    let spec = profile.spec();
    let mut state = AppState::open(&db, spec.width, spec.height).map_err(|e| e.to_string())?;
    if night {
        state.typography.night_mode = true;
    }
    if let Some(px) = font_size {
        state.typography.font_size_px = px;
    }
    let fonts = FontPack::load_default()?;
    let mut shell = Shell::new(state, fonts);
    let mut display = crate::SimDisplay::new(*profile);
    shell.apply_action(Action::OpenBook(0), &mut display);
    let total = shell
        .state
        .active_book()
        .map(|b| b.total_pages)
        .unwrap_or(1);
    for p in 0..pages.min(total) {
        if p > 0 {
            shell.apply_action(Action::NextPage, &mut display);
        }
        display.save_png(&out_dir.join(format!("page-{:02}.png", p + 1)))?;
    }
    println!(
        "rendered {} of {} pages to {}",
        pages.min(total),
        total,
        out_dir.display()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Benchmark run
// ---------------------------------------------------------------------------

struct BenchDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
    flushes: usize,
}

impl BenchDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
            flushes: 0,
        }
    }
}

impl Display for BenchDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {
        self.flushes += 1;
    }
}

fn peak_hwm_kb() -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmHWM:")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|n| n.parse::<u64>().ok())
            })
        })
        .unwrap_or(0)
}

fn thread_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid timespec pointer for clock_gettime.
    unsafe {
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts);
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

struct Rows {
    rows: Vec<(String, f64, f64, u64)>,
}

impl Rows {
    fn new() -> Self {
        Self { rows: Vec::new() }
    }

    fn record(&mut self, name: &str, wall: Duration, cpu: Duration) {
        self.rows.push((
            name.to_string(),
            cpu.as_secs_f64() * 1000.0,
            wall.as_secs_f64() * 1000.0,
            peak_hwm_kb(),
        ));
    }

    fn timed(&mut self, name: &str, f: impl FnOnce()) {
        let cpu_start = thread_cpu_time();
        let wall_start = Instant::now();
        f();
        let wall = wall_start.elapsed();
        let cpu = thread_cpu_time().saturating_sub(cpu_start);
        self.record(name, wall, cpu);
    }
}

fn measure(profile: &DeviceProfile, data_dir: &Path) -> Result<(), String> {
    let run_db = data_dir.join("run.db");
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(data_dir.join(format!("run.db{suffix}")));
    }
    fs::copy(data_dir.join("seed.db"), &run_db).map_err(|e| e.to_string())?;
    let marker = fs::read_to_string(data_dir.join(DATA_VERSION)).unwrap_or_default();
    let spec = profile.spec();
    let mut display = BenchDisplay::new(*profile);
    let mut rows = Rows::new();

    let cpu_start = thread_cpu_time();
    let start = Instant::now();
    let state = AppState::open(&run_db, spec.width, spec.height).map_err(|e| e.to_string())?;
    let fonts = FontPack::load_default()?;
    let mut shell = Shell::new(state, fonts);
    shell.render(&mut display, RefreshMode::Full);
    rows.record(
        "start_to_first_library_frame",
        start.elapsed(),
        thread_cpu_time().saturating_sub(cpu_start),
    );

    rows.timed("next_library_page", || {
        shell.apply_action(Action::LibraryNextPage, &mut display);
    });
    rows.timed("change_filter_reading", || {
        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Reading),
            &mut display,
        );
    });
    rows.timed("change_filter_highlights", || {
        shell.apply_action(
            Action::SetLibraryFilter(LibraryFilter::Highlights),
            &mut display,
        );
    });
    // Back to All without timing the setup render.
    shell.apply_action(Action::SetLibraryFilter(LibraryFilter::All), &mut display);

    rows.timed("open_topics_list", || {
        shell.apply_action(Action::OpenTopics, &mut display);
    });
    rows.timed("open_topic", || {
        shell.apply_action(Action::OpenTopicDetail(TOPIC_ID.into()), &mut display);
    });
    rows.timed("open_notes_list", || {
        shell.apply_action(Action::OpenNotes, &mut display);
    });

    // Library search: type one letter.
    shell.apply_action(Action::OpenLibrary, &mut display);
    shell.apply_action(Action::ToggleLibrarySearch, &mut display);
    rows.timed("type_letter_library_search", || {
        shell.apply_action(Action::KeyChar('a'), &mut display);
    });
    shell.apply_action(Action::CloseLibrarySearch, &mut display);

    let large_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == LARGE_ID)
        .ok_or("large book missing")?;
    rows.timed("open_large_book", || {
        shell.apply_action(Action::OpenBook(large_idx), &mut display);
    });
    if shell.state.screen != Screen::Reader {
        return Err("large book did not open".into());
    }
    rows.timed("next_page", || {
        shell.apply_action(Action::NextPage, &mut display);
    });
    // Put the reader on the last page of the first chapter, then cross over.
    let (_, chapter_last) = shell
        .state
        .active_book()
        .ok_or("no active book")?
        .current_chapter_bounds();
    if chapter_last + 1 < shell.state.books[large_idx].total_pages {
        shell.state.books[large_idx].current_page = chapter_last;
    }
    rows.timed("next_page_chapter_boundary", || {
        shell.apply_action(Action::NextPage, &mut display);
    });
    rows.timed("change_font_size", || {
        shell.apply_action(Action::FontLarger, &mut display);
    });
    rows.timed("open_reader_menu", || {
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    });
    rows.timed("open_contents_list", || {
        shell.apply_action(Action::ToggleToc, &mut display);
    });
    rows.timed("close_reader_menu", || {
        shell.apply_action(Action::ToggleReaderOverlay, &mut display);
    });
    rows.timed("jump_by_contents", || {
        shell.apply_action(Action::JumpToChapter(30), &mut display);
    });
    rows.timed("search_large_book", || {
        shell.apply_action(Action::OpenBookSearch, &mut display);
        shell.apply_action(Action::KeyChar('a'), &mut display);
    });
    shell.apply_action(Action::CloseBookSearch, &mut display);

    // Margin note composer: type one letter.
    let hl_idx = shell
        .state
        .highlights
        .iter()
        .position(|h| h.book_id == LARGE_ID)
        .ok_or("large book has no highlights")?;
    shell.state.active_highlight_index = Some(hl_idx);
    shell.state.annotation_sheet_open = true;
    shell.apply_action(Action::OpenNoteComposer, &mut display);
    rows.timed("type_letter_note_editor", || {
        shell.apply_action(Action::KeyChar('a'), &mut display);
    });

    let images_idx = shell
        .state
        .books
        .iter()
        .position(|b| b.id == IMAGES_ID)
        .ok_or("image-heavy book missing")?;
    shell.apply_action(Action::OpenLibrary, &mut display);
    rows.timed("open_image_heavy_book", || {
        shell.apply_action(Action::OpenBook(images_idx), &mut display);
    });

    println!(
        "ruelle-sim measure [{}] {}",
        profile.slug(),
        marker.trim().replace('\n', ", ")
    );
    println!(
        "{:<34} {:>10}  {:>10}  {:>10}",
        "action", "cpu ms", "wall ms", "VmHWM kB"
    );
    for (name, cpu_ms, wall_ms, hwm) in &rows.rows {
        println!("{name:<34} {cpu_ms:>10.2}  {wall_ms:>10.2}  {hwm:>10}");
    }
    let peak = peak_hwm_kb();
    println!("PEAK_VMHWM_KB {peak}");
    Ok(())
}
