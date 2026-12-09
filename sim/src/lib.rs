//! Simulated Kobo e-ink display backend (`SimDisplay`) with 16-level grayscale
//! and Kaleido 3 color quantization, refresh-mode accounting, and PNG export.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use ruelle_platform::{DeviceProfile, Display, DisplaySpec, Rect, RefreshMode};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RefreshMetrics {
    pub fast_mono_count: usize,
    pub partial_count: usize,
    pub full_count: usize,
    pub partial_since_last_full: usize,
}

pub struct SimDisplay {
    profile: DeviceProfile,
    spec: DisplaySpec,
    /// Raw RGBA buffer written by `ruelle-shell`.
    staging: Vec<u8>,
    /// Quantized e-ink panel state visible after `flush`.
    panel: Vec<u8>,
    pub metrics: RefreshMetrics,
}

impl SimDisplay {
    pub fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        let len = (spec.width * spec.height * 4) as usize;
        Self {
            profile,
            spec,
            staging: vec![255; len],
            panel: vec![255; len],
            metrics: RefreshMetrics::default(),
        }
    }

    pub fn profile(&self) -> DeviceProfile {
        self.profile
    }

    pub fn panel_rgba(&self) -> &[u8] {
        &self.panel
    }

    pub fn save_png(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        }
        let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
        let writer = BufWriter::new(file);
        let mut encoder = png::Encoder::new(writer, self.spec.width, self.spec.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png_writer = encoder
            .write_header()
            .map_err(|e| format!("png header: {e}"))?;
        png_writer
            .write_image_data(&self.panel)
            .map_err(|e| format!("png data: {e}"))?;
        Ok(())
    }
}

impl Display for SimDisplay {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.staging
    }

    fn flush(&mut self, rect: Rect, mode: RefreshMode) {
        match mode {
            RefreshMode::FastMono => {
                self.metrics.fast_mono_count += 1;
                self.metrics.partial_since_last_full += 1;
            }
            RefreshMode::Partial => {
                self.metrics.partial_count += 1;
                self.metrics.partial_since_last_full += 1;
            }
            RefreshMode::Full => {
                self.metrics.full_count += 1;
                self.metrics.partial_since_last_full = 0;
            }
        }

        let x_end = (rect.x + rect.width).min(self.spec.width);
        let y_end = (rect.y + rect.height).min(self.spec.height);
        let stride = self.spec.width;

        for y in rect.y..y_end {
            for x in rect.x..x_end {
                let idx = ((y * stride + x) * 4) as usize;
                let r = self.staging[idx];
                let g = self.staging[idx + 1];
                let b = self.staging[idx + 2];

                let (qr, qg, qb) = if self.spec.is_color {
                    quantize_kaleido3(r, g, b)
                } else {
                    let g4 = quantize_eink_gray16(r, g, b);
                    (g4, g4, g4)
                };

                self.panel[idx] = qr;
                self.panel[idx + 1] = qg;
                self.panel[idx + 2] = qb;
                self.panel[idx + 3] = 255;
            }
        }
    }
}

/// 16-level e-ink grayscale quantization with warm paper whitepoint (#F7F6F2).
fn quantize_eink_gray16(r: u8, g: u8, b: u8) -> u8 {
    let luma = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32).round();
    let level = ((luma / 255.0) * 15.0).round().clamp(0.0, 15.0) as u8;
    // Map 0..15 into realistic e-ink black (18) to reflective paper (245).
    18 + ((level as u16 * 227) / 15) as u8
}

