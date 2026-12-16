//! Shared scripts: `swarmctl pkg add github:user/repo` clones a repository of
//! Lua into Swarm's state directory and records the commit you added; then
//! `swarm.require("repo")` loads it, only at that commit. Adding is the trust
//! step: read what `pkg add` lists first.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use mlua::{Lua, Table, Value};
use serde::{Deserialize, Serialize};

use super::{rt_err, Shared};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Package {
    pub name: String,
    /// What was added: `github:user/repo@ref`, or a URL.
    pub source: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The commit that was added (or last updated to): the only one that loads.
    pub commit: String,
}

pub fn dir() -> PathBuf {
    swarm_proto::paths::state_dir().join("packages")
}

fn store() -> PathBuf {
    swarm_proto::paths::state_dir().join("packages.json")
}

pub fn load() -> BTreeMap<String, Package> {
    std::fs::read(store()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(all: &BTreeMap<String, Package>) -> Result<()> {
    let path = store();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(all)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// `github:user/repo@ref`, `gitlab:…`, `codeberg:…` or a git URL (`…#ref`):
/// the URL, the ref, and the package's default name.
pub fn parse_source(src: &str) -> Result<(String, Option<String>, String)> {
    let hosts = [("github:", "https://github.com/"), ("gitlab:", "https://gitlab.com/"), ("codeberg:", "https://codeberg.org/")];
    for (prefix, base) in hosts {
        if let Some(rest) = src.strip_prefix(prefix) {
            let (path, reference) = match rest.split_once('@') {
                Some((p, r)) if !r.is_empty() => (p, Some(r.to_string())),
                _ => (rest, None),
            };
            let parts: Vec<&str> = path.trim_end_matches(".git").split('/').collect();
            if parts.len() != 2 || parts.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))) {
                bail!("{src:?}: expected {prefix}owner/repo, optionally @ref");
            }
            let name = parts[1].trim_start_matches("swarm-").to_string();
            return Ok((format!("{base}{}/{}.git", parts[0], parts[1]), reference, name));
        }
    }
    if src.starts_with("https://") || src.starts_with("ssh://") || src.starts_with("git@") || src.starts_with("file://") {
        let (url, reference) = match src.rsplit_once('#') {
            Some((u, r)) if !r.is_empty() => (u.to_string(), Some(r.to_string())),
            _ => (src.to_string(), None),
        };
        let last = url.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("").trim_end_matches(".git").to_string();
        let name = last.trim_start_matches("swarm-").to_string();
        if name.is_empty() {
            bail!("{src:?}: can't tell the package's name; pass --name");
        }
        return Ok((url, reference, name));
    }
    bail!("{src:?}: expected github:owner/repo[@ref], gitlab:…, codeberg:… or a git URL")
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && !n.starts_with('.')
}

