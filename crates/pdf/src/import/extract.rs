//! What a PDF page draws, as far as a document needs it: every glyph with its place, size, font
//! and colour, and every picture with its box. Coordinates are page points, origin top left, y
//! down (the page's own rotation and crop box already applied).

use std::collections::HashMap;

use hayro_interpret::font::Glyph;
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::hayro_syntax::Filter;
use hayro_interpret::hayro_syntax::object::Name;
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::util::TransformExt;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, GlyphDrawMode, Image, ImageData, InterpreterCache, InterpreterSettings, Paint, PathDrawMode, SoftMask,
    interpret_page,
};
use kurbo::{Affine, BezPath, Point, Rect};

use super::fonts::{FontStyle, page_fonts, style_of};

/// Glyphs one page may contribute; past it the rest are dropped (a hostile content stream can
/// draw millions).
const MAX_GLYPHS: usize = 400_000;
/// Pictures one page may contribute.
const MAX_IMAGES: usize = 400;
/// The most pixels a picture is decoded at: a bigger one is asked for at this size.
const MAX_IMAGE_PIXELS: u64 = 24_000_000;
/// Pictures smaller than this (points, either side) are decoration, not content.
const MIN_IMAGE_SIDE: f64 = 4.0;

/// One drawn glyph.
#[derive(Clone, Debug)]
pub(crate) struct DrawnGlyph {
    /// What it reads as (may be several characters, or empty under `/ActualText`).
    pub text: String,
    /// Baseline origin.
    pub x: f32,
    pub y: f32,
    /// Advance (points), along the baseline.
    pub w: f32,
    /// Font size (points).
    pub size: f32,
    pub font: usize,
    pub color: [u8; 3],
    /// Not painted (render mode 3: a scan's text layer).
    pub invisible: bool,
    /// Painted by a stroke (alone or after a fill: synthetic bold).
    pub stroked: bool,
    /// Not on a horizontal, left-to-right baseline.
    pub rotated: bool,
}

/// One drawn picture.
#[derive(Clone, Debug)]
pub(crate) struct DrawnImage {
    /// Where it lands on the page.
    pub rect: Rect,
    /// The file to embed, and its extension (`jpeg` or `png`).
    pub bytes: Vec<u8>,
    pub ext: &'static str,
    /// A grey copy, for a picture that covers much of the page (a scan, perhaps): what text
    /// recognition reads. Rows top to bottom, as drawn.
    pub gray: Option<Gray>,
}

/// 8-bit grey pixels.
#[derive(Clone, Debug)]
pub(crate) struct Gray {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// A drawn path: what to draw in a picture of the page's drawings, and where it lies.
#[derive(Clone, Debug)]
pub(crate) struct DrawnPath {
    pub op: craft_metafile::write::Op,
    pub bbox: Rect,
    /// A flat line or bar at most 2 pt thick: a rule, or a line under or through text.
    pub thin_horizontal: bool,
}

/// Paths one page may contribute; past it the rest of its drawing is left out.
const MAX_PATHS: usize = 50_000;

/// A page's content.
#[derive(Debug, Default)]
pub(crate) struct PageContent {
    pub w: f32,
    pub h: f32,
    pub glyphs: Vec<DrawnGlyph>,
    pub images: Vec<DrawnImage>,
    /// Paths (lines, boxes, figures), in paint order.
    pub paths: Vec<DrawnPath>,
    /// Pictures that were too big or undecodable: counted for scan detection only.
    pub image_area: f64,
    /// Fonts by index (`DrawnGlyph::font`).
    pub fonts: Vec<FontStyle>,
}

/// Read `page`'s content.
pub(crate) fn page<'a>(page: &'a Page<'a>, cache: &InterpreterCache<'a>) -> PageContent {
    let (w, h) = page.render_dimensions();
    let named = page_fonts(page.resources());
    let mut dev = Collector { out: PageContent { w, h, ..Default::default() }, font_index: HashMap::new(), named, actual: Vec::new() };
    let initial = page.initial_transform(true).to_kurbo();
    let mut ctx =
        Context::new(initial, Rect::new(0.0, 0.0, f64::from(w.max(1.0)), f64::from(h.max(1.0))), cache, page.xref(), InterpreterSettings::default());
    interpret_page(page, &mut ctx, &mut dev);
    dev.out
}

/// `/ActualText` being replaced: its text, and whether a glyph has taken it yet.
struct Actual {
    text: String,
    used: bool,
}

struct Collector {
    out: PageContent,
    font_index: HashMap<u128, usize>,
    /// What the page's font dictionaries say, by font key.
    named: HashMap<u128, FontStyle>,
    actual: Vec<Option<Actual>>,
}

