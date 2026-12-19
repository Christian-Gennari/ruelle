//! Headless refresh audit for `ruelle-shell`.
//!
//! Drives every interaction in the audit brief through a recording `Display`
//! that logs each flush `(rect, mode)`, keeps a copy of what the panel shows,
//! and records the last waveform used per pixel. It asserts the refresh
//! invariants after every interaction and prints the audit table.

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::{
    AppState, DisplayTab, LibraryFilter, LibrarySort, NotesFilter, PdfViewMode, Screen, SettingsTab,
};
use ruelle_platform::{DeviceProfile, Display, DisplaySpec, InputEvent, Rect, RefreshMode};
use ruelle_protocol::HighlightColour;
use ruelle_shell::{Action, FontPack, Shell};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Flush {
    rect: Rect,
    mode: RefreshMode,
}

struct RecordingDisplay {
    spec: DisplaySpec,
    /// Framebuffer bytes written by the shell inside the flushed rect.
    pixels: Vec<u8>,
    /// What the physical panel shows after applying the flushes.
    panel: Vec<u8>,
    /// Last waveform used per pixel: 0 none, 1 FastMono, 2 Partial, 3 Full.
    waveform: Vec<u8>,
    fast_pixels: usize,
    log: Vec<Flush>,
}

impl RecordingDisplay {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        let n = (spec.width * spec.height) as usize;
        Self {
            spec,
            pixels: vec![255; n * 4],
            panel: vec![255; n * 4],
            waveform: vec![0; n],
            fast_pixels: 0,
            log: Vec::new(),
        }
    }

    fn take_log(&mut self) -> Vec<Flush> {
        std::mem::take(&mut self.log)
    }

    /// Pixels still covered by a FastMono waveform whose value is grey or
    /// anti-aliased (not paper/ink extremes), i.e. left permanently grey.
    fn permanent_grey_fastmono(&self) -> usize {
        if self.fast_pixels == 0 {
            return 0;
        }
        let mut count = 0usize;
        for (i, &wave) in self.waveform.iter().enumerate() {
            if wave != 1 {
                continue;
            }
            let p = &self.panel[i * 4..i * 4 + 4];
            let luma = p[0].min(p[1]).min(p[2]);
            let hi = p[0].max(p[1]).max(p[2]);
            if luma > 30 && hi < 235 {
                count += 1;
            }
        }
        count
    }
}

impl Display for RecordingDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    fn flush(&mut self, rect: Rect, mode: RefreshMode) {
        let w = self.spec.width as usize;
        let h = self.spec.height as usize;
        let x0 = (rect.x as usize).min(w);
        let y0 = (rect.y as usize).min(h);
        let x1 = ((rect.x + rect.width) as usize).min(w);
        let y1 = ((rect.y + rect.height) as usize).min(h);
        let code = match mode {
            RefreshMode::FastMono => 1u8,
            RefreshMode::Partial => 2u8,
            RefreshMode::Full => 3u8,
        };
        for y in y0..y1 {
            let row = y * w;
            let bytes = row * 4;
            let start = bytes + x0 * 4;
            let end = bytes + x1 * 4;
            self.panel[start..end].copy_from_slice(&self.pixels[start..end]);
            for wi in row + x0..row + x1 {
                let old = self.waveform[wi];
                if old == 1 {
                    self.fast_pixels -= 1;
                }
                if code == 1 {
                    self.fast_pixels += 1;
                }
                self.waveform[wi] = code;
            }
        }
        self.log.push(Flush { rect, mode });
    }
}

#[derive(Clone, Copy, Default)]
struct Allow {
    full: bool,
    small: bool,
    overlap: bool,
}

struct Row {
    name: String,
    flushes: usize,
    modes: String,
    flush_pct: f64,
    violations: Vec<String>,
}

struct Audit {
    /// Large flushes since the last Full one.
    large_since_full: u32,
    shell: Shell,
    display: RecordingDisplay,
    rows: Vec<Row>,
}

fn clamp_area(rect: Rect, spec: DisplaySpec) -> u64 {
    let x0 = (rect.x as u64).min(spec.width as u64);
    let y0 = (rect.y as u64).min(spec.height as u64);
    let x1 = (rect.x as u64 + rect.width as u64).min(spec.width as u64);
    let y1 = (rect.y as u64 + rect.height as u64).min(spec.height as u64);
    x1.saturating_sub(x0) * y1.saturating_sub(y0)
}