fn git_bytes(args: &[&str], cwd: Option<&Path>) -> Result<Vec<u8>> {
    let mut c = Command::new("git");
    c.args(args).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let out = c.output().context("run git")?;
    if !out.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

fn git(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    Ok(String::from_utf8_lossy(&git_bytes(args, cwd)?).trim().to_string())
}

/// The Lua files in a package, for people to read before trusting it.
fn lua_files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, d: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_name() == ".git" {
                continue;
            }
            if p.is_dir() {
                walk(root, &p, out);
            } else if p.extension().is_some_and(|x| x == "lua") {
                out.push(p.strip_prefix(root).unwrap_or(&p).display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn fetch(pkg_dir: &Path, url: &str, reference: Option<&str>) -> Result<String> {
    if pkg_dir.exists() {
        git(&["fetch", "--quiet", "--depth", "1", "origin", reference.unwrap_or("HEAD")], Some(pkg_dir))?;
        git(&["checkout", "--quiet", "--detach", "FETCH_HEAD"], Some(pkg_dir))?;
    } else {
        if let Some(d) = pkg_dir.parent() {
            std::fs::create_dir_all(d)?;
        }
        let path = pkg_dir.display().to_string();
        let mut args = vec!["clone", "--quiet", "--depth", "1"];
        if let Some(r) = reference {
            args.extend(["--branch", r]);
        }
        args.extend([url, path.as_str()]);
        git(&args, None)?;
    }
    git(&["rev-parse", "HEAD"], Some(pkg_dir))
}

pub fn add(source: &str, name: Option<&str>) -> Result<Package> {
    let (url, reference, default_name) = parse_source(source)?;
    let name = name.map(str::to_string).unwrap_or(default_name);
    if !valid_name(&name) {
        bail!("{name:?}: a package name is letters, digits, - _ and .");
    }
    let mut all = load();
    if let Some(p) = all.get(&name) {
        if p.url != url {
            bail!("there's already a package named {name} (from {}); pass --name", p.source);
        }
    }
    let d = dir().join(&name);
    let commit = fetch(&d, &url, reference.as_deref())?;
    let pkg = Package { name: name.clone(), source: source.to_string(), url, reference, commit };
    all.insert(name, pkg.clone());
    save(&all)?;
    Ok(pkg)
}

pub fn update(name: &str) -> Result<(String, Package)> {
    let mut all = load();
    let Some(mut pkg) = all.get(name).cloned() else { bail!("no package named {name} (swarmctl pkg ls)") };
    let old = pkg.commit.clone();
    pkg.commit = fetch(&dir().join(name), &pkg.url, pkg.reference.as_deref())?;
    all.insert(name.to_string(), pkg.clone());
    save(&all)?;
    Ok((old, pkg))
}

pub fn remove(name: &str) -> Result<bool> {
    let mut all = load();
    let had = all.remove(name).is_some();
    save(&all)?;
    let d = dir().join(name);
    if d.exists() {
        std::fs::remove_dir_all(&d).with_context(|| format!("remove {}", d.display()))?;
    }
    Ok(had)
}

/// `swarmctl pkg …`.
pub fn pkg_cmd(cmd: &str, arg: Option<&str>, name: Option<&str>, json: bool) -> Result<i32> {
    match cmd {
        "add" => {
            let src = arg.context("which package? (github:owner/repo)")?;
            let pkg = add(src, name)?;
            let files = lua_files(&dir().join(&pkg.name));
            if json {
                crate::print_json(&serde_json::json!({ "package": pkg, "files": files }))?;
                return Ok(0);
            }
            println!("added {} at {} ({})", pkg.name, &pkg.commit[..pkg.commit.len().min(12)], pkg.url);
            println!("files (in {}):", dir().join(&pkg.name).display());
            for f in &files {
                println!("  {f}");
            }
            println!("use it with swarm.require({:?}); it runs as you, so read it first", pkg.name);
        }
        "update" => {
            let names: Vec<String> = match arg {
                Some(n) => vec![n.to_string()],
                None => load().into_keys().collect(),
            };
            for n in names {
                let (old, pkg) = update(&n)?;
                if old == pkg.commit {
                    println!("{n}: up to date");
                } else {
                    println!("{n}: {} -> {}; review: git -C {} log -p {old}..{}", &old[..old.len().min(12)], &pkg.commit[..pkg.commit.len().min(12)], dir().join(&n).display(), pkg.commit);
                }
            }
        }
        "rm" => {
            let n = arg.context("which package?")?;
            if !remove(n)? {
                bail!("no package named {n}");
            }
            println!("removed {n}");
        }
        _ => {
            let all = load();
            if json {
                crate::print_json(&all.values().collect::<Vec<_>>())?;
                return Ok(0);
            }
            if all.is_empty() {
                println!("no packages (swarmctl pkg add github:owner/repo)");
            }
            for p in all.values() {
                println!("{}\t{}\t{}", p.name, &p.commit[..p.commit.len().min(12)], p.source);
            }
        }
    }
    Ok(0)
}

/// The file `swarm.require("name/sub")` loads, after checking the package
/// is still at the commit that was added, and that file's code, which must be the commit's.
fn resolve(spec: &str) -> Result<(String, PathBuf, Vec<u8>), String> {
    let all = load();
    let (pkg_name, sub) = match spec.split_once('/') {
        // `github:owner/repo` is a source, not name/module.
        _ if spec.contains(':') => (spec, None),
        Some((n, s)) => (n, Some(s)),
        None => (spec, None),
    };
    let pkg = all
        .values()
        .find(|p| p.name == pkg_name || p.source == pkg_name || p.source.split('@').next() == Some(pkg_name))
        .ok_or_else(|| format!("no package {pkg_name:?}; add it with swarmctl pkg add (and read it first)"))?;
    let root = dir().join(&pkg.name);
    let head = git(&["rev-parse", "HEAD"], Some(&root)).map_err(|e| format!("package {}: {e:#}", pkg.name))?;
    if head != pkg.commit {
        return Err(format!("package {} is at {head}, not the commit you added ({}); run swarmctl pkg update {} to take the new one", pkg.name, pkg.commit, pkg.name));
    }
    let candidates: Vec<PathBuf> = match sub {
        Some(s) => {
            if s.split('/').any(|c| c == ".." || c.is_empty()) {
                return Err(format!("{spec:?}: bad module path"));
            }
            vec![root.join(format!("{s}.lua")), root.join(s).join("init.lua")]
        }
        None => vec![root.join("init.lua"), root.join(format!("{}.lua", pkg.name))],
    };
    let file = candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| format!("package {}: nothing to load for {spec:?} (init.lua?)", pkg.name))?;
    let inside = file.strip_prefix(&root).unwrap_or(&file).display().to_string();
    let added = git_bytes(&["cat-file", "blob", &format!("{}:{inside}", pkg.commit)], Some(&root)).ok();
    let text = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    if added.as_ref() != Some(&text) {
        return Err(format!("package {}: {inside} was changed since you added it; undo that, or remove and add the package again", pkg.name));
    }
    Ok((format!("{}{}", pkg.name, sub.map(|s| format!("/{s}")).unwrap_or_default()), file, text))
}

pub fn install(lua: &Lua, raw: &Table, _st: &Shared) -> mlua::Result<()> {
    raw.set(
        "require",
        lua.create_async_function(|lua, spec: String| async move {
            let (key, file, text) = resolve(&spec).map_err(|e| rt_err(format!("swarm.require: {e}")))?;
            let loaded: Table = lua.named_registry_value::<Option<Table>>("swarm_packages")?.map_or_else(
                || {
                    let t = lua.create_table()?;
                    lua.set_named_registry_value("swarm_packages", &t)?;
                    Ok::<_, mlua::Error>(t)
                },
                Ok,
            )?;
            if let Some(v) = loaded.get::<Option<Value>>(key.as_str())? {
                return Ok(v);
            }
            let v: Value = lua.load(text).set_name(format!("@{}", file.display())).call_async(key.clone()).await?;
            let v = if v.is_nil() { Value::Boolean(true) } else { v };
            loaded.set(key.as_str(), &v)?;
            Ok(v)
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        let (u, r, n) = parse_source("github:someone/swarm-notify@v1").unwrap();
        assert_eq!((u.as_str(), r.as_deref(), n.as_str()), ("https://github.com/someone/swarm-notify.git", Some("v1"), "notify"));
        let (u, r, n) = parse_source("https://example.com/x/tools.git#main").unwrap();
        assert_eq!((u.as_str(), r.as_deref(), n.as_str()), ("https://example.com/x/tools.git", Some("main"), "tools"));
        assert!(parse_source("github:nope").is_err());
        assert!(parse_source("github:a/b;rm").is_err());
        assert!(parse_source("left-pad").is_err());
    }
}
