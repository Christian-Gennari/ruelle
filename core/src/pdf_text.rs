//! Text extraction from PDF pages.

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Encoding, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const MAX_FORM_DEPTH: usize = 16;
const MAX_FORM_CALLS: usize = 4096;
/// A gap wider than this fraction of an em between runs on one line is a word
/// space. Kerning inside a word is much smaller; a word space is wider.
const SPACE_GAP_EM: f64 = 0.22;
/// A baseline change larger than this fraction of an em starts a new line.
const LINE_GAP_EM: f64 = 0.45;

// ASCII widths (32..=126) in 1/1000 em for the base-14 fonts, when a PDF
// omits /Widths (common for non-embedded Helvetica, Times and Courier).
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 222, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const HELVETICA_BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 278, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667,
    611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556,
    278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];
const TIMES: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 333, 333, 333, 500, 564, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444, 921, 722, 667, 667, 722, 611,
    556, 722, 722, 333, 389, 722, 611, 889, 722, 722, 556, 722, 667, 556, 611, 722, 722, 944, 722,
    722, 611, 333, 278, 333, 469, 500, 333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500,
    278, 778, 500, 500, 500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
];
const TIMES_BOLD: [u16; 95] = [
    250, 333, 555, 500, 500, 1000, 833, 333, 333, 333, 500, 570, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, 930, 722, 667, 722, 722, 667,
    611, 778, 778, 389, 500, 778, 667, 944, 722, 778, 611, 778, 722, 556, 667, 722, 722, 1000, 722,
    722, 667, 333, 278, 333, 581, 500, 333, 500, 556, 444, 556, 444, 333, 500, 556, 278, 333, 556,
    278, 833, 556, 500, 556, 556, 444, 389, 333, 556, 500, 722, 500, 500, 444, 394, 220, 394, 520,
];
const TIMES_ITALIC: [u16; 95] = [
    250, 333, 420, 500, 500, 833, 778, 333, 333, 333, 500, 675, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 333, 333, 675, 675, 675, 500, 920, 611, 611, 667, 722, 611,
    611, 722, 722, 333, 444, 667, 556, 833, 667, 722, 611, 722, 611, 500, 556, 722, 611, 833, 611,
    556, 556, 389, 278, 389, 422, 500, 333, 500, 500, 444, 500, 444, 278, 500, 500, 278, 278, 444,
    278, 722, 500, 500, 500, 500, 389, 389, 278, 500, 444, 667, 444, 444, 389, 400, 275, 400, 541,
];
const TIMES_BOLD_ITALIC: [u16; 95] = [
    250, 389, 555, 500, 500, 833, 778, 333, 333, 333, 500, 570, 250, 333, 250, 278, 500, 500, 500,
    500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500, 832, 667, 667, 667, 722, 667,
    667, 722, 778, 389, 500, 667, 611, 889, 722, 722, 611, 722, 667, 556, 611, 722, 667, 889, 667,
    611, 611, 333, 278, 333, 570, 500, 333, 500, 500, 444, 500, 444, 333, 500, 556, 278, 278, 500,
    278, 778, 556, 500, 500, 500, 389, 389, 278, 556, 444, 667, 500, 444, 389, 348, 220, 348, 570,
];
const COURIER: [u16; 95] = [600; 95];

#[derive(Clone, Copy, Debug)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    fn translate(tx: f64, ty: f64) -> Self {
        Self {
            e: tx,
            f: ty,
            ..Self::IDENTITY
        }
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// Apply `self`, then `other`.
    fn mul(self, other: Self) -> Self {
        Self {
            a: other.a * self.a + other.c * self.b,
            b: other.b * self.a + other.d * self.b,
            c: other.a * self.c + other.c * self.d,
            d: other.b * self.c + other.d * self.d,
            e: other.a * self.e + other.c * self.f + other.e,
            f: other.b * self.e + other.d * self.f + other.f,
        }
    }

    fn x_scale(self) -> f64 {
        (self.a * self.a + self.b * self.b).sqrt()
    }

    fn y_scale(self) -> f64 {
        (self.c * self.c + self.d * self.d).sqrt()
    }

    fn x_axis(self) -> (f64, f64) {
        let scale = self.x_scale();
        if scale > 0.0 {
            (self.a / scale, self.b / scale)
        } else {
            (1.0, 0.0)
        }
    }
}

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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FontKey {
    Id(ObjectId),
    Ptr(usize),
}

