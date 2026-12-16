//! Per-project configuration: a `.swarm.lua` in a repository adds its own
//! actions when you work there, once you trust it.
//!
//! The file is found from a folder upward (a session's folder, or the one
//! `swarmctl` runs in). It loads after init.lua, and only if you trusted it with
//! `swarmctl project trust`: trust is kept with the file's SHA-256, so a changed
//! file (a `git pull`, say) is untrusted again until you look at it.
//! A project file defines actions (and requires files beside it); key bindings,
//! modes, settings and services stay in your own init.lua.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub const FILE: &str = ".swarm.lua";

/// The project file for `dir`: in it or a folder above, not above the home folder.
pub fn find(dir: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut d = Some(dir);
    while let Some(here) = d {
        let f = here.join(FILE);
        if f.is_file() {
            return Some(f);
        }
        if home.as_deref() == Some(here) {
            return None;
        }
        d = here.parent();
    }
    None
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Trust {
    Trusted,
    /// Never trusted.
    Untrusted,
    /// Trusted once, changed since.
    Changed,
}

fn store() -> PathBuf {
    swarm_proto::paths::state_dir().join("trusted-projects.json")
}

fn load() -> BTreeMap<String, String> {
    std::fs::read_to_string(store()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save(map: &BTreeMap<String, String>) -> std::io::Result<()> {
    let p = store();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(map).unwrap_or_default())?;
    std::fs::rename(tmp, p)
}

pub fn digest(text: &[u8]) -> String {
    Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

fn key(file: &Path) -> String {
    file.canonicalize().unwrap_or_else(|_| file.to_path_buf()).display().to_string()
}

pub fn trust_of(file: &Path, text: &[u8]) -> Trust {
    match load().get(&key(file)) {
        Some(d) if *d == digest(text) => Trust::Trusted,
        Some(_) => Trust::Changed,
        None => Trust::Untrusted,
    }
}

/// The project file for `dir` that doesn't load, and why: "not trusted" or "changed since…".
pub fn untrusted(dir: &Path) -> Option<(String, &'static str)> {
    let file = find(dir)?;
    let why = trust_of(&file, &std::fs::read(&file).ok()?).why()?;
    Some((file.display().to_string(), why))
}

impl Trust {
    /// Why a file doesn't load (`None`: it does).
    pub fn why(self) -> Option<&'static str> {
        match self {
            Trust::Trusted => None,
            Trust::Untrusted => Some("not trusted"),
            Trust::Changed => Some("changed since you trusted it"),
        }
    }
}

/// Trusts `file` as it is now.
pub fn trust(file: &Path) -> std::io::Result<()> {
    let text = std::fs::read(file)?;
    let mut map = load();
    map.insert(key(file), digest(&text));
    save(&map)
}

/// Whether `file` was trusted.
pub fn untrust(file: &Path) -> std::io::Result<bool> {
    let mut map = load();
    let had = map.remove(&key(file)).is_some();
    save(&map)?;
    Ok(had)
}

/// Every trusted file, and whether it's still there unchanged.
pub fn trusted() -> Vec<(String, Trust)> {
    load()
        .into_iter()
        .map(|(path, d)| {
            let t = match std::fs::read(&path) {
                Ok(text) if digest(&text) == d => Trust::Trusted,
                _ => Trust::Changed,
            };
            (path, t)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_upward_and_trusted_by_content() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        // The only test that sets SWARM_STATE_DIR.
        std::env::set_var("SWARM_STATE_DIR", &state);
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        let file = repo.join(FILE);
        std::fs::write(&file, "swarm.action{}").unwrap();
        assert_eq!(find(&repo.join("src/deep")).unwrap(), file);
        assert_eq!(find(dir.path()), None);

        assert_eq!(trust_of(&file, b"swarm.action{}"), Trust::Untrusted);
        trust(&file).unwrap();
        assert_eq!(trust_of(&file, b"swarm.action{}"), Trust::Trusted);
        assert_eq!(trust_of(&file, b"os.execute('x')"), Trust::Changed);
        assert!(untrust(&file).unwrap());
        assert_eq!(trust_of(&file, b"swarm.action{}"), Trust::Untrusted);
    }
}
