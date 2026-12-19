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
    doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()))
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
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources,
        },
        content.encode().unwrap(),
    )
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