/// Muted reflective Kaleido 3 quantization (4 bits/channel + paper-gamut soft desaturation).
fn quantize_kaleido3(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let luma = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    let desat = |c: u8| -> u8 {
        let blended = luma * 0.18 + c as f32 * 0.82;
        let q = ((blended / 255.0) * 15.0).round().clamp(0.0, 15.0) as u16;
        (20 + (q * 226) / 15) as u8
    };
    (desat(r), desat(g), desat(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruelle_core::{AppState, Screen};
    use ruelle_platform::InputEvent;
    use ruelle_protocol::HighlightColour;
    use ruelle_shell::{Action, FontPack, Shell};

    #[test]
    fn scripted_tour_navigates_all_core_screens_and_tracks_refreshes() {
        let fonts = FontPack::load_default().expect("fonts installed in dev container");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut display = SimDisplay::new(DeviceProfile::ClaraBw);

        shell.render(&mut display, RefreshMode::Full);
        assert_eq!(shell.state.screen, Screen::FirstRun);
        assert_eq!(display.metrics.full_count, 1);

        // Tap "Connect to Nostos" -> Library
        let (x, y) = shell
            .hit_center(&Action::OpenLibrary)
            .expect("library CTA present");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::Library);

        // Tap "Topics" -> Topics -> open "Solitude" TopicDetail
        let (x, y) = shell
            .hit_center(&Action::OpenTopics)
            .expect("topics nav present");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::Topics);

        let (x, y) = shell
            .hit_center(&Action::OpenTopicDetail("t-solitude".into()))
            .expect("solitude topic row present");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::TopicDetail);

        // Back to Topics -> Library -> open Meditations -> Reader
        shell.apply_action(Action::OpenLibrary, &mut display);
        let (x, y) = shell
            .hit_center(&Action::OpenBook(0))
            .expect("first book present");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::Reader);

        // Open Annotation Sheet -> verify Sage default -> tap Amber pen -> open Topic Picker -> open Note Composer
        shell.state.annotation_sheet_open = true;
        shell.render(&mut display, RefreshMode::Partial);
        assert_eq!(shell.state.highlights[0].colour, HighlightColour::Sage);
        let (x, y) = shell
            .hit_center(&Action::SelectPen(HighlightColour::Amber))
            .expect("amber pen pill present");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.highlights[0].colour, HighlightColour::Amber);
        assert_eq!(shell.state.active_pen, HighlightColour::Amber);

        let (x, y) = shell
            .hit_center(&Action::OpenTopicPicker)
            .expect("+ Topic present");
        assert!(shell.handle_input(InputEvent::TouchUp { x, y }, &mut display));
        assert_eq!(shell.state.screen, Screen::TopicPicker);
        let partial_before = display.metrics.partial_count;
        let full_before = display.metrics.full_count;
        for ch in "Inner".chars() {
            shell.apply_action(Action::KeyChar(ch), &mut display);
        }
        // Typing uses clean, non-flashing partial updates for every key.
        assert_eq!(display.metrics.partial_count, partial_before + 5);
        assert_eq!(display.metrics.full_count, full_before);

        // Create "Inner" as Idea topic and close back to Reader
        let idea_id = shell.state.topic_kinds[1].kind_id.clone();
        shell.apply_action(Action::CreateSearchedTopic(Some(idea_id)), &mut display);
        assert!(shell
            .state
            .topics
            .iter()
            .any(|t| t.normalized_name == "INNER"));
        shell.apply_action(Action::CloseTopicPicker, &mut display);

        // Open Note Composer, trigger [[ autocomplete, insert [[Homecoming]] and save
        shell.apply_action(Action::OpenNoteComposer, &mut display);
        assert_eq!(shell.state.screen, Screen::NoteComposer);
        shell.apply_action(Action::KeyWikilinkPrefix, &mut display);
        for ch in "Hom".chars() {
            shell.apply_action(Action::KeyChar(ch), &mut display);
        }
        shell.apply_action(Action::InsertWikilink("Homecoming".into()), &mut display);
        shell.apply_action(Action::CommitNote, &mut display);
        assert_eq!(shell.state.screen, Screen::Reader);
        assert!(shell.state.highlights[0].note.contains("[[Homecoming]]"));
    }

    #[test]
    fn opening_an_unloaded_book_shows_a_notice_first() {
        let fonts = FontPack::load_default().expect("fonts installed in dev container");
        let mut state = AppState::sample();
        state.books[0].loaded = false;
        state.books[0].file_path = Some("/nonexistent/slow.epub".into());
        state.screen = Screen::Library;
        let mut shell = Shell::new(state, fonts);
        let mut display = SimDisplay::new(DeviceProfile::ClaraBw);
        shell.render(&mut display, RefreshMode::Full);
        let partial = display.metrics.partial_count;
        let full = display.metrics.full_count;
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(shell.state.screen, Screen::Reader);
        assert_eq!(display.metrics.partial_count, partial + 1, "notice drawn");
        assert_eq!(display.metrics.full_count, full + 1, "reader drawn");
        assert!(shell.state.status_banner.is_none(), "notice cleared");
        // An already-open book opens without the notice.
        shell.apply_action(Action::OpenLibrary, &mut display);
        let partial = display.metrics.partial_count;
        shell.apply_action(Action::OpenBook(0), &mut display);
        assert_eq!(display.metrics.partial_count, partial);
    }

    #[test]
    fn leaving_a_book_syncs_progress_without_downloading_books() {
        use ruelle_protocol::SyncReason;
        use ruelle_shell::ShellSignal;
        let fonts = FontPack::load_default().expect("fonts installed in dev container");
        let mut state = AppState::sample();
        state.nostos_connected = true;
        state.auto_sync_progress = true;
        let mut shell = Shell::new(state, fonts);
        let mut display = SimDisplay::new(DeviceProfile::ClaraBw);
        shell.apply_action(Action::OpenBook(0), &mut display);
        shell.take_signals();
        shell.apply_action(Action::OpenLibrary, &mut display);
        assert_eq!(
            shell.take_signals(),
            vec![ShellSignal::RequestSync {
                reason: SyncReason::BookClosed
            }]
        );
        shell.apply_action(Action::RunSyncNow, &mut display);
        assert_eq!(
            shell.take_signals(),
            vec![ShellSignal::RequestSync {
                reason: SyncReason::Manual
            }]
        );
    }

    /// Battle test against a real library: `RUELLE_BATTLE_DB=/work/target/battle.db
    /// cargo test --release -p ruelle-sim battle -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn battle_real_library() {
        use std::time::{Duration, Instant};
        let db = std::env::var("RUELLE_BATTLE_DB").expect("RUELLE_BATTLE_DB");
        let fonts = FontPack::load_default().expect("fonts");
        // Work on a copy: the run saves progress and highlights.
        let copy = std::path::Path::new(&db).with_extension("run.db");
        std::fs::copy(&db, &copy).expect("copy db");
        let state = AppState::open(&copy, 1072, 1448).expect("open db");
        let mut shell = Shell::new(state, fonts);
        let mut display = SimDisplay::new(DeviceProfile::ClaraBw);
        shell.render(&mut display, RefreshMode::Full);
        let mut problems = Vec::new();
        let n = shell.state.books.len();
        for i in 0..n {
            if shell.state.books[i].file_path.is_none() {
                continue;
            }
            let title = shell.state.books[i].title.clone();
            shell.apply_action(Action::OpenLibrary, &mut display);
            let t = Instant::now();
            shell.apply_action(Action::OpenBook(i), &mut display);
            let open = t.elapsed();
            if shell.state.screen != Screen::Reader {
                problems.push(format!("{title}: open went to {:?}", shell.state.screen));
                continue;
            }
            let b = &shell.state.books[i];
            let (mut hl_total, mut hl_ok) = (0, 0);
            for h in shell.state.highlights.iter().filter(|h| h.book_id == b.id) {
                hl_total += 1;
                let head: String = h.selected_text.trim().chars().take(30).collect();
                let hit = b
                    .document
                    .chapters
                    .get(h.chapter_index)
                    .and_then(|c| c.paragraphs.get(h.paragraph_index))
                    .is_some_and(|p| !head.is_empty() && p.contains(head.as_str()));
                if hit {
                    hl_ok += 1;
                } else {
                    println!(
                        "    unplaced highlight {:?} -> ({}, {}) cfi {:?}",
                        head, h.chapter_index, h.paragraph_index, h.cfi_range
                    );
                }
            }
            if hl_total > 0 {
                println!("    highlights placed {hl_ok}/{hl_total}");
            }
            let pages = b.total_pages;
            let start = b.current_page;
            let chapters = b.document.chapters.len();
            let saved = b.saved_progress.as_ref().map(|p| p.percent);
            let mut worst = Duration::ZERO;
            let mut turns = 0;
            for _ in 0..pages.min(400) {
                let t = Instant::now();
                shell.apply_action(Action::NextPage, &mut display);
                worst = worst.max(t.elapsed());
                turns += 1;
            }
            for _ in 0..5 {
                shell.apply_action(Action::PrevPage, &mut display);
            }
            for c in (0..chapters).step_by((chapters / 20).max(1)) {
                shell.apply_action(Action::JumpToChapter(c), &mut display);
                let b = &shell.state.books[i];
                if let Some(p) = b.pages.get(b.current_page) {
                    if p.chapter_index != c
                        && b.document.chapters[c]
                            .paragraphs
                            .iter()
                            .any(|p| !p.trim().is_empty())
                    {
                        problems.push(format!(
                            "{title}: jump to ch {c} landed in ch {}",
                            p.chapter_index
                        ));
                    }
                }
            }
            // Font larger then smaller must come back to the same page.
            let mid = shell.state.books[i].total_pages / 2;
            shell.state.books[i].current_page = mid;
            let before = shell.state.books[i].pages[mid].locator.clone();
            let t = Instant::now();
            shell.apply_action(Action::FontLarger, &mut display);
            let font = t.elapsed();
            shell.apply_action(Action::FontSmaller, &mut display);
            let b = &shell.state.books[i];
            let after = b.pages[b.current_page].locator.clone();
            if b.current_page.abs_diff(mid) > 1 {
                problems.push(format!(
                    "{title}: font round trip moved page {mid} -> {} ({before} -> {after})",
                    b.current_page
                ));
            }
            let h_before = shell.state.highlights.len();
            shell.apply_action(Action::HighlightParagraph(0), &mut display);
            shell.apply_action(Action::CloseAnnotationSheet, &mut display);
            let made = shell.state.highlights.len() > h_before;
            shell.apply_action(Action::ToggleHighlightsPanel, &mut display);
            shell.apply_action(Action::ToggleHighlightsPanel, &mut display);
            println!(
                "{:>3} {:<50} open {:>7.0?} pages {:>5} start {:>4} saved {:?} ch {:>3} worst-turn {:>6.0?} ({turns}) font {:>7.0?} hl {}",
                i, title.chars().take(50).collect::<String>(), open, pages, start, saved, chapters, worst, font, made
            );
            if pages <= 1 {
                problems.push(format!("{title}: only {pages} page(s)"));
            }
            if let Some(pct) = saved {
                if pct > 2 && start == 0 {
                    problems.push(format!("{title}: saved {pct}% but opened at page 0"));
                }
            }
            if open > Duration::from_secs(3) {
                problems.push(format!("{title}: open took {open:?}"));
            }
            if worst > Duration::from_millis(400) {
                problems.push(format!("{title}: slow page turn {worst:?}"));
            }
        }
        println!("PROBLEMS ({}):", problems.len());
        for p in &problems {
            println!("  {p}");
        }
    }
}
