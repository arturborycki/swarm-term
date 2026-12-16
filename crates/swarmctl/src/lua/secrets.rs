//! Secrets per project: environment variables read from the Keychain or
//! 1Password when a shell enters a folder, so they're never typed, printed or
//! kept in a file. `swarm.secrets` says which; only references are stored.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use super::exec::shell_quote;

/// `swarm.secrets{ dir, env }`.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Secrets {
    /// The folder (and those below) they're for.
    pub dir: String,
    /// Variable → reference (`keychain:name`, `op://vault/item/field`).
    pub env: BTreeMap<String, String>,
    pub source: String,
}

pub fn valid_variable(name: &str) -> bool {
    !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// What a reference runs to get its value.
fn command(reference: &str) -> Result<Vec<String>> {
    if reference.chars().any(char::is_control) {
        bail!("{reference:?}: bad reference");
    }
    if let Some(rest) = reference.strip_prefix("keychain:") {
        let (service, account) = rest.split_once('/').map_or((rest, None), |(s, a)| (s, Some(a)));
        if service.is_empty() {
            bail!("{reference:?}: keychain:NAME or keychain:NAME/ACCOUNT");
        }
        let mut c = vec!["/usr/bin/security".to_string(), "find-generic-password".into(), "-s".into(), service.into()];
        if let Some(a) = account {
            c.extend(["-a".into(), a.into()]);
        }
        c.push("-w".into());
        return Ok(c);
    }
    if reference.starts_with("op://") {
        return Ok(vec!["op".into(), "read".into(), "--no-newline".into(), reference.into()]);
    }
    bail!("{reference:?}: expected keychain:NAME or op://vault/item/field")
}

pub fn check_reference(reference: &str) -> Result<()> {
    command(reference).map(|_| ())
}

/// The value behind `reference`. The Keychain or 1Password may ask the user.
pub async fn read(reference: &str) -> Result<String> {
    let c = command(reference)?;
    let out = tokio::process::Command::new(&c[0])
        .args(&c[1..])
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("{reference}: run {}", c[0]))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("{reference}: {}", why.trim().lines().last().unwrap_or("not found"));
    }
    let v = String::from_utf8(out.stdout).map_err(|_| anyhow::anyhow!("{reference}: not text"))?;
    Ok(v.strip_suffix('\n').unwrap_or(&v).to_string())
}

/// The variables for `cwd`: of the folders it's in, the innermost wins.
pub fn for_folder(all: &[Secrets], cwd: &str) -> BTreeMap<String, String> {
    let mut here: Vec<&Secrets> = all.iter().filter(|s| crate::resume::under(&s.dir, cwd)).collect();
    here.sort_by_key(|s| s.dir.len());
    here.into_iter().flat_map(|s| s.env.clone()).collect()
}

/// `<digest>:<names>`: what a shell remembers of the secrets it has loaded.
pub fn stamp(env: &BTreeMap<String, String>) -> String {
    if env.is_empty() {
        return String::new();
    }
    let text: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let names: Vec<&str> = env.keys().map(String::as_str).collect();
    format!("{}:{}", &super::project::digest(text.as_bytes())[..16], names.join(","))
}

/// Shell code that drops the variables of `loaded` (a stamp) and sets `values`.
pub fn shell_code(shell: &str, loaded: &str, values: &BTreeMap<String, String>, stamp: &str) -> String {
    let fish = shell == "fish";
    let quote = |v: &str| if fish { format!("'{}'", v.replace('\\', "\\\\").replace('\'', "\\'")) } else { shell_quote(v) };
    let mut out = String::new();
    let old = loaded.split_once(':').map(|(_, n)| n).unwrap_or("");
    for name in old.split(',').filter(|n| valid_variable(n) && !values.contains_key(*n)) {
        out.push_str(&if fish { format!("set -e {name}\n") } else { format!("unset {name}\n") });
    }
    for (k, v) in values {
        out.push_str(&if fish { format!("set -gx {k} {}\n", quote(v)) } else { format!("export {k}={}\n", quote(v)) });
    }
    out.push_str(&if fish { format!("set -g _swarm_secrets {}\n", quote(stamp)) } else { format!("_swarm_secrets={}\n", quote(stamp)) });
    out
}

