//! A PDF font as a document font: its family name (from the PostScript name, which is all most
//! PDFs give), whether it is bold or italic, and a stand-in when the family isn't on this
//! computer.

use std::collections::HashMap;

use hayro_interpret::CacheKey;
use hayro_interpret::font::OutlineFontData;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Stream};
use hayro_interpret::hayro_syntax::page::Resources;

/// How a PDF font reads as document formatting.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FontStyle {
    /// Family name; empty when the PDF doesn't say.
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub serif: bool,
    pub mono: bool,
}

/// The style of a font from what hayro knows of it.
pub(crate) fn style_of(data: Option<&OutlineFontData>) -> FontStyle {
    let Some(data) = data else { return FontStyle::default() };
    let ps = data.postscript_name.as_deref().unwrap_or("");
    let mut style = from_postscript(ps);
    style.bold |= data.weight.is_some_and(|w| w >= 600);
    style.italic |= data.is_italic;
    style.serif = data.is_serif;
    style.mono = data.is_monospace;
    style
}

/// Fonts of a page's resources (and of the forms it draws, a few levels deep) by the key hayro
/// gives the glyphs drawn with them: their names and descriptors, which is all a PDF says about
/// a Type 1 font.
pub(crate) fn page_fonts(resources: &Resources<'_>) -> HashMap<u128, FontStyle> {
    let mut out = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    fonts_in(&resources.fonts, &resources.x_objects, &mut out, &mut seen, 0);
    out
}

fn fonts_in(fonts: &Dict<'_>, x_objects: &Dict<'_>, out: &mut HashMap<u128, FontStyle>, seen: &mut std::collections::HashSet<u128>, depth: usize) {
    const MAX_FONTS: usize = 2000;
    for key in fonts.keys() {
        if out.len() >= MAX_FONTS {
            return;
        }
        let Some(dict) = fonts.get::<Dict<'_>>(key.as_ref()) else { continue };
        let style = style_of_dict(&dict);
        out.insert(dict.cache_key(), style.clone());
        if let Some(desc) = dict.get::<Array<'_>>(b"DescendantFonts").and_then(|a| a.iter::<Dict<'_>>().next()) {
            out.insert(desc.cache_key(), style);
        }
    }
    if depth >= 6 {
        return;
    }
    for key in x_objects.keys() {
        let Some(form) = x_objects.get::<Stream<'_>>(key.as_ref()) else { continue };
        let dict = form.dict();
        if !seen.insert(dict.cache_key()) {
            continue;
        }
        if let Some(res) = dict.get::<Dict<'_>>(b"Resources") {
            let fonts = res.get::<Dict<'_>>(b"Font").unwrap_or_default();
            let xo = res.get::<Dict<'_>>(b"XObject").unwrap_or_default();
            fonts_in(&fonts, &xo, out, seen, depth + 1);
        }
    }
}

/// A font dictionary's style: its `/BaseFont` name, then its descriptor's flags, weight and
/// angle (a composite font's from its descendant).
fn style_of_dict(dict: &Dict<'_>) -> FontStyle {
    let name = dict.get::<Name<'_>>(b"BaseFont").map(|n| n.as_str().to_string()).unwrap_or_default();
    let mut style = from_postscript(&name);
    let descendant = dict.get::<Array<'_>>(b"DescendantFonts").and_then(|a| a.iter::<Dict<'_>>().next());
    let desc = dict.get::<Dict<'_>>(b"FontDescriptor").or_else(|| descendant.as_ref().and_then(|d| d.get::<Dict<'_>>(b"FontDescriptor")));
    if let Some(desc) = desc {
        let flags = desc.get::<i64>(b"Flags").unwrap_or(0);
        style.mono |= flags & 1 != 0;
        style.serif |= flags & 2 != 0;
        style.italic |= flags & 64 != 0 || desc.get::<f32>(b"ItalicAngle").is_some_and(|a| a.abs() > 3.0);
        style.bold |= flags & 262_144 != 0 || desc.get::<f32>(b"FontWeight").is_some_and(|w| w >= 600.0);
    }
    tex_style(&name, &mut style);
    style
}

/// TeX's own font names (Computer Modern, cm-super, Latin Modern) say their shape in letters.
fn tex_style(name: &str, style: &mut FontStyle) {
    let name = match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 => rest,
        _ => name,
    };
    let lower = name.to_ascii_lowercase();
    let tex = |prefixes: &[&str]| prefixes.iter().any(|p| lower.starts_with(p));
    if !tex(&["cm", "sf", "lm", "ec", "tc"]) {
        return;
    }
    if tex(&["cmbx", "sfbx", "cmb", "ecbx", "ecrb"]) || lower.contains("bold") {
        style.bold = true;
    }
    if tex(&["cmti", "cmsl", "sfti", "sfsl", "ecti", "ecsl", "cmmi"]) || lower.contains("italic") || lower.contains("oblique") {
        style.italic = true;
    }
    if tex(&["cmtt", "sftt", "ectt", "lmmono"]) {
        style.mono = true;
        style.family = "Courier New".into();
    } else if tex(&["cmss", "sfss", "ecss", "lmsans"]) {
        style.serif = false;
        style.family = "Arial".into();
    } else {
        style.serif = true;
        style.family = "Times New Roman".into();
    }
}

