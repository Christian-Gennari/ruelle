use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use ruelle_core::reader::BookDocument;
use std::path::Path;

fn save_doc(doc: &mut Document, path: &Path) {
    doc.save(path).unwrap();
}

fn simple_font(doc: &mut Document) -> lopdf::ObjectId {
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    })
}

fn stream_for(doc: &mut Document, operations: Vec<Operation>) -> lopdf::ObjectId {
    let content = Content { operations };
    let mut stream = Stream::new(dictionary! {}, content.encode().unwrap());
    stream.compress().unwrap();
    doc.add_object(stream)
}

fn text_ops(text: &str) -> Vec<Operation> {
    vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new("Tj", vec![Object::string_literal(text)]),
        Operation::new("ET", vec![]),
    ]
}

fn form_stream(ops: Vec<Operation>, resources: lopdf::ObjectId) -> Stream {
    let content = Content { operations: ops };
    let mut stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources,
        },
        content.encode().unwrap(),
    );
    stream.compress().unwrap();
    stream
}

fn finish_single_page(
    mut doc: Document,
    page_resources: lopdf::ObjectId,
    content_id: lopdf::ObjectId,
) -> Document {
    let pages_id = doc.new_object_id();
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => content_id,
        "Resources" => page_resources,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

fn page_text(path: &Path) -> String {
    let doc = BookDocument::open(path).unwrap();
    doc.chapters
        .iter()
        .flat_map(|c| c.paragraphs.iter())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn text_drawn_inside_a_form_xobject_is_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("form.pdf");

    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let form_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let form_id = doc.add_object(form_stream(text_ops("Text inside a form."), form_resources));
    let page_resources = doc.add_object(dictionary! {
        "XObject" => dictionary! { "Fm1" => form_id },
    });
    let content_id = stream_for(
        &mut doc,
        vec![
            Operation::new("q", vec![]),
            Operation::new("Do", vec!["Fm1".into()]),
            Operation::new("Q", vec![]),
        ],
    );
    let mut doc = finish_single_page(doc, page_resources, content_id);
    save_doc(&mut doc, &path);

    let text = page_text(&path);
    assert!(text.contains("Text inside a form."), "got: {text}");
}

#[test]
fn nested_forms_with_their_own_resources_are_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested.pdf");

    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let inner_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let inner_id = doc.add_object(form_stream(text_ops("Nested form text."), inner_resources));
    let outer_resources = doc.add_object(dictionary! {
        "XObject" => dictionary! { "Inner" => inner_id },
    });
    let outer_id = doc.add_object(form_stream(
        vec![Operation::new("Do", vec!["Inner".into()])],
        outer_resources,
    ));
    let page_resources = doc.add_object(dictionary! {
        "XObject" => dictionary! { "Outer" => outer_id },
    });
    let content_id = stream_for(&mut doc, vec![Operation::new("Do", vec!["Outer".into()])]);
    let mut doc = finish_single_page(doc, page_resources, content_id);
    save_doc(&mut doc, &path);

    let text = page_text(&path);
    assert!(text.contains("Nested form text."), "got: {text}");
}

fn text_doc_with_ops(ops: Vec<Operation>, path: &Path) {
    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let page_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let content_id = stream_for(&mut doc, ops);
    let mut doc = finish_single_page(doc, page_resources, content_id);
    save_doc(&mut doc, path);
}

#[test]
fn ocr_words_placed_with_td_and_tm_get_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ocr-positions.pdf");
    // Helvetica at 12 pt: "Hello" advances 27.336 pt, "Alpha" 30.684 pt.
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new("Tj", vec![Object::string_literal("Hello")]),
        Operation::new("Td", vec![32.into(), 0.into()]),
        Operation::new("Tj", vec![Object::string_literal("world")]),
        Operation::new(
            "Tm",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                50.into(),
                680.into(),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("Alpha")]),
        Operation::new(
            "Tm",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                86.into(),
                680.into(),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("Beta")]),
        Operation::new("ET", vec![]),
    ];
    text_doc_with_ops(ops, &path);

    let text = page_text(&path);
    assert!(text.contains("Hello world"), "got: {text}");
    assert!(text.contains("Alpha Beta"), "got: {text}");
}

#[test]
fn tj_kerning_inside_a_word_does_not_insert_a_space() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kerned.pdf");
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                Object::string_literal("W"),
                (-80).into(),
                Object::string_literal("orld"),
            ])],
        ),
        Operation::new("ET", vec![]),
    ];
    text_doc_with_ops(ops, &path);

    let text = page_text(&path);
    assert!(text.contains("World"), "got: {text}");
    assert!(!text.contains("W orld"), "got: {text}");
}

#[test]
fn a_large_tj_offset_inserts_a_space() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tj-space.pdf");
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                Object::string_literal("Hello"),
                (-300).into(),
                Object::string_literal("world"),
            ])],
        ),
        Operation::new("ET", vec![]),
    ];
    text_doc_with_ops(ops, &path);

    let text = page_text(&path);
    assert!(text.contains("Hello world"), "got: {text}");
}

