//! The page flows as a document: one section per run of pages of the same size, each PDF page
//! starting a new page, paragraphs indented and spaced as the page placed them, pictures inline
//! (or behind the text where text runs over them), running headers and footers as the section's
//! own.

use std::collections::HashMap;
use std::sync::Arc;

use kurbo::Rect;
use wordcraft_doc::para::{Anchor, COLUMN_BREAK, Float, InlineObject, Wrap};
use wordcraft_doc::props::{LineSpacing, TabAlign, TabLeader, TabStop, Underline, VertAlign};
use wordcraft_doc::section::{Columns, SectionStart};
use wordcraft_doc::{Align as DocAlign, Block, Blocks, CharProps, Document, ParaProps, Paragraph, PartKind, Rgb, SectionProps, TextColor};

use super::extract::DrawnImage;
use super::layout::{Align, Flow, ParaOut, first_style};
use super::lines::{Piece, Script, Style};

/// A page ready to be written.
pub(crate) struct PageOut {
    pub w: f32,
    pub h: f32,
    pub flow: Vec<Flow>,
    pub images: Vec<DrawnImage>,
    /// Pictures text runs over: put behind the text where they were (indices into `images`).
    pub behind: Vec<usize>,
    /// Text on other baselines (rotated), with where it starts.
    pub rotated: Vec<(f32, f32, String)>,
}

/// A line repeated at the top or bottom of the pages.
#[derive(Clone, Debug)]
pub(crate) struct Running {
    pub para: ParaOut,
    /// Its number is the page number: written as a PAGE field.
    pub page_number: bool,
}

/// Running header and footer, if the pages have them.
#[derive(Clone, Debug, Default)]
pub(crate) struct RunningParts {
    pub header: Option<Running>,
    pub footer: Option<Running>,
}

/// Narrowest margin a page gets (points).
const MIN_MARGIN: f32 = 14.0;

/// Text colours this close to black are left automatic.
fn is_black(c: [u8; 3]) -> bool {
    c.iter().all(|v| *v < 40)
}

fn char_props(style: &Style) -> CharProps {
    CharProps {
        font: Some(style.family.clone()),
        size: Some(style.size),
        bold: Some(style.bold),
        italic: Some(style.italic),
        color: (!is_black(style.color)).then_some(TextColor::Rgb(Rgb(style.color[0], style.color[1], style.color[2]))),
        underline: style.underline.then_some(Underline::Single),
        strike: style.strike.then_some(true),
        vert_align: match style.script {
            Script::Normal => None,
            Script::Super => Some(VertAlign::Superscript),
            Script::Sub => Some(VertAlign::Subscript),
        },
        ..Default::default()
    }
}

fn add_text(p: &mut Paragraph, pieces: &[Piece]) {
    for piece in pieces {
        let off = p.text.len();
        // A paragraph holds any text: inserting at its end can't fail.
        let _ = p.insert_text(off, &piece.text, &char_props(&piece.style));
    }
}

/// Line ascent (with the line gap above it) and descent of `style`'s font as this computer sets
/// it, in points: what a single-spaced line of it takes above and below its baseline.
fn line_extent(style: &Style, cache: &mut HashMap<(String, bool, bool), (f64, f64)>) -> (f32, f32) {
    let key = (style.family.clone(), style.bold, style.italic);
    let (a, d) = *cache.entry(key).or_insert_with(|| {
        let face = wordcraft_fonts::word::resolve(&style.family, style.bold, style.italic).face.get();
        let (a, d) = wordcraft_fonts::word::line_metrics(face);
        let upem = if face.upem > 0.0 { face.upem } else { 1000.0 };
        (a / upem, d / upem)
    });
    let (a, d) = ((a as f32) * style.size, (d as f32) * style.size);
    if a.is_finite() && d.is_finite() && a > 0.0 { (a, d.max(0.0)) } else { (0.92 * style.size, 0.23 * style.size) }
}

