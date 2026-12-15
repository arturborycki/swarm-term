//! Output triggers: `swarm.on_output(pattern, fn)` and `swarm.wait_for{…}`.
//!
//! Sessions are watched through a read-only attachment (live output only) on a
//! connection of its own, named [`WATCH_CLIENT`] so that apps don't count it as
//! someone attached. Output is turned into lines of plain text (escape
//! sequences dropped, `\r` overwriting the line as a terminal would) and each
//! line is matched against the triggers. A match becomes an `output` event, so
//! handlers, `swarm.wait("output", …)` and the trigger's own function all hear it.
//! The line still being written (a prompt such as `Password: `) is matched too,
//! once per trigger.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use regex::Regex;
use swarm_client::{Client, StreamEvent};
use swarm_proto::{AttachMode, SessionEvent};
use tokio::sync::mpsc;

use super::events::{Item, Tx};
use crate::watch::{Event, WATCH_CLIENT};

/// The longest line kept; longer ones are matched in pieces of this size.
pub const MAX_LINE: usize = 4096;

pub struct Trigger {
    pub id: u64,
    pub re: Regex,
    /// Only this session's output (`None`: every watched session).
    pub session: Option<String>,
}

pub type Set = Arc<Mutex<Vec<Trigger>>>;

/// Builds a trigger's pattern: a regular expression, or `plain` text.
pub fn compile(pattern: &str, plain: bool, ignore_case: bool) -> Result<Regex, String> {
    let body = if plain { regex::escape(pattern) } else { pattern.to_string() };
    let full = if ignore_case { format!("(?i){body}") } else { body };
    regex::RegexBuilder::new(&full).size_limit(1 << 20).build().map_err(|e| e.to_string().lines().last().unwrap_or("bad pattern").trim().to_string())
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
enum Esc {
    #[default]
    None,
    /// After ESC.
    Start,
    /// In `ESC [ …`, until a final byte.
    Csi,
    /// In `ESC ] …` (or another string), until BEL or ESC \.
    Str,
    /// ESC seen inside a string: `\` ends it.
    StrEnd,
}

/// Turns a stream of terminal output into lines of text.
#[derive(Default)]
pub struct Lines {
    line: Vec<u8>,
    esc: Esc,
    /// A `\r` that wasn't followed by `\n`: the next text overwrites the line.
    cr: bool,
    /// Triggers that already matched the line being written.
    pub fired: Vec<u64>,
}

impl Lines {
    /// Feeds output; returns the lines it finished.
    pub fn push(&mut self, data: &[u8]) -> Vec<String> {
        let mut done = Vec::new();
        for &b in data {
            match self.esc {
                Esc::Start => {
                    self.esc = match b {
                        b'[' => Esc::Csi,
                        b']' | b'P' | b'X' | b'^' | b'_' => Esc::Str,
                        // Two-byte sequences (ESC ( B and the like take one more byte, which is
                        // printable and dropped with it).
                        b'(' | b')' | b'*' | b'+' | b'#' | b'%' => Esc::Csi,
                        _ => Esc::None,
                    };
                    continue;
                }
                Esc::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.esc = Esc::None;
                    }
                    continue;
                }
                Esc::Str => {
                    match b {
                        0x07 => self.esc = Esc::None,
                        0x1b => self.esc = Esc::StrEnd,
                        _ => {}
                    }
                    continue;
                }
                Esc::StrEnd => {
                    self.esc = if b == b'\\' { Esc::None } else { Esc::Str };
                    continue;
                }
                Esc::None => {}
            }
            match b {
                0x1b => self.esc = Esc::Start,
                b'\n' => {
                    self.cr = false;
                    done.push(self.take());
                }
                b'\r' => self.cr = true,
                0x08 => {
                    // Backspace: drop the last character (whole, if UTF-8).
                    while let Some(last) = self.line.pop() {
                        if last & 0xc0 != 0x80 {
                            break;
                        }
                    }
                }
                b'\t' => self.add(b' '),
                0..=0x1f | 0x7f => {}
                _ => self.add(b),
            }
        }
        done
    }

    fn add(&mut self, b: u8) {
        if self.cr {
            self.cr = false;
            self.line.clear();
            self.fired.clear();
        }
        if self.line.len() >= MAX_LINE {
            // A line without end (a progress bar, binary output): matched in pieces.
            self.line.clear();
            self.fired.clear();
        }
        self.line.push(b);
    }

    fn take(&mut self) -> String {
        let s = String::from_utf8_lossy(&self.line).trim_end().to_string();
        self.line.clear();
        s
    }

    /// The line being written, as far as it has got.
    pub fn partial(&self) -> String {
        String::from_utf8_lossy(&self.line).into_owned()
    }
}

