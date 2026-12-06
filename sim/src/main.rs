//! Headless scripted e-ink simulator CLI (`ruelle-sim`).

use std::path::PathBuf;

use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, InputEvent, RefreshMode};
use ruelle_shell::{Action, FontPack, Shell};
use ruelle_sim::SimDisplay;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let mut profile = DeviceProfile::ClaraBw;
    let mut out_dir = PathBuf::from("out/screens/clara-bw");

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" if i + 1 < args.len() => {
                profile = DeviceProfile::from_slug(&args[i + 1])
                    .ok_or_else(|| format!("unknown profile: {}", args[i + 1]))?;
                i += 2;
            }
            "--out-dir" if i + 1 < args.len() => {
                out_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let fonts = FontPack::load_default()?;
    let mut shell = Shell::new(AppState::sample(), fonts);
    let mut display = SimDisplay::new(profile);

    // 1. First Run screen
    shell.render(&mut display, RefreshMode::Full);
    display.save_png(&out_dir.join("01-first-run.png"))?;

    // 2. Tap through to Library
    let (x, y) = shell
        .hit_center(Action::OpenLibrary)
        .ok_or("missing Library hit target")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    display.save_png(&out_dir.join("02-library.png"))?;

    // 3. Tap Topics tab
    let (x, y) = shell
        .hit_center(Action::OpenTopics)
        .ok_or("missing Topics hit target")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    display.save_png(&out_dir.join("03-topics.png"))?;

    // 4. Back to Library -> open Meditations into Reader + Annotation Sheet
    let (x, y) = shell
        .hit_center(Action::OpenLibrary)
        .ok_or("missing Library tab")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    let (x, y) = shell
        .hit_center(Action::OpenBook(0))
        .ok_or("missing book 0")?;
    shell.handle_input(InputEvent::TouchUp { x, y }, &mut display);
    display.save_png(&out_dir.join("04-reader-highlight.png"))?;

    println!(
        "ruelle-sim [{}] rendered 4 screens to {} (full={}, partial={})",
        profile.slug(),
        out_dir.display(),
        display.metrics.full_count,
        display.metrics.partial_count
    );
    Ok(())
}
