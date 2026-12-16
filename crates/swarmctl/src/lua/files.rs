//! `swarm.watch_files`: calls a function when files that match globs change,
//! a batch at a time (changes that come close together are one call).

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use globset::{Glob, GlobSet, GlobSetBuilder};
use notify::{EventKind, RecursiveMode, Watcher};

use super::events::{Item, Tx};
use crate::watch::Event;

/// What is ignored unless `ignore = false` (or a list of one's own).
pub const DEFAULT_IGNORE: [&str; 4] = ["**/.git/**", "**/target/**", "**/node_modules/**", "**/*.swp"];

pub struct Spec {
    pub id: u64,
    pub root: PathBuf,
    pub globs: Vec<String>,
    pub ignore: Vec<String>,
    pub debounce: Duration,
}

/// `pattern` relative to `root`, unless it is absolute already.
fn absolute(root: &Path, pattern: &str) -> String {
    let p = super::exec::expand_home(pattern);
    if Path::new(&p).is_absolute() {
        p
    } else {
        format!("{}/{}", root.display().to_string().trim_end_matches('/'), p.trim_start_matches("./"))
    }
}

/// The directory a glob can match in: its components before the first one
/// with a wildcard.
fn base(pattern: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in Path::new(pattern).components() {
        let s = c.as_os_str().to_string_lossy();
        if s.contains(['*', '?', '[', '{']) {
            break;
        }
        out.push(c);
    }
    // A plain file: watch its directory (editors replace files by renaming).
    if out.as_os_str() == pattern && !Path::new(pattern).is_dir() {
        out.pop();
    }
    if out.as_os_str().is_empty() || out.components().all(|c| matches!(c, Component::RootDir)) {
        return PathBuf::from("/");
    }
    out
}

fn set(patterns: &[String]) -> Result<GlobSet, String> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(Glob::new(p).map_err(|e| format!("{p:?}: {e}"))?);
    }
    b.build().map_err(|e| e.to_string())
}

/// Starts watching. Dropping the watcher stops it (and its thread).
pub fn start(mut spec: Spec, tx: Tx) -> Result<notify::RecommendedWatcher, String> {
    // Paths come back resolved (/private/var on macOS, not /var).
    if let Ok(r) = std::fs::canonicalize(&spec.root) {
        spec.root = r;
    }
    let globs: Vec<String> = spec.globs.iter().map(|g| absolute(&spec.root, g)).collect();
    let ignore: Vec<String> = spec.ignore.iter().map(|g| if g.starts_with("**") { g.clone() } else { absolute(&spec.root, g) }).collect();
    let want = set(&globs)?;
    let skip = set(&ignore)?;
    let mut dirs: BTreeSet<PathBuf> = globs.iter().map(|g| base(g)).collect();
    // A directory inside another one is watched by it already.
    let all: Vec<PathBuf> = dirs.iter().cloned().collect();
    dirs.retain(|d| !all.iter().any(|o| o != d && d.starts_with(o)));
    for d in &dirs {
        if !d.exists() {
            return Err(format!("{} doesn't exist", d.display()));
        }
    }

    let (raw_tx, raw_rx) = mpsc::channel::<PathBuf>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, EventKind::Access(_) | EventKind::Other) {
            return;
        }
        for p in ev.paths {
            let _ = raw_tx.send(p);
        }
    })
    .map_err(|e| e.to_string())?;
    for d in &dirs {
        watcher.watch(d, RecursiveMode::Recursive).map_err(|e| format!("{}: {e}", d.display()))?;
    }

    let id = spec.id;
    let root = spec.root.clone();
    let debounce = spec.debounce;
    std::thread::spawn(move || {
        // Ends when the watcher (and its sender) is dropped.
        while let Ok(first) = raw_rx.recv() {
            let mut batch = BTreeSet::new();
            let mut take = |p: PathBuf| {
                if want.is_match(&p) && !skip.is_match(&p) {
                    batch.insert(p);
                }
            };
            take(first);
            // Until it's been quiet for `debounce`: a burst can be reported in parts.
            // Changes that never pause still get a call now and then.
            let latest = std::time::Instant::now() + debounce * 10;
            let mut until = std::time::Instant::now() + debounce;
            loop {
                let left = until.min(latest).saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                match raw_rx.recv_timeout(left) {
                    Ok(p) => {
                        take(p);
                        until = std::time::Instant::now() + debounce;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if batch.is_empty() {
                continue;
            }
            let paths: Vec<String> = batch.iter().map(|p| p.display().to_string()).collect();
            let rel: Vec<String> = batch.iter().map(|p| p.strip_prefix(&root).unwrap_or(p).display().to_string()).collect();
            let text = if paths.len() == 1 { format!("changed: {}", rel[0]) } else { format!("{} files changed", paths.len()) };
            let ev = Event {
                kind: "files",
                id: String::new(),
                name: String::new(),
                text,
                fields: serde_json::json!({ "trigger": id, "paths": paths, "files": rel, "root": root.display().to_string() }),
            };
            if tx.send(Item::Event(ev)).is_err() {
                return;
            }
        }
    });
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_are_rooted_and_watched_from_their_fixed_part() {
        assert_eq!(absolute(Path::new("/r"), "src/**/*.rs"), "/r/src/**/*.rs");
        assert_eq!(absolute(Path::new("/r/"), "./a.txt"), "/r/a.txt");
        assert_eq!(absolute(Path::new("/r"), "/etc/x"), "/etc/x");
        assert_eq!(base("/r/src/**/*.rs"), PathBuf::from("/r/src"));
        assert_eq!(base("/r/*.toml"), PathBuf::from("/r"));
        assert_eq!(base("/r/Cargo.toml"), PathBuf::from("/r"));
        assert_eq!(base("/**/x"), PathBuf::from("/"));
    }
}
