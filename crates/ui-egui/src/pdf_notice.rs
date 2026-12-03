//! Fork patch (76344243/wordcraft, pdf-open): the status bar says what opening a PDF did (pages
//! read as text, scanned pages recognised or kept as pictures) and where the first save over it
//! kept the original. In German when the interface is German, else in English (these few
//! sentences are not in the shared translation catalogues).

use serde_json::Value;

use crate::WordApp;

fn german() -> bool {
    crate::i18n::current().code().starts_with("de")
}

/// The message for a PDF just opened, from `file.open`'s `pdf` report.
fn opened_message(report: &Value, de: bool) -> String {
    let n = |k: &str| report.get(k).and_then(Value::as_u64).unwrap_or(0);
    let (pages, scanned, recognised) = (n("pages"), n("scanned"), n("recognised"));
    let ocr = report.get("ocrAvailable").and_then(Value::as_bool).unwrap_or(false);
    let error = report.get("ocrError").and_then(Value::as_str);
    let mut parts = Vec::new();
    parts.push(match (de, pages) {
        (true, 1) => "PDF als bearbeitbares Dokument geöffnet (1 Seite).".to_string(),
        (true, p) => format!("PDF als bearbeitbares Dokument geöffnet ({p} Seiten)."),
        (false, 1) => "PDF opened as an editable document (1 page).".to_string(),
        (false, p) => format!("PDF opened as an editable document ({p} pages)."),
    });
    if recognised > 0 {
        parts.push(match (de, recognised) {
            (true, 1) => "1 gescannte Seite wurde per Texterkennung in Text umgewandelt.".to_string(),
            (true, r) => format!("{r} gescannte Seiten wurden per Texterkennung in Text umgewandelt."),
            (false, 1) => "1 scanned page was turned into text by text recognition.".to_string(),
            (false, r) => format!("{r} scanned pages were turned into text by text recognition."),
        });
    }
    let left = scanned.saturating_sub(recognised);
    if left > 0 {
        parts.push(match (de, error, ocr) {
            (true, Some(e), _) => format!("Texterkennung fehlgeschlagen ({e}); {left} gescannte Seite(n) bleiben Bilder."),
            (true, None, false) => format!("Texterkennung gibt es nur auf dem Mac; {left} gescannte Seite(n) bleiben Bilder."),
            (true, None, true) => format!("{left} gescannte Seite(n) bleiben Bilder."),
            (false, Some(e), _) => format!("Text recognition failed ({e}); {left} scanned page(s) stay pictures."),
            (false, None, false) => format!("Text recognition is available on the Mac only; {left} scanned page(s) stay pictures."),
            (false, None, true) => format!("{left} scanned page(s) stay pictures."),
        });
    }
    parts.push(if de {
        "Speichern schreibt wieder eine PDF; das Original bleibt beim ersten Speichern als Kopie erhalten.".to_string()
    } else {
        "Saving writes a PDF again; the first save keeps the original as a copy.".to_string()
    });
    parts.join(" ")
}

/// The message for a save that kept the original PDF as `copy`.
fn kept_message(copy: &str, de: bool) -> String {
    let name = std::path::Path::new(copy).file_name().map_or_else(|| copy.to_string(), |n| n.to_string_lossy().into_owned());
    if de {
        format!("Gespeichert. Das Original liegt daneben als „{name}“.")
    } else {
        format!("Saved. The original is kept beside it as “{name}”.")
    }
}

/// After command `id` gave `result`: the status message, if it was a PDF opened or a first save
/// over one.
pub(crate) fn after(app: &mut WordApp, id: &str, result: &Value) {
    let de = german();
    match id {
        "file.open" => {
            if let Some(report) = result.get("pdf") {
                app.status_long(opened_message(report, de));
            }
        }
        "file.save" | "file.saveAs" => {
            if let Some(copy) = result.get("originalKept").and_then(Value::as_str) {
                app.status_long(kept_message(copy, de));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_open_message_names_recognised_and_kept_scans() {
        let m = opened_message(&json!({"pages": 3, "scanned": 2, "recognised": 2, "ocrAvailable": true}), true);
        assert!(m.contains("3 Seiten") && m.contains("2 gescannte Seiten wurden"), "{m}");
        let m = opened_message(&json!({"pages": 1, "scanned": 1, "recognised": 0, "ocrAvailable": false}), false);
        assert!(m.contains("Mac only") && m.contains("1 scanned page(s) stay pictures"), "{m}");
        let m = kept_message("/x/Brief (Original).pdf", true);
        assert!(m.contains("„Brief (Original).pdf“"), "{m}");
    }
}
