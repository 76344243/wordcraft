//! Round trips through WordCraft's own PDF export: what a document exports, the import reads
//! back as the same text, with its formatting. (Fork patch, 76344243/wordcraft, pdf-open.) A
//! binary of their own: the import resolves fonts on this computer, which loads system fonts
//! that the crate's own export tests are not written for.

use std::sync::Arc;

use wordcraft_doc::para::InlineObject;
use wordcraft_doc::{Block, CharProps, Document, Paragraph, PartKind, Rgb, StoryRef, TextColor, para_block};

use wordcraft_pdf::import::{ImportOptions, ImportReport, OcrImage, OcrLine, import};
use wordcraft_pdf::{PdfOptions, export};

/// Pixels (8 bits a sample) as a PNG file.
fn write_png(pixels: &[u8], w: u32, h: u32, color: png::ColorType) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(pixels).ok()?;
        writer.finish().ok()?;
    }
    Some(out)
}

fn para(text: &str, props: CharProps) -> Arc<Block> {
    para_block(Paragraph::with_text(text, props))
}

fn body_font(size: f32) -> CharProps {
    CharProps { font: Some("Liberation Serif".into()), size: Some(size), ..Default::default() }
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

fn paragraphs(doc: &Document) -> Vec<&Paragraph> {
    doc.body.iter().filter_map(|b| b.as_para()).collect()
}

fn read(bytes: &[u8]) -> (Document, ImportReport) {
    match import(bytes, &ImportOptions::default()) {
        Ok(r) => r,
        Err(e) => panic!("import failed: {e}"),
    }
}

const LONG: &str = "Dies ist ein längerer Absatz, der über mehrere Zeilen läuft, damit die Zeilen beim Einlesen wieder zu einem Absatz zusammengefügt werden. Er enthält Umlaute wie ä, ö, ü und ß sowie Satzzeichen.";

#[test]
fn text_paragraphs_and_formatting_come_back() {
    let mut d = Document::new();
    let title = CharProps { bold: Some(true), ..body_font(24.0) };
    let red = CharProps { color: Some(TextColor::Rgb(Rgb(200, 0, 0))), italic: Some(true), ..body_font(11.0) };
    d.body = vec![para("Überschrift", title), para(LONG, body_font(11.0)), para("Ein zweiter Absatz in Rot.", red)];
    let bytes = export(&d, &PdfOptions::default()).unwrap_or_default();
    let (doc, report) = read(&bytes);
    assert_eq!(report.pages, 1);
    assert_eq!(words(&doc.plain_text(StoryRef::Body)), words(&d.plain_text(StoryRef::Body)));
    let paras = paragraphs(&doc);
    assert_eq!(paras.len(), 3, "{:?}", paras.iter().map(|p| p.text.clone()).collect::<Vec<_>>());
    let first = paras.first().map(|p| p.props_at(0).clone()).unwrap_or_default();
    assert_eq!(first.bold, Some(true));
    assert!(first.size.is_some_and(|s| (s - 24.0).abs() < 0.6), "{:?}", first.size);
    assert_eq!(paras.first().and_then(|p| p.props.outline_level), Some(0), "large text reads as a heading");
    let last = paras.get(2).map(|p| p.props_at(0).clone()).unwrap_or_default();
    assert_eq!(last.italic, Some(true));
    assert!(matches!(last.color, Some(TextColor::Rgb(Rgb(r, _, _))) if r > 150));
}

#[test]
fn every_pdf_page_starts_a_page_and_page_numbers_become_a_footer() {
    let mut d = Document::new();
    let mut footer = Paragraph::with_text("Seite ", body_font(10.0));
    let field = InlineObject::Field { instr: "PAGE".into(), result: "1".into(), locked: false, dirty: false, code: false, form: String::new() };
    let off = footer.text.len();
    footer.insert_object(off, field, &body_font(10.0)).unwrap_or_default();
    footer.props.align = Some(wordcraft_doc::Align::Center);
    let part = d.add_part(PartKind::Footer, vec![para_block(footer)]);
    d.last_section.footers.default = Some(part);
    let mut body = Vec::new();
    for page in 1..=3 {
        let mut p = Paragraph::with_text(&format!("Inhalt der Seite {page}."), body_font(11.0));
        if page > 1 {
            p.props.page_break_before = Some(true);
        }
        body.push(para_block(p));
    }
    d.body = body;
    let bytes = export(&d, &PdfOptions::default()).unwrap_or_default();
    let (doc, report) = read(&bytes);
    assert_eq!(report.pages, 3);
    let paras = paragraphs(&doc);
    assert_eq!(paras.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), ["Inhalt der Seite 1.", "Inhalt der Seite 2.", "Inhalt der Seite 3."]);
    assert_eq!(paras.iter().filter(|p| p.props.page_break_before == Some(true)).count(), 2);
    let footer = doc.last_section.footers.default.and_then(|id| doc.parts.get(&id)).expect("a footer part");
    let text = footer.blocks.first().and_then(|b| b.as_para()).map(|p| p.text.clone()).unwrap_or_default();
    assert!(text.starts_with("Seite "), "{text:?}");
    assert!(text.contains(wordcraft_doc::para::OBJ), "the number is a PAGE field: {text:?}");
}