fn overlap_area(a: Rect, b: Rect) -> u64 {
    let x0 = a.x.max(b.x) as u64;
    let y0 = a.y.max(b.y) as u64;
    let x1 = (a.x as u64 + a.width as u64).min(b.x as u64 + b.width as u64);
    let y1 = (a.y as u64 + a.height as u64).min(b.y as u64 + b.height as u64);
    x1.saturating_sub(x0) * y1.saturating_sub(y0)
}

impl Audit {
    fn new(shell: Shell, display: RecordingDisplay) -> Self {
        Self {
            large_since_full: 0,
            shell,
            display,
            rows: Vec::new(),
        }
    }

    fn step(
        &mut self,
        name: &str,
        allow: Allow,
        f: impl FnOnce(&mut Shell, &mut RecordingDisplay),
    ) {
        let spec = self.display.spec;
        let width = spec.width as usize;
        let height = spec.height as usize;
        let before = self
            .shell
            .rendered_frame()
            .map(|f| f.to_vec())
            .unwrap_or_else(|| vec![255u8; width * height * 4]);
        self.display.take_log();
        f(&mut self.shell, &mut self.display);
        let after = self
            .shell
            .rendered_frame()
            .expect("shell rendered a frame")
            .to_vec();
        let flushes = self.display.take_log();
        let screen_pixels = (width * height) as u64;
        let mut violations = Vec::new();

        // Invariant (a): every pixel that changed is on the panel.
        if self.display.panel != after {
            let mut first = None;
            for (i, (a, b)) in self
                .display
                .panel
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.as_chunks::<4>().0.iter())
                .enumerate()
            {
                if a != b {
                    first = Some((i % width, i / width));
                    break;
                }
            }
            violations.push(format!(
                "panel differs from frame after step (first at {:?})",
                first
            ));
        }

        let unchanged = before == after;

        // Invariant (b): nothing flushed when nothing changed.
        if unchanged && !flushes.is_empty() {
            violations.push(format!("{} flushed with no pixel change", flushes.len()));
        }

        // Invariant (c): duplicate overlapping flush in one interaction.
        if !allow.overlap {
            for i in 0..flushes.len() {
                for j in i + 1..flushes.len() {
                    if overlap_area(flushes[i].rect, flushes[j].rect) > 0 {
                        violations.push(format!(
                            "overlapping flush {:?} then {:?}",
                            flushes[i].rect, flushes[j].rect
                        ));
                    }
                }
            }
        }

        // Invariant (d): Full only with a reason; no permanent grey FastMono.
        let mut modes = Vec::new();
        let mut flush_area = 0u64;
        for flush in &flushes {
            let name = match flush.mode {
                RefreshMode::FastMono => "FastMono",
                RefreshMode::Partial => "Partial",
                RefreshMode::Full => "Full",
            };
            if !modes.contains(&name) {
                modes.push(name);
            }
            let area = clamp_area(flush.rect, spec);
            if flush.mode == RefreshMode::Full {
                // Outside a book, every sixth large change may clean the
                // ghosts of the others.
                let in_book = self.shell.state.screen == Screen::Reader;
                if !allow.full && (in_book || self.large_since_full < 5) {
                    violations.push("Full refresh without a reason".into());
                }
                self.large_since_full = 0;
            } else if area * 2 >= screen_pixels {
                self.large_since_full += 1;
            }
            flush_area += area;
        }
        let grey = self.display.permanent_grey_fastmono();
        if grey > 0 {
            violations.push(format!("{grey} grey/anti-aliased pixels left in FastMono"));
        }
        let flush_pct = flush_area as f64 / screen_pixels as f64 * 100.0;

        // Invariant (e): small changes stay small.
        if allow.small && !flushes.is_empty() && flush_pct > 30.0 {
            violations.push(format!(
                "small change flushed {flush_pct:.1}% of the screen"
            ));
        }

        let mode_text = if modes.is_empty() {
            "-".to_string()
        } else {
            modes.join("+")
        };
        self.rows.push(Row {
            name: name.to_string(),
            flushes: flushes.len(),
            modes: mode_text,
            flush_pct,
            violations,
        });
    }
}

