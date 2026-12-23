//! Golden output for parsing and rich pagination. Hashes cover parsed
//! chapters, anchors, every rendered page paragraph/locator and every rich
//! layout box, so any change in page breaks, line positions or anchors fails.

use ruelle_core::layout::{
    self, FontFace, GlyphMeasure, LaidItem, RichLayoutRequest, RichPageLayout, RichUnit,
};
use ruelle_core::reader::{
    BookDocument, Layout, LineMeasure, PageFrame, Paginator, Typeface, TypographySettings,
};
use std::io::Write;

struct FixedGlyphMeasure;

impl GlyphMeasure for FixedGlyphMeasure {
    fn measure(&mut self, text: &str, face: FontFace, size: f32) -> f32 {
        let factor = match face {
            FontFace::Serif => 0.50,
            FontFace::SerifItalic => 0.51,
            FontFace::SerifBold => 0.52,
            FontFace::Sans => 0.52,
            FontFace::SansBold => 0.56,
            FontFace::Mono => 0.60,
            FontFace::Libron => 0.49,
            FontFace::LibronItalic => 0.50,
            FontFace::LibronBold => 0.53,
            FontFace::LibronBoldItalic => 0.54,
        };
        text.chars()
            .map(|c| if c == ' ' { size * 0.30 } else { size * factor })
            .sum()
    }
}

struct TestMeasure;

impl TestMeasure {
    fn wrap_fixed(text: &str, font_px: f32, max_w: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current = String::new();
        let mut width = 0.0f32;
        let mut m = FixedGlyphMeasure;
        let space = m.measure(" ", FontFace::Serif, font_px);
        for word in text.split_whitespace() {
            let ww = m.measure(word, FontFace::Serif, font_px);
            if !current.is_empty() && width + space + ww > max_w {
                lines.push(std::mem::take(&mut current));
                width = 0.0;
            }
            if ww > max_w {
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                    width = 0.0;
                }
                let mut piece = String::new();
                let mut pw = 0.0;
                for ch in word.chars() {
                    let cw = m.measure(&ch.to_string(), FontFace::Serif, font_px);
                    if !piece.is_empty() && pw + cw > max_w {
                        lines.push(std::mem::take(&mut piece));
                        pw = 0.0;
                    }
                    piece.push(ch);
                    pw += cw;
                }
                if !piece.is_empty() {
                    current = piece;
                    width = pw;
                }
                continue;
            }
            if !current.is_empty() {
                current.push(' ');
                width += space;
            }
            current.push_str(word);
            width += ww;
        }
        if !current.is_empty() {
            lines.push(current);
        }
        lines
    }
}

