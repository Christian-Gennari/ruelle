//! Before/after screenshots for highlight marks, including an inline picture.
//! Usage: `cargo run -p ruelle-sim --example highlight_shots -- <out-dir>`

use ruelle_core::store::StoredBook;
use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, RefreshMode};
use ruelle_protocol::HighlightColour;
use ruelle_shell::{Action, FontPack, Shell};
use ruelle_sim::SimDisplay;
use std::io::Write;
use std::path::{Path, PathBuf};

fn icon_png() -> Vec<u8> {
    let (w, h) = (48u32, 48u32);
    let mut raw = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let dark = x > 8 && x < 40 && y > 8 && y < 40;
            let v: u8 = if dark { 70 } else { 235 };
            raw.extend_from_slice(&[v, v, v]);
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

fn write_epub(path: &Path) {
    let file = std::fs::File::create(path).expect("create epub");
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    z.start_file("content.opf", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata><title>Highlight Audit</title><creator>Tester</creator></metadata><manifest><item id="c0" href="ch0.xhtml" media-type="application/xhtml+xml"/><item id="icon" href="icon.png" media-type="image/png"/></manifest><spine><itemref idref="c0"/></spine></package>"#).unwrap();
    z.start_file("ch0.xhtml", opts).unwrap();
    z.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en"><head><title>Audit</title></head><body>
<p>Start<img src="icon.png" width="24" height="24"/>after icon words.</p>
<p>Second line has four pens across the words.</p>
<p>Third line keeps a rose underline under its words.</p>
<p>Fourth line ends with amber wash below the words.</p>
</body></html>"#,
    )
    .unwrap();
    z.start_file("icon.png", opts).unwrap();
    z.write_all(&icon_png()).unwrap();
    z.finish().unwrap();
}

fn open_book(dir: &Path, dark: bool) -> Shell {
    let epub = dir.join("audit.epub");
    write_epub(&epub);
    let db = dir.join(if dark { "dark.db" } else { "light.db" });
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state.typography.night_mode = dark;
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Highlight Audit".into(),
            author: "Tester".into(),
            format: "epub".into(),
            file_path: Some(epub.to_string_lossy().into_owned()),
            file_sha256: "sha".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    state.reload_from_store().unwrap();
    Shell::new(state, FontPack::load_default().expect("fonts"))
}

fn span(shell: &Shell, para: usize, needle: &str) -> (usize, usize) {
    let text = &shell.state.active_book().unwrap().document.chapters[0].paragraphs[para];
    let byte_start = text.find(needle).expect("needle");
    let start = text[..byte_start].chars().count();
    (start, start + needle.chars().count())
}

fn add(shell: &mut Shell, para: usize, needle: &str, pen: HighlightColour) {
    let (s, e) = span(shell, para, needle);
    let selected = shell.state.active_book().unwrap().document.chapters[0].paragraphs[para]
        .chars()
        .skip(s)
        .take(e - s)
        .collect::<String>();
    shell.state.add_highlight_span(
        "b1".into(),
        (0, para),
        Some((s, e)),
        selected,
        String::new(),
        pen,
        vec![],
    );
}

fn build_shell(mut shell: Shell, display: &mut SimDisplay, all_pens: bool) -> Shell {
    shell.apply_action(Action::OpenBook(0), display);
    if all_pens {
        add(&mut shell, 0, "Start", HighlightColour::Blue);
        add(&mut shell, 1, "four pens", HighlightColour::Sage);
        add(&mut shell, 2, "rose underline", HighlightColour::Rose);
        add(&mut shell, 3, "amber wash", HighlightColour::Amber);
    } else {
        add(&mut shell, 0, "Start", HighlightColour::Blue);
        add(&mut shell, 0, "words", HighlightColour::Sage);
    }
    shell.state.annotation_sheet_open = false;
    shell.render(display, RefreshMode::Full);
    shell
}

fn main() {
    let out = PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "out/highlights/after".into()),
    );
    std::fs::create_dir_all(&out).expect("create out");
    let dir = std::env::temp_dir().join(format!("ruelle-highlight-shots-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut d = SimDisplay::new(DeviceProfile::ClaraBw);
    let shell = open_book(&dir, false);
    let mut shell = build_shell(shell, &mut d, false);
    d.save_png(&out.join("mark-next-to-picture-light.png"))
        .unwrap();
    shell.state.typography.night_mode = true;
    shell.render(&mut d, RefreshMode::Full);
    d.save_png(&out.join("mark-next-to-picture-dark.png"))
        .unwrap();

    let mut d = SimDisplay::new(DeviceProfile::ClaraBw);
    let shell = open_book(&dir, false);
    let mut shell = build_shell(shell, &mut d, true);
    d.save_png(&out.join("all-pens-light.png")).unwrap();
    shell.state.typography.night_mode = true;
    shell.render(&mut d, RefreshMode::Full);
    d.save_png(&out.join("all-pens-dark.png")).unwrap();

    let mut d = SimDisplay::new(DeviceProfile::LibraColour);
    let shell = open_book(&dir, false);
    let _shell = build_shell(shell, &mut d, false);
    d.save_png(&out.join("mark-next-to-picture-colour.png"))
        .unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}