fn write_audit_pdf(path: &Path) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for page in 1..=2 {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
        ];
        for line in 0..20 {
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    40.into(),
                    (800 - line * 30).into(),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {page} line {line}: an audit page with real PDF text."
                ))],
            ));
        }
        ops.push(Operation::new("ET", vec![]));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().unwrap(),
        ));
        let resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.0.into(), 595.into(), 900.into()],
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn build_state(dir: &Path) -> (AppState, usize) {
    let mut state = AppState::sample();
    state.screen = Screen::Library;
    state.annotation_sheet_open = false;
    state.active_highlight_index = None;
    state.reader_overlay_open = false;
    state.status_menu_book = None;
    state.library_page = 0;

    // Give the first book a chapter long enough to turn many pages.
    {
        let typo = state.typography.clone();
        let book = &mut state.books[0];
        let doc = Arc::make_mut(&mut book.document);
        for i in 0..40 {
            doc.chapters[0].paragraphs.push(format!(
                "Paragraph {i}: The quiet page holds the reader's place while the lamp warms the room and light moves across paper."
            ));
        }
        book.repaginate(1072, 1448, &typo);
    }

    // Enough works for the shelf to span several pages.
    let template = state.books[1].clone();
    for i in 0..20usize {
        let mut b = template.clone();
        b.id = format!("b-extra-{i}");
        b.work_id = None;
        b.title = format!("The Long Quiet Title of Book {i} — 日本語の長い題名");
        b.author = format!("Author {}", i % 7);
        b.percent = (i * 13 % 101) as u8;
        b.last_opened_at = format!("2026-12-{:02}T10:00:00Z", (i % 28) + 1);
        b.needs_download = false;
        state.books.push(b);
    }

    // Add a real PDF as the last book.
    let pdf_path = dir.join("audit.pdf");
    write_audit_pdf(&pdf_path);
    let mut pdf_book = state.books[0].clone();
    pdf_book.id = "b-pdf-audit".into();
    pdf_book.work_id = None;
    pdf_book.title = "Audit PDF".into();
    pdf_book.author = "PDF Author".into();
    pdf_book.format = ruelle_core::reader::BookFormat::Pdf;
    pdf_book.file_path = Some(pdf_path.to_string_lossy().into_owned());
    pdf_book.loaded = false;
    pdf_book.needs_download = false;
    pdf_book.has_file = true;
    pdf_book.pdf = None;
    pdf_book.pdf_view_mode = PdfViewMode::Page;
    pdf_book.pdf_zoom = ruelle_core::PdfZoom::FitPage;
    pdf_book.pdf_text_loaded = false;
    pdf_book.saved_progress = None;
    pdf_book.percent = 0;
    pdf_book.total_pages = 2;
    pdf_book.current_page = 0;
    pdf_book.pages = Arc::new(Vec::new());
    pdf_book.chapter_page_ranges = Arc::new(Vec::new());
    let pdf_idx = state.books.len();
    state.books.push(pdf_book);

    // Enough topics for paging.
    let kind = state.topic_kinds.first().map(|k| k.kind_id.clone());
    for i in 0..18 {
        state.ensure_topic(&format!("Topic {i:02} — 静かな読書"), kind.clone());
    }

    // Enough highlights and notes for Notes paging.
    let book_id = state.books[0].id.clone();
    let first_topic = state.topics.first().map(|t| t.id.clone());
    let para_count = state.books[0].document.chapters[0].paragraphs.len();
    for i in 0..24usize {
        let para = i % para_count;
        let text = state.books[0].document.chapters[0].paragraphs[para].clone();
        let note = if i % 3 == 0 {
            format!("Margin note {i}: a short reflection on quiet pages.")
        } else {
            String::new()
        };
        let topics = if i % 2 == 0 {
            first_topic.iter().cloned().collect()
        } else {
            Vec::new()
        };
        state.add_highlight(
            book_id.clone(),
            (0, para),
            text,
            note,
            if i % 4 == 0 {
                HighlightColour::Amber
            } else {
                HighlightColour::Sage
            },
            topics,
        );
    }
    state.annotation_sheet_open = false;
    state.active_highlight_index = None;
    state.screen = Screen::Library;
    (state, pdf_idx)
}

