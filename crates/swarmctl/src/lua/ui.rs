//! `swarm.ui.input` and `swarm.ui.pick`: an action asks a question and carries on with the
//! answer. In a terminal the question is asked there; started from the app (no terminal),
//! macOS shows it in a dialog.

use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub detail: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub struct Question {
    pub title: String,
    pub placeholder: Option<String>,
    pub value: Option<String>,
    pub confirm: Option<String>,
    pub timeout: Duration,
    /// `None` asks for text; `Some` for a choice from the list.
    pub items: Option<Vec<Item>>,
    pub multiple: bool,
    /// A pick that also takes typed text matching no item.
    pub allow_other: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Text(String),
    Picked(Vec<String>),
    /// Typed text that matches no item, with `allow_other`.
    Other(String),
    /// Why there's no answer: `cancelled`, `timeout` or `unavailable`.
    None(&'static str),
}

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(3600);
pub const MAX_ITEMS: usize = 2000;

/// Asks `q` where it can be asked, waiting at most its timeout.
pub async fn ask(q: Question) -> Answer {
    let timeout = q.timeout;
    if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
        let task = tokio::task::spawn_blocking(move || ask_terminal(&q));
        return match tokio::time::timeout(timeout, task).await {
            Ok(Ok(a)) => a,
            Ok(Err(_)) => Answer::None("cancelled"),
            Err(_) => {
                eprintln!("\n(no answer: timed out)");
                Answer::None("timeout")
            }
        };
    }
    if cfg!(target_os = "macos") {
        // A dialog that times out is closed: its osascript is killed when dropped.
        return tokio::time::timeout(timeout, ask_dialog(&q)).await.unwrap_or(Answer::None("timeout"));
    }
    Answer::None("unavailable")
}

fn ask_terminal(q: &Question) -> Answer {
    let mut err = std::io::stderr().lock();
    let stdin = std::io::stdin();
    let read = |prompt: &str, err: &mut std::io::StderrLock| -> Option<String> {
        let _ = write!(err, "{prompt}");
        let _ = err.flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        }
    };
    match &q.items {
        None => {
            let hint = q.value.as_deref().or(q.placeholder.as_deref()).map(|v| format!(" [{v}]")).unwrap_or_default();
            match read(&format!("{}{hint}: ", q.title), &mut err) {
                None => Answer::None("cancelled"),
                Some(text) if text.is_empty() && q.value.is_some() => Answer::Text(q.value.clone().unwrap_or_default()),
                Some(text) => Answer::Text(text),
            }
        }
        Some(items) => {
            let _ = writeln!(err, "{}", q.title);
            for (i, it) in items.iter().enumerate() {
                let sub = it.subtitle.as_deref().map(|s| format!("  ({s})")).unwrap_or_default();
                let mark = if it.selected { "*" } else { " " };
                let _ = writeln!(err, "{mark}{:>3}. {}{sub}", i + 1, it.title);
            }
            let prompt = match (q.multiple, q.allow_other) {
                (true, _) => "Numbers (like 1 3), or text to match: ",
                (false, false) => "Number, or text to match: ",
                (false, true) => "Number, text to match, or your own answer: ",
            };
            loop {
                let Some(line) = read(prompt, &mut err) else { return Answer::None("cancelled") };
                let line = line.trim();
                if line.is_empty() {
                    if q.multiple {
                        let pre: Vec<String> = items.iter().filter(|i| i.selected).map(|i| i.id.clone()).collect();
                        return Answer::Picked(pre);
                    }
                    return Answer::None("cancelled");
                }
                match pick_from(items, line, q.multiple) {
                    Ok(ids) => return Answer::Picked(ids),
                    Err(_) if q.allow_other && line.parse::<usize>().is_err() => return Answer::Other(line.to_string()),
                    Err(why) => {
                        let _ = writeln!(err, "{why}");
                    }
                }
            }
        }
    }
}

/// Numbers (1-based) or text matching exactly one title.
pub fn pick_from(items: &[Item], answer: &str, multiple: bool) -> Result<Vec<String>, String> {
    let words: Vec<&str> = if multiple { answer.split([' ', ',']).filter(|w| !w.is_empty()).collect() } else { vec![answer] };
    let mut out = Vec::new();
    for w in words {
        if let Ok(n) = w.parse::<usize>() {
            let it = items.get(n.wrapping_sub(1)).ok_or_else(|| format!("no item {n}"))?;
            out.push(it.id.clone());
            continue;
        }
        let lower = w.to_lowercase();
        let found: Vec<&Item> = items.iter().filter(|i| i.title.to_lowercase().contains(&lower)).collect();
        match found.as_slice() {
            [one] => out.push(one.id.clone()),
            [] => return Err(format!("nothing matches {w:?}")),
            _ => return Err(format!("{} items match {w:?}; be more specific", found.len())),
        }
    }
    Ok(out)
}