struct SimpleWidths {
    first: i64,
    values: Vec<f64>,
    missing: f64,
    standard: Option<&'static [u16; 95]>,
}

impl SimpleWidths {
    fn width_em(&self, code: u32, ch: Option<char>) -> f64 {
        let code_i = code as i64;
        if !self.values.is_empty() && code_i >= self.first {
            if let Some(width) = self.values.get((code_i - self.first) as usize) {
                return *width;
            }
        }
        if self.missing > 0.0 {
            return self.missing;
        }
        if let Some(table) = self.standard {
            if (32..=126).contains(&code) {
                return table[(code - 32) as usize] as f64 / 1000.0;
            }
        }
        fallback_width_em(ch)
    }
}

struct CompositeWidths {
    default_width: f64,
    ranges: Vec<(u32, u32, f64)>,
}

impl CompositeWidths {
    fn width_em(&self, code: u32) -> f64 {
        let index = self.ranges.partition_point(|range| range.0 <= code);
        if index > 0 {
            let (_, end, width) = self.ranges[index - 1];
            if code <= end {
                return width;
            }
        }
        self.default_width
    }
}

enum FontWidths {
    Simple(SimpleWidths),
    Composite(CompositeWidths),
}

impl FontWidths {
    fn width_em(&self, code: u32, ch: Option<char>) -> f64 {
        match self {
            Self::Simple(widths) => widths.width_em(code, ch),
            Self::Composite(widths) => widths.width_em(code),
        }
    }
}

struct FontInfo<'a> {
    encoding: Option<Encoding<'a>>,
    simple: bool,
    widths: FontWidths,
}

impl<'a> FontInfo<'a> {
    fn load(doc: &'a Document, font: &'a Dictionary) -> Self {
        let subtype = font.get(b"Subtype").and_then(Object::as_name).ok();
        let simple = matches!(
            subtype,
            Some(b"Type1" | b"MMType1" | b"TrueType" | b"Type3")
        );
        let encoding = font
            .get_font_encoding_with_limit(doc, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
            .ok();
        let widths = if simple {
            FontWidths::Simple(parse_simple_widths(doc, font))
        } else {
            FontWidths::Composite(parse_composite_widths(doc, font))
        };
        Self {
            encoding,
            simple,
            widths,
        }
    }

    fn walk_glyphs(&self, bytes: &[u8], mut visit: impl FnMut(u32, u8, &str, f64, bool)) {
        let Some(encoding) = self.encoding.as_ref() else {
            return;
        };
        let mut text = String::new();
        if self.simple {
            for &byte in bytes {
                let code = byte as u32;
                text.clear();
                let _ = encoding.write_to_string(&[byte], &mut text);
                let width = self.widths.width_em(code, text.chars().next());
                let is_space = code == 0x20;
                visit(code, 1, &text, width, is_space);
            }
        } else {
            let mut index = 0;
            while index < bytes.len() {
                let end = (index + 2).min(bytes.len());
                let mut code = 0u32;
                for &byte in &bytes[index..end] {
                    code = (code << 8) | u32::from(byte);
                }
                text.clear();
                let _ = encoding.write_to_string(&bytes[index..end], &mut text);
                let width = self.widths.width_em(code, text.chars().next());
                visit(code, (end - index) as u8, &text, width, false);
                index = end;
            }
        }
    }
}

struct FontCache<'a> {
    entries: HashMap<FontKey, Rc<FontInfo<'a>>>,
}

impl<'a> FontCache<'a> {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn get_font(&mut self, doc: &'a Document, entry: &'a Object) -> Option<Rc<FontInfo<'a>>> {
        let (id, object) = doc.dereference(entry).ok()?;
        let font = object.as_dict().ok()?;
        let key = match id {
            Some(id) => FontKey::Id(id),
            None => FontKey::Ptr(font as *const Dictionary as usize),
        };
        if let Some(font) = self.entries.get(&key) {
            return Some(Rc::clone(font));
        }
        let font = Rc::new(FontInfo::load(doc, font));
        self.entries.insert(key, Rc::clone(&font));
        Some(font)
    }
}

/// Extracts the text of PDF pages.
pub(crate) struct PdfTextExtractor<'a> {
    doc: &'a Document,
    fonts: FontCache<'a>,
}

