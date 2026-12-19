//! PDF page rendering: background worker, crop boxes, scan normalisation,
//! bounded page cache, and JPEG reduced-size decoding for scans.
//!
//! Pure CPU code: no framebuffer, EPDC or platform dependencies.

use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::content::UntypedIter;
use hayro::hayro_syntax::object::{Name, Object};
use hayro::hayro_syntax::page::{Page, Rotation};
use hayro::hayro_syntax::{Filter, Pdf};
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{render_into, RenderCache, RenderSettings};
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::reader::BookDocument;

/// Maximum PDF page side in points (about 26 metres): anything larger is refused.
const MAX_PAGE_POINTS: f32 = 100_000.0;
/// Maximum decoded image side (pixels) the regular renderer will accept.
const MAX_IMAGE_SIDE: u32 = 30_000;
/// Maximum decoded image pixels for the regular renderer.
const MAX_IMAGE_PIXELS: u64 = 60_000_000;
/// Maximum grey output side (pixels): covers every Kobo panel and a bit more.
const MAX_OUTPUT_SIDE: u32 = 4096;
/// Maximum grey pages held in memory.
pub const PDF_PAGE_CACHE_CAPACITY: usize = 3;

/// Which reader view a PDF opens in (kept per book).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfViewMode {
    #[default]
    Page,
    Text,
}

impl PdfViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Text => "text",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Self::Text,
            _ => Self::Page,
        }
    }
}

/// Zoom mode for PDF page view (kept per book).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PdfZoom {
    #[default]
    FitPage,
    FitWidth,
}

impl PdfZoom {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FitPage => "fit_page",
            Self::FitWidth => "fit_width",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fit_width" | "width" => Self::FitWidth,
            _ => Self::FitPage,
        }
    }
}

/// Normalised crop box of a rendered page (0..1 in page orientation coords).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfCropBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl PdfCropBox {
    pub const FULL: Self = Self {
        x0: 0.0,
        y0: 0.0,
        x1: 1.0,
        y1: 1.0,
    };

    /// Union of content boxes: the larger box, so nothing is cut.
    pub fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    pub fn is_full(self) -> bool {
        (self.x0 - 0.0).abs() < 1e-4
            && (self.y0 - 0.0).abs() < 1e-4
            && (self.x1 - 1.0).abs() < 1e-4
            && (self.y1 - 1.0).abs() < 1e-4
    }

    fn clamp(self) -> Self {
        let x0 = self.x0.clamp(0.0, 1.0);
        let y0 = self.y0.clamp(0.0, 1.0);
        let x1 = self.x1.clamp(x0, 1.0);
        let y1 = self.y1.clamp(y0, 1.0);
        if x1 - x0 < 0.05 || y1 - y0 < 0.05 {
            return Self::FULL;
        }
        Self { x0, y0, x1, y1 }
    }

    pub fn pad(self, pad: f32) -> Self {
        Self {
            x0: self.x0 - pad,
            y0: self.y0 - pad,
            x1: self.x1 + pad,
            y1: self.y1 + pad,
        }
        .clamp()
    }
}

/// Union of sampled content boxes (used for odd and even page boxes).
pub fn union_crop_boxes(boxes: &[PdfCropBox]) -> PdfCropBox {
    if boxes.is_empty() {
        return PdfCropBox::FULL;
    }
    boxes
        .iter()
        .copied()
        .fold(boxes[0], |a, b| a.union(b))
        .clamp()
}

/// A rendered page as 8-bit grey pixels, viewport sized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GreyPage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Page identifier including zoom/viewport/part so stale renders never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PdfPageKey {
    pub page: usize,
    pub part: usize,
    pub width: u32,
    pub height: u32,
    pub zoom: PdfZoom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfRenderError {
    MissingPage,
    TooLarge,
    DecodeFailed,
    Panicked,
}

impl std::fmt::Display for PdfRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PdfRenderStats {
    pub generation: u64,
    pub rendered: u64,
    pub dropped: u64,
    pub errors: u64,
    pub cache_len: usize,
    pub max_cache_len: usize,
}

/// One job in the render queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RenderJob {
    generation: u64,
    key: PdfPageKey,
}

/// Coalescing render queue: a new request replaces every older pending job.
#[derive(Debug, Default)]
struct PdfRenderQueue {
    generation: u64,
    pending: VecDeque<RenderJob>,
}

impl PdfRenderQueue {
    fn request(&mut self, key: PdfPageKey, next: Option<PdfPageKey>, prev: Option<PdfPageKey>) {
        self.generation += 1;
        self.pending.clear();
        let generation = self.generation;
        self.pending.push_back(RenderJob { generation, key });
        if let Some(next) = next {
            self.pending.push_back(RenderJob {
                generation,
                key: next,
            });
        }
        if let Some(prev) = prev {
            self.pending.push_back(RenderJob {
                generation,
                key: prev,
            });
        }
    }

    fn pop(&mut self) -> Option<RenderJob> {
        while let Some(job) = self.pending.pop_front() {
            if job.generation == self.generation {
                return Some(job);
            }
        }
        None
    }

    fn is_current(&self, job: RenderJob) -> bool {
        job.generation == self.generation
    }
}

/// Small bounded LRU cache of rendered grey pages (at most 3 in memory).
#[derive(Debug, Default)]
pub struct PdfPageCache {
    entries: VecDeque<(PdfPageKey, Arc<GreyPage>)>,
}

impl PdfPageCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &PdfPageKey) -> Option<Arc<GreyPage>> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, p)| p.clone())
    }

    pub fn insert(&mut self, key: PdfPageKey, page: Arc<GreyPage>, protected: Option<PdfPageKey>) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        }
        self.entries.push_back((key, page));
        while self.entries.len() > PDF_PAGE_CACHE_CAPACITY {
            let evict = self
                .entries
                .iter()
                .position(|(k, _)| *k != key && Some(*k) != protected)
                .unwrap_or(0);
            self.entries.remove(evict);
        }
    }

    #[cfg(test)]
    fn max_len(&self) -> usize {
        self.entries.len()
    }
}

struct PdfShared {
    state: Mutex<WorkerState>,
    cv: Condvar,
    text: Mutex<TextState>,
    text_requested: AtomicBool,
    has_text: AtomicBool,
}

#[derive(Default)]
struct TextState {
    result: Option<Result<BookDocument, String>>,
}