#[test]
fn the_page_size_and_margins_follow_the_pdf() {
    let mut d = Document::new();
    d.last_section.page_w = 595.0;
    d.last_section.page_h = 842.0;
    d.last_section.margin_left = 100.0;
    d.last_section.margin_right = 60.0;
    d.body = vec![para(LONG, body_font(11.0)), para(LONG, body_font(11.0))];
    let bytes = export(&d, &PdfOptions::default()).unwrap_or_default();
    let (doc, _) = read(&bytes);
    let s = &doc.last_section;
    assert!((s.page_w - 595.0).abs() < 1.0 && (s.page_h - 842.0).abs() < 1.0);
    assert!((s.margin_left - 100.0).abs() < 4.0, "left margin {}", s.margin_left);
    assert!(s.margin_right < 80.0 && s.margin_right >= 14.0, "right margin {}", s.margin_right);
}

/// A page that is only a picture, as a scanner makes it.
fn scanned_pdf() -> Vec<u8> {
    let (w, h) = (200u32, 280u32);
    let pixels = vec![235u8; (w * h) as usize];
    let png = write_png(&pixels, w, h, png::ColorType::Grayscale).unwrap_or_default();
    let mut d = Document::new();
    d.last_section.margin_left = 0.0;
    d.last_section.margin_right = 0.0;
    d.last_section.margin_top = 0.0;
    d.last_section.margin_bottom = 0.0;
    let media = d.add_media(png, "png");
    let mut p = Paragraph::new();
    let img = InlineObject::Image {
        media,
        w: 600.0,
        h: 780.0,
        alt: String::new(),
        float: Default::default(),
        crop: [0.0; 4],
        fx: Default::default(),
        ole: None,
    };
    p.insert_object(0, img, &CharProps::default()).unwrap_or_default();
    d.body = vec![para_block(p)];
    export(&d, &PdfOptions::default()).unwrap_or_default()
}

#[test]
fn a_scanned_page_is_read_with_text_recognition_and_loses_its_picture() {
    let bytes = scanned_pdf();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let ocr = |images: &[OcrImage]| -> Result<Vec<Vec<OcrLine>>, String> {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(images.len(), 1);
        assert!(images.iter().all(|i| i.png.starts_with(b"\x89PNG") && i.width > 1000));
        Ok(vec![vec![
            OcrLine { text: "Sehr geehrte Damen und Herren,".into(), x: 0.12, y: 0.85, w: 0.5, h: 0.02 },
            OcrLine { text: "dies ist ein eingescannter Brief.".into(), x: 0.12, y: 0.75, w: 0.55, h: 0.02 },
        ]])
    };
    let (doc, report) = match import(&bytes, &ImportOptions { ocr: Some(&ocr) }) {
        Ok(r) => r,
        Err(e) => panic!("{e}"),
    };
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!((report.scanned, report.recognised), (1, 1));
    let text = doc.plain_text(StoryRef::Body);
    assert!(text.contains("Sehr geehrte Damen und Herren,") && text.contains("eingescannter Brief."), "{text:?}");
    assert!(doc.media.is_empty(), "the scan is gone");
}

#[test]
fn without_text_recognition_a_scan_stays_a_picture() {
    let (doc, report) = read(&scanned_pdf());
    assert_eq!((report.scanned, report.recognised), (1, 0));
    assert_eq!(doc.media.len(), 1);
}

#[test]
fn junk_is_an_error_not_a_panic() {
    for bytes in [&b""[..], b"%PDF-1.7\n1 0 obj\n", b"%PDF-1.4\nxref\n0 1\ntrailer<</Root 9 0 R>>\n%%EOF", &[0xFFu8; 64][..]] {
        assert!(import(bytes, &ImportOptions::default()).is_err());
    }
}

#[test]
fn pictures_come_back() {
    let (w, h) = (64u32, 48u32);
    let pixels: Vec<u8> = (0..w * h * 3).map(|i| (i % 251) as u8).collect();
    let png = write_png(&pixels, w, h, png::ColorType::Rgb).unwrap_or_default();
    let mut d = Document::new();
    let media = d.add_media(png, "png");
    let mut p = Paragraph::new();
    let img = InlineObject::Image {
        media,
        w: 160.0,
        h: 120.0,
        alt: String::new(),
        float: Default::default(),
        crop: [0.0; 4],
        fx: Default::default(),
        ole: None,
    };
    p.insert_object(0, img, &CharProps::default()).unwrap_or_default();
    d.body = vec![para("Vor dem Bild.", body_font(11.0)), para_block(p), para("Nach dem Bild.", body_font(11.0))];
    let bytes = export(&d, &PdfOptions::default()).unwrap_or_default();
    let (doc, report) = read(&bytes);
    assert_eq!(report.scanned, 0);
    assert_eq!(doc.media.len(), 1);
    let paras = paragraphs(&doc);
    assert_eq!(paras.len(), 3);
    let pic = paras.get(1).and_then(|p| p.objects.first());
    assert!(matches!(pic, Some(InlineObject::Image { w, h, .. }) if (w - 160.0).abs() < 2.0 && (h - 120.0).abs() < 2.0), "{pic:?}");
}
