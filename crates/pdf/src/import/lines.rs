//! Glyphs into text: lines of glyphs sharing a baseline, split where a wide gap separates them
//! (columns, table cells) into segments, each a run of styled pieces with the spaces put back.

use super::extract::{DrawnGlyph, PageContent};
use super::fonts::{FontStyle, family_for};

/// Raised or lowered text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Script {
    #[default]
    Normal,
    Super,
    Sub,
}

/// Character formatting as read off the page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Style {
    pub family: String,
    /// Points, to the half point.
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: [u8; 3],
    pub script: Script,
    /// A line drawn under the text, or through it.
    pub underline: bool,
    pub strike: bool,
}

/// Text in one style.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Piece {
    pub text: String,
    pub style: Style,
}

/// A stretch of text on one baseline with no wide gap in it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Seg {
    pub pieces: Vec<Piece>,
    pub x0: f32,
    pub x1: f32,
    pub baseline: f32,
    /// The size most of its text has.
    pub size: f32,
    pub top: f32,
    pub bottom: f32,
    /// For a list item (a bullet, then a gap): where its text starts.
    pub item_x: Option<f32>,
}

impl Seg {
    pub fn text(&self) -> String {
        self.pieces.iter().map(|p| p.text.as_str()).collect()
    }

    pub fn bold(&self) -> bool {
        let (mut bold, mut all) = (0usize, 0usize);
        for p in &self.pieces {
            let n = p.text.chars().filter(|c| !c.is_whitespace()).count();
            all += n;
            if p.style.bold {
                bold += n;
            }
        }
        all > 0 && bold * 2 > all
    }
}

/// A gap this many times the font size splits a line into segments.
const SEGMENT_GAP: f32 = 1.8;
/// A gap this many times the font size is a space when the PDF draws none.
const SPACE_GAP: f32 = 0.1;

/// Half points.
pub(crate) fn round_size(size: f32) -> f32 {
    ((size * 2.0).round() / 2.0).clamp(1.0, 1638.0)
}

/// The page's horizontal text as segments, and the text of glyphs on other baselines (rotated or
/// vertical text), each run with the place it starts at.
pub(crate) fn segments(content: &PageContent) -> (Vec<Seg>, Vec<(f32, f32, String)>) {
    let families: Vec<String> = content.fonts.iter().map(family_for).collect();
    let mut rotated: Vec<(f32, f32, String)> = Vec::new();
    let mut upright: Vec<&DrawnGlyph> = Vec::new();
    for g in &content.glyphs {
        if g.rotated {
            match rotated.last_mut() {
                Some((_, _, s)) if !s.is_empty() && s.len() < 10_000 => s.push_str(&g.text),
                _ => rotated.push((g.x, g.y, g.text.clone())),
            }
        } else {
            upright.push(g);
        }
    }
    rotated.retain(|(_, _, s)| !s.trim().is_empty());
    let mut lines = Vec::new();
    for line in cluster_lines(upright) {
        for part in baselines(line) {
            lines.push(dedupe(part));
        }
    }
    let cuts = table_cuts(&lines);
    let mut out = Vec::new();
    for (line, cuts) in lines.iter().zip(cuts) {
        split_line(line, &cuts, &content.fonts, &families, &mut out);
    }
    (out, rotated)
}

/// A gap this many times the font size, too narrow to split a line by itself, splits it where
/// another line nearby has a cell starting at the same place: a table with narrow gaps.
const CELL_GAP: f32 = 0.45;
/// A gap at least this wide needs one other line with a cell there; a narrower one two.
const WIDE_CELL_GAP: f32 = 0.8;
/// Lines this many font sizes apart (or closer) are looked at together for table cells.
const TABLE_REACH: f32 = 8.0;

/// Where each line (glyphs left to right) starts a new piece after a wide gap: the gap's index
/// the x it ends at, and how wide it is in font sizes.
fn gaps_of(line: &[(&DrawnGlyph, bool)]) -> Vec<(usize, f32, f32)> {
    let mut out = Vec::new();
    for (i, pair) in line.windows(2).enumerate() {
        if let [(a, _), (b, _)] = pair {
            let size = a.size.max(b.size);
            let gap = b.x - (a.x + a.w);
            if gap > CELL_GAP * size && !a.text.trim().is_empty() && !b.text.trim().is_empty() {
                out.push((i + 1, b.x, gap / size));
            }
        }
    }
    out
}

