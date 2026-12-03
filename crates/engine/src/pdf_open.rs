//! Fork patch (76344243/wordcraft, pdf-open): PDF as one of the document formats.
//!
//! Opening a PDF reads it as an editable document ([`wordcraft_pdf::import`]): scanned pages go
//! through the system's text recognition where there is one (macOS). Saving the document to the
//! PDF it came from writes a new PDF there; the first time, the original is kept beside it as
//! `Name (Original).pdf`, since the new file holds only what a document can (no form fields,
//! signatures or comments of the original).

use std::sync::Mutex;

use serde_json::{Value, json};
use wordcraft_doc::Document;
use wordcraft_pdf::import::{ImportOptions, ImportReport};

/// What the last PDF opened in this process gave, for `file.open` to pass on.
static LAST: Mutex<Option<ImportReport>> = Mutex::new(None);

/// Read a PDF as a document.
pub(crate) fn open(bytes: &[u8]) -> Result<Document, String> {
    let opts = ImportOptions { ocr: wordcraft_pdf::import::system_ocr() };
    let (doc, report) = wordcraft_pdf::import::import(bytes, &opts)?;
    log::info!(
        "PDF opened: {} pages, {} scanned, {} recognised{}",
        report.pages,
        report.scanned,
        report.recognised,
        report.ocr_error.as_deref().map(|e| format!(" (recognition failed: {e})")).unwrap_or_default()
    );
    *LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report);
    Ok(doc)
}

/// Whether `path` names a PDF file.
pub fn is_pdf_path(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// The report of the PDF just opened, as `file.open` returns it: pages, scanned pages, those
/// whose text was recognised, and why recognition failed. `None` when no PDF was opened since the
/// last call.
pub(crate) fn take_report() -> Option<Value> {
    let report = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()?;
    Some(json!({
        "pages": report.pages,
        "scanned": report.scanned,
        "recognised": report.recognised,
        "ocrAvailable": wordcraft_pdf::import::system_ocr().is_some(),
        "ocrError": report.ocr_error,
    }))
}

/// Where the first save over the PDF `path` keeps the original: `Name (Original).pdf` beside it.
pub fn original_copy_path(path: &std::path::Path) -> std::path::PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Document".into());
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "pdf".into());
    path.with_file_name(format!("{stem} (Original).{ext}"))
}