struct WorkerState {
    queue: PdfRenderQueue,
    requested: Option<PdfPageKey>,
    cache: PdfPageCache,
    displayed: Option<(PdfPageKey, Arc<GreyPage>)>,
    failed_key: Option<PdfPageKey>,
    ack_failed: Option<PdfPageKey>,
    stats: PdfRenderStats,
    closed: bool,
}

/// Opened PDF held by a book: metadata, crop boxes, one background render
/// thread, and lazy background text extraction.
pub struct PdfBook {
    pub path: String,
    pub page_count: usize,
    page_sizes: Vec<Option<(f32, f32)>>,
    crops: [PdfCropBox; 2],
    shared: Arc<PdfShared>,
}

impl std::fmt::Debug for PdfBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PdfBook")
            .field("path", &self.path)
            .field("page_count", &self.page_count)
            .finish()
    }
}

impl Drop for PdfBook {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.closed = true;
            self.shared.cv.notify_all();
        }
    }
}

impl PdfBook {
    /// Open a PDF for page view. Parsing, metadata and crop sampling happen
    /// here; text extraction is never done on open.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, String> {
        let path_str = path.as_ref().to_string_lossy().into_owned();
        let data = std::fs::read(path.as_ref()).map_err(|e| format!("read pdf: {e}"))?;
        let pdf = Pdf::new(data).map_err(|e| format!("pdf: {e}"))?;
        let actual_pages = pdf.pages().len();
        let page_count = actual_pages.max(1);

        let mut page_sizes = Vec::with_capacity(actual_pages);
        for page in pdf.pages().iter() {
            let (w, h) = page.render_dimensions();
            let ok = w.is_finite()
                && h.is_finite()
                && w > 0.0
                && h > 0.0
                && w <= MAX_PAGE_POINTS
                && h <= MAX_PAGE_POINTS;
            page_sizes.push(ok.then_some((w, h)));
        }

        let has_text = pdf.pages().iter().any(|p| page_has_text(p, 0));
        let crops = sample_crop_boxes(&pdf);

        let shared = Arc::new(PdfShared {
            state: Mutex::new(WorkerState {
                queue: PdfRenderQueue::default(),
                requested: None,
                cache: PdfPageCache::new(),
                displayed: None,
                failed_key: None,
                ack_failed: None,
                stats: PdfRenderStats::default(),
                closed: false,
            }),
            cv: Condvar::new(),
            text: Mutex::new(TextState { result: None }),
            text_requested: AtomicBool::new(false),
            has_text: AtomicBool::new(has_text),
        });

        let worker_shared = shared.clone();
        let worker_crops = crops;
        thread::Builder::new()
            .name("pdf-render".into())
            .spawn(move || run_render_worker(pdf, worker_shared, worker_crops))
            .map_err(|e| format!("spawn pdf render: {e}"))?;

        Ok(Self {
            path: path_str,
            page_count,
            page_sizes,
            crops,
            shared,
        })
    }

    pub fn has_text(&self) -> bool {
        self.shared.has_text.load(Ordering::Relaxed)
    }

    pub fn set_has_text(&self, value: bool) {
        self.shared.has_text.store(value, Ordering::Relaxed);
    }

    pub fn crop_for_page(&self, page_index: usize) -> PdfCropBox {
        // Odd 1-based pages are even 0-based indices.
        if page_index % 2 == 0 {
            self.crops[0]
        } else {
            self.crops[1]
        }
    }

    pub fn page_size(&self, page_index: usize) -> Option<(f32, f32)> {
        self.page_sizes.get(page_index).copied().flatten()
    }

    pub fn parts_for_page(
        &self,
        page_index: usize,
        viewport_w: u32,
        viewport_h: u32,
        zoom: PdfZoom,
    ) -> usize {
        if zoom == PdfZoom::FitPage || viewport_w == 0 || viewport_h == 0 {
            return 1;
        }
        let Some((pw, ph)) = self.page_size(page_index) else {
            return 1;
        };
        let crop = self.crop_for_page(page_index);
        let cw = (crop.x1 - crop.x0) * pw;
        let ch = (crop.y1 - crop.y0) * ph;
        if cw <= 0.0 || ch <= 0.0 {
            return 1;
        }
        let scale = viewport_w as f32 / cw;
        let content_h = ch * scale;
        if content_h <= viewport_h as f32 + 0.5 {
            return 1;
        }
        let step = (viewport_h as f32 * 0.92).max(1.0);
        (((content_h - viewport_h as f32) / step).ceil() as usize + 1).max(1)
    }

    pub fn key_for(
        &self,
        page: usize,
        part: usize,
        viewport_w: u32,
        viewport_h: u32,
        zoom: PdfZoom,
    ) -> PdfPageKey {
        PdfPageKey {
            page: page.min(self.page_count.saturating_sub(1)),
            part,
            width: viewport_w,
            height: viewport_h,
            zoom,
        }
    }

    /// Current rendered page to show. `None` means show a blank page with the
    /// page number (before the first render or after a render error).
    pub fn displayed_page(&self) -> Option<(PdfPageKey, Arc<GreyPage>)> {
        let state = self.shared.state.lock().ok()?;
        state.displayed.clone()
    }

    pub fn failed_for(&self, key: &PdfPageKey) -> bool {
        self.shared
            .state
            .lock()
            .map(|s| s.failed_key == Some(*key))
            .unwrap_or(false)
    }

    pub fn stats(&self) -> PdfRenderStats {
        self.shared
            .state
            .lock()
            .map(|s| s.stats)
            .unwrap_or_default()
    }

    /// Request the page (and its next/previous neighbours) at the given view.
    /// Cheap and non-blocking. Identical repeat requests do nothing.
    pub fn request_page(
        &self,
        page: usize,
        part: usize,
        viewport_w: u32,
        viewport_h: u32,
        zoom: PdfZoom,
    ) {
        if viewport_w == 0 || viewport_h == 0 {
            return;
        }
        let page = page.min(self.page_count.saturating_sub(1));
        let parts = self.parts_for_page(page, viewport_w, viewport_h, zoom);
        let part = part.min(parts.saturating_sub(1));
        let key = self.key_for(page, part, viewport_w, viewport_h, zoom);
        let next = if part + 1 < parts {
            Some(self.key_for(page, part + 1, viewport_w, viewport_h, zoom))
        } else if page + 1 < self.page_count {
            Some(self.key_for(page + 1, 0, viewport_w, viewport_h, zoom))
        } else {
            None
        };
        let prev = if part > 0 {
            Some(self.key_for(page, part - 1, viewport_w, viewport_h, zoom))
        } else if page > 0 {
            let prev_page = page - 1;
            let prev_parts = self.parts_for_page(prev_page, viewport_w, viewport_h, zoom);
            Some(self.key_for(
                prev_page,
                prev_parts.saturating_sub(1),
                viewport_w,
                viewport_h,
                zoom,
            ))
        } else {
            None
        };
        let Ok(mut state) = self.shared.state.lock() else {
            return;
        };
        if state.requested == Some(key) {
            return;
        }
        state.requested = Some(key);
        state.queue.request(key, next, prev);
        state.stats.generation = state.queue.generation;
        if state.failed_key.is_some_and(|k| k != key) {
            state.failed_key = None;
        }
        if state.ack_failed.is_some_and(|k| k != key) {
            state.ack_failed = None;
        }
        self.shared.cv.notify_all();
    }

    /// Move a freshly rendered/failed page into `displayed` without blocking.
    /// Returns true when the visible page changed.
    pub fn poll_page(&self, key: &PdfPageKey) -> bool {
        let Ok(mut state) = self.shared.state.lock() else {
            return false;
        };
        if state.failed_key == Some(*key) {
            let changed = state.displayed.is_some() || state.ack_failed != Some(*key);
            state.displayed = None;
            state.ack_failed = Some(*key);
            return changed;
        }
        if let Some(page) = state.cache.get(key) {
            state.ack_failed = None;
            if state.displayed.as_ref().is_some_and(|(k, _)| k == key) {
                return false;
            }
            state.displayed = Some((*key, page));
            return true;
        }
        false
    }

    /// Ask for text extraction once. Runs on its own background thread.
    pub fn request_text(&self) {
        if self.shared.text_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let path = self.path.clone();
        let shared = self.shared.clone();
        let _ = thread::Builder::new()
            .name("pdf-text".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| BookDocument::open_pdf(&path)))
                    .unwrap_or_else(|_| {
                        Err(crate::reader::ReaderError::Pdf(
                            "text extraction panicked".into(),
                        ))
                    })
                    .map_err(|e| e.to_string());
                if let Ok(mut slot) = shared.text.lock() {
                    slot.result = Some(result);
                }
            });
    }

    pub fn text_requested(&self) -> bool {
        self.shared.text_requested.load(Ordering::Relaxed)
    }

    /// Take the extraction result when ready (non-blocking).
    pub fn take_text_result(&self) -> Option<Result<BookDocument, String>> {
        self.shared.text.lock().ok()?.result.take()
    }
}

