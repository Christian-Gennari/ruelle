use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream, StringFormat};
use ruelle_core::reader::BookDocument;
use std::collections::HashSet;
use std::path::Path;

type Line<'a> = (f32, f32, f32, &'a str);

fn simple_font(doc: &mut Document) -> lopdf::ObjectId {
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    })
}

fn write_lines_pdf(path: &Path, pages: &[Vec<Line<'_>>]) {
    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let pages_id = doc.new_object_id();
    let mut kids = Vec::new();
    for lines in pages {
        let mut ops = vec![Operation::new("BT", vec![])];
        for &(x, y, size, text) in lines {
            ops.push(Operation::new("Tf", vec!["F1".into(), size.into()]));
            ops.push(Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()],
            ));
            ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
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
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        kids.push(page_id.into());
    }
    let count = pages.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn write_single_page_ops(path: &Path, font: Object, ops: Vec<Operation>) {
    let mut doc = Document::with_version("1.5");
    let font_id = doc.add_object(font);
    let pages_id = doc.new_object_id();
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
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn paragraphs(path: &Path) -> Vec<String> {
    let doc = BookDocument::open(path).unwrap();
    doc.chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter().cloned())
        .collect()
}

fn all_text(path: &Path) -> String {
    paragraphs(path).join("\n")
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

#[test]
fn broken_lines_mid_sentence_and_hyphenated_line_ends_are_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flow.pdf");
    let page = vec![
        (
            50.0,
            760.0,
            12.0,
            "This is a full width line that continues the same sentence with many words",
        ),
        (50.0, 742.0, 12.0, "and then a short line"),
        (
            50.0,
            724.0,
            12.0,
            "keeps going on the same sentence without any break at all",
        ),
        (50.0, 706.0, 12.0, "until the paragraph finally ends here."),
        (50.0, 680.0, 12.0, "The French phenomeno-"),
        (50.0, 662.0, 12.0, "logist Maurice Merleau-"),
        (
            50.0,
            644.0,
            12.0,
            "Ponty studied the quiet mind until it was completely calm.",
        ),
    ];
    let mut ops = vec![Operation::new("BT", vec![])];
    for &(x, y, size, text) in &page {
        ops.push(Operation::new("Tf", vec!["F1".into(), size.into()]));
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()],
        ));
        ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
    }
    ops.push(Operation::new("ET", vec![]));
    let font = Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    write_single_page_ops(&path, font, ops);

    let paras = paragraphs(&path);
    let first = &paras[0];
    assert!(
        first.contains("and then a short line keeps going"),
        "short mid-sentence line split: {first}"
    );
    let second = paras
        .iter()
        .find(|p| p.contains("phenomeno"))
        .expect("hyphen paragraph");
    assert!(second.contains("phenomenologist"), "{second}");
    assert!(second.contains("Merleau-Ponty"), "{second}");
}

#[test]
fn running_headers_and_page_numbers_leave_the_flow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("headers.pdf");
    let mut pages: Vec<Vec<(f32, f32, f32, String)>> = Vec::new();
    for page in 1..=4 {
        let number = page.to_string();
        let footer = format!("- {page} -");
        let body1 = format!("Body line {page}-0 of the flowing paragraph that continues across the page boundary without stopping");
        let body2 = format!("Body line {page}-1 keeps the same sentence going with calm and steady words until it ends.");
        pages.push(vec![
            (280.0, 810.0, 9.0, number.clone()),
            (50.0, 790.0, 9.0, "Postmodern Ethics".into()),
            (50.0, 760.0, 12.0, body1),
            (50.0, 742.0, 12.0, body2),
            (280.0, 50.0, 9.0, footer),
        ]);
    }
    let refs: Vec<Vec<Line<'_>>> = pages
        .iter()
        .map(|p| {
            p.iter()
                .map(|(x, y, s, t)| (*x, *y, *s, t.as_str()))
                .collect()
        })
        .collect();
    write_lines_pdf(&path, &refs);
    let text = all_text(&path);
    assert!(!text.contains("Postmodern Ethics"), "{text}");
    assert!(!text.contains("- 1 -") && !text.contains("- 4 -"), "{text}");
    for page in 1..=4 {
        assert!(text.contains(&format!("Body line {page}-0")), "{text}");
        assert!(text.contains(&format!("Body line {page}-1")), "{text}");
    }
    // The page numbers above the running head are removed too.
    assert!(!text.lines().any(|l| l.trim() == "1"), "{text}");
}

#[test]
fn two_column_pages_read_left_column_then_right_column() {
    let dir = tempfile::tempdir().unwrap();
    for row_major in [true, false] {
        let path = dir
            .path()
            .join(if row_major { "row.pdf" } else { "col.pdf" });
        let mut lines: Vec<(f32, f32, f32, String)> = vec![
            (50.0, 800.0, 14.0, "A Title Across Both Columns".into()),
            (280.0, 50.0, 9.0, "7".into()),
        ];
        let mut rows = Vec::new();
        for i in 0..6 {
            rows.push((
                (
                    50.0,
                    760.0 - i as f32 * 18.0,
                    12.0,
                    format!("Left marker L{i}."),
                ),
                (
                    340.0,
                    760.0 - i as f32 * 18.0,
                    12.0,
                    format!("Right marker R{i}."),
                ),
            ));
        }
        if row_major {
            for (left, right) in rows {
                lines.push(left);
                lines.push(right);
            }
        } else {
            for (left, _) in &rows {
                lines.push(left.clone());
            }
            for (_, right) in &rows {
                lines.push(right.clone());
            }
        }
        let refs: Vec<Line<'_>> = lines
            .iter()
            .map(|(x, y, s, t)| (*x, *y, *s, t.as_str()))
            .collect();
        write_lines_pdf(&path, &[refs]);
        let paras = paragraphs(&path);
        let text = paras.join("\n");
        assert!(text.contains("A Title Across Both Columns"), "{text}");
        let pos = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle} in {text}"))
        };
        for i in 0..6 {
            assert!(pos(&format!("Left marker L{i}")) < pos(&format!("Right marker R{i}")));
        }
        for i in 0..5 {
            assert!(pos(&format!("Left marker L{i}")) < pos(&format!("Left marker L{}", i + 1)));
            assert!(pos(&format!("Right marker R{i}")) < pos(&format!("Right marker R{}", i + 1)));
        }
        assert!(!text.lines().any(|l| l.trim() == "7"), "{text}");
    }
}

