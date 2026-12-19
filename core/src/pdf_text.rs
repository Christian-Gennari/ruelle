//! Text extraction from PDF pages.

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};

const MAX_FORM_DEPTH: usize = 16;
const MAX_FORM_CALLS: usize = 4096;

#[derive(Clone, Default)]
struct Resources<'a> {
    dicts: Vec<&'a Dictionary>,
}

impl<'a> Resources<'a> {
    fn for_page(doc: &'a Document, page_id: ObjectId) -> Self {
        let mut dicts = Vec::new();
        if let Ok((direct, ids)) = doc.get_page_resources(page_id) {
            if let Some(dict) = direct {
                dicts.push(dict);
            }
            for id in ids {
                if let Ok(dict) = doc.get_dictionary(id) {
                    dicts.push(dict);
                }
            }
        }
        Self { dicts }
    }

    fn for_form(doc: &'a Document, form: &'a Dictionary, parent: &Self) -> Self {
        if let Ok(resources) = form.get(b"Resources") {
            if let Ok((_, object)) = doc.dereference(resources) {
                if let Ok(dict) = object.as_dict() {
                    return Self { dicts: vec![dict] };
                }
            }
        }
        parent.clone()
    }

    fn lookup(&self, doc: &'a Document, category: &[u8], name: &[u8]) -> Option<&'a Object> {
        for resources in &self.dicts {
            let Ok(category) = resources.get(category) else {
                continue;
            };
            let Ok((_, category)) = doc.dereference(category) else {
                continue;
            };
            let Ok(category) = category.as_dict() else {
                continue;
            };
            if let Ok(entry) = category.get(name) {
                return Some(entry);
            }
        }
        None
    }
}

/// Extracts the text of PDF pages.
pub(crate) struct PdfTextExtractor<'a> {
    doc: &'a Document,
    encodings: HashMap<usize, Option<lopdf::Encoding<'a>>>,
}

struct PageState {
    active_forms: HashSet<usize>,
    form_calls: usize,
}

impl<'a> PdfTextExtractor<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            encodings: HashMap::new(),
        }
    }

    pub(crate) fn page_text(&mut self, page_id: ObjectId) -> String {
        let resources = Resources::for_page(self.doc, page_id);
        let Ok(data) = self
            .doc
            .get_page_content_with_limit(page_id, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        else {
            return String::new();
        };
        let Ok(content) = Content::decode(&data) else {
            return String::new();
        };
        let mut text = String::new();
        let mut state = PageState {
            active_forms: HashSet::new(),
            form_calls: 0,
        };
        self.run_operations(
            &content.operations,
            &resources,
            &mut text,
            &mut state,
            0,
            None,
        );
        text
    }

    fn run_operations(
        &mut self,
        operations: &[Operation],
        resources: &Resources<'a>,
        text: &mut String,
        state: &mut PageState,
        depth: usize,
        inherited_font: Option<usize>,
    ) {
        let mut current_font = inherited_font;
        let mut saved_fonts: Vec<Option<usize>> = Vec::new();
        for op in operations {
            match op.operator.as_str() {
                "q" => saved_fonts.push(current_font),
                "Q" => current_font = saved_fonts.pop().flatten(),
                "Tf" => {
                    current_font =
                        op.operands
                            .first()
                            .and_then(|o| o.as_name().ok())
                            .and_then(|name| {
                                let doc = self.doc;
                                let entry = resources.lookup(doc, b"Font", name)?;
                                let (_, font_object) = doc.dereference(entry).ok()?;
                                let font = font_object.as_dict().ok()?;
                                let key = font as *const Dictionary as usize;
                                if !self.encodings.contains_key(&key) {
                                    let encoding = font
                                        .get_font_encoding_with_limit(
                                            doc,
                                            lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE,
                                        )
                                        .ok();
                                    self.encodings.insert(key, encoding);
                                }
                                Some(key)
                            });
                }
                "Tj" | "TJ" => {
                    if let Some(enc) = current_font
                        .and_then(|key| self.encodings.get(&key))
                        .and_then(|e| e.as_ref())
                    {
                        collect_pdf_text(text, enc, &op.operands);
                    }
                }
                "'" | "\"" => {
                    if let Some(enc) = current_font
                        .and_then(|key| self.encodings.get(&key))
                        .and_then(|e| e.as_ref())
                    {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        let operand = if op.operator == "'" {
                            op.operands.first()
                        } else {
                            op.operands.get(2)
                        };
                        if let Some(o) = operand {
                            collect_pdf_text(text, enc, std::slice::from_ref(o));
                        }
                    }
                }
                "T*" | "ET" if !text.is_empty() && !text.ends_with('\n') => text.push('\n'),
                "Do" => {
                    if depth >= MAX_FORM_DEPTH || state.form_calls >= MAX_FORM_CALLS {
                        continue;
                    }
                    let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) else {
                        continue;
                    };
                    let doc = self.doc;
                    let Some(entry) = resources.lookup(doc, b"XObject", name) else {
                        continue;
                    };
                    let Ok((_, xobject)) = doc.dereference(entry) else {
                        continue;
                    };
                    let Ok(stream) = xobject.as_stream() else {
                        continue;
                    };
                    if stream.dict.get(b"Subtype").and_then(Object::as_name).ok()
                        != Some(b"Form".as_slice())
                    {
                        continue;
                    }
                    let key = stream as *const Stream as usize;
                    if state.active_forms.contains(&key) {
                        continue;
                    }
                    let Ok(data) = stream
                        .decompressed_content_with_limit(lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
                    else {
                        continue;
                    };
                    let Ok(content) = Content::decode(&data) else {
                        continue;
                    };
                    let form_resources = Resources::for_form(doc, &stream.dict, resources);
                    state.form_calls += 1;
                    state.active_forms.insert(key);
                    self.run_operations(
                        &content.operations,
                        &form_resources,
                        text,
                        state,
                        depth + 1,
                        current_font,
                    );
                    state.active_forms.remove(&key);
                }
                _ => {}
            }
        }
    }
}

fn collect_pdf_text(text: &mut String, encoding: &lopdf::Encoding, operands: &[Object]) {
    for operand in operands {
        match operand {
            Object::String(bytes, _) => {
                let _ = encoding.write_to_string(bytes, text);
            }
            Object::Array(items) => {
                collect_pdf_text(text, encoding, items);
                text.push(' ');
            }
            Object::Integer(i) if *i < -100 => text.push(' '),
            Object::Real(r) if *r < -100.0 => text.push(' '),
            _ => {}
        }
    }
}

pub(crate) fn drop_pdf_images(id: (u32, u16), object: &mut Object) -> Option<((u32, u16), Object)> {
    if let Object::Stream(stream) = object {
        let is_image = stream
            .dict
            .get(b"Subtype")
            .and_then(|o| o.as_name())
            .map(|n| n == b"Image")
            .unwrap_or(false);
        if is_image {
            return None;
        }
    }
    // lopdf keeps `object` itself for top-level objects and uses the returned
    // copy only for objects inside object streams, so leave `object` intact.
    Some((id, object.clone()))
}