// ---------------------------------------------------------------------------
// Crop sampling
// ---------------------------------------------------------------------------

fn sample_crop_boxes(pdf: &Pdf) -> [PdfCropBox; 2] {
    let pages = pdf.pages();
    let n = pages.len();
    if n == 0 {
        return [PdfCropBox::FULL; 2];
    }
    let mut indices = vec![0usize];
    if n > 1 {
        indices.push(1);
    }
    let extra = 4usize;
    for i in 0..extra {
        let idx = if extra == 1 {
            0
        } else {
            i * (n - 1) / (extra - 1)
        };
        if !indices.contains(&idx) {
            indices.push(idx);
        }
    }
    indices.truncate(6);
    indices.sort_unstable();

    let cache = RenderCache::new();
    let int_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let mut odd: Option<PdfCropBox> = None;
    let mut even: Option<PdfCropBox> = None;
    for &idx in &indices {
        let Some(page) = pdf.pages().get(idx) else {
            continue;
        };
        let box_ = catch_unwind(AssertUnwindSafe(|| {
            if full_page_image(page).is_some() {
                return PdfCropBox::FULL;
            }
            sample_page_content_box(page, &cache, &int_settings, &render_settings)
                .unwrap_or(PdfCropBox::FULL)
        }))
        .unwrap_or(PdfCropBox::FULL);
        let slot = if idx % 2 == 0 { &mut odd } else { &mut even };
        *slot = Some(match slot.take() {
            Some(existing) => existing.union(box_),
            None => box_,
        });
    }
    [
        odd.unwrap_or(PdfCropBox::FULL).clamp(),
        even.unwrap_or(PdfCropBox::FULL).clamp(),
    ]
}

fn sample_page_content_box<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    render_settings: &RenderSettings,
) -> Option<PdfCropBox> {
    let (pw, ph) = page.render_dimensions();
    if !pw.is_finite() || !ph.is_finite() || pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let max = pw.max(ph);
    let scale = (96.0 / max).min(1.0);
    let w = (pw * scale).ceil().max(1.0) as u32;
    let h = (ph * scale).ceil().max(1.0) as u32;
    if w > 512 || h > 512 {
        return None;
    }
    let transform = Affine::scale(scale as f64) * page.initial_transform(true).to_kurbo();
    let pixmap = render_rgba(
        page,
        cache,
        settings,
        render_settings,
        transform,
        w as u16,
        h as u16,
    )?;
    let data = pixmap.data_as_u8_slice();
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let r = data[i];
            let g = data[i + 1];
            let b = data[i + 2];
            if r < 244 || g < 244 || b < 244 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !found {
        return None;
    }
    let box_ = PdfCropBox {
        x0: min_x as f32 / w as f32,
        y0: min_y as f32 / h as f32,
        x1: (max_x + 1) as f32 / w as f32,
        y1: (max_y + 1) as f32 / h as f32,
    };
    Some(box_.pad(0.02))
}

// ---------------------------------------------------------------------------
// PDF content analysis: single full-page image (scans) and text presence
// ---------------------------------------------------------------------------

struct FullPageImage {
    width: u32,
    height: u32,
    /// JPEG bytes when the image is a single DCT stream.
    jpeg: Option<Vec<u8>>,
}