/// Shell code for `eval "$(swarmctl secrets init <shell>)"`: loads a folder's
/// secrets on entering it and drops them on leaving.
pub fn shell_init(shell: &str, exe: &str) -> Option<String> {
    let exe = shell_quote(exe);
    match shell {
        "zsh" => Some(format!(
            r#"# Swarm secrets (swarmctl secrets init zsh)
_swarm_secrets_load() {{ eval "$({exe} secrets env zsh --cwd "$PWD" --loaded "$_swarm_secrets")" }}
autoload -Uz add-zsh-hook
add-zsh-hook chpwd _swarm_secrets_load
_swarm_secrets_load
"#
        )),
        "bash" => Some(format!(
            r#"# Swarm secrets (swarmctl secrets init bash)
_swarm_secrets_load() {{
  local rc=$?
  if [[ $PWD != "$_swarm_secrets_pwd" ]]; then
    _swarm_secrets_pwd=$PWD
    eval "$({exe} secrets env bash --cwd "$PWD" --loaded "$_swarm_secrets")"
  fi
  return $rc
}}
PROMPT_COMMAND="_swarm_secrets_load${{PROMPT_COMMAND:+; $PROMPT_COMMAND}}"
"#
        )),
        "fish" => Some(format!(
            r#"# Swarm secrets (swarmctl secrets init fish)
function _swarm_secrets_load --on-variable PWD
    {exe} secrets env fish --cwd "$PWD" --loaded "$_swarm_secrets" | source
end
_swarm_secrets_load
"#
        )),
        _ => None,
    }
}

/// Where a declaration's `dir` is: `~` works, and a project's is its own folder.
pub fn folder(dir: &str, base: &Path) -> String {
    let d = super::exec::expand_home(dir);
    let d = if Path::new(&d).is_absolute() { d } else { base.join(d).display().to_string() };
    // `..` is resolved here, so a folder that seems inside another is.
    let mut out = std::path::PathBuf::new();
    for c in Path::new(&d).components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn references() {
        assert_eq!(command("keychain:api/me").unwrap()[2..], ["-s", "api", "-a", "me", "-w"]);
        assert_eq!(command("op://dev/db/password").unwrap()[0], "op");
        for bad in ["plain", "keychain:", "file:/etc/passwd", "op://a\nb", "-x"] {
            assert!(command(bad).is_err(), "{bad}");
        }
        assert!(valid_variable("A_1") && !valid_variable("1A") && !valid_variable("A;rm") && !valid_variable(""));
    }

    #[test]
    fn the_innermost_folder_wins() {
        let s = |dir: &str, e| Secrets { dir: dir.into(), env: env(e), source: String::new() };
        let all = [s("/r/api", &[("A", "keychain:inner")]), s("/r", &[("A", "keychain:outer"), ("B", "keychain:b")])];
        assert_eq!(for_folder(&all, "/r/api/src"), env(&[("A", "keychain:inner"), ("B", "keychain:b")]));
        assert_eq!(for_folder(&all, "/r/apix"), env(&[("A", "keychain:outer"), ("B", "keychain:b")]));
        assert!(for_folder(&all, "/x").is_empty());
        let base = Path::new("/r/api");
        assert_eq!((folder(".", base).as_str(), folder("src/", base).as_str(), folder("../web", base).as_str()), ("/r/api", "/r/api/src", "/r/web"));
        assert_eq!(folder("/r/api/../..", base), "/");
    }

    #[test]
    fn shell_code_replaces_what_was_loaded() {
        let new = env(&[("B", "it's $HOME")]);
        assert_eq!(shell_code("zsh", "abc:A,B", &new, "s:B"), "unset A\nexport B='it'\\''s $HOME'\n_swarm_secrets=s:B\n");
        assert_eq!(shell_code("fish", "abc:A,x;y", &new, "s:B"), "set -e A\nset -gx B 'it\\'s $HOME'\nset -g _swarm_secrets 's:B'\n");
        assert_eq!(stamp(&env(&[])), "");
        assert!(stamp(&new).ends_with(":B"));
    }
}