/// For each line, the glyph indices it is split at: its hard gaps, and the narrower gaps that
/// line up with a cell start (after a gap) of another line close above or below.
fn table_cuts(lines: &[Vec<(&DrawnGlyph, bool)>]) -> Vec<Vec<usize>> {
    let info: Vec<(f32, f32, Vec<(usize, f32, f32)>)> = lines
        .iter()
        .map(|l| {
            let y = l.first().map_or(0.0, |(g, _)| g.y);
            let size = l.iter().map(|(g, _)| g.size).fold(0.0, f32::max);
            (y, size, gaps_of(l))
        })
        .collect();
    info.iter()
        .enumerate()
        .map(|(i, (y, size, gaps))| {
            gaps.iter()
                .filter(|(_, x, width)| {
                    if *width > SEGMENT_GAP {
                        return true;
                    }
                    let lined_up = info
                        .iter()
                        .enumerate()
                        .filter(|(j, (y2, _, g2))| {
                            *j != i && (y2 - y).abs() <= TABLE_REACH * size && g2.iter().any(|(_, x2, _)| (x2 - x).abs() <= 2.0)
                        })
                        .count();
                    lined_up >= if *width >= WIDE_CELL_GAP { 1 } else { 2 }
                })
                .map(|(k, _, _)| *k)
                .collect()
        })
        .collect()
}

/// A line left to right, a glyph printed twice in the same place (a poor man's bold) once, as
/// bold.
fn dedupe(mut line: Vec<&DrawnGlyph>) -> Vec<(&DrawnGlyph, bool)> {
    line.sort_by(|a, b| a.x.total_cmp(&b.x));
    let mut glyphs: Vec<(&DrawnGlyph, bool)> = Vec::with_capacity(line.len());
    for g in line {
        if let Some((prev, bold)) = glyphs.last_mut()
            && prev.text == g.text
            && !g.text.trim().is_empty()
            && (prev.x - g.x).abs() < 0.15 * g.size
            && (prev.y - g.y).abs() < 0.15 * g.size
        {
            *bold = true;
            continue;
        }
        glyphs.push((g, g.stroked));
    }
    glyphs
}

/// The vertical extent a glyph's text takes (ascender to descender).
fn extent(g: &DrawnGlyph) -> (f32, f32) {
    (g.y - 0.8 * g.size, g.y + 0.22 * g.size)
}

/// Glyphs grouped into lines: a glyph joins the line whose main text its height overlaps by at
/// least half.
fn cluster_lines(mut glyphs: Vec<&DrawnGlyph>) -> Vec<Vec<&DrawnGlyph>> {
    glyphs.sort_by(|a, b| a.y.total_cmp(&b.y));
    struct Acc<'g> {
        core: (f32, f32),
        core_size: f32,
        glyphs: Vec<&'g DrawnGlyph>,
    }
    let mut lines: Vec<Acc<'_>> = Vec::new();
    for g in glyphs {
        let (t, b) = extent(g);
        let mut best: Option<(usize, f32)> = None;
        let first = lines.len().saturating_sub(4);
        for (i, l) in lines.iter().enumerate().skip(first) {
            let overlap = b.min(l.core.1) - t.max(l.core.0);
            let need = 0.5 * (b - t).min(l.core.1 - l.core.0);
            if overlap >= need && best.is_none_or(|(_, o)| overlap > o) {
                best = Some((i, overlap));
            }
        }
        match best.and_then(|(i, _)| lines.get_mut(i)) {
            Some(l) => {
                if g.size > l.core_size {
                    l.core = (t, b);
                    l.core_size = g.size;
                }
                l.glyphs.push(g);
            }
            None => lines.push(Acc { core: (t, b), core_size: g.size, glyphs: vec![g] }),
        }
    }
    lines.into_iter().map(|l| l.glyphs).collect()
}

