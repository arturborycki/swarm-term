//! `git diff`'s output as files and lines to draw. It's text from the host, so nothing in it may
//! act: control and direction characters are made visible.

/// Most lines of one file that are kept; nobody reads more of one on a tablet.
const MAX_LINES: usize = 3000;
/// Longest line kept, in characters.
const MAX_WIDTH: usize = 1000;

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Added,
    Deleted,
    Renamed,
    Modified,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// Where a run of lines is in the file, and often what function it's in.
    Hunk,
    Same,
    Added,
    Removed,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    /// Line numbers before and after.
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct DiffFile {
    pub path: String,
    pub old_path: Option<String>,
    pub change: FileChange,
    pub binary: bool,
    pub added: u32,
    pub removed: u32,
    pub lines: Vec<DiffLine>,
    /// Some lines were left out.
    pub cut: bool,
}

/// Text from the host with nothing hidden in it.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\0'..='\x1f' => out.push(char::from_u32(0x2400 + c as u32).unwrap_or('\u{fffd}')),
            '\x7f' => out.push('\u{2421}'),
            // They reorder or hide what's around them.
            '\u{80}'..='\u{9f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{61c}' => {
                out.push_str(&format!("⟨U+{:04X}⟩", c as u32));
            }
            _ => out.push(c),
        }
    }
    out
}

/// `a/path`, `b/path` or `"b/pa\"th"` without the prefix; `None` for `/dev/null`.
fn name(s: &str) -> Option<String> {
    let s = s.trim_end_matches('\t');
    let s = match s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(quoted) => quoted.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => s.to_string(),
    };
    if s == "/dev/null" {
        return None;
    }
    Some(visible(s.strip_prefix("a/").or_else(|| s.strip_prefix("b/")).unwrap_or(&s)))
}

/// `-12,3` as (12, 3); without a count it's 1.
fn range(s: &str) -> Option<(u32, u32)> {
    let s = s.get(1..)?;
    match s.split_once(',') {
        Some((at, n)) => Some((at.parse().ok()?, n.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

pub fn parse(text: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    // Lines left in this hunk, before and after, and their numbers. Within a hunk every line is
    // content, whatever it looks like.
    let (mut left, mut at) = ((0u32, 0u32), (0u32, 0u32));
    for line in text.split('\n') {
        if left == (0, 0) {
            if let Some(names) = line.strip_prefix("diff --git ") {
                // Right for files that weren't renamed; the others say so below.
                let half = names.get(names.len() / 2 + 1..).unwrap_or(names);
                files.push(DiffFile {
                    path: name(half).unwrap_or_default(),
                    old_path: None,
                    change: FileChange::Modified,
                    binary: false,
                    added: 0,
                    removed: 0,
                    lines: Vec::new(),
                    cut: false,
                });
                continue;
            }
            let Some(file) = files.last_mut() else { continue };
            if line.starts_with("new file mode") {
                file.change = FileChange::Added;
            } else if line.starts_with("deleted file mode") {
                file.change = FileChange::Deleted;
            } else if let Some(from) = line.strip_prefix("rename from ") {
                file.change = FileChange::Renamed;
                file.old_path = name(from);
            } else if let Some(to) = line.strip_prefix("rename to ") {
                file.path = name(to).unwrap_or_default();
            } else if let Some(to) = line.strip_prefix("+++ ") {
                if let Some(to) = name(to) {
                    file.path = to;
                }
            } else if line.starts_with("Binary files ") {
                file.binary = true;
            } else if let Some(rest) = line.strip_prefix("@@ ") {
                let mut parts = rest.splitn(4, ' ');
                let ranges = (parts.next().and_then(range), parts.next().and_then(range));
                let (Some(old), Some(new)) = ranges else { continue };
                (at, left) = ((old.0, new.0), (old.1, new.1));
                let place = parts.nth(1).unwrap_or_default();
                push(file, LineKind::Hunk, None, None, if place.is_empty() { "" } else { place });
            }
            continue;
        }
        let Some(file) = files.last_mut() else { continue };
        let body = line.get(1..).unwrap_or_default();
        match line.as_bytes().first() {
            Some(b'+') => {
                file.added += 1;
                push(file, LineKind::Added, None, Some(at.1), body);
                (at.1, left.1) = (at.1 + 1, left.1.saturating_sub(1));
            }
            Some(b'-') => {
                file.removed += 1;
                push(file, LineKind::Removed, Some(at.0), None, body);
                (at.0, left.0) = (at.0 + 1, left.0.saturating_sub(1));
            }
            // "\ No newline at end of file" counts for neither side.
            Some(b'\\') => {}
            _ => {
                push(file, LineKind::Same, Some(at.0), Some(at.1), body);
                at = (at.0 + 1, at.1 + 1);
                left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
            }
        }
    }
    files
}

fn push(file: &mut DiffFile, kind: LineKind, old: Option<u32>, new: Option<u32>, text: &str) {
    if file.lines.len() >= MAX_LINES {
        file.cut = true;
        return;
    }
    let mut text = text.trim_end_matches('\r');
    if let Some((end, _)) = text.char_indices().nth(MAX_WIDTH) {
        text = &text[..end];
        file.cut = true;
    }
    file.lines.push(DiffLine { kind, old, new, text: visible(text) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_becomes_files_and_lines() {
        let text = "diff --git a/src/a b.rs b/src/a b.rs\nindex 1..2 100644\n--- a/src/a b.rs\t\n+++ b/src/a b.rs\t\n\
            @@ -3,3 +3,4 @@ fn x() {\n same\n--- gone\n+++ came\n+\tnew\u{1b}[31m\u{202e}\n last\n\\ No newline at end of file\n\
            diff --git a/old.txt b/new.txt\nsimilarity index 100%\nrename from old.txt\nrename to new.txt\n\
            diff --git a/i.png b/i.png\nnew file mode 100644\nBinary files /dev/null and b/i.png differ\n\
            diff --git a/d b/d\ndeleted file mode 100644\n--- a/d\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
        let files = parse(text);
        let names: Vec<_> = files.iter().map(|f| (f.path.as_str(), f.change, f.added, f.removed, f.binary)).collect();
        assert_eq!(names, [
            ("src/a b.rs", FileChange::Modified, 2, 1, false),
            ("new.txt", FileChange::Renamed, 0, 0, false),
            ("i.png", FileChange::Added, 0, 0, true),
            ("d", FileChange::Deleted, 0, 1, false),
        ]);
        assert_eq!(files[1].old_path.as_deref(), Some("old.txt"));
        let lines: Vec<_> = files[0].lines.iter().map(|l| (l.kind, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(lines, [
            (LineKind::Hunk, None, None, "fn x() {"),
            (LineKind::Same, Some(3), Some(3), "same"),
            // Content that looks like a header.
            (LineKind::Removed, Some(4), None, "-- gone"),
            (LineKind::Added, None, Some(4), "++ came"),
            (LineKind::Added, None, Some(5), "    new␛[31m⟨U+202E⟩"),
            (LineKind::Same, Some(5), Some(6), "last"),
        ]);
    }

    #[test]
    fn long_files_are_cut() {
        let body: String = (0..MAX_LINES + 5).map(|i| format!("+{i}\n")).collect();
        let files = parse(&format!("diff --git a/x b/x\n+++ b/x\n@@ -0,0 +1,{} @@\n{body}", MAX_LINES + 5));
        assert!(files[0].cut && files[0].lines.len() == MAX_LINES);
        assert_eq!(files[0].added as usize, MAX_LINES + 5);
    }
}
