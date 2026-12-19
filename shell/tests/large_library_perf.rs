//! Seeded 2,000-book / 20,000-highlight / 500-topic library generator and
//! release performance benchmark for `ruelle-shell`.
//!
//! The heavy timing and memory rows are behind `#[ignore]`:
//! `cargo test --release -p ruelle-shell --test large_library_perf -- --ignored --nocapture`

use ruelle_core::store::RuelleStore;
use ruelle_core::{AppState, LibraryFilter, LibrarySort, Screen};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};
use ruelle_protocol::normalize_topic_name;
use ruelle_shell::{Action, FontPack, Shell};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BOOKS: usize = 2000;
const HIGHLIGHTS: usize = 20_000;
const TOPICS: usize = 500;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

const TITLE_TAIL: [&str; 8] = [
    "静かな読書のための長い題名",
    "Μια ήσυχη ανάγνωση στον ήλιο",
    "Тихая книга для долгого вечера",
    "un titre long et calme pour lire",
    "ein langer, ruhiger Buchtitel",
    "un título largo y sereno",
    "a long quiet title for slow reading",
    "静かなページをめくる時間",
];
const AUTHORS: [&str; 8] = [
    "Ada Reader",
    "Ελένη Γραφέας",
    "Иван Читатель",
    "Camille Auteur",
    "李 静読",
    "Mira Vale",
    "Jonas Reed",
    "Elsa Nord",
];
const NOTE_FRAGMENTS: [&str; 6] = [
    "A quiet thought worth keeping close.",
    "This echoes the earlier chapter; compare the harbor at dusk.",
    "Note for the weekly reading group on how the argument turns here.",
    "Remember this line when talking about attention and calm.",
    "The same idea returns at the end of the volume, phrased plainly.",
    "静かな余白に残しておきたい一節。",
];

fn generate_text(rng: &mut Rng, words: usize) -> String {
    const WORDS: [&str; 16] = [
        "quiet", "page", "reader", "place", "lamp", "room", "light", "paper", "slow", "calm",
        "thought", "margin", "river", "winter", "archive", "return",
    ];
    let mut s = String::new();
    for w in 0..words {
        if w > 0 {
            s.push(' ');
        }
        s.push_str(WORDS[rng.below(WORDS.len())]);
    }
    s.push('.');
    s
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

fn write_stored_zip(path: &Path, files: &[(&str, &[u8])]) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    fs::write(path, out).expect("write test epub");
}

fn write_test_epub(path: &Path) {
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    files.push((
        "META-INF/container.xml".into(),
        br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.to_vec(),
    ));
    for ch in 0..4 {
        manifest.push_str(&format!(
            r#"<item id="ch{ch}" href="ch{ch}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="ch{ch}"/>"#));
        let mut body = format!("<h1>Chapter {}</h1>", ch + 1);
        for p in 0..28 {
            body.push_str(&format!(
                "<p>Chapter {ch} paragraph {p}. The quiet page keeps the reader's place while a lamp warms the room and turns the light across the paper.</p>"
            ));
        }
        let html = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter {}</title></head><body>{body}</body></html>"#,
            ch + 1
        );
        files.push((format!("OEBPS/ch{ch}.xhtml"), html.into_bytes()));
    }
    files.push((
        "OEBPS/content.opf".into(),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata><title>The Quiet Library Volume</title><creator>Ada Reader</creator></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
        )
        .into_bytes(),
    ));
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_slice()))
        .collect();
    write_stored_zip(path, &refs);
}