/// A paragraph's tallest ascent and deepest descent (raised and lowered text aside).
fn para_extent(pieces: &[Piece], cache: &mut HashMap<(String, bool, bool), (f64, f64)>) -> (f32, f32) {
    let mut out = (0.0f32, 0.0f32);
    for p in pieces.iter().filter(|p| p.style.script == Script::Normal && !p.text.trim().is_empty()) {
        let (a, d) = line_extent(&p.style, cache);
        out = (out.0.max(a), out.1.max(d));
    }
    if out.0 <= 0.0
        && let Some(p) = pieces.first()
    {
        out = line_extent(&p.style, cache);
    }
    out
}

/// The text area of a section's pages: (left, right, top, bottom) margins.
fn margins(pages: &[&PageOut]) -> (f32, f32, f32, f32) {
    let (mut l, mut r, mut t, mut b) = (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY);
    let (mut w, mut h) = (612.0f32, 792.0f32);
    for page in pages {
        (w, h) = (page.w, page.h);
        for f in &page.flow {
            match f {
                Flow::Para(p) => {
                    l = l.min(p.x_first.min(p.x_rest));
                    r = r.max(p.x_right);
                    t = t.min(p.top);
                    b = b.max(p.bottom);
                }
                Flow::Image { rect, .. } => {
                    l = l.min(rect.x0 as f32);
                    r = r.max(rect.x1 as f32);
                    t = t.min(rect.y0 as f32);
                    b = b.max(rect.y1 as f32);
                }
                Flow::Columns(_) | Flow::ColumnBreak | Flow::ColumnsEnd => {}
            }
        }
    }
    if !l.is_finite() || !r.is_finite() || r - l < 72.0 {
        return (72.0, 72.0, 72.0, 72.0);
    }
    let left = l.clamp(MIN_MARGIN, w * 0.3);
    let right = (w - r).clamp(MIN_MARGIN, w * 0.3);
    let top = if t.is_finite() { t.clamp(MIN_MARGIN, h * 0.3).min(72.0) } else { 72.0 };
    let bottom = if b.is_finite() { (h - b).clamp(MIN_MARGIN, h * 0.3).min(72.0) } else { 72.0 };
    (left, right, top, bottom)
}

/// Section geometry for pages of `w` × `h` with these margins.
fn section(w: f32, h: f32, (left, right, top, bottom): (f32, f32, f32, f32), header: f32, footer: f32) -> SectionProps {
    SectionProps {
        page_w: w,
        page_h: h,
        landscape: w > h,
        margin_left: left,
        margin_right: right,
        margin_top: top,
        margin_bottom: bottom,
        header,
        footer,
        ..SectionProps::default()
    }
}

/// Sections as they are written: the one being filled, and where its blocks start.
struct Sections {
    cur: SectionProps,
    start: usize,
}

impl Sections {
    /// Start the section `next` after the blocks written so far: the current section ends with
    /// the last of them. A section with no blocks yet becomes `next` instead, keeping how it
    /// starts when `keep_start` (columns turned on or off where nothing has been written yet).
    fn begin(&mut self, body: &mut Blocks, mut next: SectionProps, keep_start: bool) {
        if body.len() == self.start {
            if keep_start {
                next.start = self.cur.start;
            }
            self.cur = next;
            return;
        }
        let ended = std::mem::replace(&mut self.cur, next);
        match body.last_mut().map(Arc::make_mut) {
            Some(Block::Para(p)) => p.section = Some(Box::new(ended)),
            _ => {
                let mut p = empty_para();
                p.section = Some(Box::new(ended));
                body.push(Arc::new(Block::Para(p)));
            }
        }
        self.start = body.len();
    }
}

