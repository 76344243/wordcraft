//! Fork patch (76344243/wordcraft, pdf-open): a PDF opened as a document.
//!
//! The pages are read with hayro (the renderer PdfCraft uses): every glyph with its place, size,
//! font and colour, every picture with its box. Glyphs become lines and segments
//! ([`lines`]), the segments are put in reading order and joined into paragraphs ([`layout`]),
//! and the paragraphs are written into a document whose pages have the PDF's size and margins,
//! each PDF page starting a new page ([`build`]). The layout is an approximation that can be
//! edited: the text, its fonts, sizes, colours, alignment, indents and spacing follow the PDF,
//! while what a word processor can't hold (exact glyph positions, vector drawings, form fields,
//! annotations) is not kept.
//!
//! A scanned page (a picture and next to no text) is read with text recognition when the caller
//! passes one ([`ImportOptions::ocr`], [`system_ocr`] on macOS): its lines become text and the
//! scan is dropped. A scan that already carries an invisible text layer uses that layer. Without
//! recognition a scanned page keeps its picture.

mod build;
mod extract;
mod fonts;
mod layout;
mod lines;
mod ocr;

use std::panic::AssertUnwindSafe;

use hayro_interpret::InterpreterCache;
use hayro_interpret::hayro_syntax::LoadPdfError;
use hayro_interpret::hayro_syntax::Pdf;
use kurbo::Rect;
use wordcraft_doc::Document;

pub use ocr::{OcrImage, OcrLine, parse_output, system_ocr};

use build::{PageOut, Running, RunningParts};
use extract::PageContent;
use layout::Flow;
use lines::Seg;

/// Text recognition: the lines found on each image, in the order given.
pub type OcrFn<'a> = dyn Fn(&[OcrImage]) -> Result<Vec<Vec<OcrLine>>, String> + Sync + 'a;

/// How to import.
#[derive(Clone, Copy, Default)]
pub struct ImportOptions<'a> {
    /// Text recognition for scanned pages; `None` keeps them as pictures.
    pub ocr: Option<&'a OcrFn<'a>>,
}

/// What the import did, for the caller to tell the user.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImportReport {
    pub pages: usize,
    /// Pages that were scans without text.
    pub scanned: usize,
    /// Of those, the pages whose text was recognised.
    pub recognised: usize,
    /// Why recognition failed, if it did.
    pub ocr_error: Option<String>,
}

/// Pages read at most; a longer PDF opens with its first pages.
pub const MAX_PAGES: usize = 3000;
/// Longest side of a scanned page's image for recognition (pixels, about 300 dpi for A4).
const OCR_MAX_SIDE: f32 = 3000.0;

/// Whether `bytes` look like a PDF file (`%PDF-` within the first kilobyte).
pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.get(..1024.min(bytes.len())).is_some_and(|head| head.windows(5).any(|w| w == b"%PDF-"))
}

