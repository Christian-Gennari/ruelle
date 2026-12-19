//! Text extraction from PDF pages.

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Encoding, Object, ObjectId, Stream};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const MAX_FORM_DEPTH: usize = 32;
const MAX_FORM_CALLS: usize = 4096;
/// A gap wider than this fraction of an em between runs on one line is a word
/// space. Kerning inside a word is much smaller.
const SPACE_GAP_EM: f64 = 0.22;
/// Between this and `SPACE_GAP_EM` a gap can be a narrow word space or loose
/// spacing inside a word. `resolve_narrow_gaps` decides for the whole page.
const NARROW_GAP_EM: f64 = 0.14;
/// Marks such a gap until then. A Unicode noncharacter: never in real text.
const NARROW_GAP: char = '\u{FDD0}';
/// A horizontal jump wider than this is a column gutter, not a word space.
const COLUMN_GAP_EM: f64 = 1.5;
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

const MAX_CMAP_BYTES: usize = 16 * 1024 * 1024;
const MAX_CMAP_RANGES: usize = 250_000;
const FONT_CACHE_LIMIT: usize = 8;

#[derive(Debug, Clone)]
enum CMapTarget {
    Single(u16),
    Multi(Vec<u16>),
    Array(Vec<Vec<u16>>),
}

#[derive(Debug)]
struct CMapRange {
    start: u32,
    end: u32,
    target: CMapTarget,
    priority: u32,
}

#[derive(Default, Debug)]
struct ToUnicodeCMap {
    ranges: [Vec<CMapRange>; 4],
    codespace: Vec<(u32, u32, u8)>,
}

impl ToUnicodeCMap {
    fn write_unicode(&self, code: u32, code_len: u8, out: &mut String) -> bool {
        if code_len == 0 || code_len > 4 {
            return false;
        }
        let ranges = &self.ranges[(code_len - 1) as usize];
        let index = ranges.partition_point(|range| range.start <= code);
        if index == 0 {
            return false;
        }
        let range = &ranges[index - 1];
        if code > range.end {
            return false;
        }
        match &range.target {
            CMapTarget::Single(base) => {
                let unit = base.wrapping_add((code - range.start) as u16);
                for ch in char::decode_utf16([unit]) {
                    out.push(ch.unwrap_or('\u{FFFD}'));
                }
                true
            }
            CMapTarget::Multi(base) => {
                let offset = (code - range.start) as u16;
                let last = base.len().saturating_sub(1);
                for ch in char::decode_utf16(base.iter().enumerate().map(|(i, &unit)| {
                    if i == last {
                        unit.wrapping_add(offset)
                    } else {
                        unit
                    }
                })) {
                    out.push(ch.unwrap_or('\u{FFFD}'));
                }
                true
            }
            CMapTarget::Array(items) => {
                let Some(units) = items.get((code - range.start) as usize) else {
                    return false;
                };
                for ch in char::decode_utf16(units.iter().copied()) {
                    out.push(ch.unwrap_or('\u{FFFD}'));
                }
                true
            }
        }
    }

    fn code_length(&self, bytes: &[u8], index: usize) -> usize {
        let remaining = bytes.len() - index;
        if self.codespace.is_empty() {
            return remaining.min(2);
        }
        for len in 1..=4usize {
            if len > remaining {
                break;
            }
            let mut code = 0u32;
            for &byte in &bytes[index..index + len] {
                code = (code << 8) | u32::from(byte);
            }
            if self.codespace.iter().any(|&(low, high, length)| {
                length as usize == len && codespace_contains(low, high, code, len)
            }) {
                return len;
            }
        }
        remaining.min(2)
    }
}

fn codespace_contains(low: u32, high: u32, code: u32, len: usize) -> bool {
    (0..len).all(|i| {
        let shift = 8 * i;
        let byte = ((code >> shift) & 0xff) as u8;
        let low_byte = ((low >> shift) & 0xff) as u8;
        let high_byte = ((high >> shift) & 0xff) as u8;
        low_byte <= byte && byte <= high_byte
    })
}

fn parse_to_unicode_stream(stream: &Stream) -> Option<ToUnicodeCMap> {
    let data = stream.get_plain_content_with_limit(MAX_CMAP_BYTES).ok()?;
    let cmap = parse_cmap(&data);
    if cmap.ranges.iter().all(Vec::is_empty) && cmap.codespace.is_empty() {
        None
    } else {
        Some(cmap)
    }
}