impl<'a> PdfTextExtractor<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            fonts: FontCache::new(),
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
        let mut renderer = PageRenderer {
            doc: self.doc,
            cache: &mut self.fonts,
            output: TextOutput::default(),
            active_forms: HashSet::new(),
            form_calls: 0,
        };
        let mut gs = GraphicsState::default();
        let mut ts = TextState::default();
        renderer.run_operations(&content.operations, &resources, &mut gs, &mut ts, 0);
        renderer.output.text
    }
}

#[derive(Clone)]
struct GraphicsState<'a> {
    ctm: Matrix,
    font: Option<Rc<FontInfo<'a>>>,
    font_size: f64,
    char_spacing: f64,
    word_spacing: f64,
    h_scale: f64,
    leading: f64,
}

impl Default for GraphicsState<'_> {
    fn default() -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            font: None,
            font_size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            h_scale: 1.0,
            leading: 0.0,
        }
    }
}

struct TextState {
    tm: Matrix,
    tlm: Matrix,
}

impl Default for TextState {
    fn default() -> Self {
        Self {
            tm: Matrix::IDENTITY,
            tlm: Matrix::IDENTITY,
        }
    }
}

#[derive(Default)]
struct TextOutput {
    text: String,
    has_text: bool,
    last_origin: (f64, f64),
    last_end: (f64, f64),
    last_dir: (f64, f64),
    last_em_x: f64,
    last_em_y: f64,
}

impl TextOutput {
    fn before_glyph(&mut self, origin: (f64, f64), dir: (f64, f64), em_x: f64, em_y: f64) {
        if self.has_text {
            let perp = (origin.0 - self.last_origin.0) * -self.last_dir.1
                + (origin.1 - self.last_origin.1) * self.last_dir.0;
            let line_em = em_y.max(self.last_em_y).max(1e-3);
            if perp.abs() > line_em * LINE_GAP_EM {
                if !self.text.ends_with('\n') {
                    self.text.push('\n');
                }
            } else {
                let advance =
                    (origin.0 - self.last_end.0) * dir.0 + (origin.1 - self.last_end.1) * dir.1;
                let space_em = em_x.max(self.last_em_x).max(1e-3);
                if advance > space_em * SPACE_GAP_EM
                    && !self.text.chars().last().is_some_and(char::is_whitespace)
                {
                    self.text.push(' ');
                }
            }
        }
        self.last_origin = origin;
        self.last_dir = dir;
        self.last_em_x = em_x;
        self.last_em_y = em_y;
    }

    fn push_glyph(&mut self, glyph: &str) {
        if glyph.is_empty() {
            return;
        }
        if self.has_text
            && glyph.chars().all(char::is_whitespace)
            && self.text.chars().last().is_some_and(char::is_whitespace)
        {
            return;
        }
        self.text.push_str(glyph);
        self.has_text = true;
    }

    fn after_glyph(&mut self, end: (f64, f64)) {
        self.last_end = end;
    }

    fn ensure_newline(&mut self) {
        if self.has_text && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }
}

struct PageRenderer<'a, 'b> {
    doc: &'a Document,
    cache: &'b mut FontCache<'a>,
    output: TextOutput,
    active_forms: HashSet<usize>,
    form_calls: usize,
}