#[test]
fn ligatures_expand_to_ascii_letters() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ligatures.pdf");
    let mut doc = Document::with_version("1.5");
    let cmap = b"/CIDInit /ProcSet findresource begin\n\
12 dict begin\nbegincmap\n\
1 begincodespacerange\n<00> <FF>\nendcodespacerange\n\
2 beginbfchar\n<01> <FB01>\n<02> <FB02>\nendbfchar\n\
endcmap\nend\nend\n"
        .to_vec();
    let cmap_id = doc.add_object(Stream::new(dictionary! {}, cmap));
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
        "ToUnicode" => cmap_id,
    });
    let pages_id = doc.new_object_id();
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new(
            "Tj",
            vec![Object::String(
                vec![1, b'n', b'd', b' ', 2, b'o', b'w'],
                StringFormat::Hexadecimal,
            )],
        ),
        Operation::new("ET", vec![]),
    ];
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
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(&path).unwrap();
    let text = all_text(&path);
    assert_eq!(text.trim(), "find flow");
    assert!(!text.chars().any(|c| ('\u{FB00}'..='\u{FB06}').contains(&c)));
}

#[test]
fn narrow_word_gaps_get_a_space_and_loose_letters_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gap.pdf");
    let font = Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    // TJ moves each next piece 0.18 em to the right.
    let line = |pieces: &[&str]| {
        let mut array = Vec::new();
        for piece in pieces {
            array.push(Object::string_literal(*piece));
            array.push((-180).into());
        }
        vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![50.into(), 700.into()]),
            Operation::new("TJ", vec![Object::Array(array)]),
            Operation::new("ET", vec![]),
        ]
    };
    let words = line(&["The", "quick", "brown", "fox", "jumps"]);
    write_single_page_ops(&path, font.clone(), words);
    assert_eq!(all_text(&path).trim(), "The quick brown fox jumps");

    // The same gap after one or two letters is loose spacing inside a word.
    let loose = line(&["o", "f fe", "ar a", "nd ho", "pe th", "e end"]);
    write_single_page_ops(&path, font, loose);
    assert_eq!(all_text(&path).trim(), "of fear and hope the end");
}

#[test]
fn an_unmapped_space_glyph_still_separates_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing-space.pdf");
    let mut doc = Document::with_version("1.5");
    let cmap = b"/CIDInit /ProcSet findresource begin\n\
12 dict begin\nbegincmap\n\
1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
1 beginbfrange\n<0041> <005A> <0041>\nendbfrange\n\
endcmap\nend\nend\n"
        .to_vec();
    let cmap_id = doc.add_object(Stream::new(dictionary! {}, cmap));
    let descendant_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => "Demo",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "DW" => 500,
    });
    let font = Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "Demo",
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![descendant_id.into()],
        "ToUnicode" => cmap_id,
    });
    let bytes: Vec<u8> = "The quick"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new("Tj", vec![Object::String(bytes, StringFormat::Hexadecimal)]),
        Operation::new("ET", vec![]),
    ];
    write_single_page_ops(&path, font, ops);
    assert_eq!(all_text(&path).trim(), "The quick");
}

#[test]
fn every_non_header_word_survives_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("survive.pdf");
    let mut pages: Vec<Vec<String>> = Vec::new();
    let mut expected: HashSet<String> = HashSet::new();
    for page in 1..=3 {
        let mut lines = Vec::new();
        lines.push(format!("{page}"));
        lines.push("A Running Head".into());
        for i in 0..8 {
            let text =
                format!("word{page}{i} alpha{page}{i} beta{page}{i} gamma{page}{i} delta{page}{i}");
            for word in text.split_whitespace() {
                expected.insert(word.to_string());
            }
            lines.push(text);
        }
        lines.push(format!("Page {page}"));
        pages.push(lines);
    }
    let refs: Vec<Vec<Line<'_>>> = pages
        .iter()
        .map(|lines| {
            lines
                .iter()
                .enumerate()
                .map(|(i, text)| {
                    let (x, y, size) = if i == 0 {
                        (280.0, 810.0, 9.0)
                    } else if text == "A Running Head" {
                        (50.0, 790.0, 9.0)
                    } else if text.starts_with("Page ") {
                        (280.0, 50.0, 9.0)
                    } else {
                        (50.0, 760.0 - ((i - 2) as f32) * 18.0, 12.0)
                    };
                    (x, y, size, text.as_str())
                })
                .collect()
        })
        .collect();
    write_lines_pdf(&path, &refs);
    let text = all_text(&path);
    let found: HashSet<String> = words(&text).into_iter().collect();
    for word in &expected {
        assert!(found.contains(word), "lost word {word} in {text}");
    }
    assert!(!text.contains("A Running Head"), "{text}");
}