enum CMapItem<'a> {
    Hex(&'a [u8]),
    ArrayOpen,
    ArrayClose,
    Word(&'a [u8]),
}

struct CMapReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CMapReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn skip_ws(&mut self) {
        loop {
            while self.pos < self.data.len() && self.data[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.pos < self.data.len() && self.data[self.pos] == b'%' {
                self.pos += 1;
                while self.pos < self.data.len()
                    && self.data[self.pos] != b'\n'
                    && self.data[self.pos] != b'\r'
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn skip_literal_string(&mut self) {
        self.pos += 1;
        let mut depth = 1usize;
        while self.pos < self.data.len() && depth > 0 {
            let byte = self.data[self.pos];
            self.pos += 1;
            match byte {
                b'\\' => {
                    if self.pos < self.data.len() {
                        self.pos += 1;
                    }
                }
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
        }
    }

    fn skip_dictionary(&mut self) {
        self.pos += 2;
        let mut depth = 1usize;
        while self.pos < self.data.len() && depth > 0 {
            let byte = self.data[self.pos];
            match byte {
                b'<' if self.data.get(self.pos + 1) == Some(&b'<') => {
                    depth += 1;
                    self.pos += 2;
                }
                b'>' if self.data.get(self.pos + 1) == Some(&b'>') => {
                    depth -= 1;
                    self.pos += 2;
                }
                b'(' => self.skip_literal_string(),
                b'%' => {
                    while self.pos < self.data.len()
                        && self.data[self.pos] != b'\n'
                        && self.data[self.pos] != b'\r'
                    {
                        self.pos += 1;
                    }
                }
                _ => self.pos += 1,
            }
        }
    }

    fn next_item(&mut self) -> Option<CMapItem<'a>> {
        loop {
            self.skip_ws();
            let &byte = self.data.get(self.pos)?;
            match byte {
                b'<' => {
                    if self.data.get(self.pos + 1) == Some(&b'<') {
                        self.skip_dictionary();
                        continue;
                    }
                    self.pos += 1;
                    let start = self.pos;
                    while self.pos < self.data.len() && self.data[self.pos] != b'>' {
                        self.pos += 1;
                    }
                    let slice = &self.data[start..self.pos];
                    if self.pos < self.data.len() {
                        self.pos += 1;
                    }
                    return Some(CMapItem::Hex(slice));
                }
                b'>' | b')' => {
                    self.pos += 1;
                }
                b'[' => {
                    self.pos += 1;
                    return Some(CMapItem::ArrayOpen);
                }
                b']' => {
                    self.pos += 1;
                    return Some(CMapItem::ArrayClose);
                }
                b'(' => {
                    self.skip_literal_string();
                }
                _ => {
                    let start = self.pos;
                    while self.pos < self.data.len() {
                        let c = self.data[self.pos];
                        if c.is_ascii_whitespace()
                            || matches!(c, b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'%')
                        {
                            break;
                        }
                        self.pos += 1;
                    }
                    if start == self.pos {
                        self.pos += 1;
                    } else {
                        return Some(CMapItem::Word(&self.data[start..self.pos]));
                    }
                }
            }
        }
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_hex_bytes(slice: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut high = None;
    for &byte in slice {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let value = hex_value(byte)?;
        if let Some(hi) = high {
            bytes.push((hi << 4) | value);
            if bytes.len() > max_bytes {
                return None;
            }
            high = None;
        } else {
            high = Some(value);
        }
    }
    if high.is_some() {
        return None;
    }
    Some(bytes)
}

fn parse_code_hex(slice: &[u8]) -> Option<(u32, u8)> {
    let bytes = parse_hex_bytes(slice, 4)?;
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    let mut code = 0u32;
    for &byte in &bytes {
        code = (code << 8) | u32::from(byte);
    }
    Some((code, bytes.len() as u8))
}

fn parse_target_hex(slice: &[u8]) -> Option<Vec<u16>> {
    let bytes = parse_hex_bytes(slice, 512)?;
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() == 1 {
        return Some(vec![u16::from(bytes[0])]);
    }
    let mut units = Vec::with_capacity(bytes.len().div_ceil(2));
    for chunk in bytes.chunks(2) {
        if chunk.len() == 2 {
            units.push((u16::from(chunk[0]) << 8) | u16::from(chunk[1]));
        } else {
            units.push(u16::from(chunk[0]));
        }
    }
    Some(units)
}

fn target_from_units(units: Vec<u16>) -> CMapTarget {
    if units.len() == 1 {
        CMapTarget::Single(units[0])
    } else {
        CMapTarget::Multi(units)
    }
}

fn add_cmap_range(
    cmap: &mut ToUnicodeCMap,
    start: u32,
    end: u32,
    code_len: u8,
    target: CMapTarget,
    total: &mut usize,
) {
    if code_len == 0 || code_len > 4 || end < start || *total >= MAX_CMAP_RANGES {
        return;
    }
    cmap.ranges[(code_len - 1) as usize].push(CMapRange {
        start,
        end,
        target,
        priority: *total as u32,
    });
    *total += 1;
}

fn shifted_target(target: &CMapTarget, offset: u32) -> CMapTarget {
    match target {
        CMapTarget::Single(base) => CMapTarget::Single(base.wrapping_add(offset as u16)),
        CMapTarget::Multi(base) => {
            let mut shifted = base.clone();
            if let Some(last) = shifted.last_mut() {
                *last = last.wrapping_add(offset as u16);
            }
            CMapTarget::Multi(shifted)
        }
        CMapTarget::Array(items) => {
            let offset = offset as usize;
            let shifted = if offset < items.len() {
                items[offset..].to_vec()
            } else {
                Vec::new()
            };
            CMapTarget::Array(shifted)
        }
    }
}

/// Sort ranges for binary search and make overlapping ranges disjoint, with
/// later ranges taking precedence over earlier ones.
fn normalize_cmap_ranges(mut ranges: Vec<CMapRange>) -> Vec<CMapRange> {
    if ranges.len() < 2 {
        return ranges;
    }
    ranges.sort_by_key(|range| range.start);
    let mut overlaps = false;
    let mut max_end = 0u32;
    for (index, range) in ranges.iter().enumerate() {
        if index > 0 && range.start <= max_end {
            overlaps = true;
            break;
        }
        max_end = max_end.max(range.end);
    }
    if !overlaps {
        return ranges;
    }
    let mut events = Vec::with_capacity(ranges.len() * 2);
    for (index, range) in ranges.iter().enumerate() {
        events.push((u64::from(range.start), true, index));
        events.push((u64::from(range.end) + 1, false, index));
    }
    events.sort_by_key(|event| event.0);
    let mut active = std::collections::BTreeSet::new();
    let mut result = Vec::new();
    let mut index = 0;
    while index < events.len() {
        let position = events[index].0;
        while index < events.len() && events[index].0 == position {
            let (_, starts, range_index) = events[index];
            let key = (ranges[range_index].priority, range_index);
            if starts {
                active.insert(key);
            } else {
                active.remove(&key);
            }
            index += 1;
        }
        if index >= events.len() || position > u64::from(u32::MAX) {
            continue;
        }
        let next = events[index].0.min(u64::from(u32::MAX) + 1);
        if next <= position {
            continue;
        }
        if let Some(&(priority, range_index)) = active.iter().next_back() {
            let offset = (position - u64::from(ranges[range_index].start)) as u32;
            result.push(CMapRange {
                start: position as u32,
                end: (next - 1) as u32,
                target: shifted_target(&ranges[range_index].target, offset),
                priority,
            });
        }
    }
    result
}

fn parse_cmap(data: &[u8]) -> ToUnicodeCMap {
    let mut reader = CMapReader::new(data);
    let mut cmap = ToUnicodeCMap::default();
    let mut total = 0usize;
    while let Some(item) = reader.next_item() {
        let CMapItem::Word(word) = item else {
            continue;
        };
        match word {
            b"begincodespacerange" => parse_codespace_section(&mut reader, &mut cmap),
            b"beginbfchar" => parse_bfchar_section(&mut reader, &mut cmap, &mut total),
            b"beginbfrange" => parse_bfrange_section(&mut reader, &mut cmap, &mut total),
            _ => {}
        }
    }
    for ranges in &mut cmap.ranges {
        let taken = std::mem::take(ranges);
        *ranges = normalize_cmap_ranges(taken);
    }
    cmap
}

fn parse_codespace_section(reader: &mut CMapReader<'_>, cmap: &mut ToUnicodeCMap) {
    while let Some(item) = reader.next_item() {
        match item {
            CMapItem::Word(word) if word == b"endcodespacerange" => break,
            CMapItem::Hex(low) => match reader.next_item() {
                Some(CMapItem::Hex(high)) => {
                    if let (Some((low, low_len)), Some((high, high_len))) =
                        (parse_code_hex(low), parse_code_hex(high))
                    {
                        if low_len == high_len && high >= low {
                            cmap.codespace.push((low, high, low_len));
                        }
                    }
                }
                Some(CMapItem::Word(word)) if word == b"endcodespacerange" => break,
                _ => {}
            },
            _ => {}
        }
    }
}

fn parse_bfchar_section(reader: &mut CMapReader<'_>, cmap: &mut ToUnicodeCMap, total: &mut usize) {
    while let Some(item) = reader.next_item() {
        match item {
            CMapItem::Word(word) if word == b"endbfchar" => break,
            CMapItem::Hex(source) => match reader.next_item() {
                Some(CMapItem::Hex(destination)) => {
                    if let (Some((code, len)), Some(units)) =
                        (parse_code_hex(source), parse_target_hex(destination))
                    {
                        add_cmap_range(cmap, code, code, len, target_from_units(units), total);
                    }
                }
                Some(CMapItem::Word(word)) if word == b"endbfchar" => break,
                _ => {}
            },
            _ => {}
        }
    }
}

fn parse_bfrange_section(reader: &mut CMapReader<'_>, cmap: &mut ToUnicodeCMap, total: &mut usize) {
    while let Some(item) = reader.next_item() {
        match item {
            CMapItem::Word(word) if word == b"endbfrange" => break,
            CMapItem::Hex(low) => {
                let Some(CMapItem::Hex(high)) = reader.next_item() else {
                    break;
                };
                let Some(target_item) = reader.next_item() else {
                    break;
                };
                let (Some((low, low_len)), Some((high, high_len))) =
                    (parse_code_hex(low), parse_code_hex(high))
                else {
                    continue;
                };
                if low_len != high_len || high < low {
                    continue;
                }
                let target = match target_item {
                    CMapItem::Hex(destination) => {
                        parse_target_hex(destination).map(target_from_units)
                    }
                    CMapItem::ArrayOpen => {
                        let mut items = Vec::new();
                        let mut closed = false;
                        while let Some(item) = reader.next_item() {
                            match item {
                                CMapItem::Hex(destination) => {
                                    if let Some(units) = parse_target_hex(destination) {
                                        items.push(units);
                                    }
                                }
                                CMapItem::ArrayClose => {
                                    closed = true;
                                    break;
                                }
                                CMapItem::Word(word) if word == b"endbfrange" => break,
                                _ => {}
                            }
                        }
                        closed.then_some(CMapTarget::Array(items))
                    }
                    _ => None,
                };
                if let Some(target) = target {
                    add_cmap_range(cmap, low, high, low_len, target, total);
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
enum SimpleBase {
    WinAnsi,
    Standard,
    MacRoman,
    PdfDoc,
    Other,
}

impl SimpleBase {
    fn from_name(name: &[u8]) -> Self {
        match name {
            b"WinAnsiEncoding" => Self::WinAnsi,
            b"StandardEncoding" => Self::Standard,
            b"MacRomanEncoding" => Self::MacRoman,
            b"PDFDocEncoding" => Self::PdfDoc,
            _ => Self::Other,
        }
    }
}

struct SimpleFallback {
    base: SimpleBase,
    differences: HashMap<u8, String>,
}

impl SimpleFallback {
    fn from_font(doc: &Document, font: &Dictionary) -> Self {
        let mut base = SimpleBase::Standard;
        let mut differences = HashMap::new();
        if let Ok(encoding) = font.get(b"Encoding") {
            if let Ok((_, object)) = doc.dereference(encoding) {
                match object {
                    Object::Name(name) => base = SimpleBase::from_name(name),
                    Object::Dictionary(dict) => {
                        if let Ok(value) = dict.get(b"BaseEncoding") {
                            if let Ok((_, value)) = doc.dereference(value) {
                                if let Ok(name) = value.as_name() {
                                    base = SimpleBase::from_name(name);
                                }
                            }
                        }
                        if let Ok(value) = dict.get(b"Differences") {
                            if let Ok((_, value)) = doc.dereference(value) {
                                if let Ok(array) = value.as_array() {
                                    let mut current: Option<u8> = None;
                                    for item in array {
                                        match item {
                                            Object::Integer(code) => {
                                                if (0..=255).contains(code) {
                                                    current = Some(*code as u8);
                                                }
                                            }
                                            Object::Name(name) => {
                                                if let Some(code) = current {
                                                    if let Some(text) = glyph_name_to_string(name) {
                                                        differences.insert(code, text);
                                                    }
                                                    current = Some(code.wrapping_add(1));
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Self { base, differences }
    }

    fn decode_byte(&self, byte: u8, out: &mut String) {
        if let Some(text) = self.differences.get(&byte) {
            out.push_str(text);
            return;
        }
        match self.base {
            SimpleBase::WinAnsi => {
                let encoding = Encoding::SimpleEncoding(b"WinAnsiEncoding");
                let _ = encoding.write_to_string(&[byte], out);
            }
            SimpleBase::Standard => {
                if (32..=126).contains(&byte) {
                    out.push(byte as char);
                }
            }
            SimpleBase::MacRoman | SimpleBase::PdfDoc => {
                if byte < 128 {
                    out.push(byte as char);
                } else if let Some(ch) = char::from_u32(byte as u32) {
                    out.push(ch);
                }
            }
            SimpleBase::Other => {}
        }
    }
}

fn glyph_name_to_string(name: &[u8]) -> Option<String> {
    if name.len() == 1 && name[0].is_ascii_alphabetic() {
        return Some((name[0] as char).to_string());
    }
    if let Some(rest) = name.strip_prefix(b"uni") {
        if rest.len() >= 4 && rest.len() % 4 == 0 {
            let mut units = Vec::new();
            let mut valid = true;
            for chunk in rest.chunks(4) {
                let mut unit = 0u16;
                for &byte in chunk {
                    let Some(value) = hex_value(byte) else {
                        valid = false;
                        break;
                    };
                    unit = (unit << 4) | u16::from(value);
                }
                if !valid {
                    break;
                }
                units.push(unit);
            }
            if valid && !units.is_empty() {
                return Some(
                    char::decode_utf16(units)
                        .map(|ch| ch.unwrap_or('\u{FFFD}'))
                        .collect(),
                );
            }
        }
    }
    if let Some(rest) = name.strip_prefix(b"u") {
        if (4..=6).contains(&rest.len()) {
            let mut code = 0u32;
            let mut valid = true;
            for &byte in rest {
                let Some(value) = hex_value(byte) else {
                    valid = false;
                    break;
                };
                code = (code << 4) | u32::from(value);
            }
            if valid {
                if let Some(ch) = char::from_u32(code) {
                    return Some(ch.to_string());
                }
            }
        }
    }
    let text = match name {
        b"space" => " ",
        b"exclam" => "!",
        b"quotedbl" => "\"",
        b"numbersign" => "#",
        b"dollar" => "$",
        b"percent" => "%",
        b"ampersand" => "&",
        b"quotesingle" => "'",
        b"parenleft" => "(",
        b"parenright" => ")",
        b"asterisk" => "*",
        b"plus" => "+",
        b"comma" => ",",
        b"hyphen" | b"minus" => "-",
        b"period" => ".",
        b"slash" => "/",
        b"zero" => "0",
        b"one" => "1",
        b"two" => "2",
        b"three" => "3",
        b"four" => "4",
        b"five" => "5",
        b"six" => "6",
        b"seven" => "7",
        b"eight" => "8",
        b"nine" => "9",
        b"colon" => ":",
        b"semicolon" => ";",
        b"less" => "<",
        b"equal" => "=",
        b"greater" => ">",
        b"question" => "?",
        b"at" => "@",
        b"bracketleft" => "[",
        b"backslash" => "\\",
        b"bracketright" => "]",
        b"asciicircum" => "^",
        b"underscore" => "_",
        b"grave" => "`",
        b"braceleft" => "{",
        b"bar" => "|",
        b"braceright" => "}",
        b"asciitilde" => "~",
        b"quoteleft" => "\u{2018}",
        b"quoteright" => "\u{2019}",
        b"quotedblleft" => "\u{201C}",
        b"quotedblright" => "\u{201D}",
        b"endash" => "\u{2013}",
        b"emdash" => "\u{2014}",
        b"bullet" => "\u{2022}",
        b"ellipsis" => "\u{2026}",
        b"fi" => "fi",
        b"fl" => "fl",
        b"ffi" => "ffi",
        b"ffl" => "ffl",
        b"AE" => "\u{00C6}",
        b"ae" => "\u{00E6}",
        b"OE" => "\u{0152}",
        b"oe" => "\u{0153}",
        b"germandbls" => "\u{00DF}",
        b"eacute" => "\u{00E9}",
        b"egrave" => "\u{00E8}",
        b"agrave" => "\u{00E0}",
        b"aacute" => "\u{00E1}",
        b"ccedilla" => "\u{00E7}",
        b"udiaeresis" => "\u{00FC}",
        b"odiaeresis" => "\u{00F6}",
        b"adiaeresis" => "\u{00E4}",
        b"ntilde" => "\u{00F1}",
        b"iacute" => "\u{00ED}",
        b"oacute" => "\u{00F3}",
        b"uacute" => "\u{00FA}",
        b"Eacute" => "\u{00C9}",
        b"nbspace" => " ",
        b"degree" => "\u{00B0}",
        b"copyright" => "\u{00A9}",
        b"registered" => "\u{00AE}",
        b"trademark" => "\u{2122}",
        b"section" => "\u{00A7}",
        b"paragraph" => "\u{00B6}",
        b"sterling" => "\u{00A3}",
        b"yen" => "\u{00A5}",
        b"Euro" => "\u{20AC}",
        b"periodcentered" => "\u{00B7}",
        _ => return None,
    };
    Some(text.to_string())
}

struct FontInfo<'a> {
    to_unicode: Option<ToUnicodeCMap>,
    encoding: Option<Encoding<'a>>,
    simple: bool,
    identity: bool,
    simple_fallback: Option<SimpleFallback>,
    widths: FontWidths,
}

impl<'a> FontInfo<'a> {
    fn load(doc: &'a Document, font: &'a Dictionary) -> Self {
        let subtype = font.get(b"Subtype").and_then(Object::as_name).ok();
        let simple = matches!(
            subtype,
            Some(b"Type1" | b"MMType1" | b"TrueType" | b"Type3")
        );
        let identity = subtype == Some(b"Type0".as_slice())
            && matches!(
                font.get(b"Encoding").and_then(Object::as_name),
                Ok(b"Identity-H" | b"Identity-V")
            );
        let cmap_stream = font
            .get_deref(b"ToUnicode", doc)
            .ok()
            .and_then(|object| object.as_stream().ok());
        let has_cmap = cmap_stream.is_some();
        let to_unicode = cmap_stream.and_then(parse_to_unicode_stream);
        let (encoding, simple_fallback) = if has_cmap {
            let fallback = simple.then(|| SimpleFallback::from_font(doc, font));
            (None, fallback)
        } else {
            let encoding = font
                .get_font_encoding_with_limit(doc, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
                .ok();
            (encoding, None)
        };
        let widths = if simple {
            FontWidths::Simple(parse_simple_widths(doc, font))
        } else {
            FontWidths::Composite(parse_composite_widths(doc, font))
        };
        Self {
            to_unicode,
            encoding,
            simple,
            identity,
            simple_fallback,
            widths,
        }
    }

    fn decode_simple_byte(&self, byte: u8, out: &mut String) {
        if let Some(cmap) = &self.to_unicode {
            let code = u32::from(byte);
            if cmap.write_unicode(code, 1, out) || cmap.write_unicode(code, 2, out) {
                return;
            }
        }
        if let Some(encoding) = &self.encoding {
            let _ = encoding.write_to_string(&[byte], out);
        } else if let Some(fallback) = &self.simple_fallback {
            fallback.decode_byte(byte, out);
        }
    }

    fn decode_composite_code(&self, code: u32, code_len: usize, slice: &[u8], out: &mut String) {
        if let Some(cmap) = &self.to_unicode {
            cmap.write_unicode(code, code_len as u8, out);
            return;
        }
        if let Some(encoding) = &self.encoding {
            let _ = encoding.write_to_string(slice, out);
        }
    }

    fn walk_glyphs(&self, bytes: &[u8], mut visit: impl FnMut(u32, u8, &str, f64, bool)) {
        let mut text = String::new();
        if self.simple {
            for &byte in bytes {
                let code = u32::from(byte);
                text.clear();
                self.decode_simple_byte(byte, &mut text);
                let width = self.widths.width_em(code, text.chars().next());
                let is_space = code == 0x20;
                visit(code, 1, &text, width, is_space);
            }
        } else {
            let mut index = 0;
            while index < bytes.len() {
                let len = if self.identity {
                    (bytes.len() - index).min(2)
                } else if let Some(cmap) = &self.to_unicode {
                    cmap.code_length(bytes, index)
                } else {
                    (bytes.len() - index).min(2)
                };
                let slice = &bytes[index..index + len];
                let mut code = 0u32;
                for &byte in slice {
                    code = (code << 8) | u32::from(byte);
                }
                text.clear();
                self.decode_composite_code(code, len, slice, &mut text);
                let width = self.widths.width_em(code, text.chars().next());
                visit(code, len as u8, &text, width, false);
                index += len;
            }
        }
    }
}

struct FontCache<'a> {
    entries: HashMap<FontKey, Rc<FontInfo<'a>>>,
    order: Vec<FontKey>,
}

impl<'a> FontCache<'a> {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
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
            let font = Rc::clone(font);
            if let Some(position) = self.order.iter().position(|cached| *cached == key) {
                self.order.remove(position);
            }
            self.order.push(key);
            return Some(font);
        }
        let font = Rc::new(FontInfo::load(doc, font));
        while self.entries.len() >= FONT_CACHE_LIMIT {
            if self.order.is_empty() {
                break;
            }
            let oldest = self.order.remove(0);
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, Rc::clone(&font));
        self.order.push(key);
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

    fn page_lines(&mut self, page_id: ObjectId) -> Vec<ExtractedLine> {
        let resources = Resources::for_page(self.doc, page_id);
        let Ok(data) = self
            .doc
            .get_page_content_with_limit(page_id, lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE)
        else {
            return Vec::new();
        };
        let Ok(content) = Content::decode(&data) else {
            return Vec::new();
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
        order_page_lines(renderer.output.finish())
    }

    pub(crate) fn page_text(&mut self, page_id: ObjectId) -> String {
        let lines = self.page_lines(page_id);
        let mut out = String::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                // Pieces of one row that are not columns (a running head and
                // its page number) are one line again.
                let prev = &lines[i - 1];
                let same_row = prev.horizontal
                    && line.horizontal
                    && (line.y - prev.y).abs() <= line.em.max(prev.em) * LINE_GAP_EM
                    && line.x0 >= prev.x1;
                out.push(if same_row { ' ' } else { '\n' });
            }
            out.push_str(&line.text);
        }
        out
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

/// One visual text line with enough geometry to reorder columns.
struct ExtractedLine {
    text: String,
    x0: f64,
    x1: f64,
    y: f64,
    em: f64,
    horizontal: bool,
    seq: usize,
}

struct TextOutput {
    lines: Vec<ExtractedLine>,
    current: Option<ExtractedLine>,
    has_text: bool,
    last_origin: (f64, f64),
    last_end: (f64, f64),
    last_dir: (f64, f64),
    last_em_x: f64,
    last_em_y: f64,
    next_seq: usize,
}

impl Default for TextOutput {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            current: None,
            has_text: false,
            last_origin: (0.0, 0.0),
            last_end: (0.0, 0.0),
            last_dir: (1.0, 0.0),
            last_em_x: 0.0,
            last_em_y: 0.0,
            next_seq: 0,
        }
    }
}

impl TextOutput {
    fn finish_line(&mut self) {
        if let Some(line) = self.current.take() {
            if !line.text.is_empty() {
                self.lines.push(line);
            }
        }
    }

    fn finish(mut self) -> Vec<ExtractedLine> {
        self.finish_line();
        resolve_narrow_gaps(&mut self.lines);
        self.lines
    }

    fn before_glyph(&mut self, origin: (f64, f64), dir: (f64, f64), em_x: f64, em_y: f64) {
        if self.has_text {
            let perp = (origin.0 - self.last_origin.0) * -self.last_dir.1
                + (origin.1 - self.last_origin.1) * self.last_dir.0;
            let line_em = em_y.max(self.last_em_y).max(1e-3);
            if perp.abs() > line_em * LINE_GAP_EM {
                self.finish_line();
            } else {
                let advance =
                    (origin.0 - self.last_end.0) * dir.0 + (origin.1 - self.last_end.1) * dir.1;
                let space_em = em_x.max(self.last_em_x).max(1e-3);
                let horizontal = dir.0.abs() > 0.9 && self.last_dir.0.abs() > 0.9;
                if advance > space_em * COLUMN_GAP_EM && horizontal {
                    // A wide horizontal jump on the same baseline is a column
                    // gutter: keep the two sides as separate lines so the
                    // page can be put back in reading order.
                    self.finish_line();
                } else if advance > space_em * NARROW_GAP_EM {
                    if let Some(line) = &mut self.current {
                        if !line.text.ends_with(char::is_whitespace) {
                            line.text.push(if advance > space_em * SPACE_GAP_EM {
                                ' '
                            } else {
                                NARROW_GAP
                            });
                        }
                    }
                }
            }
        }
        match &mut self.current {
            Some(line) => {
                if origin.0 < line.x0 {
                    line.x0 = origin.0;
                }
                if origin.0 > line.x1 {
                    line.x1 = origin.0;
                }
                if em_y > line.em {
                    line.em = em_y;
                }
            }
            None => {
                self.current = Some(ExtractedLine {
                    text: String::new(),
                    x0: origin.0,
                    x1: origin.0,
                    y: origin.1,
                    em: em_y.max(1e-3),
                    horizontal: dir.0.abs() > 0.9,
                    seq: self.next_seq,
                });
                self.next_seq += 1;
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
        let Some(line) = &mut self.current else {
            return;
        };
        if self.has_text
            && glyph.chars().all(char::is_whitespace)
            && line.text.chars().last().is_some_and(char::is_whitespace)
        {
            return;
        }
        if glyph.starts_with(char::is_whitespace) && line.text.ends_with(NARROW_GAP) {
            line.text.pop();
        }
        line.text.push_str(glyph);
        self.has_text = true;
    }

    fn after_glyph(&mut self, end: (f64, f64)) {
        self.last_end = end;
        if let Some(line) = &mut self.current {
            if end.0 > line.x1 {
                line.x1 = end.0;
            }
        }
    }

    fn ensure_newline(&mut self) {
        self.finish_line();
    }
}

/// Turns each narrow gap into a space or into nothing. A page set with narrow
/// word spaces cuts at whole words; a page with loose letters cuts off
/// one- and two-letter pieces ("o f", "fe ar").
fn resolve_narrow_gaps(lines: &mut [ExtractedLine]) {
    const MIN_GAPS: usize = 4;
    let is_cut = |c: char| c == NARROW_GAP || c.is_whitespace();
    let (mut gaps, mut stubs) = (0usize, 0usize);
    for line in lines.iter() {
        for (at, _) in line.text.match_indices(NARROW_GAP) {
            let left = line.text[..at].chars().rev().take_while(|&c| !is_cut(c));
            gaps += 1;
            stubs += usize::from(left.filter(|c| c.is_alphabetic()).count() <= 2);
        }
    }
    let word_spaces = gaps >= MIN_GAPS && stubs * 5 < gaps * 2;
    for line in lines.iter_mut().filter(|l| l.text.contains(NARROW_GAP)) {
        let mut out = String::with_capacity(line.text.len());
        let mut chars = line.text.chars().peekable();
        while let Some(c) = chars.next() {
            if c != NARROW_GAP {
                out.push(c);
                continue;
            }
            let (prev, next) = (out.chars().last(), chars.peek().copied());
            let inside = |c: Option<char>| {
                c.is_none_or(|c| matches!(c, '—' | '–' | '-' | '(' | '[' | '“' | '‘' | '~'))
            };
            let after_stop = prev.is_some_and(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'))
                && next.is_some_and(char::is_alphabetic);
            if after_stop
                || (word_spaces && !inside(prev) && next.is_some_and(char::is_alphanumeric))
            {
                out.push(' ');
            }
        }
        line.text = out;
    }
}

/// Put the lines of one page into reading order. Two-column pages (drawn
/// row by row or column by column) are detected from their x geometry and
/// read left column first, then right column, with full-width headers and
/// footers kept at the top and bottom.
fn order_page_lines(lines: Vec<ExtractedLine>) -> Vec<ExtractedLine> {
    let lines: Vec<ExtractedLine> = lines
        .into_iter()
        .filter(|line| !line.text.trim().is_empty())
        .collect();
    if lines.len() < 4 || lines.iter().any(|line| !line.horizontal) {
        return lines;
    }
    let min_x = lines.iter().map(|l| l.x0).fold(f64::INFINITY, f64::min);
    let max_x = lines.iter().map(|l| l.x1).fold(f64::NEG_INFINITY, f64::max);
    let span = max_x - min_x;
    if !span.is_finite() || span <= 0.0 {
        return lines;
    }
    let mut intervals: Vec<(f64, f64)> = lines
        .iter()
        .filter(|l| l.x1 - l.x0 <= span * 0.72)
        .map(|l| (l.x0, l.x1))
        .collect();
    if intervals.len() < 4 {
        return lines;
    }
    intervals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (start, end) in intervals {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 + span * 0.002 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    let mut best_gap: Option<(f64, f64, f64)> = None;
    for pair in merged.windows(2) {
        let (gap_start, gap_end) = (pair[0].1, pair[1].0);
        let width = gap_end - gap_start;
        let center = (gap_start + gap_end) / 2.0;
        if width <= span * 0.015 || center < min_x + span * 0.18 || center > max_x - span * 0.18 {
            continue;
        }
        if best_gap.is_none_or(|(_, _, best)| width > best) {
            best_gap = Some((gap_start, gap_end, width));
        }
    }
    let Some((gap_start, gap_end, _)) = best_gap else {
        return lines;
    };
    let split = (gap_start + gap_end) / 2.0;
    let mut left_idx = Vec::new();
    let mut right_idx = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.x1 <= split {
            left_idx.push(idx);
        } else if line.x0 >= split {
            right_idx.push(idx);
        }
    }
    if left_idx.len() < 2 || right_idx.len() < 2 {
        return lines;
    }
    let y_range = |indices: &[usize]| {
        let mut low = f64::INFINITY;
        let mut high = f64::NEG_INFINITY;
        for &idx in indices {
            low = low.min(lines[idx].y);
            high = high.max(lines[idx].y);
        }
        (low, high)
    };
    let (left_low, left_high) = y_range(&left_idx);
    let (right_low, right_high) = y_range(&right_idx);
    let overlap = left_high.min(right_high) - left_low.max(right_low);
    if overlap <= 0.0 {
        return lines;
    }
    let max_em = lines.iter().map(|l| l.em).fold(0.0, f64::max).max(1.0);
    let near_y = |y: f64, indices: &[usize]| {
        indices
            .iter()
            .any(|&idx| (lines[idx].y - y).abs() <= max_em * 2.0)
    };
    let mut paired: Vec<usize> = Vec::new();
    for &idx in &left_idx {
        if near_y(lines[idx].y, &right_idx) {
            paired.push(idx);
        }
    }
    for &idx in &right_idx {
        if near_y(lines[idx].y, &left_idx) {
            paired.push(idx);
        }
    }
    if paired.is_empty() {
        return lines;
    }
    let body_top = paired
        .iter()
        .map(|&idx| lines[idx].y)
        .fold(f64::NEG_INFINITY, f64::max);
    let body_bottom = paired
        .iter()
        .map(|&idx| lines[idx].y)
        .fold(f64::INFINITY, f64::min);
    let edge = max_em * 0.6;
    let mid_y = (body_top + body_bottom) / 2.0;
    let mut top_page = Vec::new();
    let mut left_col = Vec::new();
    let mut right_col = Vec::new();
    let mut bottom_page = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.y > body_top + edge {
            top_page.push(idx);
        } else if line.y < body_bottom - edge {
            bottom_page.push(idx);
        } else if line.x1 <= split {
            left_col.push(idx);
        } else if line.x0 >= split {
            right_col.push(idx);
        } else if line.y > mid_y {
            top_page.push(idx);
        } else {
            bottom_page.push(idx);
        }
    }
    let sort_page = |indices: &mut Vec<usize>| {
        indices.sort_by(|&a, &b| {
            lines[b]
                .y
                .partial_cmp(&lines[a].y)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(lines[a].seq.cmp(&lines[b].seq))
        });
    };
    let sort_column = |indices: &mut Vec<usize>| {
        indices.sort_by(|&a, &b| {
            lines[b]
                .y
                .partial_cmp(&lines[a].y)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(lines[a].seq.cmp(&lines[b].seq))
        });
    };
    sort_page(&mut top_page);
    sort_column(&mut left_col);
    sort_column(&mut right_col);
    sort_page(&mut bottom_page);
    let order: Vec<usize> = top_page
        .into_iter()
        .chain(left_col)
        .chain(right_col)
        .chain(bottom_page)
        .collect();
    let mut slots: Vec<Option<ExtractedLine>> = lines.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|idx| slots[idx].take())
        .collect()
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
                output.after_glyph(end_origin);
            }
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
        Some(
            'i' | 'l' | 'j' | 't' | 'f' | 'r' | 'I' | '1' | '.' | ',' | ':' | ';' | '\'' | '!'
            | '|',
        ) => 0.30,
        Some('m' | 'w' | 'M' | 'W') => 0.80,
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

#[cfg(test)]
mod tests {
    use super::{drop_pdf_images, parse_cmap};
    use lopdf::{dictionary, Object, Stream};

    #[test]
    fn cmap_ranges_and_bfchar_overrides_decode_without_expanding() {
        let data = b"1 begincodespacerange <0000> <FFFF> endcodespacerange\n\
                     1 beginbfrange <0000> <FFFF> <0000> endbfrange\n\
                     1 beginbfchar <0041> <0058> endbfchar\n";
        let cmap = parse_cmap(data);
        let mut text = String::new();
        assert!(cmap.write_unicode(0x0048, 2, &mut text));
        assert_eq!(text, "H");
        text.clear();
        assert!(cmap.write_unicode(0x0041, 2, &mut text));
        assert_eq!(text, "X");
        text.clear();
        assert!(cmap.write_unicode(0x0042, 2, &mut text));
        assert_eq!(text, "B");
    }

    #[test]
    fn cmap_ranges_decode_offsets_arrays_and_ligatures() {
        let data = b"1 begincodespacerange <00> <FF> endcodespacerange\n\
                     2 beginbfrange\n\
                     <20> <25> <0041>\n\
                     <30> <31> [<00660069> <0042>]\n\
                     endbfrange\n";
        let cmap = parse_cmap(data);
        let mut text = String::new();
        assert!(cmap.write_unicode(0x20, 1, &mut text));
        assert_eq!(text, "A");
        text.clear();
        assert!(cmap.write_unicode(0x25, 1, &mut text));
        assert_eq!(text, "F");
        text.clear();
        assert!(cmap.write_unicode(0x30, 1, &mut text));
        assert_eq!(text, "fi");
        text.clear();
        assert!(cmap.write_unicode(0x31, 1, &mut text));
        assert_eq!(text, "B");
    }

    #[test]
    fn drop_pdf_images_drops_images_but_keeps_form_xobjects() {
        let mut image = Object::Stream(Stream::new(
            dictionary! { "Subtype" => "Image" },
            vec![1, 2, 3],
        ));
        assert!(drop_pdf_images((1, 0), &mut image).is_none());
        let mut form = Object::Stream(Stream::new(dictionary! { "Subtype" => "Form" }, Vec::new()));
        assert!(drop_pdf_images((1, 0), &mut form).is_some());
    }
}