/// A native dialog through AppleScript; the question goes in as arguments, never as code.
async fn ask_dialog(q: &Question) -> Answer {
    let (script, args): (&str, Vec<String>) = match &q.items {
        None => (
            r#"on run argv
  set r to display dialog (item 1 of argv) default answer (item 2 of argv) buttons {"Cancel", item 3 of argv} default button 2 cancel button 1 with title "Swarm"
  return text returned of r
end run"#,
            vec![q.title.clone(), q.value.clone().unwrap_or_default(), q.confirm.clone().unwrap_or_else(|| "OK".into())],
        ),
        Some(items) => {
            let mut args = vec![q.title.clone(), if q.multiple { "1".into() } else { "0".into() }, q.confirm.clone().unwrap_or_else(|| "OK".into())];
            args.extend(items.iter().enumerate().map(|(i, it)| label(i, it)));
            if q.allow_other {
                args.push(OTHER.to_string());
            }
            (
                r#"on run argv
  set theItems to items 4 thru -1 of argv
  if (item 2 of argv) is "1" then
    set r to choose from list theItems with prompt (item 1 of argv) OK button name (item 3 of argv) with title "Swarm" with multiple selections allowed
  else
    set r to choose from list theItems with prompt (item 1 of argv) OK button name (item 3 of argv) with title "Swarm"
  end if
  if r is false then error number -128
  set AppleScript's text item delimiters to linefeed
  return r as text
end run"#,
                args,
            )
        }
    };
    let out = tokio::process::Command::new("osascript")
        .arg("-e")
        .arg(script)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await;
    let Ok(out) = out else { return Answer::None("unavailable") };
    if !out.status.success() {
        return Answer::None("cancelled");
    }
    let text = String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string();
    match &q.items {
        None => Answer::Text(text),
        Some(_) if q.allow_other && text.lines().any(|l| l == OTHER) => {
            let ask = Question { items: None, allow_other: false, value: None, ..q.clone() };
            match Box::pin(ask_dialog(&ask)).await {
                Answer::Text(t) => Answer::Other(t),
                other => other,
            }
        }
        Some(items) => {
            let ids = text
                .lines()
                .filter_map(|l| l.split_once(". ").and_then(|(n, _)| n.trim().parse::<usize>().ok()))
                .filter_map(|n| items.get(n.wrapping_sub(1)).map(|i| i.id.clone()))
                .collect();
            Answer::Picked(ids)
        }
    }
}

/// The last row of a dialog's list when the person may type their own answer.
const OTHER: &str = "Other…";

/// A list row with its number in front, so equal titles stay apart.
fn label(i: usize, it: &Item) -> String {
    let mut s = format!("{}. {}", i + 1, it.title);
    if let Some(sub) = &it.subtitle {
        s.push_str(&format!(" — {sub}"));
    }
    if let Some(d) = &it.detail {
        s.push_str(&format!(" [{d}]"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Item> {
        ["Apple", "Banana", "Cherry"]
            .iter()
            .map(|t| Item { id: t.to_lowercase(), title: t.to_string(), subtitle: None, detail: None, selected: false })
            .collect()
    }

    #[test]
    fn picking_by_number_or_text() {
        assert_eq!(pick_from(&items(), "2", false).unwrap(), vec!["banana"]);
        assert_eq!(pick_from(&items(), "cher", false).unwrap(), vec!["cherry"]);
        assert_eq!(pick_from(&items(), "1 3", true).unwrap(), vec!["apple", "cherry"]);
        assert!(pick_from(&items(), "a", false).is_err(), "matches three");
        assert!(pick_from(&items(), "9", false).is_err());
        assert!(pick_from(&items(), "0", false).is_err());
    }

    #[test]
    fn rows_are_numbered() {
        let it = Item { id: "x".into(), title: "rex".into(), subtitle: Some("~/Apps/rex".into()), detail: Some("M".into()), selected: false };
        assert_eq!(label(0, &it), "1. rex — ~/Apps/rex [M]");
    }
}
