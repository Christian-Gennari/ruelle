use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream, StringFormat};
use ruelle_core::reader::BookDocument;
use std::time::{Duration, Instant};

const PAGES: usize = 400;

fn vm_hwm_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmHWM:")
                .and_then(|value| value.split_whitespace().next())
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}

fn identity_to_unicode_cmap() -> Vec<u8> {
    b"/CIDInit /ProcSet findresource begin\n\
      12 dict begin\n\
      begincmap\n\
      /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
      /CMapName /Adobe-Identity-UCS def\n\
      /CMapType 2 def\n\
      1 begincodespacerange\n\
      <0000> <FFFF>\n\
      endcodespacerange\n\
      1 beginbfrange\n\
      <0000> <FFFF> <0000>\n\
      endbfrange\n\
      endcmap\n\
      CMapName currentdict /CMap defineresource pop\n\
      end\n\
      end\n"
        .to_vec()
}

fn text_code_units(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .flat_map(|unit| unit.to_be_bytes())
        .collect()
}

fn build_many_font_pdf(path: &std::path::Path) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let cmap = identity_to_unicode_cmap();
    let mut page_ids = Vec::with_capacity(PAGES);
    for number in 1..=PAGES {
        let mut to_unicode = Stream::new(dictionary! {}, cmap.clone());
        to_unicode.compress().unwrap();
        let to_unicode_id = doc.add_object(to_unicode);
        let descendant_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType0",
            "BaseFont" => "OCRFont",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "DW" => 1000,
        });
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "OCRFont",
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![descendant_id.into()],
            "ToUnicode" => to_unicode_id,
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![50.into(), 700.into()]),
                Operation::new(
                    "Tj",
                    vec![Object::String(
                        text_code_units(&format!(
                            "Hello page {number}. This line is long enough that the layout pass \
                             does not take it for a running head."
                        )),
                        StringFormat::Hexadecimal,
                    )],
                ),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        page_ids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids,
            "Count" => PAGES as i64,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

#[test]
fn many_per_page_full_range_cmaps_stay_within_memory_and_time_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("many-fonts.pdf");
    build_many_font_pdf(&path);

    let before_kb = vm_hwm_kb();
    let start = Instant::now();
    let doc = BookDocument::open(&path).unwrap();
    let elapsed = start.elapsed();
    let growth_mb = vm_hwm_kb().saturating_sub(before_kb) as f64 / 1024.0;

    // Consecutive PDF pages flow in one chapter unless an outline/heading
    // starts a new one; every page's words are still present.
    for page in 1..=PAGES {
        let needle = format!("Hello page {page}.");
        assert!(
            doc.chapters
                .iter()
                .any(|c| c.paragraphs.iter().any(|p| p.contains(&needle))),
            "page {page} missing"
        );
    }
    assert!(
        growth_mb < 60.0,
        "VmHWM growth was {growth_mb:.1} MB (limit 60 MB)"
    );
    assert!(
        elapsed < Duration::from_secs(60),
        "extraction took {elapsed:?}"
    );
}
