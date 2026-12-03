//! Reading order and paragraphs. A page's segments and pictures are cut recursively along the
//! widest blank strip (columns first, then the blank bands between blocks), which puts columns
//! one after the other; consecutive lines then join into paragraphs where their size, spacing
//! and edges say they continue one another.

use kurbo::Rect;

use super::lines::{Piece, Seg, Style};

/// Paragraph alignment as read off the page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// A paragraph of the page, in page coordinates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParaOut {
    /// The text; a table-like row has its cells separated by tabs.
    pub pieces: Vec<Piece>,
    /// Tab stops (page x) for a table-like row.
    pub tabs: Vec<f32>,
    /// Left edge of the first line, and of the lines after it.
    pub x_first: f32,
    pub x_rest: f32,
    /// Rightmost line end.
    pub x_right: f32,
    /// The column it sits in (left, right).
    pub region: (f32, f32),
    pub align: Align,
    pub top: f32,
    pub bottom: f32,
    pub first_baseline: f32,
    pub last_baseline: f32,
    /// Baseline to baseline, when it has more than one line.
    pub pitch: Option<f32>,
    pub size: f32,
    pub lines: usize,
    /// Outline level (0 = Heading 1), set later for large text.
    pub heading: Option<u8>,
}

/// What a page holds, in reading order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Flow {
    Para(ParaOut),
    /// A picture (index into the page's pictures) on a line of its own.
    Image {
        index: usize,
        rect: Rect,
        region: (f32, f32),
    },
    /// Columns side by side start here: each column's left and right edge.
    Columns(Vec<(f32, f32)>),
    /// The next column starts.
    ColumnBreak,
    /// The columns end; the page's full width again.
    ColumnsEnd,
}

/// Recursion bound for the cuts; deeper nodes are read top to bottom.
const MAX_DEPTH: usize = 160;

#[derive(Clone, Copy, Debug)]
struct Bx {
    x0: f32,
    x1: f32,
    top: f32,
    bottom: f32,
}

enum Item<'a> {
    Seg(&'a Seg),
    Img(usize, Rect),
}

impl Item<'_> {
    fn bx(&self) -> Bx {
        match self {
            Item::Seg(s) => Bx { x0: s.x0, x1: s.x1, top: s.top, bottom: s.bottom },
            Item::Img(_, r) => Bx { x0: r.x0 as f32, x1: r.x1 as f32, top: r.y0 as f32, bottom: r.y1 as f32 },
        }
    }
}

/// The page's flow: `segs` and the pictures `images` (index, box) that stand in the text, with
/// `region` the text area's left and right edges.
pub(crate) fn flow(segs: &[Seg], images: &[(usize, Rect)], region: (f32, f32)) -> Vec<Flow> {
    let mut items: Vec<Item<'_>> = segs.iter().map(Item::Seg).collect();
    items.extend(images.iter().map(|(i, r)| Item::Img(*i, *r)));
    let boxes: Vec<Bx> = items.iter().map(Item::bx).collect();
    let tree = cut((0..items.len()).collect(), &items, &boxes, region, 0);
    let mut rows: Vec<RowOrImage<'_>> = Vec::new();
    serialize(tree, &items, &boxes, false, &mut rows);
    paragraphs(rows)
}

fn median_size(ids: &[usize], items: &[Item<'_>]) -> f32 {
    let mut sizes: Vec<f32> = ids.iter().filter_map(|i| if let Some(Item::Seg(s)) = items.get(*i) { Some(s.size) } else { None }).collect();
    sizes.sort_by(f32::total_cmp);
    sizes.get(sizes.len() / 2).copied().unwrap_or(10.0)
}

/// Blank strips between the intervals, widest first: (start, end).
fn gaps(mut spans: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    let mut end: Option<f32> = None;
    for (a, b) in spans {
        match end {
            Some(e) if a > e => {
                out.push((e, a));
                end = Some(b);
            }
            Some(e) => end = Some(e.max(b)),
            None => end = Some(b),
        }
    }
    out.sort_by(|x, y| (y.1 - y.0).total_cmp(&(x.1 - x.0)));
    out
}

/// The page cut into blocks: stacked bands, columns side by side, and leaves of text read top
/// to bottom.
enum Node {
    Leaf(Vec<usize>, (f32, f32)),
    Stack(Vec<Node>),
    Cols(Vec<Node>),
}

/// Columns of a page that become columns of the document; more, or narrower, are read one after
/// the other.
const MAX_COLUMNS: usize = 6;
const MIN_COLUMN_WIDTH: f32 = 54.0;

fn node_span(n: &Node, boxes: &[Bx]) -> (f32, f32) {
    match n {
        Node::Leaf(ids, _) => span(ids, boxes),
        Node::Stack(c) | Node::Cols(c) => {
            c.iter().map(|n| node_span(n, boxes)).fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), (l, r)| (a.min(l), b.max(r)))
        }
    }
}