impl<'a, 'b> PageRenderer<'a, 'b> {
    fn run_operations(
        &mut self,
        operations: &[Operation],
        resources: &Resources<'a>,
        gs: &mut GraphicsState<'a>,
        ts: &mut TextState,
        depth: usize,
    ) {
        let mut saved_states: Vec<GraphicsState<'a>> = Vec::new();
        for op in operations {
            match op.operator.as_str() {
                "q" => saved_states.push(gs.clone()),
                "Q" => {
                    if let Some(saved) = saved_states.pop() {
                        *gs = saved;
                    }
                }
                "cm" => {
                    if let Some(matrix) = matrix_from_operands(&op.operands) {
                        gs.ctm = matrix.mul(gs.ctm);
                    }
                }
                "BT" => {
                    ts.tm = Matrix::IDENTITY;
                    ts.tlm = Matrix::IDENTITY;
                }
                "ET" => {}
                "Tf" => {
                    if let Some(name) = op.operands.first().and_then(|o| o.as_name().ok()) {
                        if let Some(entry) = resources.lookup(self.doc, b"Font", name) {
                            gs.font = self.cache.get_font(self.doc, entry);
                        } else {
                            gs.font = None;
                        }
                    }
                    if let Some(size) = operand_number(&op.operands, 1) {
                        gs.font_size = size;
                    }
                }
                "Tc" => {
                    if let Some(value) = operand_number(&op.operands, 0) {
                        gs.char_spacing = value;
                    }
                }
                "Tw" => {
                    if let Some(value) = operand_number(&op.operands, 0) {
                        gs.word_spacing = value;
                    }
                }
                "Tz" => {
                    if let Some(value) = operand_number(&op.operands, 0) {
                        gs.h_scale = value / 100.0;
                    }
                }
                "TL" => {
                    if let Some(value) = operand_number(&op.operands, 0) {
                        gs.leading = value;
                    }
                }
                "Td" => {
                    if let (Some(tx), Some(ty)) = (
                        operand_number(&op.operands, 0),
                        operand_number(&op.operands, 1),
                    ) {
                        translate_line(ts, tx, ty);
                    }
                }
                "TD" => {
                    if let (Some(tx), Some(ty)) = (
                        operand_number(&op.operands, 0),
                        operand_number(&op.operands, 1),
                    ) {
                        gs.leading = -ty;
                        translate_line(ts, tx, ty);
                    }
                }
                "Tm" => {
                    if let Some(matrix) = matrix_from_operands(&op.operands) {
                        ts.tm = matrix;
                        ts.tlm = matrix;
                    }
                }
                "T*" => {
                    next_line(gs, ts);
                }
                "Tj" => {
                    if let Some(Object::String(bytes, _)) = op.operands.first() {
                        self.show_string(bytes, gs, ts);
                    }
                }
                "TJ" => {
                    if let Some(Object::Array(items)) = op.operands.first() {
                        for item in items {
                            match item {
                                Object::String(bytes, _) => self.show_string(bytes, gs, ts),
                                Object::Integer(number) => {
                                    adjust_tj(*number as f64, gs, ts);
                                }
                                Object::Real(number) => {
                                    adjust_tj(*number, gs, ts);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "'" => {
                    next_line(gs, ts);
                    self.output.ensure_newline();
                    if let Some(Object::String(bytes, _)) = op.operands.first() {
                        self.show_string(bytes, gs, ts);
                    }
                }
                "\"" => {
                    if let Some(value) = operand_number(&op.operands, 0) {
                        gs.word_spacing = value;
                    }
                    if let Some(value) = operand_number(&op.operands, 1) {
                        gs.char_spacing = value;
                    }
                    next_line(gs, ts);
                    self.output.ensure_newline();
                    if let Some(Object::String(bytes, _)) = op.operands.get(2) {
                        self.show_string(bytes, gs, ts);
                    }
                }
                "Do" => {
                    self.invoke_form(&op.operands, resources, gs, depth);
                }
                _ => {}
            }
        }
    }

    fn show_string(&mut self, bytes: &[u8], gs: &GraphicsState<'a>, ts: &mut TextState) {
        let Some(font) = gs.font.clone() else {
            return;
        };
        if font.encoding.is_none() {
            return;
        }
        let ctm = gs.ctm;
        let mut tm = ts.tm;
        let combined = tm.mul(ctm);
        let mut origin = combined.apply(0.0, 0.0);
        let dir = combined.x_axis();
        let em_x = (gs.font_size * combined.x_scale() * gs.h_scale.abs()).max(1e-3);
        let em_y = (gs.font_size * combined.y_scale()).abs().max(1e-3);
        let output = &mut self.output;
        font.walk_glyphs(bytes, |_code, _len, glyph, width_em, is_space| {
            let mut advance = (width_em * gs.font_size + gs.char_spacing) * gs.h_scale;
            if is_space {
                advance += gs.word_spacing * gs.h_scale;
            }
            let end_origin = (
                origin.0 + combined.a * advance,
                origin.1 + combined.b * advance,
            );
            if !glyph.is_empty() {
                output.before_glyph(origin, dir, em_x, em_y);
                output.push_glyph(glyph);
            }
            output.after_glyph(end_origin);
            tm.e += tm.a * advance;
            tm.f += tm.b * advance;
            origin = end_origin;
        });
        ts.tm = tm;
    }

    fn invoke_form(
        &mut self,
        operands: &[Object],
        resources: &Resources<'a>,
        gs: &GraphicsState<'a>,
        depth: usize,
    ) {
        if depth >= MAX_FORM_DEPTH || self.form_calls >= MAX_FORM_CALLS {
            return;
        }
        let Some(name) = operands.first().and_then(|o| o.as_name().ok()) else {
            return;
        };
        let Some(entry) = resources.lookup(self.doc, b"XObject", name) else {
            return;
        };
        let Ok((_, xobject)) = self.doc.dereference(entry) else {
            return;
        };
        let Ok(stream) = xobject.as_stream() else {
            return;
        };
        if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form".as_slice()) {
            return;
        }
        let key = stream as *const Stream as usize;
        if self.active_forms.contains(&key) {
            return;
        }
        let Ok(data) = stream.decompressed_content_with_limit(lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        else {
            return;
        };
        let Ok(content) = Content::decode(&data) else {
            return;
        };
        let form_resources = Resources::for_form(self.doc, &stream.dict, resources);
        let mut form_gs = gs.clone();
        if let Some(matrix) = form_matrix(self.doc, &stream.dict) {
            form_gs.ctm = matrix.mul(form_gs.ctm);
        }
        let mut form_ts = TextState::default();
        self.form_calls += 1;
        self.active_forms.insert(key);
        self.run_operations(
            &content.operations,
            &form_resources,
            &mut form_gs,
            &mut form_ts,
            depth + 1,
        );
        self.active_forms.remove(&key);
    }
}

fn operand_number(operands: &[Object], index: usize) -> Option<f64> {
    operands.get(index)?.as_float_f64().ok()
}

fn matrix_from_operands(operands: &[Object]) -> Option<Matrix> {
    if operands.len() < 6 {
        return None;
    }
    Some(Matrix {
        a: operands[0].as_float_f64().ok()?,
        b: operands[1].as_float_f64().ok()?,
        c: operands[2].as_float_f64().ok()?,
        d: operands[3].as_float_f64().ok()?,
        e: operands[4].as_float_f64().ok()?,
        f: operands[5].as_float_f64().ok()?,
    })
}

fn translate_line(ts: &mut TextState, tx: f64, ty: f64) {
    ts.tlm = Matrix::translate(tx, ty).mul(ts.tlm);
    ts.tm = ts.tlm;
}

fn next_line(gs: &GraphicsState, ts: &mut TextState) {
    ts.tlm = Matrix::translate(0.0, -gs.leading).mul(ts.tlm);
    ts.tm = ts.tlm;
}

fn adjust_tj(number: f64, gs: &GraphicsState, ts: &mut TextState) {
    let tx = -(number / 1000.0) * gs.font_size * gs.h_scale;
    ts.tm.e += ts.tm.a * tx;
    ts.tm.f += ts.tm.b * tx;
}

fn deref_object<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, object)| object)
}

fn doc_object_number<'a>(doc: &'a Document, object: &'a Object) -> Option<f64> {
    deref_object(doc, object)?.as_float_f64().ok()
}

fn dict_number<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<f64> {
    let object = dict.get(key).ok()?;
    doc_object_number(doc, object)
}

fn dict_i64<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<i64> {
    dict_number(doc, dict, key).map(|value| value as i64)
}

fn dict_array<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Vec<Object>> {
    let object = dict.get(key).ok()?;
    deref_object(doc, object)?.as_array().ok()
}

fn base_font_standard_widths(dict: &Dictionary) -> Option<&'static [u16; 95]> {
    let base = dict.get(b"BaseFont").ok()?.as_name().ok()?;
    let lower = String::from_utf8_lossy(base).to_ascii_lowercase();
    let name = lower.rsplit('+').next().unwrap_or(&lower);
    let bold = name.contains("bold");
    let italic = name.contains("italic") || name.contains("oblique");
    if name.contains("courier") || name.contains("mono") {
        Some(&COURIER)
    } else if name.contains("times") || name.contains("roman") || name.contains("serif") {
        Some(match (bold, italic) {
            (false, false) => &TIMES,
            (true, false) => &TIMES_BOLD,
            (false, true) => &TIMES_ITALIC,
            (true, true) => &TIMES_BOLD_ITALIC,
        })
    } else if name.contains("helvetica") || name.contains("arial") || name.contains("sans") {
        Some(if bold { &HELVETICA_BOLD } else { &HELVETICA })
    } else {
        None
    }
}