/// The `output` event for a match of `re` in `line`.
pub fn matched(id: &str, name: &str, trigger: u64, re: &Regex, line: &str, partial: bool) -> Option<Event> {
    let caps = re.captures(line)?;
    let groups: Vec<serde_json::Value> =
        caps.iter().skip(1).map(|g| g.map(|m| serde_json::Value::String(m.as_str().to_string())).unwrap_or(serde_json::Value::Null)).collect();
    let mut named = serde_json::Map::new();
    for n in re.capture_names().flatten() {
        if let Some(m) = caps.name(n) {
            named.insert(n.to_string(), m.as_str().into());
        }
    }
    Some(Event {
        kind: "output",
        id: id.to_string(),
        name: name.to_string(),
        text: line.to_string(),
        fields: serde_json::json!({
            "line": line,
            "trigger": trigger,
            "match": caps.get(0).map(|m| m.as_str()).unwrap_or_default(),
            "groups": groups,
            "named": named,
            "partial": partial,
        }),
    })
}

/// Checks the finished `lines` and the line being written against the triggers.
fn check(set: &Set, id: &str, name: &str, lines: &mut Lines, done: Vec<String>, tx: &Tx) -> bool {
    let triggers = set.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mine = || triggers.iter().filter(|t| t.session.as_deref().is_none_or(|s| s == id));
    for line in done {
        for t in mine() {
            // Matched while it was being written: not again now it's done.
            if lines.fired.contains(&t.id) {
                continue;
            }
            if let Some(ev) = matched(id, name, t.id, &t.re, &line, false) {
                if tx.send(Item::Event(ev)).is_err() {
                    return false;
                }
            }
        }
        lines.fired.clear();
    }
    let partial = lines.partial();
    if !partial.trim().is_empty() {
        for t in mine() {
            if lines.fired.contains(&t.id) {
                continue;
            }
            if let Some(ev) = matched(id, name, t.id, &t.re, partial.trim_end(), true) {
                lines.fired.push(t.id);
                if tx.send(Item::Event(ev)).is_err() {
                    return false;
                }
            }
        }
    }
    true
}

/// Watches one session's output until it ends or the script does.
async fn watch_session(client: Client, id: String, name: String, set: Set, tx: Tx) {
    let mut mode = AttachMode::Live;
    let mut lines = Lines::default();
    loop {
        let Ok(mut att) = client.attach(&id, mode, None, true).await else { return };
        loop {
            match att.recv().await {
                Some(StreamEvent::Output { data, replay, .. }) => {
                    if replay {
                        continue;
                    }
                    let done = lines.push(&data);
                    if !check(&set, &id, &name, &mut lines, done, &tx) {
                        return;
                    }
                }
                Some(StreamEvent::Lagged { resume_at }) => {
                    // Fell behind: carry on from where it was.
                    mode = AttachMode::ResumeFrom(resume_at);
                    break;
                }
                Some(StreamEvent::Exited { .. }) | Some(StreamEvent::Closed { .. }) | None => return,
            }
        }
    }
}