/// Deterministic generator: 2,000 books, 20,000 highlights/notes, 500 topics,
/// long titles and non-Latin text. Writes a complete Ruelle SQLite database.
fn generate_large_library(dir: &Path) -> (PathBuf, PathBuf) {
    let epub = dir.join("quiet.epub");
    write_test_epub(&epub);
    let epub_path = epub.to_string_lossy().into_owned();
    let db = dir.join("ruelle.db");
    let store = RuelleStore::open(&db).expect("create schema");
    let kinds: Vec<String> = store
        .list_topic_kinds()
        .expect("kinds")
        .into_iter()
        .map(|k| k.kind_id)
        .collect();
    drop(store);

    let conn = rusqlite::Connection::open(&db).expect("open sqlite directly");
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF;")
        .expect("pragmas");
    let tx = conn.unchecked_transaction().expect("transaction");

    let mut rng = Rng::new(0x5255_454C_4C45_2026);
    // Topics first so annotations can link them.
    let mut topic_names = Vec::with_capacity(TOPICS);
    for i in 0..TOPICS {
        let name = format!(
            "Topic {i:03} — {} — {}",
            TITLE_TAIL[i % TITLE_TAIL.len()],
            generate_text(&mut rng, 2).trim_end_matches('.')
        );
        let normalized = normalize_topic_name(&name);
        let description = (i % 3 != 0).then(|| {
            format!(
                "{} {}",
                generate_text(&mut rng, 8),
                generate_text(&mut rng, 4)
            )
        });
        let kind_id = kinds[i % kinds.len()].clone();
        tx.execute(
            "INSERT INTO topics(topic_id, name, normalized_name, description, kind_id, kind_source, updated_at, deleted, dirty)
             VALUES (?1, ?2, ?3, ?4, ?5, 'reader', '2026-12-19T12:00:00Z', 0, 0)",
            rusqlite::params![format!("t-{i:04}"), name, normalized, description, kind_id],
        )
        .expect("insert topic");
        tx.execute(
            "INSERT INTO topics_fts(topic_id, name, description) VALUES (?1, ?2, ?3)",
            rusqlite::params![format!("t-{i:04}"), name, description],
        )
        .expect("insert topic fts");
        topic_names.push(normalized);
    }

    for i in 0..BOOKS {
        let title = format!(
            "The Long Quiet Collected Works of Volume {i:04} — {}",
            TITLE_TAIL[i % TITLE_TAIL.len()]
        );
        let author = AUTHORS[i % AUTHORS.len()];
        let updated_at = format!(
            "2026-12-{:02}T{:02}:{:02}:{:02}Z",
            (i % 28) + 1,
            i % 24,
            (i * 7) % 60,
            (i * 13) % 60
        );
        let percent = (i * 37 % 101) as u8;
        let status = if percent == 100 {
            "finished"
        } else if percent > 0 {
            "reading"
        } else {
            "unread"
        };
        tx.execute(
            "INSERT INTO books(id, title, author, format, file_path, file_sha256, file_size,
                cover_sha256, shelf_tags_json, reading_status, updated_at, deleted, work_id, has_file)
             VALUES (?1, ?2, ?3, 'epub', ?4, ?5, ?6, NULL, '[]', ?7, ?8, 0, ?9, 1)",
            rusqlite::params![
                format!("b-{i:04}"),
                title,
                author,
                epub_path,
                format!("{i:064x}"),
                200_000u64 + (i as u64 * 97) % 400_000,
                status,
                updated_at,
                format!("w-{i:04}"),
            ],
        )
        .expect("insert book");
        if i % 2 == 0 || percent > 0 {
            tx.execute(
                "INSERT INTO progress(book_id, locator, chapter_index, page_index, total_pages, percent,
                    updated_at, remote_locator, remote_percent, remote_updated_at, dirty)
                 VALUES (?1, 'epubcfi(/6/2!/4/2)', 0, 0, 32, ?2, ?3, NULL, NULL, NULL, 0)",
                rusqlite::params![format!("b-{i:04}"), percent, updated_at],
            )
            .expect("insert progress");
        }
    }

    let colours = ["sage", "amber", "rose", "sky"];
    for i in 0..HIGHLIGHTS {
        let book_id = format!("b-{:04}", i % BOOKS);
        let quote = format!(
            "{} {} — selected passage {} from {}.",
            generate_text(&mut rng, 7 + i % 9),
            TITLE_TAIL[i % TITLE_TAIL.len()],
            i,
            AUTHORS[i % AUTHORS.len()]
        );
        let note = if i % 5 == 4 {
            String::new()
        } else {
            format!(
                "{} {}",
                NOTE_FRAGMENTS[i % NOTE_FRAGMENTS.len()],
                generate_text(&mut rng, 4 + (i % 11))
            )
        };
        let cfi = format!(
            "epubcfi(/6/2!/4/{},/1:0,/1:{})",
            (i % 28 + 1) * 2,
            quote.chars().count()
        );
        let created = format!(
            "2026-12-{:02}T{:02}:{:02}:{:02}Z",
            (i / 86400) % 28 + 1,
            (i / 3600) % 24,
            (i / 60) % 60,
            i % 60
        );
        tx.execute(
            "INSERT INTO annotations(note_id, book_id, kind, selected_text, content, highlight_colour,
                cfi_range, source_anchor_kind, source_anchor_value, context_before, context_after,
                passage_title, passage_end, created_at, updated_at, base_updated_at, deleted_at, dirty)
             VALUES (?1, ?2, 'note', ?3, ?4, ?5, ?6, 'epub_cfi', ?7, NULL, NULL, NULL, NULL, ?8, ?8, NULL, NULL, ?9)",
            rusqlite::params![
                format!("h-{i:05}"),
                book_id,
                quote,
                note,
                colours[i % colours.len()],
                cfi,
                cfi,
                created,
                if i % 7 == 0 { 1i64 } else { 0i64 },
            ],
        )
        .expect("insert annotation");
        let first_topic = i % TOPICS;
        tx.execute(
            "INSERT INTO annotation_topics(note_id, topic_id) VALUES (?1, ?2)",
            rusqlite::params![format!("h-{i:05}"), format!("t-{first_topic:04}")],
        )
        .expect("link topic");
        if i % 3 == 0 {
            let second = (i * 17 + 3) % TOPICS;
            tx.execute(
                "INSERT OR IGNORE INTO annotation_topics(note_id, topic_id) VALUES (?1, ?2)",
                rusqlite::params![format!("h-{i:05}"), format!("t-{second:04}")],
            )
            .expect("link second topic");
        }
    }
    tx.commit().expect("seed commit");
    drop(conn);
    let _ = &topic_names;
    (db, epub)
}

