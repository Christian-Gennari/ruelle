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
}