/// Rows in reading order. Columns at the top become document columns (markers around them);
/// columns within columns are read one after the other.
fn serialize<'a>(n: Node, items: &[Item<'a>], boxes: &[Bx], in_cols: bool, out: &mut Vec<RowOrImage<'a>>) {
    match n {
        Node::Leaf(ids, region) => rows_of(&ids, items, boxes, region, out),
        Node::Stack(children) => children.into_iter().for_each(|c| serialize(c, items, boxes, in_cols, out)),
        Node::Cols(children) => {
            let spans: Vec<(f32, f32)> = children.iter().map(|c| node_span(c, boxes)).collect();
            let as_columns = !in_cols
                && (2..=MAX_COLUMNS).contains(&children.len())
                && spans.iter().all(|(l, r)| l.is_finite() && r.is_finite() && r - l >= MIN_COLUMN_WIDTH);
            if as_columns {
                out.push(RowOrImage::Mark(Flow::Columns(spans)));
            }
            for (i, c) in children.into_iter().enumerate() {
                if as_columns && i > 0 {
                    out.push(RowOrImage::Mark(Flow::ColumnBreak));
                }
                serialize(c, items, boxes, in_cols || as_columns, out);
            }
            if as_columns {
                out.push(RowOrImage::Mark(Flow::ColumnsEnd));
            }
        }
    }
}