/// Before a save writes a PDF over the file at `path`: keep the file as it is now in
/// [`original_copy_path`], unless that copy exists already (a save before made it). Returns the
/// copy when this call made it; nothing to do for a file that isn't there.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn keep_original(path: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> {
    if !is_pdf_path(path) || !path.is_file() {
        return Ok(None);
    }
    let copy = original_copy_path(path);
    if copy.exists() {
        return Ok(None);
    }
    // Through the engine's own file access, so automation roots apply to the copy too.
    let bytes = crate::io::read_file(&path.to_string_lossy())?;
    crate::io::write_file(&copy.to_string_lossy(), &bytes).map_err(|e| format!("could not keep the original PDF: {e}"))?;
    Ok(Some(copy))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn keep_original(_path: &std::path::Path) -> Result<Option<std::path::PathBuf>, String> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;
    use serde_json::json;

    #[test]
    fn a_pdf_opens_as_a_document_and_saves_back_as_a_pdf() {
        let dir = std::env::temp_dir().join(format!("wc-pdf-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut source = Document::from_text("Erster Absatz.\nZweiter Absatz.");
        source.ensure_nonempty();
        let pdf = dir.join("Vertrag.pdf");
        std::fs::write(&pdf, wordcraft_pdf::export(&source, &wordcraft_pdf::PdfOptions::default()).unwrap()).unwrap();
        let mut s = Session::new(Document::new());
        let opened = s.run("file.open", &json!({"path": pdf.to_string_lossy()})).unwrap();
        assert_eq!(opened["pdf"]["pages"], 1);
        assert!(s.doc.plain_text(wordcraft_doc::StoryRef::Body).contains("Zweiter Absatz."));
        s.run("text.insert", &json!({"text": "Neu: "})).unwrap();
        let saved = s.run("file.save", &json!({})).unwrap();
        assert_eq!(saved["saved"], true);
        assert!(!s.dirty, "saving over the PDF it came from is a save");
        let copy = dir.join("Vertrag (Original).pdf");
        assert_eq!(saved["originalKept"], json!(copy.to_string_lossy()));
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
        let again = crate::io::open_path(&pdf).unwrap();
        assert!(again.plain_text(wordcraft_doc::StoryRef::Body).contains("Neu: "));
        // The second save leaves the kept original alone and says nothing of it.
        let saved = s.run("file.save", &json!({})).unwrap();
        assert!(saved.get("originalKept").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_original_is_kept_once_beside_the_pdf() {
        let dir = std::env::temp_dir().join(format!("wc-pdf-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pdf = dir.join("Brief.pdf");
        std::fs::write(&pdf, b"original").unwrap();
        let copy = dir.join("Brief (Original).pdf");
        assert_eq!(keep_original(&pdf).unwrap(), Some(copy.clone()));
        assert_eq!(std::fs::read(&copy).unwrap(), b"original");
        // A later save leaves the first copy alone.
        std::fs::write(&pdf, b"edited").unwrap();
        assert_eq!(keep_original(&pdf).unwrap(), None);
        assert_eq!(std::fs::read(&copy).unwrap(), b"original");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The system's text recognition, checked on a Mac (CI runs these on its macOS build).
#[cfg(all(test, target_os = "macos"))]
mod mac {
    use super::*;
    use wordcraft_doc::para::InlineObject;
    use wordcraft_doc::{CharProps, Paragraph, StoryRef, para_block};

    /// A page of text drawn as a picture, as a scanner gives it.
    fn page_picture() -> Vec<u8> {
        let mut doc = Document::new();
        let props = CharProps { font: Some("Arial".into()), size: Some(16.0), ..Default::default() };
        doc.body = vec![
            para_block(Paragraph::with_text("Sehr geehrte Damen und Herren,", props.clone())),
            para_block(Paragraph::with_text("dies ist ein eingescannter Brief.", props)),
        ];
        crate::io_ext::render_png(&doc, 0, 3.0, &crate::io::ExportOptions::default()).unwrap()
    }

    #[test]
    fn vision_reads_a_page_picture() {
        let ocr = wordcraft_pdf::import::system_ocr().expect("text recognition on macOS");
        let png = page_picture();
        let lines = ocr(&[wordcraft_pdf::import::OcrImage { png, width: 0, height: 0 }]).unwrap();
        let text: String = lines.iter().flatten().map(|l| format!("{} ", l.text)).collect();
        eprintln!("recognised: {lines:?}");
        assert!(text.contains("Damen und Herren") && text.contains("eingescannter Brief"), "{text}");
        assert!(lines.iter().flatten().all(|l| (0.0..=1.0).contains(&l.x) && (0.0..=1.0).contains(&l.y) && l.w > 0.0 && l.h > 0.0));
    }

    #[test]
    fn a_scanned_pdf_opens_as_text() {
        let png = page_picture();
        let mut scan = Document::new();
        scan.last_section.margin_left = 0.0;
        scan.last_section.margin_right = 0.0;
        scan.last_section.margin_top = 0.0;
        scan.last_section.margin_bottom = 0.0;
        let media = scan.add_media(png, "png");
        let mut p = Paragraph::new();
        let img = InlineObject::Image {
            media,
            w: 612.0,
            h: 792.0,
            alt: String::new(),
            float: Default::default(),
            crop: [0.0; 4],
            fx: Default::default(),
            ole: None,
        };
        p.insert_object(0, img, &CharProps::default()).unwrap();
        scan.body = vec![para_block(p)];
        let bytes = wordcraft_pdf::export(&scan, &wordcraft_pdf::PdfOptions::default()).unwrap();
        let doc = open(&bytes).unwrap();
        let text = doc.plain_text(StoryRef::Body);
        eprintln!("opened: {text:?} {:?}", take_report());
        assert!(text.contains("Damen und Herren") && text.contains("eingescannter Brief"), "{text}");
        assert!(doc.media.is_empty(), "the scan is gone");
    }
}