/// A line's glyphs by baseline. Small raised or lowered glyphs beside the main text stay with it
/// (superscripts, subscripts); text on another baseline that runs over the main text (two small
/// lines stacked in a table cell beside a large one) is a line of its own.
fn baselines(line: Vec<&DrawnGlyph>) -> Vec<Vec<&DrawnGlyph>> {
    let mut groups: Vec<(f32, f32, Vec<&DrawnGlyph>)> = Vec::new();
    for g in line {
        match groups.iter_mut().find(|(y, s, _)| (g.y - *y).abs() <= 0.2 * s.max(g.size)) {
            Some((_, s, v)) => {
                *s = s.max(g.size);
                v.push(g);
            }
            None => groups.push((g.y, g.size, vec![g])),
        }
    }
    if groups.len() <= 1 {
        return groups.into_iter().map(|(_, _, v)| v).collect();
    }
    let weight = |v: &[&DrawnGlyph]| v.iter().map(|g| g.text.chars().count()).sum::<usize>();
    let main = groups.iter().enumerate().max_by(|(_, a), (_, b)| weight(&a.2).cmp(&weight(&b.2)).then(a.1.total_cmp(&b.1))).map_or(0, |(i, _)| i);
    let Some((main_y, main_size, main_glyphs)) = groups.get(main).cloned() else { return Vec::new() };
    let overlaps = |g: &DrawnGlyph| main_glyphs.iter().any(|m| g.x < m.x + m.w * 0.7 && m.x < g.x + g.w * 0.7);
    let mut merged = main_glyphs.clone();
    let mut out = Vec::new();
    for (i, (y, size, v)) in groups.into_iter().enumerate() {
        if i == main {
            continue;
        }
        let near = (y - main_y).abs() <= 0.35 * main_size;
        // Same size and only a little off the baseline (TeX's lowered E): part of the line.
        if (near && (size - main_size).abs() < 0.1 * main_size) || (size < 0.9 * main_size && !v.iter().any(|g| overlaps(g))) {
            merged.extend(v);
        } else {
            out.push(v);
        }
    }
    out.insert(0, merged);
    out
}

/// One line's glyphs (left to right) into segments, split at `cuts` (glyph indices).
fn split_line(glyphs: &[(&DrawnGlyph, bool)], cuts: &[usize], fonts: &[FontStyle], families: &[String], out: &mut Vec<Seg>) {
    let mut start = 0;
    for end in cuts.iter().copied().chain(std::iter::once(glyphs.len())) {
        if end <= start {
            continue;
        }
        if let Some(part) = glyphs.get(start..end)
            && let Some(seg) = segment(part, fonts, families)
        {
            out.push(seg);
        }
        start = end;
    }
}

fn segment(glyphs: &[(&DrawnGlyph, bool)], fonts: &[FontStyle], families: &[String]) -> Option<Seg> {
    // The size most characters have, and the baseline those characters sit on.
    let mut sizes: Vec<(f32, usize)> = Vec::new();
    for (g, _) in glyphs {
        let s = round_size(g.size);
        let n = g.text.chars().count().max(1);
        match sizes.iter_mut().find(|(v, _)| (*v - s).abs() < 0.01) {
            Some((_, c)) => *c += n,
            None => sizes.push((s, n)),
        }
    }
    // Ties go to the larger size: a lone superscript doesn't set the line's size.
    let size = sizes.iter().max_by(|a, b| a.1.cmp(&b.1).then(a.0.total_cmp(&b.0))).map(|(s, _)| *s)?;
    let mut base: Vec<f32> = glyphs.iter().filter(|(g, _)| (round_size(g.size) - size).abs() < 0.01).map(|(g, _)| g.y).collect();
    base.sort_by(f32::total_cmp);
    let baseline = base.get(base.len() / 2).copied()?;
    let mut pieces: Vec<Piece> = Vec::new();
    let mut prev_end: Option<f32> = None;
    let mut top = baseline - 0.8 * size;
    let mut bottom = baseline + 0.22 * size;
    for (g, double) in glyphs {
        let font = fonts.get(g.font).cloned().unwrap_or_default();
        let script = if g.size < 0.85 * size && g.y < baseline - 0.15 * size {
            Script::Super
        } else if g.size < 0.85 * size && g.y > baseline + 0.1 * size {
            Script::Sub
        } else {
            Script::Normal
        };
        let style = Style {
            family: families.get(g.font).cloned().unwrap_or_else(|| "Arial".into()),
            size: if script == Script::Normal { round_size(g.size) } else { size },
            bold: font.bold || *double,
            italic: font.italic,
            color: g.color,
            script,
            underline: false,
            strike: false,
        };
        let text: String = g.text.chars().filter(|c| !c.is_control() || *c == '\t').map(|c| if c == '\t' { ' ' } else { c }).collect();
        if let Some(end) = prev_end {
            let gap = g.x - end;
            let ends_blank = pieces.last().is_none_or(|p| p.text.ends_with(' '));
            if gap > SPACE_GAP * g.size.max(size * 0.8) && !ends_blank && !text.starts_with(' ') {
                push(&mut pieces, " ", style.clone());
            }
        }
        if !text.is_empty() {
            push(&mut pieces, &text, style);
        }
        prev_end = Some(g.x + g.w);
        let (t, b) = extent(g);
        top = top.min(t);
        bottom = bottom.max(b);
    }
    // Runs of spaces collapse; a segment neither starts nor ends with one.
    let mut cleaned: Vec<Piece> = Vec::new();
    for p in pieces {
        let mut text = String::with_capacity(p.text.len());
        let mut blank = cleaned.last().is_none_or(|q: &Piece| q.text.ends_with(' '));
        for c in p.text.chars() {
            let space = c == ' ';
            if space && blank {
                continue;
            }
            blank = space;
            text.push(c);
        }
        if !text.is_empty() {
            cleaned.push(Piece { text, style: p.style });
        }
    }
    while let Some(last) = cleaned.last_mut() {
        let trimmed = last.text.trim_end_matches(' ').len();
        last.text.truncate(trimmed);
        if last.text.is_empty() {
            cleaned.pop();
        } else {
            break;
        }
    }
    if cleaned.is_empty() {
        return None;
    }
    let (first, _) = glyphs.first()?;
    let (last, _) = glyphs.last()?;
    // A bullet set apart from its text.
    let item_x = match glyphs {
        [(b, _), rest @ ..] if b.text.trim().chars().count() == 1 && b.text.trim().chars().all(super::layout::is_bullet) => {
            rest.iter().find(|(g, _)| !g.text.trim().is_empty()).filter(|(g, _)| g.x - (b.x + b.w) > 0.2 * size).map(|(g, _)| g.x)
        }
        _ => None,
    };
    Some(Seg { pieces: cleaned, x0: first.x, x1: last.x + last.w, baseline, size, top, bottom, item_x })
}