fn cut(ids: Vec<usize>, items: &[Item<'_>], boxes: &[Bx], region: (f32, f32), depth: usize) -> Node {
    if ids.len() <= 1 || depth > MAX_DEPTH {
        return Node::Leaf(ids, region);
    }
    let size = median_size(&ids, items);
    let get = |i: &usize| boxes.get(*i).copied();
    let all: Vec<Bx> = ids.iter().filter_map(get).collect();
    let left_edge = all.iter().map(|b| b.x0).fold(f32::INFINITY, f32::min);
    let right_edge = all.iter().map(|b| b.x1).fold(f32::NEG_INFINITY, f32::max);
    let width = (right_edge - left_edge).max(1.0);
    // Columns: a blank strip from top to bottom, with text-like lines on both sides.
    for (g0, g1) in gaps(all.iter().map(|b| (b.x0, b.x1)).collect()) {
        if g1 - g0 < (0.9 * size).max(8.0) {
            break;
        }
        let (left, right): (Vec<usize>, Vec<usize>) = ids.iter().partition(|i| get(i).is_some_and(|b| b.x1 <= g0 + 0.01));
        let columns = column_like(&left, items, width) && column_like(&right, items, width);
        if columns {
            let lr = span(&left, boxes);
            let rr = span(&right, boxes);
            let mut cols = Vec::new();
            for n in [cut(left, items, boxes, lr, depth + 1), cut(right, items, boxes, rr, depth + 1)] {
                match n {
                    Node::Cols(c) => cols.extend(c),
                    n => cols.push(n),
                }
            }
            return Node::Cols(cols);
        }
    }
    // Blocks: the widest blank band across.
    let bands = gaps(all.iter().map(|b| (b.top, b.bottom)).collect());
    if let Some((g0, _)) = bands.first().filter(|(a, b)| b - a > 0.05 * size) {
        let (above, below): (Vec<usize>, Vec<usize>) = ids.iter().partition(|i| get(i).is_some_and(|b| b.bottom <= g0 + 0.01));
        let mut stack = Vec::new();
        for n in [cut(above, items, boxes, region, depth + 1), cut(below, items, boxes, region, depth + 1)] {
            match n {
                Node::Stack(c) => stack.extend(c),
                n => stack.push(n),
            }
        }
        return Node::Stack(stack);
    }
    Node::Leaf(ids, region)
}

/// Left and right edges of `ids`.
fn span(ids: &[usize], boxes: &[Bx]) -> (f32, f32) {
    let l = ids.iter().filter_map(|i| boxes.get(*i)).map(|b| b.x0).fold(f32::INFINITY, f32::min);
    let r = ids.iter().filter_map(|i| boxes.get(*i)).map(|b| b.x1).fold(f32::NEG_INFINITY, f32::max);
    if l.is_finite() && r.is_finite() { (l, r) } else { (0.0, 0.0) }
}

/// Whether one side of a candidate column cut reads like a column of text (or holds only
/// pictures): enough lines, and lines wide enough not to be table cells.
fn column_like(ids: &[usize], items: &[Item<'_>], width: f32) -> bool {
    let mut widths: Vec<f32> = ids.iter().filter_map(|i| if let Some(Item::Seg(s)) = items.get(*i) { Some(s.x1 - s.x0) } else { None }).collect();
    if widths.is_empty() {
        return !ids.is_empty();
    }
    if widths.len() < 3 {
        return false;
    }
    widths.sort_by(f32::total_cmp);
    widths.get(widths.len() / 2).is_some_and(|m| *m >= 0.22 * width)
}

enum RowOrImage<'a> {
    Mark(Flow),
    Row(Vec<&'a Seg>, (f32, f32)),
    Image(usize, Rect, (f32, f32)),
}

/// A leaf's segments in rows (segments whose text overlaps vertically), top to bottom, and its
/// pictures where they stand.
fn rows_of<'a>(ids: &[usize], items: &[Item<'a>], boxes: &[Bx], region: (f32, f32), out: &mut Vec<RowOrImage<'a>>) {
    let mut ids = ids.to_vec();
    ids.sort_by(|a, b| {
        let (ba, bb) = (boxes.get(*a), boxes.get(*b));
        ba.map(|x| x.top).unwrap_or(0.0).total_cmp(&bb.map(|x| x.top).unwrap_or(0.0))
    });
    let mut rows: Vec<RowOrImage<'a>> = Vec::new();
    for i in ids {
        match items.get(i) {
            Some(Item::Img(index, rect)) => rows.push(RowOrImage::Image(*index, *rect, region)),
            Some(Item::Seg(s)) => {
                let joins = match rows.last() {
                    Some(RowOrImage::Row(segs, _)) => segs.iter().any(|o| {
                        let overlap = s.bottom.min(o.bottom) - s.top.max(o.top);
                        overlap >= 0.5 * (s.bottom - s.top).min(o.bottom - o.top) && (s.baseline - o.baseline).abs() < 0.5 * s.size.max(o.size)
                    }),
                    _ => false,
                };
                match rows.last_mut() {
                    Some(RowOrImage::Row(segs, _)) if joins => segs.push(*s),
                    _ => rows.push(RowOrImage::Row(vec![*s], region)),
                }
            }
            None => {}
        }
    }
    for r in &mut rows {
        if let RowOrImage::Row(segs, _) = r {
            segs.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        }
    }
    out.extend(rows);
}

/// Characters that start a list item.
pub(crate) fn is_bullet(c: char) -> bool {
    matches!(
        c,
        '•' | '◦'
            | '▪'
            | '▫'
            | '■'
            | '□'
            | '●'
            | '○'
            | '–'
            | '·'
            | '➢'
            | '►'
            | '▶'
            | '✓'
            | '✔'
            | '\u{F0B7}'
            | '\u{F0A7}'
            | '\u{F076}'
            | '\u{F0D8}'
            | '\u{F0FC}'
            | '\u{F0A8}'
            | '-'
            | '*'
    )
}