impl LineMeasure for TestMeasure {
    fn wrap(&self, text: &str, _: Typeface, font_px: f32, max_w: f32) -> Vec<String> {
        Self::wrap_fixed(text, font_px, max_w)
    }
    fn rich_layout_supported(&self) -> bool {
        true
    }
    fn layout_rich(&self, request: &RichLayoutRequest<'_>) -> Option<Vec<LaidItem>> {
        let mut m = FixedGlyphMeasure;
        Some(layout::layout_paragraph(request, &mut m))
    }
    fn measure_rich(
        &self,
        request: &RichLayoutRequest<'_>,
        byte_start: usize,
        byte_end: usize,
        char_start: u32,
        _char_end: u32,
    ) -> f32 {
        let mut m = FixedGlyphMeasure;
        layout::measure_rich_range(request, byte_start, byte_end, char_start, &mut m)
    }
    fn measure_face(&self, text: &str, face: FontFace, size_px: f32) -> f32 {
        let mut m = FixedGlyphMeasure;
        m.measure(text, face, size_px)
    }
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const WORDS: &[&str] = &[
    "the",
    "and",
    "of",
    "to",
    "in",
    "a",
    "is",
    "that",
    "for",
    "it",
    "with",
    "as",
    "was",
    "on",
    "book",
    "page",
    "reader",
    "quiet",
    "light",
    "paper",
    "margin",
    "thought",
    "river",
    "winter",
    "extraordinary",
    "understanding",
    "communication",
    "hyphenation",
    "architecture",
    "international",
    "configuration",
    "characteristic",
    "demonstration",
    "implementation",
    "documentation",
    "comprehension",
    "distribution",
    "environment",
    "particularly",
    "consideration",
    "representative",
    "responsibility",
    "administration",
    "investigation",
    "remarkable",
    "foundation",
    "generation",
    "imagination",
    "knowledge",
    "landscape",
    "movement",
    "navigation",
    "observation",
    "paragraph",
    "question",
    "remember",
    "sentence",
    "together",
    "wonderful",
    "yesterday",
    "afternoon",
    "beautiful",
    "challenge",
    "different",
];

const GREEK: &[&str] = &[
    "Ἑλληνικὴ",
    "βιβλιοθήκη",
    "καὶ",
    "λόγος",
    "hyphenation",
    "ἀρετὴ",
    "σοφία",
    "διάλογος",
];

fn sentence(rng: &mut Rng, non_ascii: bool) -> String {
    let len = 4 + rng.below(8);
    let mut out = String::new();
    for i in 0..len {
        if i > 0 {
            out.push(' ');
        }
        let w = if non_ascii && rng.below(4) == 0 {
            rng.pick(GREEK)
        } else {
            rng.pick(WORDS)
        };
        if i == 0 {
            let mut c = w.chars();
            if let Some(f) = c.next() {
                out.extend(f.to_uppercase());
                out.push_str(c.as_str());
            }
        } else {
            out.push_str(w);
        }
    }
    out.push_str(if rng.below(4) == 0 { "? " } else { ". " });
    out
}

fn paragraph(rng: &mut Rng, non_ascii: bool) -> String {
    let n = 2 + rng.below(4);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(&sentence(rng, non_ascii));
    }
    s.trim_end().to_string()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn chapter_html(ch: usize, rng: &mut Rng, variant: usize, non_ascii: bool) -> String {
    let mut body = format!("<h1>Chapter {} — {}</h1>", ch + 1, rng.pick(WORDS));
    for p in 0..40 {
        if p % 13 == 3 {
            body.push_str(&format!("<h2>{}</h2>", rng.pick(WORDS)));
        } else if p % 17 == 5 {
            body.push_str("<table><tr><th>Name</th><th>Count</th><th>Note</th></tr>");
            for r in 0..4 {
                let d = paragraph(rng, non_ascii);
                body.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                    rng.pick(WORDS),
                    r * 3 + ch,
                    esc(&d)
                ));
            }
            body.push_str("</table>");
        } else if p % 19 == 7 {
            body.push_str("<pre><code>    let value = compute(alpha_one, beta_two); // sample line with punctuation\n    if (value &gt; 10) { return value; }\n</code></pre>");
        } else if p % 23 == 9 {
            body.push_str("<ul>");
            for _ in 0..4 {
                body.push_str(&format!("<li>{}</li>", esc(&paragraph(rng, non_ascii))));
            }
            body.push_str("</ul>");
        } else if p % 29 == 11 && variant != 2 {
            body.push_str("<figure><img src=\"images/fig.svg\" width=\"240\" height=\"180\"/><figcaption>A caption sentence with words.</figcaption></figure>");
            body.push_str("<p>Before <img src=\"images/icon.svg\" width=\"20\" height=\"20\"/> after icon words.</p>");
        } else if p % 21 == 13 && variant == 1 {
            body.push_str(&format!(
                "<blockquote><p>{}</p></blockquote><dl><dt>Term</dt><dd>{}</dd></dl>",
                esc(&paragraph(rng, non_ascii)),
                esc(&paragraph(rng, non_ascii))
            ));
        } else {
            let text = paragraph(rng, non_ascii);
            let p_html = if p % 7 == 0 && variant != 2 {
                let mut words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
                if words.len() > 3 {
                    let at = 1 + p % (words.len() - 2);
                    if p % 14 == 0 {
                        words[at] = format!("<em>{}</em>", words[at]);
                    } else {
                        words[at] = format!("<strong>{}</strong>", words[at]);
                    }
                }
                words.join(" ")
            } else if p % 11 == 0 {
                format!("{}&nbsp;tail &shy;word", esc(&text))
            } else if p % 6 == 0 {
                format!(
                    "{} <span class=\"smallcaps\">small caps words</span>",
                    esc(&text)
                )
            } else {
                esc(&text)
            };
            body.push_str(&format!("<p>{p_html}</p>"));
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Chapter {}</title></head><body>{body}</body></html>",
        ch + 1
    )
}