struct BenchDisplay {
    spec: DisplaySpec,
    pixels: Vec<u8>,
}

impl BenchDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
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
    fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {}
}

fn cpu_now() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts);
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

fn rss_kb(field: &str) -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix(field)
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|n| n.parse::<u64>().ok())
            })
        })
        .unwrap_or(0)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn save_png(dir: &Path, name: &str, frame: &[u8], spec: DisplaySpec) {
    let _ = fs::create_dir_all(dir);
    let path = dir.join(format!("{name}.png"));
    let file = fs::File::create(path).expect("create png");
    let mut enc = png::Encoder::new(file, spec.width, spec.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer.write_image_data(frame).expect("png data");
}

struct Timer {
    rows: Vec<(String, f64, f64)>,
    frames_dir: Option<PathBuf>,
}

impl Timer {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            frames_dir: std::env::var("RUELLE_PERF_FRAMES_DIR")
                .ok()
                .map(PathBuf::from),
        }
    }
    fn timed(&mut self, name: &str, f: impl FnOnce()) {
        let cpu0 = cpu_now();
        let wall0 = Instant::now();
        f();
        let wall = wall0.elapsed().as_secs_f64() * 1000.0;
        let cpu = cpu_now().saturating_sub(cpu0).as_secs_f64() * 1000.0;
        self.rows.push((name.to_string(), cpu, wall));
    }
    fn frame(&self, name: &str, shell: &Shell, spec: DisplaySpec) {
        let Some(frame) = shell.rendered_frame() else {
            return;
        };
        println!("FRAME {name:<26} fnv={:016x}", fnv1a(frame));
        if let Some(dir) = &self.frames_dir {
            save_png(dir, name, frame, spec);
        }
    }
    fn print(&self) {
        println!("{:<36} {:>10} {:>10}", "measurement", "cpu ms", "wall ms");
        for (name, cpu, wall) in &self.rows {
            println!("{name:<36} {cpu:>10.2} {wall:>10.2}");
        }
    }
}