fn full_page_image(page: &Page<'_>) -> Option<FullPageImage> {
    if !matches!(page.rotation(), Rotation::None) {
        return None;
    }
    let mut stack: Vec<[f64; 6]> = Vec::new();
    let mut ctm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut image_name: Option<Name<'_>> = None;
    let mut image_ctm = ctm;
    let mut image_count = 0usize;
    let mut ops = page.operations();
    while let Some(instr) = ops.next() {
        let op = &instr.operator[..];
        let operands: Vec<&Object<'_>> = instr.operands().collect();
        match op {
            b"q" => stack.push(ctm),
            b"Q" => ctm = stack.pop().unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            b"cm" => {
                let nums: Vec<f64> = operands
                    .iter()
                    .filter_map(|o| match o {
                        Object::Number(n) => Some(n.as_f32() as f64),
                        _ => None,
                    })
                    .collect();
                if nums.len() != 6 {
                    return None;
                }
                let m = [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]];
                ctm = mul_affine(m, ctm);
            }
            b"Do" => {
                image_count += 1;
                if image_count > 1 {
                    return None;
                }
                image_name = match operands.first() {
                    Some(Object::Name(n)) => Some(n.clone()),
                    _ => return None,
                };
                image_ctm = ctm;
            }
            b"BI" | b"Tj" | b"TJ" | b"'" | b"\"" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B"
            | b"B*" | b"b" | b"b*" | b"sh" => return None,
            _ => {}
        }
    }
    if image_count != 1 {
        return None;
    }
    let name = image_name?;
    let stream = page.resources().get_x_object(&name)?;
    let dict = stream.dict();
    let subtype = dict.get::<Name<'_>>("Subtype")?;
    if subtype.as_ref() != b"Image" {
        return None;
    }
    let width = dict
        .get::<u32>("Width")
        .or_else(|| dict.get::<u32>("W"))
        .unwrap_or(0);
    let height = dict
        .get::<u32>("Height")
        .or_else(|| dict.get::<u32>("H"))
        .unwrap_or(0);
    if width == 0 || height == 0 {
        return None;
    }
    // Axis-aligned placement covering the page crop box.
    let ctm = image_ctm;
    if ctm[1].abs() > 1e-6 || ctm[2].abs() > 1e-6 || ctm[0] <= 0.0 || ctm[3] <= 0.0 {
        return None;
    }
    let corners = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let mut bx0 = f64::INFINITY;
    let mut by0 = f64::INFINITY;
    let mut bx1 = f64::NEG_INFINITY;
    let mut by1 = f64::NEG_INFINITY;
    for (x, y) in corners {
        let px = ctm[0] * x + ctm[2] * y + ctm[4];
        let py = ctm[1] * x + ctm[3] * y + ctm[5];
        bx0 = bx0.min(px);
        by0 = by0.min(py);
        bx1 = bx1.max(px);
        by1 = by1.max(py);
    }
    let crop = page.intersected_crop_box();
    let tol_x = crop.width() * 0.02 + 0.5;
    let tol_y = crop.height() * 0.02 + 0.5;
    if bx0 > crop.x0 + tol_x
        || by0 > crop.y0 + tol_y
        || bx1 < crop.x1 - tol_x
        || by1 < crop.y1 - tol_y
    {
        return None;
    }
    let filters = stream.filters();
    let is_dct = filters.len() == 1 && matches!(filters.first(), Some(Filter::DctDecode));
    let jpeg = if is_dct {
        Some(stream.raw_data().into_owned())
    } else {
        None
    };
    Some(FullPageImage {
        width,
        height,
        jpeg,
    })
}