/// Whether `text` starts like a list item: a bullet, or a number or letter with `.` or `)`.
fn starts_item(text: &str) -> bool {
    let t = text.trim_start();
    let mut chars = t.chars();
    let Some(first) = chars.next() else { return false };
    if is_bullet(first) {
        return chars.next().is_some_and(char::is_whitespace);
    }
    let head: String = t.chars().take(5).collect();
    let marker_end = head.find(['.', ')']);
    match marker_end {
        Some(i) if i > 0 => {
            let label = head.get(..i).unwrap_or("");
            let rest = t.get(i + 1..).unwrap_or("");
            let numeric = label.trim_start_matches('(').chars().all(|c| c.is_ascii_digit());
            let letter = label.trim_start_matches('(').chars().count() == 1 && label.chars().all(|c| c.is_alphabetic() || c == '(');
            (numeric || letter) && rest.starts_with(' ')
        }
        _ => false,
    }
}

/// An open paragraph.
struct Acc<'a> {
    lines: Vec<&'a Seg>,
    region: (f32, f32),
    pieces: Vec<Piece>,
    tabs: Vec<f32>,
    tabular: bool,
}

fn paragraphs(rows: Vec<RowOrImage<'_>>) -> Vec<Flow> {
    let mut out = Vec::new();
    let mut open: Option<Acc<'_>> = None;
    for row in rows {
        match row {
            RowOrImage::Mark(mark) => {
                if let Some(a) = open.take() {
                    out.push(Flow::Para(close(a)));
                }
                out.push(mark);
            }
            RowOrImage::Image(index, rect, region) => {
                if let Some(a) = open.take() {
                    out.push(Flow::Para(close(a)));
                }
                out.push(Flow::Image { index, rect, region });
            }
            RowOrImage::Row(segs, region) => {
                if segs.len() > 1 {
                    if let Some(a) = open.take() {
                        out.push(Flow::Para(close(a)));
                    }
                    out.push(Flow::Para(close(tabular(segs, region))));
                    continue;
                }
                let Some(seg) = segs.first().copied() else { continue };
                match open.as_mut() {
                    Some(a) if continues(a, seg, region) => append(a, seg),
                    _ => {
                        if let Some(a) = open.take() {
                            out.push(Flow::Para(close(a)));
                        }
                        open = Some(Acc { lines: vec![seg], region, pieces: seg.pieces.clone(), tabs: Vec::new(), tabular: false });
                    }
                }
            }
        }
    }
    if let Some(a) = open.take() {
        out.push(Flow::Para(close(a)));
    }
    out
}

/// A row of separate cells as one paragraph: the cells' text with tabs between, a stop at each
/// cell's left edge.
fn tabular<'a>(segs: Vec<&'a Seg>, region: (f32, f32)) -> Acc<'a> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut tabs = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        if i > 0 {
            let style = pieces.last().map(|p| p.style.clone()).or_else(|| s.pieces.first().map(|p| p.style.clone()));
            if let Some(style) = style {
                pieces.push(Piece { text: "\t".into(), style });
            }
            tabs.push(s.x0);
        }
        pieces.extend(s.pieces.iter().cloned());
    }
    Acc { lines: segs, region, pieces, tabs, tabular: true }
}