/// Append `text` in `style`, to the last piece when it has the same style.
fn push(pieces: &mut Vec<Piece>, text: &str, style: Style) {
    match pieces.last_mut() {
        Some(p) if p.style == style => p.text.push_str(text),
        _ => pieces.push(Piece { text: text.to_string(), style }),
    }
}

/// A line of text recognised on a scanned page (see [`super::OcrLine`]) as a segment, in a plain
/// style sized from its height.
pub(crate) fn ocr_segment(line: &super::OcrLine, page_w: f32, page_h: f32) -> Option<Seg> {
    let text: String = line.text.chars().filter(|c| !c.is_control()).collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    let vals = [line.x, line.y, line.w, line.h];
    if vals.iter().any(|v| !v.is_finite()) || line.w <= 0.0 || line.h <= 0.0 {
        return None;
    }
    // Vision's boxes are fractions of the image, origin bottom left.
    let x0 = (line.x.clamp(0.0, 1.0)) * page_w;
    let x1 = ((line.x + line.w).clamp(0.0, 1.0)) * page_w;
    let top = (1.0 - (line.y + line.h)).clamp(0.0, 1.0) * page_h;
    let bottom = (1.0 - line.y).clamp(0.0, 1.0) * page_h;
    if x1 <= x0 || bottom <= top {
        return None;
    }
    // A line's box spans ascenders to descenders, about 1.2 of the font size.
    let size = round_size(((bottom - top) / 1.2).clamp(4.0, 120.0));
    let baseline = bottom - 0.2 * size;
    let style =
        Style { family: "Arial".into(), size, bold: false, italic: false, color: [0, 0, 0], script: Script::Normal, underline: false, strike: false };
    Some(Seg { pieces: vec![Piece { text, style }], x0, x1, baseline, size, top, bottom, item_x: None })
}

/// How wide `text` is in `family`, in ems (the font size), as this computer sets it.
fn text_em(family: &str, text: &str) -> Option<f32> {
    let face = wordcraft_fonts::word::resolve(family, false, false).face.get();
    let upem = if face.upem > 0.0 { face.upem } else { return None };
    let advance: i64 = wordcraft_fonts::shape(face, text, &[], |c| c).iter().map(|g| i64::from(g.x_advance)).sum();
    let em = (advance as f64 / upem) as f32;
    (em.is_finite() && em > 0.5).then_some(em)
}