/// Write the pages as `doc`'s body. Returns where each page's blocks start.
pub(crate) fn fill(doc: &mut Document, pages: &[PageOut], running: &RunningParts) -> Vec<usize> {
    let mut page_starts = Vec::with_capacity(pages.len());
    let mut body: Blocks = Vec::new();
    // Runs of pages with the same size.
    let mut runs: Vec<Vec<&PageOut>> = Vec::new();
    for page in pages {
        match runs.last_mut() {
            Some(run) if run.last().is_some_and(|p| (p.w - page.w).abs() < 1.0 && (p.h - page.h).abs() < 1.0) => run.push(page),
            _ => runs.push(vec![page]),
        }
    }
    let header_part = running.header.as_ref().map(|r| doc.add_part(PartKind::Header, vec![Arc::new(Block::Para(running_para(r)))]));
    let footer_part = running.footer.as_ref().map(|r| doc.add_part(PartKind::Footer, vec![Arc::new(Block::Para(running_para(r)))]));
    let mut sections = Sections { cur: SectionProps::default(), start: 0 };
    let mut metrics = HashMap::new();
    for (ri, run) in runs.iter().enumerate() {
        let (w, h) = run.first().map_or((612.0, 792.0), |p| (p.w, p.h));
        let m = margins(run);
        let header_y = running.header.as_ref().map_or(36.0, |r| r.para.top.clamp(0.0, h / 3.0));
        let footer_y = running.footer.as_ref().map_or(36.0, |r| (h - r.para.bottom).clamp(0.0, h / 3.0));
        let mut base = section(w, h, m, header_y, footer_y);
        base.headers.default = header_part;
        base.footers.default = footer_part;
        if ri == 0 {
            sections.cur = base.clone();
        } else {
            // A new page size: a section of its own, starting on a new page.
            sections.begin(&mut body, base.clone(), false);
        }
        for (pi, page) in run.iter().enumerate() {
            let page_start = body.len();
            page_starts.push(page_start);
            write_page(doc, page, m, &base, &mut sections, &mut body, &mut metrics);
            if body.len() == page_start {
                body.push(Arc::new(Block::Para(empty_para())));
            }
            // Each PDF page starts a page.
            if pi > 0
                && let Some(Block::Para(p)) = body.get_mut(page_start).map(Arc::make_mut)
            {
                p.props.page_break_before = Some(true);
            }
        }
    }
    if body.is_empty() {
        body.push(Arc::new(Block::Para(empty_para())));
    }
    doc.body = body;
    doc.last_section = sections.cur;
    page_starts
}

/// Rounds of [`fit`]; each lays the document out once.
const FIT_ROUNDS: usize = 4;