/// Whether `seg` is the next line of the paragraph `a`.
fn continues(a: &Acc<'_>, seg: &Seg, region: (f32, f32)) -> bool {
    let Some(last) = a.lines.last() else { return false };
    if a.tabular || a.region != region {
        return false;
    }
    let size = last.size;
    if (seg.size - size).abs() > 0.12 * size || seg.bold() != last.bold() {
        return false;
    }
    let pitch = seg.baseline - last.baseline;
    if pitch < 0.6 * size || pitch > 1.8 * size {
        return false;
    }
    if a.lines.len() >= 2
        && let (Some(p), Some(q)) = (a.lines.get(a.lines.len() - 2), a.lines.last())
        && (pitch - (q.baseline - p.baseline)).abs() > 0.2 * size
    {
        return false;
    }
    let text = seg.text();
    if starts_item(&text) {
        return false;
    }
    // The line before is full when the next line's first word would not have fitted after it.
    let right = if a.lines.len() >= 2 { a.lines.iter().map(|l| l.x1).fold(f32::NEG_INFINITY, f32::max) } else { region.1 };
    let word = text.split_whitespace().next().map_or(0, |w| w.chars().count()) as f32;
    let room = right - last.x1;
    let full = room < word * 0.55 * size + 0.6 * size || room < 1.0 * size;
    let centre = (region.0 + region.1) / 2.0;
    let centred = |l: &Seg| ((l.x0 + l.x1) / 2.0 - centre).abs() < (1.5 * size).max(0.03 * (region.1 - region.0)) && l.x0 > region.0 + 1.5 * size;
    if !full && !(centred(last) && centred(seg)) {
        return false;
    }
    let first = a.lines.first().map_or(seg.x0, |l| l.x0);
    if a.lines.len() >= 2 {
        let rest = a.lines.get(1).map_or(seg.x0, |l| l.x0);
        if (seg.x0 - rest).abs() > 0.6 * size && !(centred(last) && centred(seg)) {
            return false;
        }
    } else if seg.x0 > first + 0.6 * size && !starts_item(&a.lines.first().map(|l| l.text()).unwrap_or_default()) && !(centred(last) && centred(seg))
    {
        // The second line further in than the first: a new, indented paragraph.
        return false;
    }
    true
}

/// Join `seg` to the paragraph as its next line.
fn append<'a>(a: &mut Acc<'a>, seg: &'a Seg) {
    let prev_text: String = a.pieces.iter().map(|p| p.text.as_str()).collect();
    let next = seg.text();
    let mut prev_chars = prev_text.chars().rev();
    let hyphen_join =
        prev_chars.next() == Some('-') && prev_chars.next().is_some_and(char::is_lowercase) && next.chars().next().is_some_and(char::is_lowercase);
    if hyphen_join {
        if let Some(last) = a.pieces.last_mut() {
            last.text.pop();
        }
    } else if let Some(last) = a.pieces.last_mut()
        && !last.text.ends_with(' ')
    {
        last.text.push(' ');
    }
    for p in &seg.pieces {
        match a.pieces.last_mut() {
            Some(last) if last.style == p.style => last.text.push_str(&p.text),
            _ => a.pieces.push(p.clone()),
        }
    }
    a.lines.push(seg);
}

fn close(a: Acc<'_>) -> ParaOut {
    let lines = &a.lines;
    let x_first = lines.first().map_or(0.0, |l| l.x0);
    let x_rest = if lines.len() >= 2 { lines.iter().skip(1).map(|l| l.x0).fold(f32::INFINITY, f32::min) } else { x_first };
    let x_right = lines.iter().map(|l| l.x1).fold(f32::NEG_INFINITY, f32::max);
    let first_baseline = lines.first().map_or(0.0, |l| l.baseline);
    let last_baseline = lines.last().map_or(first_baseline, |l| l.baseline);
    let top = lines.iter().map(|l| l.top).fold(f32::INFINITY, f32::min);
    let bottom = lines.iter().map(|l| l.bottom).fold(f32::NEG_INFINITY, f32::max);
    let size = dominant_size(&a.pieces).unwrap_or_else(|| lines.first().map_or(11.0, |l| l.size));
    let pitch = (lines.len() >= 2 && !a.tabular).then(|| (last_baseline - first_baseline) / (lines.len() - 1) as f32);
    let align = if a.tabular { Align::Left } else { align_of(lines, a.region, size) };
    let mut pieces = a.pieces;
    // A list item: the bullet's space becomes a tab to where its text starts, which the lines
    // after it hang at too.
    let item_x = lines.first().and_then(|l| l.item_x);
    let mut tabs = a.tabs;
    let mut x_rest = x_rest;
    let hang = item_x.or((lines.len() >= 2 && x_rest > x_first + 0.3 * size).then_some(x_rest));
    if let Some(text_x) = hang
        && !a.tabular
        && let Some(first) = pieces.first_mut()
        && first.text.chars().next().is_some_and(is_bullet)
        && let Some(i) = first.text.find(' ')
    {
        first.text.replace_range(i..i + 1, "\t");
        if lines.len() < 2 {
            x_rest = text_x;
        }
        tabs.push(text_x);
    }
    ParaOut {
        pieces,
        tabs,
        x_first,
        x_rest: if x_rest.is_finite() { x_rest } else { x_first },
        x_right: if x_right.is_finite() { x_right } else { x_first },
        region: a.region,
        align,
        top: if top.is_finite() { top } else { first_baseline - size },
        bottom: if bottom.is_finite() { bottom } else { last_baseline },
        first_baseline,
        last_baseline,
        pitch,
        size,
        lines: lines.len(),
        heading: None,
    }
}