fn build_epub(dir: &std::path::Path, seed: u64, variant: usize, lang: &str) -> BookDocument {
    let path = dir.join(format!("book-{variant}.epub"));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("META-INF/container.xml", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut rng = Rng::new(seed);
    let chapters = 4 + variant;
    let non_ascii = variant == 2;
    for ch in 0..chapters {
        let html = chapter_html(ch, &mut rng, variant, non_ascii);
        zip.start_file(format!("OEBPS/ch{ch}.xhtml"), opts).unwrap();
        zip.write_all(html.as_bytes()).unwrap();
        manifest.push_str(&format!(
            "<item id=\"ch{ch}\" href=\"ch{ch}.xhtml\" media-type=\"application/xhtml+xml\"/>"
        ));
        spine.push_str(&format!("<itemref idref=\"ch{ch}\"/>"));
    }
    for (name, w, h) in [("fig.svg", 240, 180), ("icon.svg", 20, 20)] {
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\"/>"
        );
        zip.start_file(format!("OEBPS/images/{name}"), opts)
            .unwrap();
        zip.write_all(svg.as_bytes()).unwrap();
        manifest.push_str(&format!(
            "<item id=\"{}\" href=\"images/{name}\" media-type=\"image/svg+xml\"/>",
            name.trim_end_matches(".svg")
        ));
    }
    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\"><metadata><title>Golden {variant}</title><creator>Tester</creator><language>{lang}</language></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"
    );
    zip.start_file("OEBPS/content.opf", opts).unwrap();
    zip.write_all(opf.as_bytes()).unwrap();
    zip.finish().unwrap();
    BookDocument::open(&path).unwrap()
}

struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn str(&mut self, s: &str) {
        self.usize(s.len());
        self.bytes(s.as_bytes());
    }
    fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(s) => {
                self.u64(1);
                self.str(s);
            }
            None => self.u64(0),
        }
    }
}

fn hash_layout(layout: &RichPageLayout, h: &mut Fnv) {
    h.usize(layout.units.len());
    for unit in &layout.units {
        match unit {
            RichUnit::Line(l) => {
                h.u64(1);
                h.u32(l.paragraph_index);
                h.u32(l.start_char);
                h.u32(l.end_char);
                h.u32(l.start_byte);
                h.u32(l.end_byte);
                h.f32(l.x);
                h.f32(l.baseline);
                h.f32(l.width);
                h.f32(l.extra_space);
                h.f32(l.font_size);
                h.u64(l.flags as u64);
            }
            RichUnit::Image(i) => {
                h.u64(2);
                h.str(&i.href);
                h.str(&i.alt);
                h.f32(i.x);
                h.f32(i.y);
                h.f32(i.width);
                h.f32(i.height);
            }
            RichUnit::Rule(r) => {
                h.u64(3);
                h.f32(r.x);
                h.f32(r.y);
                h.f32(r.width);
                h.f32(r.height);
            }
            RichUnit::InlineImage(i) => {
                h.u64(4);
                h.u32(i.paragraph_index);
                h.u32(i.image_index);
                h.u32(i.at_char);
                h.u32(i.line_index);
                h.f32(i.x);
                h.f32(i.y);
                h.f32(i.width);
                h.f32(i.height);
                h.f32(i.advance);
            }
            RichUnit::TableLabel(l) => {
                h.u64(5);
                h.f32(l.x);
                h.f32(l.baseline);
                h.f32(l.font_size);
                h.str(&l.text);
            }
        }
    }
}

fn page_hashes(doc: &BookDocument, typo: &TypographySettings) -> Vec<u64> {
    let frame = PageFrame {
        first_baseline: 36.0 + typo.font_size_px,
        last_baseline: 1448.0 - 36.0,
        paragraph_gap: typo.font_size_px * 0.52,
    };
    let measure = TestMeasure;
    let pages = Paginator::paginate_with(
        doc,
        1072,
        1448,
        typo,
        Some(Layout {
            measure: &measure,
            frame,
        }),
    );
    let (_, layouts) = layout::rich_pages_for(doc, 1072, 1448, typo, frame).unwrap();
    assert_eq!(pages.len(), layouts.len());
    pages
        .iter()
        .zip(layouts.iter())
        .map(|(page, layout)| {
            let mut h = Fnv::new();
            h.usize(page.global_page_index);
            h.usize(page.chapter_index);
            h.str(&page.chapter_title);
            h.str(&page.locator);
            h.usize(page.paragraphs.len());
            for pp in &page.paragraphs {
                h.usize(pp.paragraph_index);
                h.usize(pp.start_char);
                h.str(&pp.text);
            }
            hash_layout(layout, &mut h);
            h.0
        })
        .collect()
}

