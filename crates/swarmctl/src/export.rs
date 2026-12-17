//! `swarmctl dump --html` and `swarmctl record`: a session's output as a web
//! page with its colors, or as an asciinema recording (asciicast v2).

use crate::lines::{escape, Lines};

/// Terminal output as an HTML page: each line as it ended up, with its colors,
/// bold, italic and underline; other escape sequences and control or invisible
/// characters are dropped. `cols` is the terminal's width.
pub fn to_html(bytes: &[u8], title: &str, cols: u16) -> String {
    let mut lines = Lines::html(cols);
    lines.feed(bytes);
    let body = lines.finish();
    format!(
        "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>{t}</title>\n\
         <style>body{{margin:0;background:#1b1b1d;color:#e6e6e6}}\
         pre{{margin:0;padding:16px;font:13px/1.35 ui-monospace,SFMono-Regular,Menlo,monospace;white-space:pre-wrap}}</style>\n\
         </head><body><pre>{body}</pre></body></html>\n",
        t = escape(title)
    )
}

/// Output as UTF-8 text for asciicast events: a character cut off at the end
/// of a chunk waits for the next one.
#[derive(Default)]
pub struct Utf8Chunks {
    carry: Vec<u8>,
}

impl Utf8Chunks {
    pub fn push(&mut self, data: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.carry);
        bytes.extend_from_slice(data);
        match std::str::from_utf8(&bytes) {
            Ok(s) => s.to_string(),
            Err(e) if e.error_len().is_none() => {
                let (good, rest) = bytes.split_at(e.valid_up_to());
                self.carry = rest.to_vec();
                String::from_utf8_lossy(good).into_owned()
            }
            Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
        }
    }
}

/// The asciicast v2 header line.
pub fn cast_header(cols: u16, rows: u16, title: &str, unix_secs: u64) -> String {
    serde_json::json!({
        "version": 2,
        "width": cols,
        "height": rows,
        "timestamp": unix_secs,
        "title": title,
        "env": { "TERM": "xterm-256color" },
    })
    .to_string()
}

/// One asciicast output event line.
pub fn cast_event(seconds: f64, text: &str) -> String {
    serde_json::json!([(seconds * 1_000_000.0).round() / 1_000_000.0, "o", text]).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_become_spans_and_other_escapes_go() {
        let html = to_html(b"\x1b[1;31merr\x1b[0m <ok>\r\n\x1b]0;title\x07\x1b[38;5;21mblue\x1b[m\x1b[2J", "t", 80);
        assert!(html.contains("<span style=\"color:#cd3131;font-weight:bold;\">err</span> &lt;ok&gt;\n"), "{html}");
        assert!(html.contains("<span style=\"color:#0000ff;\">blue</span>"), "{html}");
        assert!(!html.contains("title\x07") && !html.contains("2J"));
    }

    #[test]
    fn truecolor_and_hostile_text() {
        let html = to_html(b"\x1b[48;2;1;2;3mx\x1b[0m\xe2\x80\xaey</pre><script>", "a<b", 80);
        assert!(html.contains("background:#010203;"));
        assert!(html.contains("y&lt;/pre&gt;&lt;script&gt;"), "{html}");
        assert!(!html.contains('\u{202e}'), "bidi overrides are dropped");
        assert!(html.contains("<title>a&lt;b</title>"));
    }

    #[test]
    fn cast_lines_and_split_characters() {
        let mut u = Utf8Chunks::default();
        assert_eq!(u.push(b"a\xc3"), "a");
        assert_eq!(u.push(b"\xa9"), "\u{e9}");
        assert_eq!(cast_event(1.5, "hi\n"), r#"[1.5,"o","hi\n"]"#);
        assert!(cast_header(80, 24, "dev", 1).starts_with(r#"{"version":2,"width":80,"height":24"#));
    }
}
