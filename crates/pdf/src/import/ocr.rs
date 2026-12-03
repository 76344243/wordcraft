//! Text recognition for scanned pages. The importer hands page images to an [`super::Ocr`]
//! function; on macOS [`system_ocr`] is the system's own recogniser (the Vision framework, run
//! through `osascript` so no native bindings are needed). Elsewhere there is none, and scanned
//! pages stay pictures.

/// A page image to read: a PNG file's bytes.
#[derive(Clone, Debug)]
pub struct OcrImage {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// A line of recognised text and its box, as fractions of the image (origin bottom left, as
/// Vision gives them).
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Lines `osascript` printed: `L<TAB>page<TAB>x<TAB>y<TAB>w<TAB>h<TAB>text` for a line,
/// `E<TAB>page<TAB>message` for a page Vision could not read. Pages count from 1. Numbers may
/// use a decimal comma (the user's locale).
pub fn parse_output(out: &str, pages: usize) -> Result<Vec<Vec<OcrLine>>, String> {
    let mut result: Vec<Vec<OcrLine>> = vec![Vec::new(); pages];
    let mut errors = Vec::new();
    let num = |s: &str| s.trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite());
    for line in out.lines() {
        let mut parts = line.splitn(7, '\t');
        match parts.next() {
            Some("L") => {
                let page = parts.next().and_then(|p| p.trim().parse::<usize>().ok());
                let (x, y, w, h) = (parts.next().and_then(num), parts.next().and_then(num), parts.next().and_then(num), parts.next().and_then(num));
                let text = parts.next().unwrap_or("").trim().to_string();
                if let (Some(page), Some(x), Some(y), Some(w), Some(h)) = (page, x, y, w, h)
                    && !text.is_empty()
                    && let Some(lines) = page.checked_sub(1).and_then(|i| result.get_mut(i))
                {
                    lines.push(OcrLine { text, x, y, w, h });
                }
            }
            Some("E") => {
                let _page = parts.next();
                errors.push(parts.collect::<Vec<_>>().join(" "));
            }
            _ => {}
        }
    }
    if result.iter().all(Vec::is_empty) && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    Ok(result)
}