/// Family, bold and italic from a PostScript name such as `ABCDEF+TimesNewRomanPS-BoldItalicMT`
/// or `Arial,Bold`.
pub(crate) fn from_postscript(name: &str) -> FontStyle {
    // A subset's six-letter tag.
    let name = match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_uppercase()) => rest,
        _ => name,
    };
    let (family, style) = match name.find(['-', ',']) {
        Some(i) => (name.get(..i).unwrap_or(name), name.get(i + 1..).unwrap_or("")),
        None => (name, ""),
    };
    let lower = name.to_ascii_lowercase();
    let style_lower = style.to_ascii_lowercase();
    let bold = ["bold", "black", "heavy", "semibold", "demi", "extrabold"].iter().any(|k| lower.contains(k));
    let italic = ["italic", "oblique", "kursiv"].iter().any(|k| style_lower.contains(k) || lower.ends_with(k));
    let mut family = family.to_string();
    // Weight or slant written into the family part (`Helvetica-Bold` is handled above;
    // `ArialBold`, `TimesNewRomanBoldItalic` are not uncommon).
    for suffix in ["BoldItalic", "BoldOblique", "Bold", "Italic", "Oblique", "Regular", "Roman"] {
        if family.len() > suffix.len() + 2 && family.ends_with(suffix) && family != "TimesNewRoman" && !family.ends_with("NewRoman") {
            family.truncate(family.len() - suffix.len());
        }
    }
    for suffix in ["PSMT", "MT", "PS", "Std"] {
        if family.len() > suffix.len() + 2 && family.ends_with(suffix) {
            family.truncate(family.len() - suffix.len());
        }
    }
    FontStyle { family: spaced(&family), bold, italic, serif: false, mono: false }
}

/// `TimesNewRoman` → `Times New Roman`: a space before an upper-case letter that follows a
/// lower-case one. Names that already have spaces, or are all capitals, stay as they are.
fn spaced(name: &str) -> String {
    let name = name.trim();
    if name.contains(' ') {
        return name.to_string();
    }
    let mut out = String::with_capacity(name.len() + 4);
    let mut prev_lower = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push(' ');
        }
        prev_lower = c.is_ascii_lowercase();
        out.push(c);
    }
    out
}

/// The family to write for `style`: its own when the computer has it or a known substitute,
/// else a common family of the same kind. Fonts a PDF embeds only as subsets can't be typed with,
/// so they aren't used as they are.
pub(crate) fn family_for(style: &FontStyle) -> String {
    let lower = style.family.to_ascii_lowercase();
    let named_mono = ["mono", "courier", "consol", "typewriter", "code"].iter().any(|k| lower.contains(k));
    let named_serif = [
        "times",
        "termes",
        "roman",
        "serif",
        "garamond",
        "georgia",
        "minion",
        "palatino",
        "pagella",
        "book",
        "schola",
        "cambria",
        "caslon",
        "baskerville",
        "bodoni",
        "didot",
        "utopia",
        "charter",
        "antiqua",
        "century",
        "bembo",
        "sabon",
        "plantin",
        "charis",
        "libertin",
        "source serif",
        "noto serif",
        "dejavu serif",
        "merriweather",
        "constantia",
    ]
    .iter()
    .any(|k| lower.contains(k))
        && !lower.contains("sans");
    let generic = if style.mono || named_mono {
        "Courier New"
    } else if style.serif || named_serif {
        "Times New Roman"
    } else {
        "Arial"
    };
    let family = style.family.trim();
    if family.is_empty() || family.len() > 64 || family.eq_ignore_ascii_case("GlyphLessFont") {
        return generic.to_string();
    }
    // Standard 14 names.
    let standard = match family.to_ascii_lowercase().as_str() {
        "times" | "times new roman" => Some("Times New Roman"),
        "helvetica" | "arial" => Some("Arial"),
        "courier" | "courier new" => Some("Courier New"),
        "symbol" => Some("Symbol"),
        "zapf dingbats" | "zapfdingbats" => Some("Wingdings"),
        _ => None,
    };
    if let Some(s) = standard {
        return s.to_string();
    }
    let resolved = wordcraft_fonts::word::resolve(family, style.bold, style.italic);
    if !resolved.substituted || wordcraft_fonts::word::has_named_substitutes(family) { family.to_string() } else { generic.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postscript_names_read_as_families_with_their_style() {
        let s = from_postscript("ABCDEF+TimesNewRomanPS-BoldItalicMT");
        assert_eq!((s.family.as_str(), s.bold, s.italic), ("Times New Roman", true, true));
        let s = from_postscript("Arial,Bold");
        assert_eq!((s.family.as_str(), s.bold, s.italic), ("Arial", true, false));
        let s = from_postscript("ArialMT");
        assert_eq!((s.family.as_str(), s.bold, s.italic), ("Arial", false, false));
        let s = from_postscript("Helvetica-Oblique");
        assert_eq!((s.family.as_str(), s.bold, s.italic), ("Helvetica", false, true));
        let s = from_postscript("MinionPro-Regular");
        assert_eq!((s.family.as_str(), s.bold, s.italic), ("Minion Pro", false, false));
        let s = from_postscript("CourierNewPSMT");
        assert_eq!(s.family, "Courier New");
    }
}