impl Collector {
    fn font_of(&mut self, g: &Glyph<'_>) -> usize {
        let (key, style) = match g {
            Glyph::Outline(o) => {
                let key = o.font_cache_key();
                if let Some(i) = self.font_index.get(&key) {
                    return *i;
                }
                let mut style = style_of(o.font_data().as_ref());
                // A font program without a name (Type 1) is named by its dictionary.
                if let Some(named) = self.named.get(&key) {
                    if style.family.is_empty() {
                        style.family.clone_from(&named.family);
                    }
                    style.bold |= named.bold;
                    style.italic |= named.italic;
                    style.serif |= named.serif;
                    style.mono |= named.mono;
                }
                (key, style)
            }
            // Type 3 glyphs draw themselves; all of them count as one plain font.
            Glyph::Type3(_) => {
                let key = 3;
                if let Some(i) = self.font_index.get(&key) {
                    return *i;
                }
                (key, FontStyle::default())
            }
        };
        let i = self.out.fonts.len();
        self.out.fonts.push(style);
        self.font_index.insert(key, i);
        i
    }

    /// The text `g` stands for: under `/ActualText` the first glyph carries the whole replacement
    /// and the rest nothing.
    fn text_of(&mut self, g: &Glyph<'_>) -> String {
        if let Some(Some(a)) = self.actual.last_mut() {
            if a.used {
                return String::new();
            }
            a.used = true;
            return a.text.clone();
        }
        match g.as_unicode() {
            Some(BfString::Char(c)) => c.to_string(),
            Some(BfString::String(s)) => s.to_string(),
            None => String::new(),
        }
    }
}

fn color_of(paint: &Paint<'_>) -> [u8; 3] {
    match paint {
        Paint::Color(c) => {
            let rgba = c.to_rgba().to_rgba8();
            [rgba[0], rgba[1], rgba[2]]
        }
        _ => [0, 0, 0],
    }
}

/// A PDF text string (`/ActualText`): UTF-16BE with a byte order mark, UTF-8 with one, else
/// PDFDocEncoding (taken as Latin-1, which it matches for letters).
pub(crate) fn pdf_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    bytes.iter().map(|b| char::from(*b)).collect()
}