#[test]
#[ignore]
fn bench_large_library_refresh_and_speed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let gen_start = Instant::now();
    let (db, _epub) = generate_large_library(dir.path());
    println!("seeded large library in {:?}", gen_start.elapsed());
    let profile = DeviceProfile::ClaraBw;
    let spec = profile.spec();
    let display = &mut BenchDisplay::new(profile);
    let mut timer = Timer::new();
    let rss_start = rss_kb("VmRSS:");

    let mut shell = None;
    let mut startup_breakdown = (0.0, 0.0, 0.0, 0.0);
    timer.timed("start_to_first_library_frame", || {
        let t0 = Instant::now();
        let state = AppState::open(&db, spec.width, spec.height).expect("open state");
        let t1 = Instant::now();
        let fonts = FontPack::load_default().expect("fonts");
        let t2 = Instant::now();
        let mut s = Shell::new(state, fonts);
        let t3 = Instant::now();
        s.render(display, RefreshMode::Full);
        let t4 = Instant::now();
        startup_breakdown = (
            (t1 - t0).as_secs_f64() * 1000.0,
            (t2 - t1).as_secs_f64() * 1000.0,
            (t3 - t2).as_secs_f64() * 1000.0,
            (t4 - t3).as_secs_f64() * 1000.0,
        );
        shell = Some(s);
    });
    println!(
        "STARTUP_BREAKDOWN open_state_ms={:.2} fonts_ms={:.2} shell_new_ms={:.2} first_render_ms={:.2}",
        startup_breakdown.0, startup_breakdown.1, startup_breakdown.2, startup_breakdown.3
    );
    let shell = shell.as_mut().expect("shell");
    let rss_library = rss_kb("VmRSS:");
    let hwm_after_start = rss_kb("VmHWM:");
    timer.frame("library_page0", shell, spec);

    timer.timed("shelf_page_next", || {
        shell.apply_action(Action::LibraryNextPage, display);
    });
    timer.frame("library_page1", shell, spec);
    timer.timed("shelf_page_prev", || {
        shell.apply_action(Action::LibraryPrevPage, display);
    });

    timer.timed("filter_reading", || {
        shell.apply_action(Action::SetLibraryFilter(LibraryFilter::Reading), display);
    });
    timer.frame("filter_reading", shell, spec);
    timer.timed("filter_highlights", || {
        shell.apply_action(Action::SetLibraryFilter(LibraryFilter::Highlights), display);
    });
    timer.frame("filter_highlights", shell, spec);
    timer.timed("filter_all", || {
        shell.apply_action(Action::SetLibraryFilter(LibraryFilter::All), display);
    });

    timer.timed("sort_title", || {
        shell.apply_action(Action::SetLibrarySort(LibrarySort::Title), display);
    });
    timer.frame("sort_title", shell, spec);
    timer.timed("sort_author", || {
        shell.apply_action(Action::SetLibrarySort(LibrarySort::Author), display);
    });
    timer.timed("sort_recent", || {
        shell.apply_action(Action::SetLibrarySort(LibrarySort::Recent), display);
    });

    // Search: time each typed letter.
    shell.apply_action(Action::ToggleLibrarySearch, display);
    for (ch, name) in [
        ('q', "search_type_q"),
        ('u', "search_type_qu"),
        ('i', "search_type_qui"),
        ('e', "search_type_quie"),
        ('t', "search_type_quiet"),
    ] {
        timer.timed(name, || {
            shell.apply_action(Action::KeyChar(ch), display);
        });
    }
    timer.frame("search_quiet", shell, spec);
    shell.apply_action(Action::CloseLibrarySearch, display);

    timer.timed("open_notes_list", || {
        shell.apply_action(Action::OpenNotes, display);
    });
    timer.frame("notes_page0", shell, spec);
    timer.timed("notes_page_next", || {
        shell.apply_action(Action::NotesNextPage, display);
    });
    timer.frame("notes_page1", shell, spec);

    timer.timed("open_topics_list", || {
        shell.apply_action(Action::OpenTopics, display);
    });
    timer.frame("topics_page0", shell, spec);
    timer.timed("topics_page_next", || {
        shell.apply_action(Action::TopicsNextPage, display);
    });
    timer.frame("topics_page1", shell, spec);

    // Open a book then return to the library.
    shell.apply_action(Action::OpenLibrary, display);
    timer.timed("open_book", || {
        shell.apply_action(Action::OpenBook(0), display);
    });
    timer.frame("reader_page0", shell, spec);
    assert_eq!(shell.state.screen, Screen::Reader);
    timer.timed("return_book_to_library", || {
        shell.apply_action(Action::OpenLibrary, display);
    });
    timer.frame("library_returned", shell, spec);
    timer.timed("reopen_notes_cached", || {
        shell.apply_action(Action::OpenNotes, display);
    });

    let rss_end = rss_kb("VmRSS:");
    let hwm_end = rss_kb("VmHWM:");
    timer.print();
    println!(
        "MEMORY start_rss_kb={rss_start} library_rss_kb={rss_library} end_rss_kb={rss_end} hwm_after_start_kb={hwm_after_start} peak_hwm_kb={hwm_end}"
    );

    // Costs of the SQLite reads inside AppState::open (reported for the
    // store query audit; kept after the memory snapshot).
    let t0 = Instant::now();
    let store = RuelleStore::open(&db).expect("store open");
    let t1 = Instant::now();
    let kinds = store.list_topic_kinds().unwrap();
    let t2 = Instant::now();
    let topics = store.list_topics(None).unwrap();
    let t3 = Instant::now();
    let books = store.list_books().unwrap();
    let t4 = Instant::now();
    let progress = store.list_progress().unwrap();
    let t5 = Instant::now();
    let rows = store.list_highlight_rows().unwrap();
    let t6 = Instant::now();
    println!(
        "QUERY_COSTS store_open_ms={:.2} kinds({})_ms={:.2} topics({})_ms={:.2} books({})_ms={:.2} progress({})_ms={:.2} highlights({})_ms={:.2}",
        (t1 - t0).as_secs_f64() * 1000.0,
        kinds.len(),
        (t2 - t1).as_secs_f64() * 1000.0,
        topics.len(),
        (t3 - t2).as_secs_f64() * 1000.0,
        books.len(),
        (t4 - t3).as_secs_f64() * 1000.0,
        progress.len(),
        (t5 - t4).as_secs_f64() * 1000.0,
        rows.len(),
        (t6 - t5).as_secs_f64() * 1000.0,
    );
}