#[test]
fn letters_drawn_one_by_one_stay_one_word() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letters.pdf");
    // Helvetica at 10 pt: C=7.22, a=5.56, t=2.78.
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 10.into()]),
        Operation::new(
            "Tm",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                50.into(),
                700.into(),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("C")]),
        Operation::new(
            "Tm",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                57.22.into(),
                700.into(),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("a")]),
        Operation::new(
            "Tm",
            vec![
                1.into(),
                0.into(),
                0.into(),
                1.into(),
                62.78.into(),
                700.into(),
            ],
        ),
        Operation::new("Tj", vec![Object::string_literal("t")]),
        Operation::new("ET", vec![]),
    ];
    text_doc_with_ops(ops, &path);

    let text = page_text(&path);
    assert!(text.contains("Cat"), "got: {text}");
    assert!(
        !text.contains("C at") && !text.contains("Ca t"),
        "got: {text}"
    );
}

#[test]
fn invisible_text_mode_is_extracted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invisible.pdf");
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("Tr", vec![3.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new("Tj", vec![Object::string_literal("Hidden OCR text.")]),
        Operation::new("ET", vec![]),
    ];
    text_doc_with_ops(ops, &path);

    let text = page_text(&path);
    assert!(text.contains("Hidden OCR text."), "got: {text}");
}

#[test]
fn text_positions_break_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.pdf");
    // Helvetica at 12 pt: first line ends after 52.946 pt.
    let ops = vec![
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec!["F1".into(), 12.into()]),
        Operation::new("TL", vec![14.into()]),
        Operation::new("Td", vec![50.into(), 700.into()]),
        Operation::new("Tj", vec![Object::string_literal("First line")]),
        Operation::new("T*", vec![]),
        Operation::new("Tj", vec![Object::string_literal("Second line")]),
        Operation::new("ET", vec![]),
    ];
    text_doc_with_ops(ops, &path);

    let doc = BookDocument::open(&path).unwrap();
    let paragraphs = &doc.chapters[0].paragraphs;
    assert_eq!(
        paragraphs,
        &vec!["First line".to_string(), "Second line".to_string()]
    );
}

#[test]
fn deeply_nested_forms_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep.pdf");

    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let text_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut child_id = doc.add_object(form_stream(text_ops("Too deep to reach."), text_resources));
    for _ in 0..64 {
        let resources = doc.add_object(dictionary! {
            "XObject" => dictionary! { "Next" => child_id },
        });
        child_id = doc.add_object(form_stream(
            vec![Operation::new("Do", vec!["Next".into()])],
            resources,
        ));
    }
    let page_resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
        "XObject" => dictionary! { "Fm" => child_id },
    });
    let mut ops = text_ops("Top level text.");
    ops.push(Operation::new("Do", vec!["Fm".into()]));
    let content_id = stream_for(&mut doc, ops);
    let mut doc = finish_single_page(doc, page_resources, content_id);
    save_doc(&mut doc, &path);

    let text = page_text(&path);
    assert!(text.contains("Top level text."), "got: {text}");
}

#[test]
fn empty_pages_keep_their_original_page_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.pdf");

    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let first_content = stream_for(&mut doc, Vec::new());
    let second_content = stream_for(
        &mut doc,
        vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![50.into(), 700.into()]),
            Operation::new(
                "Tj",
                vec![Object::string_literal("Text on the second page.")],
            ),
            Operation::new("ET", vec![]),
        ],
    );
    let pages_id = doc.new_object_id();
    let page1 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => first_content,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    let page2 = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => second_content,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page1.into(), page2.into()],
            "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    save_doc(&mut doc, &path);

    let doc = BookDocument::open(&path).unwrap();
    assert_eq!(doc.chapters.len(), 1);
    assert_eq!(doc.chapters[0].paragraphs[0], "[PDF Page 1]");
    assert!(doc.chapters[0]
        .paragraphs
        .join(" ")
        .contains("Text on the second page."));
    let idx = doc.chapters[0]
        .paragraphs
        .iter()
        .position(|p| p.contains("Text on the second page."))
        .unwrap();
    assert_eq!(doc.pdf_page_for_char(0, idx, 0), Some(2));
}

#[test]
fn a_form_cycle_terminates_and_keeps_extracted_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cycle.pdf");

    let mut doc = Document::with_version("1.5");
    let font_id = simple_font(&mut doc);
    let resources_id = doc.new_object_id();
    let form_id = doc.new_object_id();
    let mut ops = text_ops("Before the cycle.");
    ops.push(Operation::new("Do", vec!["Self".into()]));
    let form = form_stream(ops, resources_id);
    doc.objects.insert(form_id, Object::Stream(form));
    doc.objects.insert(
        resources_id,
        Object::Dictionary(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
            "XObject" => dictionary! { "Self" => form_id },
        }),
    );
    let page_resources = doc.add_object(dictionary! {
        "XObject" => dictionary! { "Fm" => form_id },
    });
    let content_id = stream_for(&mut doc, vec![Operation::new("Do", vec!["Fm".into()])]);
    let mut doc = finish_single_page(doc, page_resources, content_id);
    save_doc(&mut doc, &path);

    let text = page_text(&path);
    assert!(text.contains("Before the cycle."), "got: {text}");
}