impl<'a> Device<'a> for Collector {
    fn set_soft_mask(&mut self, _: Option<SoftMask<'a>>) {}
    fn set_blend_mode(&mut self, _: BlendMode) {}
    fn draw_path(&mut self, path: &BezPath, transform: Affine, paint: &Paint<'a>, mode: &PathDrawMode) {
        use craft_metafile::write::{Dash, Op, Pen};
        use kurbo::Shape;
        if self.out.paths.len() >= MAX_PATHS {
            return;
        }
        // Gradients and patterns are left out: a picture of the drawing holds plain colours.
        let Paint::Color(_) = paint else { return };
        let rgb = color_of(paint);
        let mut p = path.clone();
        p.apply_affine(transform);
        let bbox = p.bounding_box();
        let page = Rect::new(0.0, 0.0, f64::from(self.out.w), f64::from(self.out.h));
        if !bbox.is_finite() || bbox.intersect(page).area() <= 0.0 && (bbox.width() > 0.0 && bbox.height() > 0.0) {
            return;
        }
        let page_area = page.area().max(1.0);
        let op = match mode {
            PathDrawMode::Fill(rule) => {
                // White paper under the page is no drawing.
                if rgb == [255, 255, 255] && bbox.intersect(page).area() >= 0.8 * page_area {
                    return;
                }
                Op::Fill { path: p, even_odd: matches!(rule, hayro_interpret::FillRule::EvenOdd), rgb }
            }
            PathDrawMode::Stroke(sp) => {
                let [a, b, c, d, _, _] = transform.as_coeffs();
                let scale = (a * d - b * c).abs().sqrt();
                let width = (f64::from(sp.line_width) * scale).clamp(0.25, 200.0);
                let cap = match sp.line_cap {
                    kurbo::Cap::Butt => craft_metafile::Cap::Flat,
                    kurbo::Cap::Round => craft_metafile::Cap::Round,
                    kurbo::Cap::Square => craft_metafile::Cap::Square,
                };
                let join = match sp.line_join {
                    kurbo::Join::Bevel => craft_metafile::Join::Bevel,
                    kurbo::Join::Miter => craft_metafile::Join::Miter,
                    kurbo::Join::Round => craft_metafile::Join::Round,
                };
                let dash = (!sp.dash_array.is_empty()).then(|| Dash {
                    pattern: sp.dash_array.iter().map(|v| f64::from(*v) * scale).collect(),
                    offset: f64::from(sp.dash_offset) * scale,
                });
                Op::Stroke { path: p, pen: Pen { rgb, width, cap, join, miter: f64::from(sp.miter_limit).clamp(1.0, 100.0), dash } }
            }
        };
        let thickness = match &op {
            Op::Stroke { pen, .. } => bbox.height() + pen.width,
            _ => bbox.height(),
        };
        let thin_horizontal = thickness <= 2.0 && bbox.width() >= 4.0;
        self.out.paths.push(DrawnPath { op, bbox, thin_horizontal });
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn begin_marked_content(&mut self, _tag: &[u8], _mcid: Option<i32>) {
        self.actual.push(None);
    }

    fn actual_text(&mut self, text: &[u8]) {
        if let Some(top) = self.actual.last_mut() {
            *top = Some(Actual { text: pdf_text(text), used: false });
        }
    }

    fn end_marked_content(&mut self) {
        self.actual.pop();
    }

    fn draw_glyph(&mut self, g: &Glyph<'a>, transform: Affine, glyph_transform: Affine, paint: &Paint<'a>, mode: &GlyphDrawMode) {
        if self.out.glyphs.len() >= MAX_GLYPHS {
            return;
        }
        let t = transform * glyph_transform;
        let [a, b, c, d, _, _] = t.as_coeffs();
        // Outlines are in a 1000-unit em: the y axis's length is the size.
        let size = (c.hypot(d) * 1000.0) as f32;
        let x_scale = a.hypot(b);
        if !size.is_finite() || !(0.5..=2000.0).contains(&size) || !x_scale.is_finite() {
            return;
        }
        let origin = t * Point::ORIGIN;
        if !origin.x.is_finite() || !origin.y.is_finite() {
            return;
        }
        let rotated = b.abs() > a.abs() * 0.1 || a <= 0.0 || d >= 0.0 || matches!(g, Glyph::Outline(o) if o.is_vertical());
        let adv = match g {
            Glyph::Outline(o) => o.advance_width(),
            Glyph::Type3(t3) => t3.advance_width(),
        };
        let w = adv.filter(|v| v.is_finite() && *v > 0.0).map_or(f64::from(size) * 0.5, |v| f64::from(v) * x_scale);
        let text = self.text_of(g);
        let font = self.font_of(g);
        let color = color_of(paint);
        let stroked = matches!(mode, GlyphDrawMode::Stroke(_));
        // Fill then stroke (render mode 2) draws a glyph twice: keep one, marked as stroked.
        if stroked
            && let Some(last) = self.out.glyphs.last_mut()
            && (last.x - origin.x as f32).abs() < 0.01
            && (last.y - origin.y as f32).abs() < 0.01
        {
            last.stroked = true;
            return;
        }
        self.out.glyphs.push(DrawnGlyph {
            text,
            x: origin.x as f32,
            y: origin.y as f32,
            w: (w as f32).clamp(0.0, 4.0 * size),
            size,
            font,
            color,
            invisible: matches!(mode, GlyphDrawMode::Invisible),
            stroked,
            rotated,
        });
    }

    fn draw_image(&mut self, image: Image<'a, '_>, transform: Affine) {
        let Image::Raster(raster) = image else { return };
        // The transform places the image's pixel grid, row 0 first.
        let (iw, ih) = (f64::from(raster.width().max(1)), f64::from(raster.height().max(1)));
        let rect = transform.transform_rect_bbox(Rect::new(0.0, 0.0, iw, ih));
        if !rect.is_finite() || rect.width() < MIN_IMAGE_SIDE || rect.height() < MIN_IMAGE_SIDE {
            return;
        }
        let page = Rect::new(0.0, 0.0, f64::from(self.out.w), f64::from(self.out.h));
        let visible = rect.intersect(page);
        if visible.width() <= 0.0 || visible.height() <= 0.0 {
            return;
        }
        self.out.image_area += visible.area();
        if self.out.images.len() >= MAX_IMAGES {
            return;
        }
        // Mirrored when row 0 lands below the last row, or column 0 right of the last.
        let top = transform * Point::new(0.0, 0.0);
        let bottom = transform * Point::new(0.0, ih);
        let left = top;
        let right = transform * Point::new(iw, 0.0);
        let flip_v = top.y > bottom.y;
        let flip_h = left.x > right.x;
        let big = visible.area() >= 0.25 * page.area();
        // Decoded at no more than about 300 dpi of its box, and never past the pixel cap.
        let want_w = (rect.width() * 300.0 / 72.0).clamp(1.0, 20_000.0) as u32;
        let want_h = (rect.height() * 300.0 / 72.0).clamp(1.0, 20_000.0) as u32;
        let jpeg = if flip_v || flip_h { None } else { plain_jpeg(&raster) };
        let mut png = None;
        let mut gray = None;
        if jpeg.is_none() || big {
            raster.with_rgba(
                |data, alpha| {
                    if big {
                        gray = gray_of(&data, flip_h, flip_v);
                    }
                    if jpeg.is_none() {
                        png = encode_png(&data, alpha.as_ref().map(|a| (&a.data[..], a.width, a.height)), flip_h, flip_v);
                    }
                },
                Some((want_w, want_h)),
            );
        }
        match (jpeg, png) {
            (Some(bytes), _) => self.out.images.push(DrawnImage { rect, bytes, ext: "jpeg", gray }),
            (None, Some(bytes)) => self.out.images.push(DrawnImage { rect, bytes, ext: "png", gray }),
            (None, None) => {}
        }
    }
}

/// The picture's own JPEG file, when it is one a document can embed as it is: DCT-coded only,
/// RGB or grey, no mask and no decode array.
fn plain_jpeg(raster: &hayro_interpret::RasterImage<'_>) -> Option<Vec<u8>> {
    let stream = raster.stream();
    let filters = stream.filters();
    if filters.len() != 1 || !matches!(filters.first(), Some(Filter::DctDecode)) {
        return None;
    }
    let dict = stream.dict();
    if dict.contains_key(b"SMask") || dict.contains_key(b"Mask") || dict.contains_key(b"Decode") {
        return None;
    }
    let space = dict.get::<Name<'_>>(b"ColorSpace")?;
    if !matches!(&*space, b"DeviceRGB" | b"DeviceGray") {
        return None;
    }
    let raw = stream.raw_data();
    raw.starts_with(&[0xFF, 0xD8]).then(|| raw.into_owned())
}

/// A decoded picture in grey, mirrored as drawn.
fn gray_of(data: &ImageData, flip_h: bool, flip_v: bool) -> Option<Gray> {
    let (w, h) = (data.width(), data.height());
    let pixels = u64::from(w).checked_mul(u64::from(h))?;
    if w == 0 || h == 0 || pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
    let mut px = Vec::with_capacity(wu.checked_mul(hu)?);
    for row in 0..hu {
        let sy = if flip_v { hu - 1 - row } else { row };
        for col in 0..wu {
            let sx = if flip_h { wu - 1 - col } else { col };
            let i = sy * wu + sx;
            let v = match data {
                ImageData::Rgb(d) => {
                    let p = d.data.get(i * 3..i * 3 + 3)?;
                    let l = (u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000;
                    u8::try_from(l).unwrap_or(u8::MAX)
                }
                ImageData::Luma(d) => *d.data.get(i)?,
            };
            px.push(v);
        }
    }
    Some(Gray { w, h, px })
}

/// A decoded picture as PNG (with its alpha when it has one of the same size), mirrored as drawn.
fn encode_png(data: &ImageData, alpha: Option<(&[u8], u32, u32)>, flip_h: bool, flip_v: bool) -> Option<Vec<u8>> {
    let (w, h) = (data.width(), data.height());
    let pixels = u64::from(w).checked_mul(u64::from(h))?;
    if w == 0 || h == 0 || pixels > MAX_IMAGE_PIXELS {
        return None;
    }
    let (src, channels): (&[u8], usize) = match data {
        ImageData::Rgb(d) => (&d.data, 3),
        ImageData::Luma(d) => (&d.data, 1),
    };
    let n = usize::try_from(pixels).ok()?;
    if src.len() < n.checked_mul(channels)? {
        return None;
    }
    let alpha = alpha.filter(|(a, aw, ah)| *aw == w && *ah == h && a.len() >= n).map(|(a, _, _)| a);
    let out_channels = channels + usize::from(alpha.is_some());
    let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
    let mut buf = Vec::with_capacity(n.checked_mul(out_channels)?);
    for row in 0..hu {
        let sy = if flip_v { hu - 1 - row } else { row };
        for col in 0..wu {
            let sx = if flip_h { wu - 1 - col } else { col };
            let i = sy * wu + sx;
            buf.extend_from_slice(src.get(i * channels..(i + 1) * channels)?);
            if let Some(a) = alpha {
                buf.push(*a.get(i)?);
            }
        }
    }
    let color = match out_channels {
        1 => png::ColorType::Grayscale,
        2 => png::ColorType::GrayscaleAlpha,
        3 => png::ColorType::Rgb,
        _ => png::ColorType::Rgba,
    };
    write_png(&buf, w, h, color)
}

/// `pixels` (8 bits a sample) as a PNG file.
pub(crate) fn write_png(pixels: &[u8], w: u32, h: u32, color: png::ColorType) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(pixels).ok()?;
        writer.finish().ok()?;
    }
    Some(out)
}
