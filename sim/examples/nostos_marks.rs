//! Before/after screenshots for multi-paragraph and unresolved Nostos marks.
//! Usage: `cargo run -p ruelle-sim --example nostos_marks -- <out-dir> <before|after>`

use ruelle_core::store::{NewAnnotation, StoredBook};
use ruelle_core::AppState;
use ruelle_platform::{DeviceProfile, RefreshMode};
use ruelle_protocol::{HighlightColour, NoteKind, SourceAnchorKind};
use ruelle_shell::{Action, FontPack, Shell};
use ruelle_sim::SimDisplay;
use std::io::Write;
use std::path::{Path, PathBuf};

const PARAGRAPHS: [&str; 4] = [
    "The first paragraph begins the passage and carries a careful reader across the margin into the next lines of thought without stopping early.",
    "The second paragraph continues the very same kept passage, with enough words to fill several lines and make the multi paragraph mark clear.",
    "The third paragraph carries the passage further across the page and shows that every covered line takes the chosen pen mark.",
    "The fourth paragraph ends the kept passage with a last quiet sentence about reading slowly and keeping exact places in a book.",
];

fn write_epub(path: &Path) {
    let file = std::fs::File::create(path).expect("create epub");
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    z.start_file("META-INF/container.xml", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    z.start_file("content.opf", opts).unwrap();
    z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata><title>Mark Audit</title><creator>Tester</creator></metadata><manifest><item id="c0" href="ch0.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c0"/></spine></package>"#).unwrap();
    z.start_file("ch0.xhtml", opts).unwrap();
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en"><head><title>Audit</title></head><body><h1>A Quiet Book</h1><p>{}</p><p>{}</p><p>{}</p><p>{}</p></body></html>"#,
        PARAGRAPHS[0], PARAGRAPHS[1], PARAGRAPHS[2], PARAGRAPHS[3]
    );
    z.write_all(body.as_bytes()).unwrap();
    z.finish().unwrap();
}

fn selected_span() -> String {
    let start = PARAGRAPHS[0].find("first paragraph").expect("start");
    let end_in_last =
        PARAGRAPHS[3].find("quiet sentence").expect("end") + "quiet sentence".chars().count();
    let mut text = String::new();
    text.push_str(&PARAGRAPHS[0][start..]);
    for p in &PARAGRAPHS[1..3] {
        text.push('\n');
        text.push_str(p);
    }
    text.push('\n');
    text.push_str(&PARAGRAPHS[3][..end_in_last]);
    text
}

fn open_case(dir: &Path, colour: HighlightColour, unresolved: bool, dark: bool) -> AppState {
    let epub = dir.join("mark.epub");
    if !epub.exists() {
        write_epub(&epub);
    }
    let db = dir.join(format!("{}-{}-{}.db", colour.as_str(), unresolved, dark));
    let mut state = AppState::open(&db, 1072, 1448).unwrap();
    state.typography.night_mode = dark;
    state
        .store
        .upsert_book(&StoredBook {
            id: "b1".into(),
            title: "Mark Audit".into(),
            author: "Tester".into(),
            format: "epub".into(),
            file_path: Some(epub.to_string_lossy().into_owned()),
            file_sha256: "sha".into(),
            file_size: 1,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-20T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        })
        .unwrap();
    if unresolved {
        state
            .store
            .create_annotation(NewAnnotation {
                book_id: "b1".into(),
                kind: NoteKind::Note,
                selected_text: Some(
                    "This passage is not anywhere in the sample book at all.".into(),
                ),
                content: String::new(),
                highlight_colour: colour,
                cfi_range: None,
                source_anchor_kind: SourceAnchorKind::Unknown,
                source_anchor_value: None,
                context_before: None,
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: vec![],
            })
            .unwrap();
    } else {
        let text = selected_span();
        let end =
            PARAGRAPHS[3].find("quiet sentence").expect("end") + "quiet sentence".chars().count();
        state
            .store
            .create_annotation(NewAnnotation {
                book_id: "b1".into(),
                kind: NoteKind::Note,
                selected_text: Some(text),
                content: "A kept multi-paragraph passage.".into(),
                highlight_colour: colour,
                cfi_range: Some(format!("epubcfi(/6/2!/4/4,/1:4,/1:{end})")),
                source_anchor_kind: SourceAnchorKind::EpubCfi,
                source_anchor_value: Some("epubcfi(/6/2!/4/4)".into()),
                context_before: Some("A Quiet Book ".into()),
                context_after: None,
                passage_title: None,
                passage_end: None,
                topic_ids: vec![],
            })
            .unwrap();
    }
    state.reload_from_store().unwrap();
    state
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = PathBuf::from(
        args.get(1)
            .cloned()
            .unwrap_or_else(|| "out/nostos-marks".into()),
    );
    let label = args.get(2).cloned().unwrap_or_else(|| "after".into());
    std::fs::create_dir_all(&out).expect("create out");
    let dir = std::env::temp_dir().join(format!(
        "ruelle-nostos-marks-{}-{label}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    for pen in HighlightColour::ALL {
        let mut d = SimDisplay::new(DeviceProfile::ClaraBw);
        let state = open_case(&dir, pen, false, false);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
        shell.apply_action(Action::OpenBook(0), &mut d);
        shell.state.annotation_sheet_open = false;
        shell.render(&mut d, RefreshMode::Full);
        d.save_png(&out.join(format!("multi-paragraph-{}-{label}.png", pen.as_str())))
            .unwrap();
    }
    {
        let mut d = SimDisplay::new(DeviceProfile::ClaraBw);
        let state = open_case(&dir, HighlightColour::Sage, false, true);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
        shell.apply_action(Action::OpenBook(0), &mut d);
        shell.state.annotation_sheet_open = false;
        shell.render(&mut d, RefreshMode::Full);
        d.save_png(&out.join(format!("multi-paragraph-sage-dark-{label}.png")))
            .unwrap();
    }
    {
        let mut d = SimDisplay::new(DeviceProfile::LibraColour);
        let state = open_case(&dir, HighlightColour::Amber, false, false);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
        shell.apply_action(Action::OpenBook(0), &mut d);
        shell.state.annotation_sheet_open = false;
        shell.render(&mut d, RefreshMode::Full);
        d.save_png(&out.join(format!("multi-paragraph-amber-colour-{label}.png")))
            .unwrap();
    }
    {
        let mut d = SimDisplay::new(DeviceProfile::ClaraBw);
        let state = open_case(&dir, HighlightColour::Sage, true, false);
        let mut shell = Shell::new(state, FontPack::load_default().expect("fonts"));
        shell.apply_action(Action::OpenBook(0), &mut d);
        shell.state.annotation_sheet_open = false;
        shell.render(&mut d, RefreshMode::Full);
        d.save_png(&out.join(format!("unresolved-{label}.png")))
            .unwrap();
        shell.apply_action(Action::ToggleReaderOverlay, &mut d);
        shell.apply_action(Action::ToggleHighlightsPanel, &mut d);
        d.save_png(&out.join(format!("unresolved-panel-{label}.png")))
            .unwrap();
    }

    let _ = std::fs::remove_dir_all(&dir);
}