/// The system's text recognition, where there is one.
pub fn system_ocr() -> Option<&'static super::OcrFn<'static>> {
    #[cfg(target_os = "macos")]
    {
        Some(&mac::recognise)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod mac {
    use super::{OcrImage, OcrLine, parse_output};
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// AppleScriptObjC: Vision's accurate text recognition on each image file given, one output
    /// line per recognised line (see [`parse_output`]).
    pub(crate) const SCRIPT: &str = r#"use AppleScript version "2.7"
use framework "Foundation"
use framework "Vision"
use scripting additions

on clean(t)
	set s to current application's NSString's stringWithString:t
	set s to s's stringByReplacingOccurrencesOfString:(tab) withString:" "
	set s to s's stringByReplacingOccurrencesOfString:(linefeed) withString:" "
	set s to s's stringByReplacingOccurrencesOfString:(return) withString:" "
	return s as text
end clean

on run argv
	set out to current application's NSMutableArray's array()
	set pageIndex to 0
	repeat with p in argv
		set pageIndex to pageIndex + 1
		try
			set theURL to current application's |NSURL|'s fileURLWithPath:(p as text)
			set reqHandler to current application's VNImageRequestHandler's alloc()'s initWithURL:theURL options:(current application's NSDictionary's dictionary())
			set req to current application's VNRecognizeTextRequest's alloc()'s init()
			req's setRecognitionLevel:0 -- accurate
			req's setUsesLanguageCorrection:true
			try
				req's setRecognitionLanguages:{"de-DE", "en-US"}
			end try
			try
				req's setAutomaticallyDetectsLanguage:true
			end try
			set {ok, theError} to reqHandler's performRequests:{req} |error|:(reference)
			if ok as boolean then
				set found to req's results()
				if found is not missing value then
					repeat with obs in (found as list)
						set cands to (obs's topCandidates:1) as list
						if (count of cands) > 0 then
							set t to my clean(((item 1 of cands)'s |string|()) as text)
							set bb to obs's boundingBox()
							set bx to missing value
							try
								set bx to {item 1 of item 1 of bb, item 2 of item 1 of bb, item 1 of item 2 of bb, item 2 of item 2 of bb}
							end try
							if bx is missing value then
								try
									set o to origin of bb
									set z to |size| of bb
									set bx to {x of o, y of o, width of z, height of z}
								end try
							end if
							if bx is not missing value then
								(out's addObject:("L" & tab & pageIndex & tab & (item 1 of bx) & tab & (item 2 of bx) & tab & (item 3 of bx) & tab & (item 4 of bx) & tab & t))
							end if
						end if
					end repeat
				end if
			else
				(out's addObject:("E" & tab & pageIndex & tab & my clean((theError's localizedDescription()) as text)))
			end if
		on error msg
			(out's addObject:("E" & tab & pageIndex & tab & my clean(msg)))
		end try
	end repeat
	return (out's componentsJoinedByString:linefeed) as text
end run
"#;

    /// Read `images` with Vision. Fails (instead of returning nothing) when the script could not
    /// run at all.
    pub(crate) fn recognise(images: &[OcrImage]) -> Result<Vec<Vec<OcrLine>>, String> {
        if images.is_empty() {
            return Ok(Vec::new());
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("wordcraft-ocr-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("text recognition: {e}"))?;
        let result = run_in(&dir, images);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    fn run_in(dir: &std::path::Path, images: &[OcrImage]) -> Result<Vec<Vec<OcrLine>>, String> {
        let script = dir.join("ocr.applescript");
        std::fs::write(&script, SCRIPT).map_err(|e| format!("text recognition: {e}"))?;
        let mut files = Vec::with_capacity(images.len());
        for (i, img) in images.iter().enumerate() {
            let path = dir.join(format!("page-{}.png", i + 1));
            std::fs::write(&path, &img.png).map_err(|e| format!("text recognition: {e}"))?;
            files.push(path);
        }
        let mut child = Command::new("/usr/bin/osascript")
            .arg(&script)
            .args(&files)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("text recognition could not start: {e}"))?;
        // About ten seconds a page is generous for Vision; a stuck run is ended.
        let limit = Duration::from_secs(30u64.saturating_add(15u64.saturating_mul(images.len() as u64)));
        let started = Instant::now();
        let mut stdout = child.stdout.take();
        let reader = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(out) = stdout.as_mut() {
                let _ = out.read_to_string(&mut s);
            }
            s
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() > limit => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("text recognition took too long and was stopped".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(format!("text recognition: {e}")),
            }
        };
        let out = reader.join().unwrap_or_default();
        if !status.success() {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err);
            }
            return Err(format!("text recognition failed: {}", err.trim()));
        }
        parse_output(&out, images.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_lines_are_read_with_either_decimal_mark() {
        let out = "L\t1\t0.1\t0.8\t0.5\t0.03\tHallo Welt\nL\t2\t0,2\t0,5\t0,4\t0,02\tZweite Seite\nE\t3\tno text\nL\t9\t0\t0\t1\t1\tout of range\n";
        let pages = parse_output(out, 3).unwrap_or_default();
        assert_eq!(pages.len(), 3);
        assert_eq!(pages.first().map(|p| p.len()), Some(1));
        assert_eq!(pages.get(1).and_then(|p| p.first()).map(|l| (l.text.as_str(), l.x)), Some(("Zweite Seite", 0.2)));
        assert!(pages.get(2).is_some_and(Vec::is_empty));
    }

    #[test]
    fn only_errors_is_an_error() {
        assert!(parse_output("E\t1\tVision failed\n", 1).is_err());
    }
}