fn parse_simple_widths<'a>(doc: &'a Document, font: &'a Dictionary) -> SimpleWidths {
    let first = dict_i64(doc, font, b"FirstChar").unwrap_or(0);
    let values = dict_array(doc, font, b"Widths")
        .map(|array| {
            array
                .iter()
                .map(|item| doc_object_number(doc, item).unwrap_or(0.0) / 1000.0)
                .collect()
        })
        .unwrap_or_default();
    let mut missing = 0.0;
    if let Ok(descriptor) = font.get(b"FontDescriptor") {
        if let Some(descriptor) = deref_object(doc, descriptor).and_then(|o| o.as_dict().ok()) {
            if let Some(width) = dict_number(doc, descriptor, b"MissingWidth") {
                missing = width / 1000.0;
            }
        }
    }
    SimpleWidths {
        first,
        values,
        missing,
        standard: base_font_standard_widths(font),
    }
}

fn parse_composite_widths<'a>(doc: &'a Document, font: &'a Dictionary) -> CompositeWidths {
    let mut default_width = 1.0;
    let mut ranges = Vec::new();
    let descendant = dict_array(doc, font, b"DescendantFonts")
        .and_then(|array| array.first())
        .and_then(|object| deref_object(doc, object))
        .and_then(|object| object.as_dict().ok());
    if let Some(descendant) = descendant {
        if let Some(width) = dict_number(doc, descendant, b"DW") {
            default_width = width / 1000.0;
        } else if let Ok(descriptor) = descendant.get(b"FontDescriptor") {
            if let Some(descriptor) = deref_object(doc, descriptor).and_then(|o| o.as_dict().ok()) {
                if let Some(width) = dict_number(doc, descriptor, b"MissingWidth") {
                    default_width = width / 1000.0;
                }
            }
        }
        if let Some(array) = dict_array(doc, descendant, b"W") {
            let mut index = 0;
            while index < array.len() {
                let Some(first) = doc_object_number(doc, &array[index]) else {
                    index += 1;
                    continue;
                };
                let first = first as u32;
                if index + 1 >= array.len() {
                    break;
                }
                let second = deref_object(doc, &array[index + 1]);
                if let Some(widths) = second.and_then(|o| o.as_array().ok()) {
                    for (offset, item) in widths.iter().enumerate() {
                        if let Some(width) = doc_object_number(doc, item) {
                            let code = first + offset as u32;
                            ranges.push((code, code, width / 1000.0));
                        }
                    }
                    index += 2;
                } else if index + 2 < array.len() {
                    let Some(last) = doc_object_number(doc, &array[index + 1]) else {
                        break;
                    };
                    let Some(width) = doc_object_number(doc, &array[index + 2]) else {
                        break;
                    };
                    let last = last as u32;
                    if last >= first {
                        ranges.push((first, last, width / 1000.0));
                    }
                    index += 3;
                } else {
                    break;
                }
            }
        }
    }
    ranges.sort_by_key(|range| range.0);
    CompositeWidths {
        default_width,
        ranges,
    }
}