fn mul_affine(m: [f64; 6], n: [f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

fn operand_has_text(obj: &Object<'_>) -> bool {
    match obj {
        Object::String(s) => !s
            .as_bytes()
            .iter()
            .all(|b| b.is_ascii_whitespace() || *b == 0),
        Object::Array(arr) => arr.iter::<Object<'_>>().any(|o| operand_has_text(&o)),
        _ => false,
    }
}

fn stream_has_text(
    data: &[u8],
    resources: &hayro::hayro_syntax::page::Resources<'_>,
    depth: u8,
) -> bool {
    let mut ops = UntypedIter::new(data);
    while let Some(instr) = ops.next() {
        let op = &instr.operator[..];
        if matches!(op, b"Tj" | b"TJ" | b"'" | b"\"") {
            if instr.operands().any(|o| operand_has_text(o)) {
                return true;
            }
        } else if op == b"Do" && depth < 3 {
            let name = instr.operands().find_map(|o| match o {
                Object::Name(n) => Some((*n).clone()),
                _ => None,
            });
            if let Some(name) = name {
                if let Some(xobj) = resources.get_x_object(&name) {
                    let subtype = xobj
                        .dict()
                        .get::<Name<'_>>("Subtype")
                        .map(|n| n.as_ref().to_vec());
                    if subtype.as_deref() == Some(b"Form") {
                        if let Ok(data) = xobj.decoded_data() {
                            if stream_has_text(&data, resources, depth + 1) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

fn page_has_text(page: &Page<'_>, depth: u8) -> bool {
    let Some(data) = page.page_stream() else {
        return false;
    };
    if stream_has_text(data, page.resources(), depth) {
        return true;
    }
    // Text inside Form XObjects referenced from the page stream is checked by
    // stream_has_text; annotations are rare in the reader's corpus.
    false
}

fn page_has_oversized_image(page: &Page<'_>, depth: u8) -> bool {
    if depth > 3 {
        return true;
    }
    let resources = page.resources();
    for name in resources.x_objects.keys() {
        let Some(xobj) = resources.get_x_object(&name) else {
            continue;
        };
        let dict = xobj.dict();
        let subtype = dict.get::<Name<'_>>("Subtype");
        match subtype.as_ref().map(|n| n.as_ref()) {
            Some(b"Image") => {
                let w = dict
                    .get::<u32>("Width")
                    .or_else(|| dict.get::<u32>("W"))
                    .unwrap_or(0);
                let h = dict
                    .get::<u32>("Height")
                    .or_else(|| dict.get::<u32>("H"))
                    .unwrap_or(0);
                if w > MAX_IMAGE_SIDE
                    || h > MAX_IMAGE_SIDE
                    || (w as u64).saturating_mul(h as u64) > MAX_IMAGE_PIXELS
                {
                    return true;
                }
            }
            Some(b"Form") => {
                if let Ok(data) = xobj.decoded_data() {
                    // Form resources may be on the form dict; check text-less form content is rare.
                    let nested = dict.get::<hayro::hayro_syntax::object::Dict<'_>>("Resources");
                    if let Some(nested_dict) = nested {
                        let res = hayro::hayro_syntax::page::Resources::new(nested_dict);
                        if form_has_oversized_image(&data, &res, depth + 1) {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn form_has_oversized_image(
    data: &[u8],
    resources: &hayro::hayro_syntax::page::Resources<'_>,
    depth: u8,
) -> bool {
    if depth > 3 {
        return true;
    }
    let mut ops = UntypedIter::new(data);
    while let Some(instr) = ops.next() {
        if &instr.operator[..] != b"Do" {
            continue;
        }
        let name = instr.operands().find_map(|o| match o {
            Object::Name(n) => Some((*n).clone()),
            _ => None,
        });
        let Some(name) = name else { continue };
        let Some(xobj) = resources.get_x_object(&name) else {
            continue;
        };
        let dict = xobj.dict();
        let subtype = dict.get::<Name<'_>>("Subtype");
        match subtype.as_ref().map(|n| n.as_ref()) {
            Some(b"Image") => {
                let w = dict
                    .get::<u32>("Width")
                    .or_else(|| dict.get::<u32>("W"))
                    .unwrap_or(0);
                let h = dict
                    .get::<u32>("Height")
                    .or_else(|| dict.get::<u32>("H"))
                    .unwrap_or(0);
                if w > MAX_IMAGE_SIDE
                    || h > MAX_IMAGE_SIDE
                    || (w as u64).saturating_mul(h as u64) > MAX_IMAGE_PIXELS
                {
                    return true;
                }
            }
            Some(b"Form") => {
                if let Ok(data) = xobj.decoded_data() {
                    if let Some(nested) =
                        dict.get::<hayro::hayro_syntax::object::Dict<'_>>("Resources")
                    {
                        let res = hayro::hayro_syntax::page::Resources::new(nested);
                        if form_has_oversized_image(&data, &res, depth + 1) {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render_rgba<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    transform: Affine,
    width: u16,
    height: u16,
) -> Option<Pixmap> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut ctx = RenderContext::new(width, height);
    render_into(page, cache, settings, render_settings, &mut ctx, transform);
    ctx.flush();
    let mut pixmap = Pixmap::new(width, height);
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    Some(pixmap)
}

/// Normalise a scan with grey or yellow paper so paper becomes white and ink
/// black, preserving saturated photo pixels. RGBA bytes, in place. Returns
/// true when the page looked like a paper scan and was normalised.
pub fn normalise_scan_rgba(width: u32, height: u32, data: &mut [u8]) -> bool {
    let pixels = (width as usize).saturating_mul(height as usize);
    if pixels == 0 || data.len() < pixels * 4 {
        return false;
    }
    let mut hist = [0u64; 256];
    let mut step = 1usize;
    if pixels > 200_000 {
        step = (pixels / 200_000).max(1);
    }
    let mut sampled = 0usize;
    let mut total = 0usize;
    for i in (0..pixels).step_by(step) {
        let off = i * 4;
        let luma = luma(data[off], data[off + 1], data[off + 2]);
        hist[luma as usize] += 1;
        sampled += 1;
        total += 1;
    }
    let _ = total;
    if sampled == 0 {
        return false;
    }
    let pick = |frac: f32| -> u8 {
        let target = (sampled as f32 * frac).round() as u64;
        let mut acc = 0u64;
        for (v, &count) in hist.iter().enumerate() {
            acc += count;
            if acc >= target {
                return v as u8;
            }
        }
        255
    };
    let paper_luma = pick(0.90);
    let black_luma = pick(0.04);
    if paper_luma < 120 || (paper_luma as i16 - black_luma as i16) < 50 {
        return false;
    }

    let mut paper = [0u64; 3];
    let mut paper_n = 0u64;
    let mut black = [0u64; 3];
    let mut black_n = 0u64;
    let mut near_paper = 0u64;
    for i in (0..pixels).step_by(step) {
        let off = i * 4;
        let (r, g, b) = (data[off], data[off + 1], data[off + 2]);
        let l = luma(r, g, b);
        if l >= paper_luma.saturating_sub(18) {
            paper[0] += r as u64;
            paper[1] += g as u64;
            paper[2] += b as u64;
            paper_n += 1;
        } else if l <= black_luma.saturating_add(18) {
            black[0] += r as u64;
            black[1] += g as u64;
            black[2] += b as u64;
            black_n += 1;
        }
        if l >= paper_luma.saturating_sub(28) {
            near_paper += 1;
        }
    }
    if paper_n == 0 || black_n == 0 {
        return false;
    }
    let paper = [
        (paper[0] / paper_n) as u8,
        (paper[1] / paper_n) as u8,
        (paper[2] / paper_n) as u8,
    ];
    let black = [
        (black[0] / black_n) as u8,
        (black[1] / black_n) as u8,
        (black[2] / black_n) as u8,
    ];
    let paper_frac = near_paper as f32 / sampled as f32;
    if paper_frac < 0.32 {
        // A full-page photo or illustrated page: keep it natural.
        return false;
    }
    let already_white = paper.iter().all(|&c| c >= 246) && black.iter().all(|&c| c <= 22);
    // Even a clean white scan with very faint paper tint gets levels only when
    // paper is not already pure white.
    if already_white {
        return false;
    }
    let inv = |c: u8, lo: u8, hi: u8| -> u8 {
        if hi <= lo {
            return if c >= hi { 255 } else { 0 };
        }
        let v = (c.saturating_sub(lo) as u32 * 255) / (hi - lo) as u32;
        v.min(255) as u8
    };
    let pdist = |r: u8, g: u8, b: u8| -> i32 {
        (r as i32 - paper[0] as i32).abs()
            + (g as i32 - paper[1] as i32).abs()
            + (b as i32 - paper[2] as i32).abs()
    };
    for i in 0..pixels {
        let off = i * 4;
        let (r, g, b) = (data[off], data[off + 1], data[off + 2]);
        let maxc = r.max(g).max(b);
        let minc = r.min(g).min(b);
        let chroma = maxc - minc;
        // Leave strongly coloured photo pixels (not paper) natural.
        if chroma > 48 && pdist(r, g, b) > 110 {
            continue;
        }
        data[off] = inv(r, black[0], paper[0]);
        data[off + 1] = inv(g, black[1], paper[1]);
        data[off + 2] = inv(b, black[2], paper[2]);
    }
    true
}

#[inline]
fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32) >> 8) as u8
}

fn decode_jpeg_scaled(
    jpeg: &[u8],
    img_w: u32,
    img_h: u32,
    needed_w: u32,
    needed_h: u32,
) -> Result<(u32, u32, Vec<u8>, u8), PdfRenderError> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::JpegDecoder;

    let scale = choose_jpeg_scale(img_w, img_h, needed_w, needed_h);
    let mut options = DecoderOptions::default()
        .set_max_width(MAX_IMAGE_SIDE as usize)
        .set_max_height(MAX_IMAGE_SIDE as usize)
        .jpeg_set_scale(scale)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options.clone());
    if decoder.decode_headers().is_err() {
        return Err(PdfRenderError::DecodeFailed);
    }
    let (out_w, out_h) = decoder
        .output_dimensions()
        .ok_or(PdfRenderError::DecodeFailed)?;
    if out_w == 0
        || out_h == 0
        || out_w > MAX_OUTPUT_SIDE as usize
        || out_h > MAX_OUTPUT_SIDE as usize
    {
        return Err(PdfRenderError::TooLarge);
    }
    if (out_w as u64).saturating_mul(out_h as u64) > 16_000_000 {
        return Err(PdfRenderError::TooLarge);
    }
    options = options.jpeg_set_out_colorspace(ColorSpace::RGB);
    decoder.set_options(options);
    let pixels = decoder.decode().map_err(|_| PdfRenderError::DecodeFailed)?;
    let expected = out_w.saturating_mul(out_h).saturating_mul(3);
    if pixels.len() < expected {
        return Err(PdfRenderError::DecodeFailed);
    }
    Ok((out_w as u32, out_h as u32, pixels, 3))
}

fn choose_jpeg_scale(
    img_w: u32,
    img_h: u32,
    needed_w: u32,
    needed_h: u32,
) -> Option<zune_jpeg::JpegScale> {
    use zune_jpeg::JpegScale;
    if img_w == 0 || img_h == 0 || needed_w == 0 || needed_h == 0 {
        return None;
    }
    if img_w <= needed_w * 2 && img_h <= needed_h * 2 {
        return None;
    }
    let min_w = ((needed_w * 65) / 100).max(1);
    let min_h = ((needed_h * 65) / 100).max(1);
    for scale in [JpegScale::Eighth, JpegScale::Quarter, JpegScale::Half] {
        let den = scale.denominator() as u32;
        let w = img_w.div_ceil(den);
        let h = img_h.div_ceil(den);
        if w >= min_w && h >= min_h {
            return Some(scale);
        }
    }
    Some(JpegScale::Half)
}

fn stretch_rgb_to_rgba(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut out = vec![255u8; (dst_w as usize) * (dst_h as usize) * 4];
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return out;
    }
    // Nearest neighbour is enough for the ancient e-ink panel and keeps the
    // fast path linear and allocation-light.
    for y in 0..dst_h {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64) as u32;
        let sy = sy.min(src_h - 1);
        for x in 0..dst_w {
            let sx = ((x as u64 * src_w as u64) / dst_w as u64) as u32;
            let sx = sx.min(src_w - 1);
            let s = ((sy * src_w + sx) * 3) as usize;
            let d = ((y * dst_w + x) * 4) as usize;
            if s + 2 < src.len() && d + 3 < out.len() {
                out[d] = src[s];
                out[d + 1] = src[s + 1];
                out[d + 2] = src[s + 2];
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
struct RenderPlan {
    crop: PdfCropBox,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    /// Content part height before centering (used for viewport composition).
    content_w: u32,
    content_h: u32,
    at_top: bool,
    at_bottom: bool,
}

fn plan_render(
    page_w: f32,
    page_h: f32,
    crop: PdfCropBox,
    viewport_w: u32,
    viewport_h: u32,
    zoom: PdfZoom,
    part: usize,
) -> Option<RenderPlan> {
    let cw = (crop.x1 - crop.x0) * page_w;
    let ch = (crop.y1 - crop.y0) * page_h;
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }
    match zoom {
        PdfZoom::FitPage => {
            let scale = (viewport_w as f32 / cw).min(viewport_h as f32 / ch);
            if !scale.is_finite() || scale <= 0.0 {
                return None;
            }
            let content_w = ((cw * scale).ceil() as u32).clamp(1, MAX_OUTPUT_SIDE);
            let content_h = ((ch * scale).ceil() as u32).clamp(1, MAX_OUTPUT_SIDE);
            let offset_x = ((viewport_w.saturating_sub(content_w)) as f32 / 2.0).floor();
            let offset_y = ((viewport_h.saturating_sub(content_h)) as f32 / 2.0).floor();
            Some(RenderPlan {
                crop,
                scale,
                offset_x,
                offset_y,
                content_w,
                content_h,
                at_top: true,
                at_bottom: true,
            })
        }
        PdfZoom::FitWidth => {
            let scale = viewport_w as f32 / cw;
            if !scale.is_finite() || scale <= 0.0 {
                return None;
            }
            let content_h_full = (ch * scale).ceil().max(1.0) as u32;
            let content_h = content_h_full.min(viewport_h);
            let parts = if content_h_full <= viewport_h {
                1
            } else {
                let step = (viewport_h as f32 * 0.92).max(1.0);
                (((content_h_full as f32 - viewport_h as f32) / step).ceil() as usize + 1).max(1)
            };
            let part = part.min(parts.saturating_sub(1));
            let step = (viewport_h as f32 * 0.92).max(1.0);
            let max_offset = content_h_full.saturating_sub(viewport_h) as f32;
            let offset = (part as f32 * step).min(max_offset).max(0.0);
            Some(RenderPlan {
                crop,
                scale,
                offset_x: 0.0,
                offset_y: offset,
                content_w: viewport_w,
                content_h,
                at_top: part == 0,
                at_bottom: content_h_full <= viewport_h || offset >= max_offset - 0.5,
            })
        }
    }
}

fn render_page<'a>(
    pdf: &'a Pdf,
    cache: &mut RenderCache<'a>,
    settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    key: PdfPageKey,
    crop: PdfCropBox,
) -> Result<GreyPage, PdfRenderError> {
    if key.width == 0
        || key.height == 0
        || key.width > MAX_OUTPUT_SIDE
        || key.height > MAX_OUTPUT_SIDE
    {
        return Err(PdfRenderError::TooLarge);
    }
    let page = pdf
        .pages()
        .get(key.page)
        .ok_or(PdfRenderError::MissingPage)?;
    let (page_w, page_h) = page.render_dimensions();
    if !page_w.is_finite()
        || !page_h.is_finite()
        || page_w <= 0.0
        || page_h <= 0.0
        || page_w > MAX_PAGE_POINTS
        || page_h > MAX_PAGE_POINTS
    {
        return Err(PdfRenderError::TooLarge);
    }
    let full = PdfCropBox::FULL;
    let initial_plan = plan_render(
        page_w, page_h, crop, key.width, key.height, key.zoom, key.part,
    )
    .ok_or(PdfRenderError::TooLarge)?;

    let scan = full_page_image(page);
    let is_scan = scan.is_some();

    // Fast path: a page that is one full-page JPEG is decoded directly at a
    // reduced IDCT size chosen for the screen.
    if let Some(ref info) = scan {
        if let Some(ref jpeg) = info.jpeg {
            let plan = initial_plan;
            // Needed pixels in content space (large enough for a crisp render).
            let needed_w = plan.content_w.max(1);
            let needed_h = if key.zoom == PdfZoom::FitWidth {
                plan.content_h.max(1)
            } else {
                plan.content_h.max(1)
            };
            match decode_jpeg_scaled(jpeg, info.width, info.height, needed_w, needed_h) {
                Ok((sw, sh, pixels, _)) => {
                    let mut rgba =
                        stretch_rgb_to_rgba(sw, sh, &pixels, plan.content_w, plan.content_h);
                    if is_scan {
                        normalise_scan_rgba(plan.content_w, plan.content_h, &mut rgba);
                    }
                    let mut viewport = vec![255u8; (key.width as usize) * (key.height as usize)];
                    blit_rgba_grey(
                        &mut viewport,
                        key.width,
                        key.height,
                        &rgba,
                        plan.content_w,
                        plan.content_h,
                        plan.offset_x as i32,
                        if key.zoom == PdfZoom::FitWidth {
                            0
                        } else {
                            plan.offset_y as i32
                        },
                    );
                    return Ok(GreyPage {
                        width: key.width,
                        height: key.height,
                        pixels: viewport,
                    });
                }
                Err(PdfRenderError::DecodeFailed) => {
                    // Fall back to hayro's own decoder below.
                }
                Err(e) => return Err(e),
            }
        }
    }

    if page_has_oversized_image(page, 0) {
        return Err(PdfRenderError::TooLarge);
    }

    let initial = page.initial_transform(true).to_kurbo();
    let crop_plan = |crop: PdfCropBox| -> Option<RenderPlan> {
        plan_render(
            page_w, page_h, crop, key.width, key.height, key.zoom, key.part,
        )
    };
    let mut plan = initial_plan;
    let mut pixmap = render_cropped(
        page,
        cache,
        settings,
        render_settings,
        initial,
        page_w,
        page_h,
        plan,
        key.zoom,
    )?;
    // Never cut content: if ink touches the crop border, re-render the whole page.
    if !plan.crop.is_full() && boundary_has_ink(&pixmap, plan.at_top, plan.at_bottom, true, true) {
        if let Some(full_plan) = crop_plan(full) {
            plan = full_plan;
            pixmap = render_cropped(
                page,
                cache,
                settings,
                render_settings,
                initial,
                page_w,
                page_h,
                plan,
                key.zoom,
            )?;
        }
    }
    let mut rgba = pixmap.data_as_u8_slice().to_vec();
    if is_scan {
        normalise_scan_rgba(plan.content_w, plan.content_h, &mut rgba);
    }
    let mut viewport = vec![255u8; (key.width as usize) * (key.height as usize)];
    blit_rgba_grey(
        &mut viewport,
        key.width,
        key.height,
        &rgba,
        plan.content_w,
        plan.content_h,
        plan.offset_x as i32,
        if key.zoom == PdfZoom::FitWidth {
            0
        } else {
            plan.offset_y as i32
        },
    );
    Ok(GreyPage {
        width: key.width,
        height: key.height,
        pixels: viewport,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_cropped<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    initial: Affine,
    page_w: f32,
    page_h: f32,
    plan: RenderPlan,
    zoom: PdfZoom,
) -> Result<Pixmap, PdfRenderError> {
    let cx0 = plan.crop.x0 * page_w;
    let cy0 = plan.crop.y0 * page_h;
    let s = plan.scale as f64;
    let (tx, ty) = match zoom {
        PdfZoom::FitPage => (0.0, 0.0),
        PdfZoom::FitWidth => (0.0, -(plan.offset_y as f64)),
    };
    let transform =
        Affine::new([s, 0.0, 0.0, s, tx - cx0 as f64 * s, ty - cy0 as f64 * s]) * initial;
    let w = plan.content_w.min(MAX_OUTPUT_SIDE) as u16;
    let h = plan.content_h.min(MAX_OUTPUT_SIDE) as u16;
    render_rgba(page, cache, settings, render_settings, transform, w, h)
        .ok_or(PdfRenderError::DecodeFailed)
}

fn boundary_has_ink(
    pixmap: &Pixmap,
    check_top: bool,
    check_bottom: bool,
    check_left: bool,
    check_right: bool,
) -> bool {
    let w = pixmap.width() as u32;
    let h = pixmap.height() as u32;
    if w == 0 || h == 0 {
        return false;
    }
    let data = pixmap.data_as_u8_slice();
    let check = |x: u32, y: u32| -> bool {
        let i = ((y * w + x) * 4) as usize;
        luma(data[i], data[i + 1], data[i + 2]) < 225
    };
    if check_top {
        for x in 0..w {
            if check(x, 0) {
                return true;
            }
        }
    }
    if check_bottom {
        for x in 0..w {
            if check(x, h - 1) {
                return true;
            }
        }
    }
    if check_left {
        for y in 0..h {
            if check(0, y) {
                return true;
            }
        }
    }
    if check_right {
        for y in 0..h {
            if check(w - 1, y) {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn blit_rgba_grey(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dx: i32,
    dy: i32,
) {
    for y in 0..src_h {
        let ty = y as i32 + dy;
        if ty < 0 || ty >= dst_h as i32 {
            continue;
        }
        for x in 0..src_w {
            let tx = x as i32 + dx;
            if tx < 0 || tx >= dst_w as i32 {
                continue;
            }
            let si = ((y * src_w + x) * 4) as usize;
            let di = ((ty as u32 * dst_w) + tx as u32) as usize;
            if si + 2 < src_rgba.len() && di < dst.len() {
                dst[di] = luma(src_rgba[si], src_rgba[si + 1], src_rgba[si + 2]);
            }
        }
    }
}

fn run_render_worker(pdf: Pdf, shared: Arc<PdfShared>, crops: [PdfCropBox; 2]) {
    let settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let mut cache = RenderCache::new();
    loop {
        let job = {
            let Ok(mut state) = shared.state.lock() else {
                return;
            };
            loop {
                if state.closed {
                    return;
                }
                if let Some(job) = state.queue.pop() {
                    break job;
                }
                state = match shared.cv.wait(state) {
                    Ok(s) => s,
                    Err(_) => return,
                };
            }
        };
        {
            let Ok(mut state) = shared.state.lock() else {
                return;
            };
            if state.closed || !state.queue.is_current(job) {
                continue;
            }
            if state.cache.get(&job.key).is_some() {
                if state.failed_key == Some(job.key) {
                    state.failed_key = None;
                }
                continue;
            }
        }
        let crop = if job.key.page % 2 == 0 {
            crops[0]
        } else {
            crops[1]
        };
        let mut panicked = false;
        let result = match catch_unwind(AssertUnwindSafe(|| {
            render_page(&pdf, &mut cache, &settings, &render_settings, job.key, crop)
        })) {
            Ok(result) => result,
            Err(_) => {
                panicked = true;
                Err(PdfRenderError::Panicked)
            }
        };
        if panicked {
            // Do not reuse a cache that a panic may have left half-updated.
            cache = RenderCache::new();
        }

        let Ok(mut state) = shared.state.lock() else {
            return;
        };
        if state.closed {
            return;
        }
        if !state.queue.is_current(job) {
            state.stats.dropped += 1;
            continue;
        }
        state.stats.rendered += 1;
        let is_current = state.requested == Some(job.key);
        match result {
            Ok(page) => {
                let protected = state.displayed.as_ref().map(|(k, _)| *k);
                state.cache.insert(job.key, Arc::new(page), protected);
                state.stats.cache_len = state.cache.len();
                state.stats.max_cache_len = state.stats.max_cache_len.max(state.cache.len());
                if state.failed_key == Some(job.key) {
                    state.failed_key = None;
                }
                if is_current {
                    state.ack_failed = None;
                }
            }
            Err(_e) => {
                state.stats.errors += 1;
                if is_current {
                    state.failed_key = Some(job.key);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(page: usize) -> PdfPageKey {
        PdfPageKey {
            page,
            part: 0,
            width: 1072,
            height: 1448,
            zoom: PdfZoom::FitPage,
        }
    }

    #[test]
    fn render_queue_drops_out_of_date_requests() {
        let mut q = PdfRenderQueue::default();
        q.request(key(1), Some(key(2)), None);
        let stale = q.pop().unwrap();
        q.request(key(5), Some(key(6)), Some(key(4)));
        assert!(!q.is_current(stale));
        let first = q.pop().unwrap();
        assert_eq!(first.key.page, 5);
        assert_eq!(q.pop().unwrap().key.page, 6);
        assert_eq!(q.pop().unwrap().key.page, 4);
        assert!(q.pop().is_none());
    }

    #[test]
    fn page_cache_keeps_at_most_three_pages() {
        let mut cache = PdfPageCache::new();
        for page in 0..7 {
            let grey = Arc::new(GreyPage {
                width: 2,
                height: 2,
                pixels: vec![page as u8; 4],
            });
            cache.insert(key(page), grey, None);
            assert!(cache.len() <= PDF_PAGE_CACHE_CAPACITY);
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.max_len(), 3);
        assert!(cache.get(&key(6)).is_some());
        assert!(cache.get(&key(0)).is_none());
    }

    #[test]
    fn crop_union_takes_larger_box() {
        let a = PdfCropBox {
            x0: 0.10,
            y0: 0.10,
            x1: 0.90,
            y1: 0.90,
        };
        let b = PdfCropBox {
            x0: 0.04,
            y0: 0.12,
            x1: 0.88,
            y1: 0.86,
        };
        assert_eq!(
            union_crop_boxes(&[a, b]),
            PdfCropBox {
                x0: 0.04,
                y0: 0.10,
                x1: 0.90,
                y1: 0.90
            }
        );
    }

    #[test]
    fn yellow_grey_scan_normalisation_whitens_paper_and_blackens_ink() {
        let (w, h) = (64u32, 64u32);
        let mut data = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let ink = (20..44).contains(&x) && (20..44).contains(&y) && ((x + y) % 3 == 0);
                if ink {
                    data[i..i + 4].copy_from_slice(&[40, 38, 30, 255]);
                } else {
                    data[i..i + 4].copy_from_slice(&[226, 214, 168, 255]);
                }
            }
        }
        assert!(normalise_scan_rgba(w, h, &mut data));
        // Paper becomes white.
        let paper_i = (2 * w + 2) as usize * 4;
        assert!(
            data[paper_i] >= 250 && data[paper_i + 1] >= 250 && data[paper_i + 2] >= 250,
            "{:?}",
            &data[paper_i..paper_i + 3]
        );
        // Ink becomes dark.
        let ink_i = (21 * w + 21) as usize * 4;
        assert!(data[ink_i] < 30 && data[ink_i + 1] < 30 && data[ink_i + 2] < 30);
    }

    #[test]
    fn full_page_colour_photo_is_not_normalised() {
        let (w, h) = (64u32, 64u32);
        let mut data = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                // A saturated gradient with no dominant paper.
                data[i..i + 4].copy_from_slice(&[
                    (x * 4) as u8,
                    (y * 4) as u8,
                    ((x + y) * 2) as u8,
                    255,
                ]);
            }
        }
        let before = data.clone();
        assert!(!normalise_scan_rgba(w, h, &mut data));
        assert_eq!(data, before);
    }

    #[test]
    fn jpeg_scale_chosen_reduced_for_large_scans() {
        use zune_jpeg::JpegScale;
        assert_eq!(choose_jpeg_scale(400, 600, 400, 600), None);
        assert_eq!(
            choose_jpeg_scale(4000, 6000, 1000, 1500),
            Some(JpegScale::Quarter)
        );
        assert_eq!(
            choose_jpeg_scale(8000, 12000, 1000, 1500),
            Some(JpegScale::Eighth)
        );
        assert_eq!(
            choose_jpeg_scale(2400, 3600, 1000, 1500),
            Some(JpegScale::Half)
        );
    }
}