/// Read the PDF `bytes` as a document.
pub fn import(bytes: &[u8], opts: &ImportOptions<'_>) -> Result<(Document, ImportReport), String> {
    // hayro is used by PdfCraft on hostile files every day; this is the last line of defence.
    match std::panic::catch_unwind(AssertUnwindSafe(|| import_inner(bytes, opts))) {
        Ok(r) => r,
        Err(_) => Err("This PDF could not be read.".into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Real text.
    Text,
    /// A scan with an invisible text layer: the layer is the text.
    TextLayer,
    /// A scan without text.
    Scan,
}

fn import_inner(bytes: &[u8], opts: &ImportOptions<'_>) -> Result<(Document, ImportReport), String> {
    let pdf = Pdf::new(bytes.to_vec()).map_err(|e| match e {
        LoadPdfError::Decryption(_) => "This PDF is protected with a password, which WordCraft can't open.".to_string(),
        _ => "This file is not a readable PDF.".to_string(),
    })?;
    let pages = pdf.pages();
    if pages.is_empty() {
        return Err("This PDF has no pages.".into());
    }
    let cache = InterpreterCache::new();
    let mut contents: Vec<PageContent> = pages.iter().take(MAX_PAGES).map(|p| extract::page(p, &cache)).collect();
    let kinds: Vec<Kind> = contents.iter().map(kind_of).collect();
    let mut report = ImportReport { pages: contents.len(), scanned: kinds.iter().filter(|k| **k == Kind::Scan).count(), ..Default::default() };

    // Text recognition for the scans, all in one call.
    let mut recognised: Vec<Option<Vec<OcrLine>>> = vec![None; contents.len()];
    if report.scanned > 0
        && let Some(ocr) = opts.ocr
    {
        let mut images = Vec::new();
        let mut which = Vec::new();
        for (i, content) in contents.iter().enumerate() {
            if kinds.get(i) == Some(&Kind::Scan)
                && let Some(img) = page_for_ocr(content)
            {
                images.push(img);
                which.push(i);
            }
        }
        match ocr(&images) {
            Ok(found) => {
                for (i, lines) in which.into_iter().zip(found) {
                    if let Some(slot) = recognised.get_mut(i) {
                        *slot = Some(lines);
                    }
                }
            }
            Err(e) => report.ocr_error = Some(e),
        }
        report.recognised = recognised.iter().filter(|r| r.is_some()).count();
    }

    // Segments and the pictures that stay, page by page.
    let mut page_segs: Vec<Vec<Seg>> = Vec::with_capacity(contents.len());
    let mut rotated = Vec::with_capacity(contents.len());
    for (i, content) in contents.iter_mut().enumerate() {
        let kind = kinds.get(i).copied().unwrap_or(Kind::Text);
        let ocr_lines = recognised.get(i).and_then(Option::as_ref);
        let (segs, rot) = match (kind, ocr_lines) {
            (Kind::Scan, Some(found)) => {
                let mut segs: Vec<Seg> = found.iter().filter_map(|l| lines::ocr_segment(l, content.w, content.h)).collect();
                lines::settle_ocr_sizes(&mut segs);
                (segs, Vec::new())
            }
            (Kind::Scan, None) => (Vec::new(), Vec::new()),
            _ => lines::segments(content),
        };
        // A scan whose text is read loses its picture.
        if kind == Kind::TextLayer || (kind == Kind::Scan && ocr_lines.is_some()) {
            content.images.clear();
            content.paths.clear();
        }
        let mut segs = segs;
        // Lines under or through text become its formatting; the rest of the drawing becomes
        // pictures.
        let paths = std::mem::take(&mut content.paths);
        let rest = decorate(&mut segs, paths);
        content.images.extend(drawings(rest, content.w, content.h));
        page_segs.push(segs);
        rotated.push(rot);
    }

    let running = running_parts(&mut page_segs, &contents);

    // The text area, from all pages of the same width.
    let mut flows: Vec<Vec<Flow>> = Vec::with_capacity(contents.len());
    let mut behind_all = Vec::with_capacity(contents.len());
    for (i, content) in contents.iter().enumerate() {
        let segs = page_segs.get(i).map(Vec::as_slice).unwrap_or(&[]);
        let region = text_region(&page_segs, &contents, content.w);
        let (inline, behind) = place_images(content, segs);
        flows.push(layout::flow(segs, &inline, region));
        behind_all.push(behind);
    }
    layout::mark_headings(&mut flows);

    let mut outs = Vec::with_capacity(contents.len());
    for ((content, flow), (behind, rot)) in contents.into_iter().zip(flows).zip(behind_all.into_iter().zip(rotated)) {
        outs.push(PageOut { w: content.w, h: content.h, flow, images: content.images, behind, rotated: rot });
    }
    let mut doc = Document::new();
    let page_starts = build::fill(&mut doc, &outs, &running);
    build::fit(&mut doc, &page_starts);
    let meta = pdf.metadata();
    if let Some(t) = meta.title.as_deref() {
        doc.core.title = extract::pdf_text(t).trim().chars().take(500).collect();
    }
    if let Some(a) = meta.author.as_deref() {
        doc.core.creator = extract::pdf_text(a).trim().chars().take(500).collect();
    }
    Ok((doc, report))
}

fn kind_of(c: &PageContent) -> Kind {
    let visible = c.glyphs.iter().filter(|g| !g.invisible && !g.text.trim().is_empty()).count();
    let invisible = c.glyphs.iter().filter(|g| g.invisible && !g.text.trim().is_empty()).count();
    let area = f64::from(c.w.max(1.0)) * f64::from(c.h.max(1.0));
    let covered = c.image_area / area;
    if covered >= 0.4 && invisible >= 10 && visible * 4 < invisible {
        Kind::TextLayer
    } else if covered >= 0.4 && visible < 10 && invisible < 10 {
        Kind::Scan
    } else {
        Kind::Text
    }
}

/// The page as text recognition sees it: its big pictures on white paper, in grey, at most
/// [`OCR_MAX_SIDE`] pixels on the long side (about 300 dpi for A4).
fn page_for_ocr(c: &PageContent) -> Option<OcrImage> {
    let side = c.w.max(c.h);
    if !side.is_finite() || side <= 0.0 {
        return None;
    }
    // As sharp as the sharpest picture, within the limit.
    let mut scale: f32 = 2.0;
    for img in &c.images {
        if let Some(g) = &img.gray
            && img.rect.width() > 0.0
        {
            scale = scale.max(g.w as f32 / img.rect.width() as f32);
        }
    }
    let scale = scale.min(OCR_MAX_SIDE / side).max(0.5);
    let (pw, ph) = ((c.w * scale).round().max(1.0) as u32, (c.h * scale).round().max(1.0) as u32);
    let (pwu, phu) = (usize::try_from(pw).ok()?, usize::try_from(ph).ok()?);
    let mut canvas = vec![255u8; pwu.checked_mul(phu)?];
    let mut drawn = false;
    for img in &c.images {
        let Some(g) = &img.gray else { continue };
        let r = img.rect;
        let (x0, y0) = ((r.x0 as f32 * scale).floor(), (r.y0 as f32 * scale).floor());
        let (x1, y1) = ((r.x1 as f32 * scale).ceil(), (r.y1 as f32 * scale).ceil());
        let (dw, dh) = ((x1 - x0).max(1.0), (y1 - y0).max(1.0));
        for py in (y0.max(0.0) as usize)..(y1.min(ph as f32).max(0.0) as usize) {
            let sy = (((py as f32 - y0) / dh) * g.h as f32) as usize;
            for px in (x0.max(0.0) as usize)..(x1.min(pw as f32).max(0.0) as usize) {
                let sx = (((px as f32 - x0) / dw) * g.w as f32) as usize;
                let wu = usize::try_from(g.w).unwrap_or(0);
                if let (Some(v), Some(dst)) = (g.px.get(sy.saturating_mul(wu).saturating_add(sx)), canvas.get_mut(py * pwu + px)) {
                    *dst = *v;
                    drawn = true;
                }
            }
        }
    }
    if !drawn {
        return None;
    }
    let png = extract::write_png(&canvas, pw, ph, png::ColorType::Grayscale)?;
    Some(OcrImage { png, width: pw, height: ph })
}

/// Left and right edges of the text on all pages as wide as `w`: of the lines of body text
/// (twenty characters or more) where there are any, so a stray mark doesn't widen it.
fn text_region(segs: &[Vec<Seg>], contents: &[PageContent], w: f32) -> (f32, f32) {
    let edges = |min_chars: usize| {
        let (mut l, mut r) = (f32::INFINITY, f32::NEG_INFINITY);
        for (page, c) in segs.iter().zip(contents) {
            if (c.w - w).abs() > 1.0 {
                continue;
            }
            for s in page.iter().filter(|s| s.text().chars().count() >= min_chars) {
                l = l.min(s.x0);
                r = r.max(s.x1);
            }
        }
        (l.is_finite() && r.is_finite() && r - l > 36.0).then_some((l, r))
    };
    edges(20).or_else(|| edges(0)).unwrap_or((w * 0.12, w * 0.88))
}

/// The page's pictures: those standing on their own, with no text beside or over them (index
/// and box, for the flow), and the others, put behind the text where they were.
fn place_images(c: &PageContent, segs: &[Seg]) -> (Vec<(usize, Rect)>, Vec<usize>) {
    let mut inline = Vec::new();
    let mut behind = Vec::new();
    for (i, img) in c.images.iter().enumerate() {
        let r = img.rect;
        let beside = segs.iter().any(|s| {
            let overlap = (r.y1 as f32).min(s.bottom) - (r.y0 as f32).max(s.top);
            overlap > 0.3 * (s.bottom - s.top)
        });
        if beside {
            behind.push(i);
        } else {
            inline.push((i, r));
        }
    }
    (inline, behind)
}

/// Mark the text that lines are drawn under or through as underlined or struck through, and
/// return the paths that are not such lines.
fn decorate(segs: &mut [Seg], paths: Vec<extract::DrawnPath>) -> Vec<extract::DrawnPath> {
    let mut rest = Vec::with_capacity(paths.len());
    'paths: for p in paths {
        if p.thin_horizontal {
            let y = ((p.bbox.y0 + p.bbox.y1) / 2.0) as f32;
            let (x0, x1) = (p.bbox.x0 as f32, p.bbox.x1 as f32);
            for s in segs.iter_mut() {
                let overlap = x1.min(s.x1) - x0.max(s.x0);
                let width = s.x1 - s.x0;
                if width <= 0.0 || overlap < 0.8 * width || x1 - x0 > width + 2.0 * s.size {
                    continue;
                }
                let under = y >= s.baseline - 0.05 * s.size && y <= s.baseline + 0.3 * s.size;
                let through = y >= s.baseline - 0.45 * s.size && y <= s.baseline - 0.15 * s.size;
                if under || through {
                    for piece in &mut s.pieces {
                        if under {
                            piece.style.underline = true;
                        } else {
                            piece.style.strike = true;
                        }
                    }
                    continue 'paths;
                }
            }
        }
        rest.push(p);
    }
    rest
}

/// The page's drawing as pictures: paths close to one another (within a few points) make one
/// picture, an EMF of them where they lie.
fn drawings(paths: Vec<extract::DrawnPath>, w: f32, h: f32) -> Vec<extract::DrawnImage> {
    const NEAR: f64 = 4.0;
    let page = Rect::new(0.0, 0.0, f64::from(w), f64::from(h));
    // Union-find over paths whose boxes (grown a little) touch.
    let n = paths.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while let Some(&p) = parent.get(i) {
            if p == i {
                break;
            }
            let gp = parent.get(p).copied().unwrap_or(p);
            if let Some(slot) = parent.get_mut(i) {
                *slot = gp;
            }
            i = p;
        }
        i
    }
    let boxes: Vec<Rect> = paths.iter().map(|p| p.bbox.inflate(NEAR, NEAR)).collect();
    // Sorted by left edge, so only boxes that can still touch are compared.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|a, b| boxes.get(*a).map_or(0.0, |r| r.x0).total_cmp(&boxes.get(*b).map_or(0.0, |r| r.x0)));
    for (k, &i) in order.iter().enumerate() {
        let Some(bi) = boxes.get(i).copied() else { continue };
        for &j in order.iter().skip(k + 1) {
            let Some(bj) = boxes.get(j).copied() else { continue };
            if bj.x0 > bi.x1 {
                break;
            }
            if bi.intersect(bj).area() > 0.0 || (bi.y0 <= bj.y1 && bj.y0 <= bi.y1) && bi.x0 <= bj.x1 && bj.x0 <= bi.x1 {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj
                    && let Some(slot) = parent.get_mut(ri)
                {
                    *slot = rj;
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Vec<usize>> = std::collections::BTreeMap::new();
    for i in 0..n {
        let root = find(&mut parent, i);
        groups.entry(root).or_default().push(i);
    }
    let mut out = Vec::new();
    for members in groups.into_values() {
        let mut region: Option<Rect> = None;
        let mut ops = Vec::with_capacity(members.len());
        for i in members {
            if let Some(p) = paths.get(i) {
                let pad = match &p.op {
                    craft_metafile::write::Op::Stroke { pen, .. } => pen.width / 2.0,
                    _ => 0.0,
                };
                let b = p.bbox.inflate(pad, pad);
                region = Some(region.map_or(b, |r| r.union(b)));
                ops.push(p.op.clone());
            }
        }
        let Some(region) = region.map(|r| r.intersect(page)) else { continue };
        if region.width() < 1.0 && region.height() < 1.0 || !region.is_finite() {
            continue;
        }
        // A hairline still needs a height (and width) to be a picture.
        let region = Rect::new(region.x0, region.y0, region.x1.max(region.x0 + 1.0), region.y1.max(region.y0 + 1.0));
        // Paths keep their order on the page within the picture.
        if let Some(bytes) = craft_metafile::write::emf(&ops, region, "WordCraft", "PDF drawing") {
            out.push(extract::DrawnImage { rect: region, bytes, ext: "emf", gray: None });
        }
    }
    out
}

/// The text a running header or footer line is known by: digits stand for any number.
fn running_key(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        if c.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Lines repeated at the top or bottom of at least half the pages (and two) are the running
/// header and footer: taken off the pages and made the section's header and footer.
fn running_parts(page_segs: &mut [Vec<Seg>], contents: &[PageContent]) -> RunningParts {
    let n = page_segs.len();
    if n < 2 {
        return RunningParts::default();
    }
    let need = n.div_ceil(2).max(2);
    let in_band = |s: &Seg, h: f32, top: bool| if top { s.bottom < 0.12 * h } else { s.top > 0.88 * h };
    // In the band, and apart from the page's text: some text lies beyond it, more than a line
    // away (for a header, text outside both bands: a footer is no body).
    let band = |s: &Seg, segs: &[Seg], h: f32, top: bool| {
        in_band(s, h, top)
            && segs
                .iter()
                .filter(|o| !in_band(o, h, top) && (!top || !in_band(o, h, false)))
                .any(|o| if top { o.top - s.bottom > 0.9 * s.size } else { s.top - o.bottom > 0.9 * s.size })
    };
    let mut parts = RunningParts::default();
    for top in [true, false] {
        // Count each key once per page.
        let mut counts: Vec<(String, usize)> = Vec::new();
        for (segs, c) in page_segs.iter().zip(contents) {
            let mut seen: Vec<String> = Vec::new();
            for s in segs.iter().filter(|s| band(s, segs, c.h, top)) {
                let key = running_key(&s.text());
                if key.is_empty() || seen.contains(&key) {
                    continue;
                }
                seen.push(key.clone());
                match counts.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, c)) => *c += 1,
                    None => counts.push((key, 1)),
                }
            }
        }
        let keys: Vec<String> = counts.into_iter().filter(|(_, c)| *c >= need).map(|(k, _)| k).collect();
        if keys.is_empty() {
            continue;
        }
        // The line as one page has it (the first page that has all of it), and whether its
        // number changes from page to page.
        let mut sample: Option<(Vec<Seg>, f32)> = None;
        let mut numbers: Vec<String> = Vec::new();
        for (segs, c) in page_segs.iter_mut().zip(contents) {
            let all = std::mem::take(segs);
            let (taken, kept): (Vec<Seg>, Vec<Seg>) =
                all.iter().cloned().partition(|s| band(s, &all, c.h, top) && keys.contains(&running_key(&s.text())));
            *segs = kept;
            let digits: String = taken.iter().map(|s| s.text().chars().filter(char::is_ascii_digit).collect::<String>()).collect();
            if !taken.is_empty() {
                numbers.push(digits);
            }
            if sample.as_ref().is_none_or(|(s, _)| s.len() < taken.len()) && !taken.is_empty() {
                sample = Some((taken, c.w));
            }
        }
        let Some((segs, w)) = sample else { continue };
        numbers.dedup();
        let page_number = numbers.len() > 1 && keys.iter().any(|k| k.contains('#'));
        let flow = layout::flow(&segs, &[], (0.0, w));
        let para = flow.into_iter().find_map(|f| if let Flow::Para(p) = f { Some(p) } else { None });
        if let Some(mut para) = para {
            // A page-wide line: centred or right aligned against the page, not the text area.
            let centre = w / 2.0;
            if ((para.x_first + para.x_right) / 2.0 - centre).abs() < 0.05 * w {
                para.align = layout::Align::Center;
            } else if para.x_first > centre {
                para.align = layout::Align::Right;
            }
            let running = Running { para, page_number };
            if top {
                parts.header = Some(running);
            } else {
                parts.footer = Some(running);
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests;