fn form_matrix<'a>(doc: &'a Document, form: &'a Dictionary) -> Option<Matrix> {
    let object = form.get(b"Matrix").ok()?;
    let object = deref_object(doc, object)?;
    let array = object.as_array().ok()?;
    if array.len() < 6 {
        return None;
    }
    Some(Matrix {
        a: doc_object_number(doc, &array[0])?,
        b: doc_object_number(doc, &array[1])?,
        c: doc_object_number(doc, &array[2])?,
        d: doc_object_number(doc, &array[3])?,
        e: doc_object_number(doc, &array[4])?,
        f: doc_object_number(doc, &array[5])?,
    })
}

fn fallback_width_em(ch: Option<char>) -> f64 {
    match ch {
        Some(' ') => 0.278,
        Some(c) if c.is_ascii_digit() => 0.556,
        Some(c)
            if matches!(
                c,
                'i' | 'l'
                    | 'j'
                    | 't'
                    | 'f'
                    | 'r'
                    | 'I'
                    | '1'
                    | '.'
                    | ','
                    | ':'
                    | ';'
                    | '\''
                    | '!'
                    | '|'
            ) =>
        {
            0.30
        }
        Some(c) if matches!(c, 'm' | 'w' | 'M' | 'W') => 0.80,
        Some(c) if c.is_uppercase() => 0.66,
        Some(c) if c.is_lowercase() => 0.50,
        _ => 0.50,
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