/// Starts watching: every running session (`all`), or those in `ids` and the
/// ones sent on `add` later. Uses a connection of its own (see the module docs).
pub fn start(host: Option<String>, set: Set, tx: Tx, all: bool, ids: Vec<String>, mut add: mpsc::UnboundedReceiver<String>) {
    tokio::spawn(async move {
        let client = match &host {
            Some(h) => Client::connect_ssh(h, WATCH_CLIENT).await,
            None => Client::connect_local(WATCH_CLIENT).await,
        };
        let client = match client {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Item::Lost(format!("output triggers: {e:#}")));
                return;
            }
        };
        let Ok(mut events) = client.subscribe().await else { return };
        let mut watching: HashSet<String> = HashSet::new();
        let start_one = |id: String, name: String, watching: &mut HashSet<String>| {
            if watching.insert(id.clone()) {
                tokio::spawn(watch_session(client.clone(), id, name, set.clone(), tx.clone()));
            }
        };
        let name_of = |list: &[swarm_proto::SessionInfo], id: &str| list.iter().find(|s| s.id == id).map(|s| s.display_name().to_string()).unwrap_or_default();
        if let Ok(list) = client.list().await {
            for s in list.iter().filter(|s| s.is_running()) {
                if all || ids.contains(&s.id) {
                    start_one(s.id.clone(), s.display_name().to_string(), &mut watching);
                }
            }
        }
        loop {
            tokio::select! {
                ev = events.recv() => match ev {
                    Ok(SessionEvent::Created(s)) if all => start_one(s.id.clone(), s.display_name().to_string(), &mut watching),
                    Ok(SessionEvent::Removed { id }) => {
                        watching.remove(&id);
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return,
                },
                id = add.recv() => match id {
                    Some(id) => {
                        let list = client.list().await.unwrap_or_default();
                        let name = name_of(&list, &id);
                        start_one(id, name, &mut watching);
                    }
                    None => return,
                },
            }
            if tx.is_closed() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_becomes_lines_of_text() {
        let mut l = Lines::default();
        assert_eq!(l.push(b"\x1b[1;31merror\x1b[0m: bad\r\nnext"), vec!["error: bad"]);
        assert_eq!(l.partial(), "next");
        assert_eq!(l.push(b" line\n"), vec!["next line"]);
        // A title (OSC) and a charset switch leave nothing behind.
        assert_eq!(l.push(b"\x1b]0;title\x07\x1b(Bok\n"), vec!["ok"]);
        assert_eq!(l.push(b"\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\n"), vec!["link"]);
        // A progress bar redrawn with \r: only what's last shown.
        assert_eq!(l.push(b"10%\r50%\r100% done\n"), vec!["100% done"]);
        assert_eq!(l.push(b"ab\x08c\tx\n"), vec!["ac x"]);
        // Split anywhere, even inside an escape sequence or a character.
        assert!(l.push(b"\x1b[3").is_empty());
        assert_eq!(l.push("2mgr\u{fc}n\x1b[0m\n".as_bytes()), vec!["gr\u{fc}n"]);
        let bytes = "é\n".as_bytes();
        assert!(l.push(&bytes[..1]).is_empty());
        assert_eq!(l.push(&bytes[1..]), vec!["é"]);
    }

    #[test]
    fn matches_carry_their_groups() {
        let re = compile(r"listening on (?P<host>\S+):(\d+)", false, false).unwrap();
        let ev = matched("s1", "web", 7, &re, "server listening on localhost:3000", false).unwrap();
        assert_eq!(ev.kind, "output");
        assert_eq!(ev.fields["match"], "listening on localhost:3000");
        assert_eq!(ev.fields["groups"], serde_json::json!(["localhost", "3000"]));
        assert_eq!(ev.fields["named"], serde_json::json!({ "host": "localhost" }));
        assert_eq!(ev.fields["trigger"], 7);
        assert!(matched("s1", "web", 7, &re, "nothing here", false).is_none());
        let plain = compile("a.b (1)", true, true).unwrap();
        assert!(plain.is_match("see A.B (1)") && !plain.is_match("axb (1)"));
        assert!(compile("(", false, false).is_err());
    }

    #[test]
    fn a_line_being_written_matches_once() {
        let set: Set = Arc::new(Mutex::new(vec![Trigger { id: 1, re: compile("Password:", true, false).unwrap(), session: None }]));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut l = Lines::default();
        let done = l.push(b"Password: ");
        assert!(check(&set, "s", "n", &mut l, done, &tx));
        let done = l.push(b"*");
        assert!(check(&set, "s", "n", &mut l, done, &tx));
        let done = l.push(b"\nPassword: again\n");
        assert!(check(&set, "s", "n", &mut l, done, &tx));
        let mut got = Vec::new();
        while let Ok(Item::Event(ev)) = rx.try_recv() {
            got.push((ev.text, ev.fields["partial"].as_bool().unwrap()));
        }
        assert_eq!(got, vec![("Password:".to_string(), true), ("Password: again".to_string(), false)]);
    }
}