/// The size most of the text is set in.
pub(crate) fn dominant_size(pieces: &[Piece]) -> Option<f32> {
    let mut counts: Vec<(f32, usize)> = Vec::new();
    for p in pieces {
        let n = p.text.chars().filter(|c| !c.is_whitespace()).count();
        match counts.iter_mut().find(|(s, _)| (*s - p.style.size).abs() < 0.01) {
            Some((_, c)) => *c += n,
            None => counts.push((p.style.size, n)),
        }
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(s, _)| s)
}

fn align_of(lines: &[&Seg], region: (f32, f32), size: f32) -> Align {
    let width = region.1 - region.0;
    let centre = (region.0 + region.1) / 2.0;
    let tol = (1.5 * size).max(0.03 * width);
    // Centred: every line's middle at the column's, clear of both edges, and (with more than one
    // line) lines that don't all start at the same place, as left-aligned or justified ones do.
    let starts_vary = lines.len() < 2 || {
        let (lo, hi) = lines.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), l| (a.min(l.x0), b.max(l.x0)));
        hi - lo > size
    };
    if starts_vary && lines.iter().all(|l| ((l.x0 + l.x1) / 2.0 - centre).abs() < tol && l.x0 > region.0 + 1.5 * size && l.x1 < region.1 - 1.5 * size)
    {
        return Align::Center;
    }
    if lines.iter().all(|l| (l.x1 - region.1).abs() < 0.8 * size && l.x0 > region.0 + 0.25 * width) {
        return Align::Right;
    }
    if lines.len() >= 2 {
        let right = lines.iter().map(|l| l.x1).fold(f32::NEG_INFINITY, f32::max);
        let body = lines.get(..lines.len() - 1).unwrap_or(&[]);
        if body.iter().all(|l| (right - l.x1) < 0.5 * size) && lines.len() >= 3 {
            return Align::Justify;
        }
    }
    Align::Left
}

/// Mark large paragraphs as headings: sizes clearly above the body size, the largest first, at
/// most three levels; long paragraphs stay body text.
pub(crate) fn mark_headings(pages: &mut [Vec<Flow>]) {
    let mut counts: Vec<(f32, usize)> = Vec::new();
    for flow in pages.iter() {
        for f in flow {
            if let Flow::Para(p) = f {
                for piece in &p.pieces {
                    let n = piece.text.chars().filter(|c| !c.is_whitespace()).count();
                    match counts.iter_mut().find(|(s, _)| (*s - piece.style.size).abs() < 0.01) {
                        Some((_, c)) => *c += n,
                        None => counts.push((piece.style.size, n)),
                    }
                }
            }
        }
    }
    let Some(body) = counts.iter().max_by_key(|(_, n)| *n).map(|(s, _)| *s) else { return };
    let mut big: Vec<f32> = counts.iter().map(|(s, _)| *s).filter(|s| *s >= 1.25 * body).collect();
    big.sort_by(|a, b| b.total_cmp(a));
    big.dedup_by(|a, b| (*a - *b).abs() < 0.6);
    for flow in pages.iter_mut() {
        for f in flow.iter_mut() {
            if let Flow::Para(p) = f
                && p.lines <= 3
                && p.tabs.is_empty()
                && let Some(level) = big.iter().position(|s| (*s - p.size).abs() < 0.6)
                && level < 3
            {
                p.heading = u8::try_from(level).ok();
            }
        }
    }
}