/// Make each PDF page fit on one page of the document where it can: the fonts this computer
/// sets the text in may run longer than the PDF's, and a page that spills over leaves the next
/// page mostly empty (every PDF page starts a new one). A page that spills has its spacing
/// tightened, then its line spacing, then its text made a little smaller, until it fits.
pub(crate) fn fit(doc: &mut Document, page_starts: &[usize]) {
    let mut cache = wordcraft_layout::LayoutCache::new();
    let opts = wordcraft_layout::LayoutOptions::default();
    let mut tries = vec![0usize; page_starts.len()];
    for _ in 0..FIT_ROUNDS {
        let lay = wordcraft_layout::layout(doc, &mut cache, &opts);
        let page_of = |block: usize, last: bool| {
            let pieces = lay.index.get(&(wordcraft_doc::StoryRef::Body, wordcraft_doc::Path::top(block)))?;
            let piece = if last { pieces.last() } else { pieces.first() }?;
            Some(piece.0)
        };
        let mut changed = false;
        for (k, start) in page_starts.iter().enumerate() {
            let end = page_starts.get(k + 1).copied().unwrap_or(doc.body.len());
            if end <= *start {
                continue;
            }
            let (Some(first), Some(last)) = (page_of(*start, false), page_of(end - 1, true)) else { continue };
            if last <= first {
                continue;
            }
            let Some(round) = tries.get_mut(k) else { continue };
            *round += 1;
            changed = true;
            for block in doc.body.get_mut(*start..end).into_iter().flatten() {
                if let Block::Para(p) = Arc::make_mut(block) {
                    tighten(p, *round);
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// One step of making a paragraph take less room (see [`fit`]).
fn tighten(p: &mut Paragraph, round: usize) {
    match round {
        1 => {
            p.props.space_before = p.props.space_before.map(|v| v * 0.4);
        }
        2 => {
            p.props.space_before = p.props.space_before.map(|v| v.min(2.0));
            if matches!(p.props.line_spacing, Some(LineSpacing::AtLeast(_))) {
                p.props.line_spacing = Some(LineSpacing::Multiple(1.0));
            }
        }
        _ => {
            let scale = 0.92;
            let shrink = |c: &mut CharProps| c.size = c.size.map(|s| ((s * scale * 2.0).round() / 2.0).max(4.0));
            let len = p.text.len();
            let _ = p.format(0, len, &|c| shrink(c));
            shrink(&mut p.mark);
        }
    }
}

fn empty_para() -> Paragraph {
    let mut p = Paragraph::new();
    p.props.space_before = Some(0.0);
    p.props.space_after = Some(0.0);
    p
}

fn doc_align(a: Align) -> DocAlign {
    match a {
        Align::Left => DocAlign::Left,
        Align::Center => DocAlign::Center,
        Align::Right => DocAlign::Right,
        Align::Justify => DocAlign::Justify,
    }
}

/// A running header or footer line as a paragraph of its part; with `page_number` its first
/// number is the page's own, a PAGE field.
fn running_para(r: &Running) -> Paragraph {
    let mut p = empty_para();
    p.props.align = Some(doc_align(r.para.align));
    let mut done = !r.page_number;
    for piece in &r.para.pieces {
        if !done && let Some(start) = piece.text.find(|c: char| c.is_ascii_digit()) {
            let end = piece.text.get(start..).and_then(|t| t.find(|c: char| !c.is_ascii_digit())).map_or(piece.text.len(), |e| start + e);
            let before = piece.text.get(..start).unwrap_or("");
            let after = piece.text.get(end..).unwrap_or("");
            add_text(&mut p, &[Piece { text: before.into(), style: piece.style.clone() }]);
            let field =
                InlineObject::Field { instr: "PAGE".into(), result: "1".into(), locked: false, dirty: false, code: false, form: String::new() };
            let off = p.text.len();
            let _ = p.insert_object(off, field, &char_props(&piece.style));
            add_text(&mut p, &[Piece { text: after.into(), style: piece.style.clone() }]);
            done = true;
            continue;
        }
        add_text(&mut p, std::slice::from_ref(piece));
    }
    if let Some(s) = first_style(&r.para) {
        p.mark = char_props(s);
    }
    p
}

/// The frame paragraphs are placed in: the text area, or one column of it.
#[derive(Clone, Copy)]
struct Frame {
    left: f32,
    right: f32,
}

/// The columns' section: the base section with these columns, whose widths fill the text area
/// (the first starts at the left margin, the last ends at the right one).
fn columns_section(base: &SectionProps, spans: &[(f32, f32)], frame: Frame) -> (SectionProps, Vec<Frame>) {
    let mut frames: Vec<Frame> = Vec::with_capacity(spans.len());
    let n = spans.len();
    for (i, (l, r)) in spans.iter().enumerate() {
        let left = if i == 0 { frame.left } else { *l };
        let right = if i + 1 == n { frame.right } else { *r };
        frames.push(Frame { left, right: right.max(left + 36.0) });
    }
    let mut widths = Vec::with_capacity(n);
    for (i, f) in frames.iter().enumerate() {
        let space = frames.get(i + 1).map_or(0.0, |next| (next.left - f.right).max(6.0));
        widths.push((f.right - f.left, space));
    }
    let mut sect = base.clone();
    sect.start = SectionStart::Continuous;
    sect.columns = Columns { count: u32::try_from(n).unwrap_or(1), space: widths.first().map_or(18.0, |w| w.1), separator: false, widths };
    (sect, frames)
}

/// A paragraph that only ends a column.
fn column_break() -> Paragraph {
    let mut p = empty_para();
    let tiny = CharProps { size: Some(1.0), ..Default::default() };
    let _ = p.insert_text(0, &COLUMN_BREAK.to_string(), &tiny);
    p.mark = tiny;
    p.props.line_spacing = Some(LineSpacing::Exactly(1.0));
    p
}

fn write_page(
    doc: &mut Document,
    page: &PageOut,
    (ml, mr, mt, _mb): (f32, f32, f32, f32),
    base: &SectionProps,
    sections: &mut Sections,
    body: &mut Blocks,
    metrics: &mut HashMap<(String, bool, bool), (f64, f64)>,
) {
    let full = Frame { left: ml, right: page.w - mr };
    let mut frame = full;
    let mut frames: Vec<Frame> = Vec::new();
    let mut column = 0usize;
    // The last line written: its baseline and how far its text reaches below it.
    let mut prev: Option<(f32, f32)> = None;
    // Where the columns start: each column's first paragraph is spaced from there.
    let mut cols_top: Option<(f32, f32)> = None;
    // The lowest any column reached, for what follows the columns.
    let mut cols_low: Option<(f32, f32)> = None;
    let lower = |a: Option<(f32, f32)>, b: Option<(f32, f32)>| match (a, b) {
        (Some(x), Some(y)) => Some(if x.0 + x.1 >= y.0 + y.1 { x } else { y }),
        (x, y) => x.or(y),
    };
    let first_block = body.len();
    for f in &page.flow {
        let (text_left, text_right) = (frame.left, frame.right);
        match f {
            Flow::Columns(spans) => {
                let (sect, fs) = columns_section(base, spans, full);
                sections.begin(body, sect, true);
                frames = fs;
                column = 0;
                if let Some(first) = frames.first() {
                    frame = *first;
                }
                cols_top = prev;
            }
            Flow::ColumnBreak => {
                cols_low = lower(cols_low, prev);
                body.push(Arc::new(Block::Para(column_break())));
                column += 1;
                if let Some(next) = frames.get(column) {
                    frame = *next;
                }
                prev = cols_top;
            }
            Flow::ColumnsEnd => {
                let mut next = base.clone();
                next.start = SectionStart::Continuous;
                sections.begin(body, next, true);
                frame = full;
                frames.clear();
                // The full width continues below the longest column.
                prev = lower(cols_low, prev);
                cols_low = None;
            }
            Flow::Para(po) => {
                let mut p = Paragraph::new();
                add_text(&mut p, &po.pieces);
                if let Some(s) = first_style(po) {
                    p.mark = char_props(s);
                }
                let mut props = ParaProps { align: Some(doc_align(po.align)), space_after: Some(0.0), ..Default::default() };
                match po.align {
                    Align::Center | Align::Right => {
                        let l = (po.region.0 - text_left).max(0.0);
                        let r = (text_right - po.region.1).max(0.0);
                        props.indent_left = (l > 1.0).then_some(l);
                        props.indent_right = (r > 1.0).then_some(r);
                    }
                    Align::Left | Align::Justify => {
                        let left = (po.x_rest - text_left).clamp(-text_left, (text_right - text_left - 36.0).max(0.0));
                        props.indent_left = (left.abs() > 0.5).then_some(left);
                        let first = po.x_first - po.x_rest;
                        props.indent_first = (first.abs() > 0.5).then_some(first);
                        if po.align == Align::Justify {
                            let r = (text_right - po.x_right).max(0.0);
                            props.indent_right = (r > 2.0).then_some(r);
                        }
                    }
                }
                if !po.tabs.is_empty() {
                    props.tabs = Some(
                        po.tabs
                            .iter()
                            .map(|x| TabStop { pos: (x - text_left).max(0.0), align: TabAlign::Left, leader: TabLeader::default() })
                            .collect(),
                    );
                }
                let (ascent, descent) = para_extent(&po.pieces, metrics);
                let pitch = po.pitch.filter(|p| p.is_finite()).map(|p| p.clamp(0.8 * po.size, 4.0 * po.size));
                props.line_spacing = Some(match pitch {
                    Some(pitch) => LineSpacing::AtLeast(pitch),
                    None => LineSpacing::Multiple(1.0),
                });
                // A line "at least" as tall as the pitch puts what it adds above the text.
                let above = pitch.map_or(ascent, |p| (p - descent).max(ascent));
                let before = match prev {
                    Some((baseline, below)) => po.first_baseline - baseline - below - above,
                    None => po.first_baseline - mt - above,
                };
                props.space_before = Some(before.clamp(0.0, 400.0));
                props.outline_level = po.heading;
                p.props = props;
                prev = Some((po.last_baseline, descent));
                body.push(Arc::new(Block::Para(p)));
            }
            Flow::Image { index, rect, region } => {
                let Some(img) = page.images.get(*index) else { continue };
                let media = doc.add_media(img.bytes.clone(), img.ext);
                let max_w = (text_right - text_left).max(36.0);
                let (mut w, mut h) = (rect.width() as f32, rect.height() as f32);
                if w > max_w {
                    h *= max_w / w;
                    w = max_w;
                }
                let mut p = Paragraph::new();
                let obj = InlineObject::Image {
                    media,
                    w,
                    h,
                    alt: String::new(),
                    float: Float::default(),
                    crop: [0.0; 4],
                    fx: Default::default(),
                    ole: None,
                };
                let _ = p.insert_object(0, obj, &CharProps::default());
                let centre = (region.0 + region.1) / 2.0;
                let img_centre = ((rect.x0 + rect.x1) / 2.0) as f32;
                let mut props = ParaProps { space_after: Some(0.0), line_spacing: Some(LineSpacing::Multiple(1.0)), ..Default::default() };
                if (img_centre - centre).abs() < 0.05 * (region.1 - region.0) && (rect.x0 as f32) > region.0 + 12.0 {
                    props.align = Some(DocAlign::Center);
                } else {
                    props.align = Some(DocAlign::Left);
                    let left = (rect.x0 as f32 - text_left).clamp(0.0, (text_right - text_left - w).max(0.0));
                    props.indent_left = (left > 0.5).then_some(left);
                }
                let top = rect.y0 as f32;
                let before = match prev {
                    Some((baseline, below)) => top - baseline - below,
                    None => top - mt,
                };
                props.space_before = Some(before.clamp(0.0, 400.0));
                p.props = props;
                // The picture sits on the line's baseline.
                prev = Some((top + h, 0.0));
                body.push(Arc::new(Block::Para(p)));
            }
        }
    }
    // Text on other baselines, after the page's own.
    for (_, _, text) in &page.rotated {
        let mut p = empty_para();
        let style = Style {
            family: "Arial".into(),
            size: 10.0,
            bold: false,
            italic: false,
            color: [0; 3],
            script: Script::Normal,
            underline: false,
            strike: false,
        };
        add_text(&mut p, &[Piece { text: text.clone(), style }]);
        body.push(Arc::new(Block::Para(p)));
    }
    // Pictures behind the text, where the page had them.
    if !page.behind.is_empty() {
        if body.len() == first_block {
            body.push(Arc::new(Block::Para(empty_para())));
        }
        for index in &page.behind {
            let Some(img) = page.images.get(*index) else { continue };
            let media = doc.add_media(img.bytes.clone(), img.ext);
            let r: Rect = img.rect.intersect(Rect::new(0.0, 0.0, f64::from(page.w), f64::from(page.h)));
            let float =
                Float { wrap: Wrap::BehindText, h_rel: Anchor::Page, v_rel: Anchor::Page, x: r.x0 as f32, y: r.y0 as f32, ..Float::default() };
            let obj = InlineObject::Image {
                media,
                w: img.rect.width() as f32,
                h: img.rect.height() as f32,
                alt: String::new(),
                float,
                crop: [0.0; 4],
                fx: Default::default(),
                ole: None,
            };
            if let Some(Block::Para(p)) = body.get_mut(first_block).map(Arc::make_mut) {
                let _ = p.insert_object(0, obj, &CharProps::default());
            }
        }
    }
}