fn run_main_audit(dir: &Path) -> (Vec<Row>, usize) {
    let (state, _pdf_idx) = build_state(dir);
    let mut audit = Audit::new(
        Shell::new(state, FontPack::load_default().expect("fonts")),
        RecordingDisplay::new(DeviceProfile::ClaraBw),
    );
    let a = Allow::default();

    audit.step("startup first frame", Allow { full: true, ..a }, |s, d| {
        s.render(d, RefreshMode::Full);
    });

    // Shelf paging, filters, sort, search.
    audit.step("shelf page next", a, |s, d| {
        s.apply_action(Action::LibraryNextPage, d)
    });
    audit.step("shelf page prev", a, |s, d| {
        s.apply_action(Action::LibraryPrevPage, d)
    });
    audit.step("open library search", a, |s, d| {
        s.apply_action(Action::ToggleLibrarySearch, d)
    });
    for ch in ['m', 'e', 'd', 'i'] {
        audit.step(
            &format!("library search type '{ch}'"),
            if ch == 'i' {
                Allow { small: true, ..a }
            } else {
                a
            },
            |s, d| s.apply_action(Action::KeyChar(ch), d),
        );
    }
    audit.step(
        "library search backspace",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::KeyBackspace, d),
    );
    audit.step("library search clear", a, |s, d| {
        s.apply_action(Action::ClearLibrarySearch, d)
    });
    audit.step("close library search", a, |s, d| {
        s.apply_action(Action::CloseLibrarySearch, d)
    });
    audit.step("library filter Reading", a, |s, d| {
        s.apply_action(Action::SetLibraryFilter(LibraryFilter::Reading), d)
    });
    audit.step("library filter All", a, |s, d| {
        s.apply_action(Action::SetLibraryFilter(LibraryFilter::All), d)
    });
    audit.step("library sort cycle", a, |s, d| {
        s.apply_action(Action::CycleLibrarySort, d)
    });
    audit.step("library sort recent", a, |s, d| {
        s.apply_action(Action::SetLibrarySort(LibrarySort::Recent), d)
    });
    audit.step("status menu open", a, |s, d| {
        s.apply_action(Action::OpenStatusMenu(0), d)
    });
    audit.step("status menu close", a, |s, d| {
        s.apply_action(Action::CloseStatusMenu, d)
    });

    // Topics.
    audit.step("open Topics", a, |s, d| {
        s.apply_action(Action::OpenTopics, d)
    });
    audit.step("Topics page next", a, |s, d| {
        s.apply_action(Action::TopicsNextPage, d)
    });
    audit.step("Topics page prev", a, |s, d| {
        s.apply_action(Action::TopicsPrevPage, d)
    });
    audit.step("Topics filter kind", a, |s, d| {
        s.apply_action(Action::FilterKind(Some(0)), d)
    });
    audit.step("Topics filter all", a, |s, d| {
        s.apply_action(Action::FilterKind(None), d)
    });
    let topic_id = audit.shell.state.topics[0].id.clone();
    audit.step("open topic detail", a, |s, d| {
        s.apply_action(Action::OpenTopicDetail(topic_id.clone()), d)
    });
    audit.step("close topic detail", a, |s, d| {
        s.apply_action(Action::OpenTopics, d)
    });

    // Notes.
    audit.step("open Notes", a, |s, d| s.apply_action(Action::OpenNotes, d));
    audit.step("Notes filter With notes", a, |s, d| {
        s.apply_action(Action::SetNotesFilter(NotesFilter::WithNotes), d)
    });
    audit.step("Notes page next", a, |s, d| {
        s.apply_action(Action::NotesNextPage, d)
    });
    audit.step("Notes page prev", a, |s, d| {
        s.apply_action(Action::NotesPrevPage, d)
    });
    audit.step("Notes filter All", a, |s, d| {
        s.apply_action(Action::SetNotesFilter(NotesFilter::All), d)
    });
    audit.step("back to library", a, |s, d| {
        s.apply_action(Action::OpenLibrary, d)
    });

    // Reader (EPUB).
    audit.step("open EPUB book", Allow { full: true, ..a }, |s, d| {
        s.apply_action(Action::OpenBook(0), d)
    });
    audit.step("EPUB page next", a, |s, d| {
        s.apply_action(Action::NextPage, d)
    });
    audit.step("EPUB page prev", a, |s, d| {
        s.apply_action(Action::PrevPage, d)
    });
    // The default interval is 6: the sixth partial page turn flashes Full.
    for turn in 3..=6 {
        audit.step(
            &format!("EPUB page turn {turn}"),
            if turn == 6 {
                Allow { full: true, ..a }
            } else {
                a
            },
            |s, d| s.apply_action(Action::NextPage, d),
        );
    }
    audit.step("reader overlay open", a, |s, d| {
        s.apply_action(Action::ToggleReaderOverlay, d)
    });
    audit.step("Display sheet open", a, |s, d| {
        s.apply_action(Action::ToggleTypography, d)
    });
    audit.step("Display tab Light", a, |s, d| {
        s.apply_action(Action::SetDisplayTab(DisplayTab::Light), d)
    });
    // Light slider drag (Brightness = first slider on the Light tab).
    audit.step(
        "Brightness slider drag",
        Allow {
            small: true,
            overlap: true,
            ..a
        },
        |s, d| {
            let touch = s.slider_touch_areas()[0];
            let y = (touch.y + touch.height / 2) as i32;
            let x0 = (touch.x + touch.width / 8) as i32;
            let x1 = (touch.x + touch.width * 3 / 4) as i32;
            s.handle_input(InputEvent::TouchDown { x: x0, y }, d);
            s.handle_input(InputEvent::TouchMove { x: x1, y }, d);
            s.handle_input(InputEvent::TouchUp { x: x1, y }, d);
        },
    );
    audit.step("Brightness step +10", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::FrontlightDelta(10), d)
    });
    audit.step(
        "Warmth slider drag",
        Allow {
            small: true,
            overlap: true,
            ..a
        },
        |s, d| {
            let touch = s.slider_touch_areas()[1];
            let y = (touch.y + touch.height / 2) as i32;
            let x0 = (touch.x + touch.width / 8) as i32;
            let x1 = (touch.x + touch.width * 3 / 4) as i32;
            s.handle_input(InputEvent::TouchDown { x: x0, y }, d);
            s.handle_input(InputEvent::TouchMove { x: x1, y }, d);
            s.handle_input(InputEvent::TouchUp { x: x1, y }, d);
        },
    );
    audit.step("Warmth step -10", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::WarmthDelta(-10), d)
    });
    audit.step("Display tab Text", a, |s, d| {
        s.apply_action(Action::SetDisplayTab(DisplayTab::Text), d)
    });
    audit.step(
        "Font size slider drag",
        Allow { overlap: true, ..a },
        |s, d| {
            let touch = s.slider_touch_areas()[0];
            let y = (touch.y + touch.height / 2) as i32;
            let x0 = (touch.x + touch.width * 2 / 5) as i32;
            let x1 = (touch.x + touch.width * 3 / 5) as i32;
            s.handle_input(InputEvent::TouchDown { x: x0, y }, d);
            s.handle_input(InputEvent::TouchMove { x: x1, y }, d);
            s.handle_input(InputEvent::TouchUp { x: x1, y }, d);
        },
    );
    audit.step("Display typeface Sans", a, |s, d| {
        s.apply_action(Action::SetTypeface(ruelle_core::reader::Typeface::Sans), d)
    });
    audit.step("Display line height", a, |s, d| {
        s.apply_action(Action::SetLineHeightStop(3), d)
    });
    audit.step("Display margin", a, |s, d| {
        s.apply_action(Action::SetMarginStop(2), d)
    });
    audit.step("Display sheet close", a, |s, d| {
        s.apply_action(Action::CloseReaderOverlay, d)
    });

    // Highlight selection and note composer.
    audit.step("highlight paragraph", a, |s, d| {
        s.apply_action(Action::HighlightParagraph(0), d)
    });
    audit.step(
        "annotation select pen",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::SelectPen(HighlightColour::Rose), d),
    );
    let topic2 = audit.shell.state.topics[1].id.clone();
    audit.step("annotation toggle topic", a, |s, d| {
        s.apply_action(Action::ToggleTopicOnActive(topic2.clone()), d)
    });
    audit.step("annotation sheet close", a, |s, d| {
        s.apply_action(Action::CloseAnnotationSheet, d)
    });
    audit.step("word selection start", a, |s, d| {
        s.apply_action(Action::StartWordSelection, d)
    });
    audit.step("word selection cancel", a, |s, d| {
        s.apply_action(Action::CancelWordSelection, d)
    });
    audit.step("open note composer", a, |s, d| {
        s.apply_action(Action::OpenNoteComposer, d)
    });
    audit.step("note type 'q'", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::KeyChar('q'), d)
    });
    audit.step("note type 'u'", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::KeyChar('u'), d)
    });
    audit.step("note backspace", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::KeyBackspace, d)
    });
    audit.step("note composer cancel", a, |s, d| {
        s.apply_action(Action::CancelNote, d)
    });
    audit.step("close annotation sheet", a, |s, d| {
        s.apply_action(Action::CloseAnnotationSheet, d)
    });
    audit.step(
        "return from book to library",
        Allow { full: true, ..a },
        |s, d| s.apply_action(Action::OpenLibrary, d),
    );

    // Settings: every tab and control.
    audit.step("open Settings", a, |s, d| {
        s.apply_action(Action::OpenSettings, d)
    });
    audit.step(
        "Settings dark mode on",
        Allow { full: true, ..a },
        |s, d| s.apply_action(Action::ToggleNightMode, d),
    );
    audit.step(
        "Settings dark mode off",
        Allow { full: true, ..a },
        |s, d| s.apply_action(Action::ToggleNightMode, d),
    );
    audit.step("Settings dark mode same", a, |s, d| {
        s.apply_action(Action::SetNightMode(false), d)
    });
    audit.step(
        "Settings brightness -10",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::FrontlightDelta(-10), d),
    );
    audit.step(
        "Settings brightness +10",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::FrontlightDelta(10), d),
    );
    audit.step("Settings warmth +10", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::WarmthDelta(10), d)
    });
    audit.step("Settings warmth -10", Allow { small: true, ..a }, |s, d| {
        s.apply_action(Action::WarmthDelta(-10), d)
    });
    audit.step(
        "Settings cycle refresh interval",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::CycleFullRefreshInterval, d),
    );
    audit.step(
        "Settings sleep mode toggle",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ToggleSleepScreenMode, d),
    );
    audit.step("Settings tab Sync", a, |s, d| {
        s.apply_action(Action::SetSettingsTab(SettingsTab::Sync), d)
    });
    audit.step("Settings pair link", a, |s, d| {
        s.apply_action(Action::OpenPair, d)
    });
    audit.step("return to Settings from Pair", a, |s, d| {
        s.apply_action(Action::OpenSettings, d)
    });
    audit.step("Settings Wi-Fi link", a, |s, d| {
        s.apply_action(Action::OpenWifi, d);
        let _ = s.take_signals();
    });
    audit.step("return to Settings from Wi-Fi", a, |s, d| {
        s.apply_action(Action::OpenSettings, d);
        s.state.wifi_status = None;
    });
    audit.step(
        "Settings sync on close",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ToggleAutoSyncProgress, d),
    );
    audit.step("Settings Sync now", a, |s, d| {
        s.apply_action(Action::RunSyncNow, d)
    });
    audit.step(
        "Sync progress update 1",
        Allow { small: true, ..a },
        |s, d| {
            if s.state.set_sync_progress(Some("library 3 of 2000")) {
                s.render(d, RefreshMode::Partial);
            }
        },
    );
    audit.step(
        "Sync progress update 2",
        Allow { small: true, ..a },
        |s, d| {
            if s.state.set_sync_progress(Some("notes 12 of 50")) {
                s.render(d, RefreshMode::Partial);
            }
        },
    );
    audit.step("Sync stop", a, |s, d| s.apply_action(Action::CancelSync, d));
    audit.step("open Settings from Sync", a, |s, d| {
        s.apply_action(Action::OpenSettings, d)
    });
    audit.step("Settings tab Books", a, |s, d| {
        s.apply_action(Action::SetSettingsTab(SettingsTab::Books), d)
    });
    audit.step(
        "Settings download policy",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ToggleDownloadPolicy, d),
    );
    audit.step(
        "Settings connect to computer",
        Allow { small: true, ..a },
        |s, d| {
            s.apply_action(Action::ConnectUsb, d);
            let _ = s.take_signals();
        },
    );
    audit.step(
        "dismiss connect status",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::DismissStatusBanner, d),
    );
    audit.step(
        "Settings reindex books",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ReindexBooks, d),
    );
    audit.step(
        "dismiss status banner",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::DismissStatusBanner, d),
    );
    audit.step(
        "Settings export markdown",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ExportMarkdown, d),
    );
    audit.step(
        "dismiss status banner 2",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::DismissStatusBanner, d),
    );
    audit.step("Settings tab Device", a, |s, d| {
        s.apply_action(Action::SetSettingsTab(SettingsTab::Device), d)
    });
    audit.step(
        "Settings check update",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::CheckForUpdate, d),
    );
    audit.step("Settings arm revert dialog", a, |s, d| {
        s.apply_action(Action::ArmRevertToNickel, d)
    });
    audit.step(
        "Settings cancel revert",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::CancelRevertToNickel, d),
    );
    audit.step("Settings tab Display", a, |s, d| {
        s.apply_action(Action::SetSettingsTab(SettingsTab::Display), d)
    });

    // Storage and its confirmation dialog.
    audit.step("open Storage", a, |s, d| {
        s.apply_action(Action::OpenStorage, d)
    });
    let id1 = audit.shell.state.books[0].id.clone();
    let id2 = audit.shell.state.books[1].id.clone();
    audit.step(
        "Storage select book 1",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ToggleStorageSelect(id1.clone()), d),
    );
    audit.step(
        "Storage select book 2",
        Allow { small: true, ..a },
        |s, d| s.apply_action(Action::ToggleStorageSelect(id2.clone()), d),
    );
    audit.step("Storage remove selected dialog", a, |s, d| {
        s.apply_action(Action::RemoveSelectedDownloads, d)
    });
    audit.step("Storage cancel removal", a, |s, d| {
        s.apply_action(Action::CancelRemoveDownloads, d)
    });
    audit.step("Storage page next", a, |s, d| {
        s.apply_action(Action::StorageNextPage, d)
    });
    audit.step("Storage page prev", a, |s, d| {
        s.apply_action(Action::StoragePrevPage, d)
    });

    // PDF page turns on a fresh shell so the library state stays simple.
    let (state2, pdf_idx2) = {
        let mut s = AppState::sample();
        s.screen = Screen::Library;
        s.annotation_sheet_open = false;
        s.active_highlight_index = None;
        let pdf_path = dir.join("audit-min.pdf");
        write_audit_pdf(&pdf_path);
        let mut pdf_book = s.books[0].clone();
        pdf_book.id = "b-pdf-audit".into();
        pdf_book.work_id = None;
        pdf_book.title = "Audit PDF".into();
        pdf_book.author = "PDF Author".into();
        pdf_book.format = ruelle_core::reader::BookFormat::Pdf;
        pdf_book.file_path = Some(pdf_path.to_string_lossy().into_owned());
        pdf_book.loaded = false;
        pdf_book.needs_download = false;
        pdf_book.has_file = true;
        pdf_book.pdf = None;
        pdf_book.pdf_view_mode = PdfViewMode::Page;
        pdf_book.pdf_zoom = ruelle_core::PdfZoom::FitPage;
        pdf_book.pdf_text_loaded = false;
        pdf_book.saved_progress = None;
        pdf_book.percent = 0;
        pdf_book.total_pages = 2;
        pdf_book.current_page = 0;
        pdf_book.pages = Arc::new(Vec::new());
        pdf_book.chapter_page_ranges = Arc::new(Vec::new());
        let idx = s.books.len();
        s.books.push(pdf_book);
        (s, idx)
    };
    let mut pdf_audit = Audit::new(
        Shell::new(state2, FontPack::load_default().expect("fonts")),
        RecordingDisplay::new(DeviceProfile::ClaraBw),
    );
    pdf_audit
        .shell
        .render(&mut pdf_audit.display, RefreshMode::Full);
    // Opening a PDF from disk shows the progress line, then the reader
    // screen: the progress banner and the screen change are both justified.
    pdf_audit.step(
        "PDF open book",
        Allow {
            full: true,
            overlap: true,
            ..a
        },
        |s, d| {
            s.apply_action(Action::OpenBook(pdf_idx2), d);
        },
    );
    pdf_audit.step(
        "PDF page 1 arrives",
        Allow { overlap: true, ..a },
        |s, d| {
            let start = Instant::now();
            loop {
                if s.state.books[pdf_idx2]
                    .pdf
                    .as_ref()
                    .is_some_and(|p| p.displayed_page().is_some())
                {
                    break;
                }
                s.poll_background(d);
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "PDF render timeout"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        },
    );
    pdf_audit.step("PDF page turn next", a, |s, d| {
        s.apply_action(Action::NextPage, d)
    });
    pdf_audit.step(
        "PDF page 2 arrives",
        Allow { overlap: true, ..a },
        |s, d| {
            let start = Instant::now();
            loop {
                let key = s.state.books[pdf_idx2]
                    .pdf
                    .as_ref()
                    .map(|p| p.key_for(1, 0, 1072, 1448, s.state.books[pdf_idx2].pdf_zoom));
                if let Some(key) = key {
                    if s.state.books[pdf_idx2]
                        .pdf
                        .as_ref()
                        .and_then(|p| p.displayed_page())
                        .is_some_and(|(k, _)| k == key)
                    {
                        break;
                    }
                }
                s.poll_background(d);
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "PDF render timeout"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        },
    );
    pdf_audit.step("PDF page turn prev", a, |s, d| {
        s.apply_action(Action::PrevPage, d)
    });
    pdf_audit.step(
        "PDF page 1 returns",
        Allow { overlap: true, ..a },
        |s, d| {
            let start = Instant::now();
            loop {
                let key = s.state.books[pdf_idx2]
                    .pdf
                    .as_ref()
                    .map(|p| p.key_for(0, 0, 1072, 1448, s.state.books[pdf_idx2].pdf_zoom));
                if let Some(key) = key {
                    if s.state.books[pdf_idx2]
                        .pdf
                        .as_ref()
                        .and_then(|p| p.displayed_page())
                        .is_some_and(|(k, _)| k == key)
                    {
                        break;
                    }
                }
                s.poll_background(d);
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "PDF render timeout"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        },
    );
    audit.rows.extend(pdf_audit.rows);
    let count = audit
        .rows
        .iter()
        .filter(|r| !r.violations.is_empty())
        .count();
    (audit.rows, count)
}

/// Full table. The matrix renders ~100 interactions through the software
/// renderer, so it runs on demand:
/// `cargo test -p ruelle-shell --test refresh_audit -- --ignored --nocapture`

#[test]
fn refresh_audit_key_interactions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut state, _) = build_state(dir.path());
    state.screen = Screen::Library;
    state.annotation_sheet_open = false;
    state.active_highlight_index = None;
    let mut audit = Audit::new(
        Shell::new(state, FontPack::load_default().expect("fonts")),
        RecordingDisplay::new(DeviceProfile::ClaraBw),
    );
    let a = Allow::default();
    audit.step("startup first frame", Allow { full: true, ..a }, |s, d| {
        s.render(d, RefreshMode::Full);
    });
    audit.step("shelf page next", a, |s, d| {
        s.apply_action(Action::LibraryNextPage, d)
    });
    audit.step("open library search", a, |s, d| {
        s.apply_action(Action::ToggleLibrarySearch, d)
    });
    audit.step("library search type", a, |s, d| {
        s.apply_action(Action::KeyChar('m'), d)
    });
    audit.step("close library search", a, |s, d| {
        s.apply_action(Action::CloseLibrarySearch, d)
    });
    audit.step("open Notes", a, |s, d| s.apply_action(Action::OpenNotes, d));
    audit.step("Notes page next", a, |s, d| {
        s.apply_action(Action::NotesNextPage, d)
    });
    audit.step("open Topics", a, |s, d| {
        s.apply_action(Action::OpenTopics, d)
    });
    audit.step("open EPUB book", Allow { full: true, ..a }, |s, d| {
        s.apply_action(Action::OpenBook(0), d)
    });
    audit.step("EPUB page next", a, |s, d| {
        s.apply_action(Action::NextPage, d)
    });
    audit.step("reader overlay open", a, |s, d| {
        s.apply_action(Action::ToggleReaderOverlay, d)
    });
    audit.step("Display sheet open", a, |s, d| {
        s.apply_action(Action::ToggleTypography, d)
    });
    audit.step("Display tab Light", a, |s, d| {
        s.apply_action(Action::SetDisplayTab(DisplayTab::Light), d)
    });
    audit.step(
        "Brightness slider drag",
        Allow {
            small: true,
            overlap: true,
            ..a
        },
        |s, d| {
            let touch = s.slider_touch_areas()[0];
            let y = (touch.y + touch.height / 2) as i32;
            let x0 = (touch.x + touch.width / 8) as i32;
            let x1 = (touch.x + touch.width * 3 / 4) as i32;
            s.handle_input(InputEvent::TouchDown { x: x0, y }, d);
            s.handle_input(InputEvent::TouchMove { x: x1, y }, d);
            s.handle_input(InputEvent::TouchUp { x: x1, y }, d);
        },
    );
    audit.step("Display sheet close", a, |s, d| {
        s.apply_action(Action::CloseReaderOverlay, d)
    });
    audit.step(
        "return from book to library",
        Allow { full: true, ..a },
        |s, d| s.apply_action(Action::OpenLibrary, d),
    );
    audit.step("open Settings", a, |s, d| {
        s.apply_action(Action::OpenSettings, d)
    });
    audit.step(
        "Settings dark mode on",
        Allow { full: true, ..a },
        |s, d| s.apply_action(Action::ToggleNightMode, d),
    );
    audit.step("Settings dark mode same", a, |s, d| {
        s.apply_action(Action::SetNightMode(true), d)
    });
    audit.step(
        "Settings dark mode off",
        Allow { full: true, ..a },
        |s, d| s.apply_action(Action::ToggleNightMode, d),
    );
    let violations: Vec<String> = audit
        .rows
        .iter()
        .flat_map(|row| row.violations.iter().map(|v| format!("{}: {v}", row.name)))
        .collect();
    assert!(
        violations.is_empty(),
        "refresh invariants broke:\n{}",
        violations.join("\n")
    );
}

#[test]
#[ignore]
fn refresh_audit_invariants_and_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (rows, bad) = run_main_audit(dir.path());
    println!(
        "\n{:<34} {:>4} {:<18} {:>8}",
        "interaction", "n", "modes", "% screen"
    );
    println!("{}", "-".repeat(68));
    let mut violations = Vec::new();
    for row in &rows {
        println!(
            "{:<34} {:>4} {:<18} {:>7.1}%",
            row.name, row.flushes, row.modes, row.flush_pct
        );
        for v in &row.violations {
            violations.push(format!("{}: {v}", row.name));
        }
    }
    if !violations.is_empty() {
        panic!(
            "{bad} interactions break refresh invariants:\n{}",
            violations.join("\n")
        );
    }
}