/// Style of a paragraph's first text, for its empty mark.
pub(crate) fn first_style(p: &ParaOut) -> Option<&Style> {
    p.pieces.first().map(|x| &x.style)
}

#[cfg(test)]
mod tests {
    use super::super::lines::Script;
    use super::*;

    fn seg(text: &str, x0: f32, x1: f32, baseline: f32, size: f32) -> Seg {
        let style = Style {
            family: "Arial".into(),
            size,
            bold: false,
            italic: false,
            color: [0; 3],
            script: Script::Normal,
            underline: false,
            strike: false,
        };
        Seg {
            pieces: vec![Piece { text: text.into(), style }],
            x0,
            x1,
            baseline,
            size,
            top: baseline - 0.8 * size,
            bottom: baseline + 0.22 * size,
            item_x: None,
        }
    }

    fn texts(flow: &[Flow]) -> Vec<String> {
        flow.iter()
            .map(|f| match f {
                Flow::Para(p) => p.pieces.iter().map(|x| x.text.as_str()).collect(),
                Flow::Image { .. } => "[image]".into(),
                Flow::Columns(_) => "[columns]".into(),
                Flow::ColumnBreak => "[break]".into(),
                Flow::ColumnsEnd => "[end]".into(),
            })
            .collect()
    }

    #[test]
    fn lines_join_into_paragraphs_and_a_short_line_ends_one() {
        let segs = vec![
            seg("The first line runs", 72.0, 540.0, 100.0, 11.0),
            seg("all the way and this ends", 72.0, 300.0, 113.0, 11.0),
            seg("A new paragraph after a gap.", 72.0, 400.0, 140.0, 11.0),
        ];
        let flow = flow(&segs, &[], (72.0, 540.0));
        assert_eq!(texts(&flow), ["The first line runs all the way and this ends", "A new paragraph after a gap."]);
    }

    #[test]
    fn two_columns_are_read_one_after_the_other() {
        let mut segs = Vec::new();
        for i in 0..6 {
            let y = 100.0 + 13.0 * i as f32;
            segs.push(seg(&format!("left {i}"), 72.0, 290.0, y, 11.0));
            segs.push(seg(&format!("right {i}"), 320.0, 540.0, y, 11.0));
        }
        let flow = flow(&segs, &[], (72.0, 540.0));
        let all = texts(&flow).join(" ");
        assert!(all.find("left 5").unwrap_or(usize::MAX) < all.find("right 0").unwrap_or(0), "{all}");
        assert!(all.starts_with("[columns]") && all.contains("left 5 [break] right 0") && all.ends_with("[end]"), "{all}");
    }

    #[test]
    fn a_table_row_stays_a_row_with_tabs() {
        let mut segs = Vec::new();
        for i in 0..4 {
            let y = 100.0 + 14.0 * i as f32;
            segs.push(seg(&format!("Item {i}"), 72.0, 120.0, y, 11.0));
            segs.push(seg(&format!("{i},00 €"), 400.0, 440.0, y, 11.0));
        }
        let flow = flow(&segs, &[], (72.0, 540.0));
        assert_eq!(texts(&flow).first().map(String::as_str), Some("Item 0\t0,00 €"));
        assert!(matches!(flow.first(), Some(Flow::Para(p)) if p.tabs == [400.0]));
    }

    #[test]
    fn a_hyphenated_line_end_is_joined() {
        let segs = vec![seg("eine Zusammen-", 72.0, 540.0, 100.0, 11.0), seg("arbeit endet hier.", 72.0, 200.0, 113.0, 11.0)];
        let flow = flow(&segs, &[], (72.0, 540.0));
        assert_eq!(texts(&flow), ["eine Zusammenarbeit endet hier."]);
    }

    #[test]
    fn a_centred_title_reads_as_centred() {
        let segs = vec![seg("Title", 280.0, 332.0, 100.0, 20.0), seg("Body text that fills the line", 72.0, 540.0, 140.0, 11.0)];
        let flow = flow(&segs, &[], (72.0, 540.0));
        assert!(matches!(flow.first(), Some(Flow::Para(p)) if p.align == Align::Center));
    }
}