fn full_hash(doc: &BookDocument, typo: &TypographySettings) -> u64 {
    let mut h = Fnv::new();
    h.str(&doc.title);
    h.str(&doc.author);
    h.usize(doc.chapters.len());
    for ch in &doc.chapters {
        h.usize(ch.index);
        h.usize(ch.spine_index);
        h.str(&ch.title);
        h.str(&ch.href);
        h.usize(ch.paragraphs.len());
        for p in &ch.paragraphs {
            h.str(p);
        }
    }
    h.usize(doc.toc.len());
    for t in &doc.toc {
        h.str(&t.title);
        h.usize(t.chapter_index);
    }
    if let Some(rich) = doc.rich.as_ref() {
        h.str(&format!("{:?}", rich.chapters));
    }
    // Anchors for a spread of paragraphs (used by highlights and sync).
    for (ci, ch) in doc.chapters.iter().enumerate() {
        for pi in (0..ch.paragraphs.len()).step_by(7) {
            let text = &ch.paragraphs[pi];
            let chars: Vec<char> = text.chars().collect();
            let start = chars.len().min(3);
            let end = (start + 7).min(chars.len());
            let anchor = doc.build_anchor(ci, pi, start, end);
            h.str(&anchor.selected_text);
            h.opt_str(anchor.cfi_range.as_deref());
            h.opt_str(anchor.source_anchor_value.as_deref());
            h.opt_str(anchor.context_before.as_deref());
            h.opt_str(anchor.context_after.as_deref());
        }
    }
    for page in page_hashes(doc, typo) {
        h.u64(page);
    }
    h.0
}

fn settings() -> Vec<(&'static str, TypographySettings)> {
    let mut out = Vec::new();
    let base = TypographySettings::default();
    out.push(("default", base.clone()));
    let mut larger = base.clone();
    larger.increase_font();
    out.push(("font_larger", larger));
    let mut smaller = base.clone();
    smaller.decrease_font();
    out.push(("font_smaller", smaller));
    let mut margin = base.clone();
    margin.cycle_margin();
    out.push(("margin", margin));
    let mut line_h = base.clone();
    line_h.cycle_line_height();
    out.push(("line_height", line_h));
    let mut sans = base.clone();
    sans.typeface = Typeface::Sans;
    out.push(("sans", sans));
    out.push(("dpi227", base.scaled_for_dpi(227)));
    out
}

#[test]
fn golden_layout_output_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let books = [
        ("mixed-en", 0xa11ce_u64, 0usize, "en"),
        ("structures-en", 0xb0bc_u64, 1usize, "en"),
        ("greek-mixed", 0xc0ffee_u64, 2usize, "en"),
    ];
    let mut records = Vec::new();
    for (name, seed, variant, lang) in books {
        let doc = build_epub(dir.path(), seed, variant, lang);
        for (setting, typo) in settings() {
            let hash = full_hash(&doc, &typo);
            records.push((name, setting, hash));
        }
    }
    // Expected values are filled from the layout code after full pages were
    // stretched to the bottom margin. They are stored below as a table so any divergence names the
    // exact book and setting.
    const EXPECTED: &[(&str, &str, u64)] = &[
        ("mixed-en", "default", 0x89c9782c4fcb3516),
        ("mixed-en", "font_larger", 0x44b0b1ecc146cdfc),
        ("mixed-en", "font_smaller", 0xd6069e960018a6f2),
        ("mixed-en", "margin", 0xb12db17ed7e3c6e2),
        ("mixed-en", "line_height", 0xc6f4906bc908a118),
        ("mixed-en", "sans", 0x658373299801c65e),
        ("mixed-en", "dpi227", 0x067000c61cea8cf9),
        ("structures-en", "default", 0xc3afbb11264af551),
        ("structures-en", "font_larger", 0x5a5885b47c73b6fb),
        ("structures-en", "font_smaller", 0x2d71ddbe1fc801df),
        ("structures-en", "margin", 0x1264ddba1c6c2f0d),
        ("structures-en", "line_height", 0xb45b4703517ec1e7),
        ("structures-en", "sans", 0x71bf22c668007a11),
        ("structures-en", "dpi227", 0x89c73af04452caf5),
        ("greek-mixed", "default", 0x66e642c602b83d8a),
        ("greek-mixed", "font_larger", 0x92ad7b9d5ba0b7e5),
        ("greek-mixed", "font_smaller", 0x8fc6ed5f6ff54db7),
        ("greek-mixed", "margin", 0x72f7abada61b214e),
        ("greek-mixed", "line_height", 0x914800986dc92b7b),
        ("greek-mixed", "sans", 0x0ba33f8163b93140),
        ("greek-mixed", "dpi227", 0x961299f1e3182be0),
    ];
    for &(name, setting, hash) in EXPECTED {
        let (_, _, actual) = records
            .iter()
            .find(|(n, s, _)| *n == name && *s == setting)
            .unwrap_or_else(|| panic!("missing golden {name}:{setting}"));
        assert_eq!(
            *actual, hash,
            "golden layout changed for {name}:{setting} (got 0x{actual:016x} expected 0x{hash:016x})"
        );
    }
    assert_eq!(EXPECTED.len(), records.len());
}