/// Font sizes for the lines recognised on a scanned page. A line of some length gets the size
/// that makes it as wide in its font as on the scan; sizes within a fifth of one another are
/// made one (a justified line is stretched a little), so a paragraph's lines share a size. A
/// short line takes the nearest of those sizes when its height is close to it.
pub(crate) fn settle_ocr_sizes(segs: &mut [Seg]) {
    // Bullets that recognition read as another sign.
    for s in segs.iter_mut() {
        if let Some(p) = s.pieces.first_mut() {
            let mut chars = p.text.chars();
            if let (Some(c), Some(' ')) = (chars.next(), chars.next())
                && matches!(c, '°' | '¢' | '*' | '·' | '«' | '»' | '®' | '©' | '■' | '□' | '●' | '○' | '▪')
            {
                p.text.replace_range(..c.len_utf8(), "•");
            }
        }
    }
    let mut long: Vec<(usize, f32, usize)> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        let text = s.text();
        let chars = text.chars().count();
        if chars < 8 {
            continue;
        }
        let family = s.pieces.first().map_or("Arial", |p| p.style.family.as_str());
        if let Some(size) = text_em(family, &text).map(|em| (s.x1 - s.x0) / em).filter(|v| v.is_finite() && *v > 3.0 && *v < 1.6 * s.size) {
            long.push((i, size, chars));
        }
    }
    long.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut sizes: Vec<(usize, f32)> = Vec::new();
    let mut groups: Vec<f32> = Vec::new();
    let mut k = 0;
    while k < long.len() {
        let first = long.get(k).map_or(0.0, |v| v.1);
        let mut end = k;
        while long.get(end).is_some_and(|v| v.1 <= first * 1.2) {
            end += 1;
        }
        let group = long.get(k..end).unwrap_or(&[]);
        let total: usize = group.iter().map(|v| v.2).sum();
        // The size half the group's characters are set at or below.
        let mut acc = 0;
        let mut size = first;
        for (_, v, n) in group {
            acc += n;
            size = *v;
            if acc * 2 >= total {
                break;
            }
        }
        let size = round_size(size.clamp(4.0, 120.0));
        groups.push(size);
        sizes.extend(group.iter().map(|(i, _, _)| (*i, size)));
        k = end.max(k + 1);
    }
    for (i, s) in segs.iter_mut().enumerate() {
        let size = match sizes.iter().find(|(j, _)| *j == i) {
            Some((_, size)) => *size,
            None => groups
                .iter()
                .copied()
                .min_by(|a, b| (a / s.size).ln().abs().total_cmp(&(b / s.size).ln().abs()))
                .filter(|g| (g / s.size).ln().abs() < 0.6)
                .unwrap_or(s.size),
        };
        s.size = size;
        s.baseline = s.bottom - 0.21 * size;
        for p in &mut s.pieces {
            p.style.size = size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(text: &str, x: f32, y: f32, size: f32) -> DrawnGlyph {
        DrawnGlyph {
            text: text.into(),
            x,
            y,
            w: size * 0.5 * text.chars().count() as f32,
            size,
            font: 0,
            color: [0, 0, 0],
            invisible: false,
            stroked: false,
            rotated: false,
        }
    }

    fn content(glyphs: Vec<DrawnGlyph>) -> PageContent {
        PageContent { w: 600.0, h: 800.0, glyphs, fonts: vec![FontStyle::default()], ..Default::default() }
    }

    #[test]
    fn words_get_their_spaces_and_wide_gaps_split_segments() {
        // "Hello world" with a gap but no space glyph, then a far column.
        let mut gs = Vec::new();
        let mut x = 72.0;
        for c in "Hello".chars() {
            gs.push(glyph(&c.to_string(), x, 100.0, 10.0));
            x += 5.0;
        }
        x += 3.0;
        for c in "world".chars() {
            gs.push(glyph(&c.to_string(), x, 100.0, 10.0));
            x += 5.0;
        }
        gs.push(glyph("Far", 400.0, 100.2, 10.0));
        let (segs, _) = segments(&content(gs));
        let texts: Vec<String> = segs.iter().map(Seg::text).collect();
        assert_eq!(texts, ["Hello world", "Far"]);
    }

    #[test]
    fn a_raised_small_glyph_is_a_superscript_of_its_line() {
        let gs = vec![glyph("E", 72.0, 100.0, 12.0), glyph("2", 78.0, 95.0, 7.0), glyph("x", 300.0, 115.0, 12.0)];
        let (segs, _) = segments(&content(gs));
        let first = segs.iter().find(|s| s.text().starts_with('E')).map(|s| s.pieces.clone()).unwrap_or_default();
        assert_eq!(first.len(), 2);
        assert_eq!(first.get(1).map(|p| p.style.script), Some(Script::Super));
        // The next line stays a line of its own.
        assert_eq!(segs.len(), 2);
    }
}
