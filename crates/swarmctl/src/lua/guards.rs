//! Command guards: `swarm.guard{ … }` in init.lua (or a trusted .swarm.lua)
//! names commands to stop or confirm before the shell runs them. The shell
//! asks `swarmctl guard check -- <line>` (set up by `swarmctl guard init`).

use mlua::{Function, Lua, Table, Value};
use serde::Serialize;

use super::{here, rt_err, Phase, Runtime, Shared};

/// What to do with a command that a guard matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Allow,
    Warn,
    Confirm,
    Deny,
}

#[derive(Clone)]
pub struct Guard {
    pub re: regex::Regex,
    pub when: Option<Function>,
    pub action: Verdict,
    pub message: Option<String>,
    /// Only for commands run under one of these directories.
    pub dirs: Vec<String>,
    pub info: GuardInfo,
}

/// A guard as `swarmctl config check --json` and `guard ls` show it.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct GuardInfo {
    pub pattern: String,
    pub action: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
    pub when: bool,
    pub source: String,
}

/// What `check` decided, and why.
#[derive(Debug, Serialize)]
pub struct Decision {
    pub verdict: Verdict,
    pub messages: Vec<String>,
}

fn declare(lua: &Lua, st: &Shared, def: Table) -> mlua::Result<()> {
    let at = here(lua);
    if st.borrow().phase != Phase::Config {
        return Err(rt_err("swarm.guard: guards are declared in init.lua or a project's .swarm.lua"));
    }
    let res = (|| -> Result<Guard, String> {
        let s = |k: &str| def.get::<Option<String>>(k).map_err(|_| format!("swarm.guard: {k} must be text"));
        let (pattern, plain) = match (s("pattern")?, s("text")?) {
            (Some(p), None) => (p, false),
            (None, Some(t)) => (t, true),
            (Some(_), Some(_)) => return Err("swarm.guard: give pattern or text, not both".into()),
            (None, None) => return Err("swarm.guard: a pattern (or text = …) is required".into()),
        };
        let ignore_case = def.get::<Option<bool>>("ignore_case").map_err(|_| "swarm.guard: ignore_case is true or false".to_string())?.unwrap_or(false);
        let re = super::triggers::compile(&pattern, plain, ignore_case).map_err(|e| format!("swarm.guard: pattern {pattern:?}: {e}"))?;
        let action = match s("action")?.as_deref() {
            None | Some("confirm") => Verdict::Confirm,
            Some("deny") => Verdict::Deny,
            Some("warn") => Verdict::Warn,
            Some(other) => return Err(format!("swarm.guard: action {other:?}: confirm, deny or warn")),
        };
        let when = match def.get::<Value>("when").map_err(|e| e.to_string())? {
            Value::Nil => None,
            Value::Function(f) => Some(f),
            other => return Err(format!("swarm.guard: when must be a function, got {}", other.type_name())),
        };
        let dirs: Vec<String> = match def.get::<Value>("dir").map_err(|e| e.to_string())? {
            Value::Nil => Vec::new(),
            Value::String(d) => vec![d.to_string_lossy()],
            Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<_>>().map_err(|_| "swarm.guard: dir is a folder or a list of them".to_string())?,
            _ => return Err("swarm.guard: dir is a folder or a list of them".into()),
        };
        let dirs: Vec<String> = dirs.iter().map(|d| super::exec::expand_home(d).trim_end_matches('/').to_string()).collect();
        let message = s("message")?;
        let info = GuardInfo { pattern, action, message: message.clone(), dirs: dirs.clone(), when: when.is_some(), source: at.clone() };
        Ok(Guard { re, when, action, message, dirs, info })
    })();
    match res {
        Ok(g) => {
            let mut s = st.borrow_mut();
            s.config.guards.push(g.info.clone());
            s.guards.push(g);
        }
        Err(e) => st.borrow_mut().config.error(&at, e),
    }
    Ok(())
}

pub fn install(lua: &Lua, raw: &Table, st: &Shared) -> mlua::Result<()> {
    let st = st.clone();
    raw.set("guard", lua.create_function(move |lua, def: Table| declare(lua, &st, def))?)
}

fn under(dir: &str, cwd: &str) -> bool {
    cwd == dir || cwd.starts_with(&format!("{dir}/"))
}

impl Runtime {
    /// Runs the guards on `line`, typed in `cwd`.
    pub async fn check_command(&self, line: &str, cwd: &str, session: Option<&str>) -> Decision {
        let guards: Vec<Guard> = self.state.borrow().guards.clone();
        let mut verdict = Verdict::Allow;
        let mut messages = Vec::new();
        for Guard { re, when, action, message, dirs, info } in guards {
            let pattern = info.pattern;
            if !dirs.is_empty() && !dirs.iter().any(|d| under(d, cwd)) {
                continue;
            }
            let Some(m) = re.find(line) else { continue };
            let mut message = message;
            if let Some(f) = when {
                let ctx = match self.lua.create_table() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                let _ = ctx.set("cwd", cwd);
                let _ = ctx.set("session_id", session);
                let _ = ctx.set("match", m.as_str());
                match f.call_async::<Value>((line, ctx)).await {
                    Ok(Value::Nil) | Ok(Value::Boolean(false)) => continue,
                    Ok(Value::String(s)) => message = Some(s.to_string_lossy()),
                    Ok(_) => {}
                    Err(e) => {
                        // A broken rule shouldn't stop every command: say so, then carry on.
                        messages.push(format!("guard {pattern:?}: {}", super::short_error(&e)));
                        continue;
                    }
                }
            }
            messages.push(message.unwrap_or_else(|| format!("{:?} matches the guard {pattern:?}", m.as_str())));
            verdict = verdict.max(action);
        }
        Decision { verdict, messages }
    }
}

/// Shell code for `eval "$(swarmctl guard init <shell>)"`: before a command
/// line runs, ask `swarmctl guard check`; 0 runs it, 2 asks first, 3 doesn't.
/// Anything else (swarmctl missing, broken) runs it.
pub fn shell_init(shell: &str, exe: &str) -> Option<String> {
    let exe = super::exec::shell_quote(exe);
    match shell {
        "zsh" => Some(format!(
            r#"# Swarm command guards (swarmctl guard init zsh)
_swarm_guard_accept_line() {{
  if [[ -n ${{BUFFER// }} ]]; then
    local out rc k
    out=$({exe} guard check --cwd "$PWD" -- "$BUFFER" 2>&1); rc=$?
    if (( rc == 3 )); then
      zle -M "$out"
      return
    elif (( rc == 2 )); then
      zle -M "$out  Run it anyway? [y/N]"
      read -k 1 k
      zle -M ""
      [[ $k == [yY] ]] || return
    elif [[ -n $out && $rc == 0 ]]; then
      zle -M "$out"
    fi
  fi
  zle .accept-line
}}
zle -N accept-line _swarm_guard_accept_line
"#
        )),
        "bash" => Some(format!(
            r#"# Swarm command guards (swarmctl guard init bash; bash 4 or later)
_swarm_guard_line() {{
  [[ -z ${{READLINE_LINE// }} ]] && return
  local out rc k
  out=$({exe} guard check --cwd "$PWD" -- "$READLINE_LINE" 2>&1); rc=$?
  if (( rc == 3 )); then
    printf '%s\n' "$out" >&2
    history -s -- "$READLINE_LINE"
    READLINE_LINE=
  elif (( rc == 2 )); then
    printf '%s  Run it anyway? [y/N] ' "$out" >&2
    read -r -n 1 k </dev/tty
    printf '\n' >&2
    if [[ $k != [yY] ]]; then
      history -s -- "$READLINE_LINE"
      READLINE_LINE=
    fi
  elif [[ -n $out && $rc == 0 ]]; then
    printf '%s\n' "$out" >&2
  fi
}}
bind -x '"\C-x\C-]": _swarm_guard_line'
bind '"\C-x\C-^": accept-line'
bind '"\C-m": "\C-x\C-]\C-x\C-^"'
bind '"\C-j": "\C-x\C-]\C-x\C-^"'
"#
        )),
        "fish" => Some(format!(
            r#"# Swarm command guards (swarmctl guard init fish)
function __swarm_guard_execute
  set -l line (commandline)
  if string length -q -- (string trim -- "$line")
    set -l out ({exe} guard check --cwd $PWD -- "$line" 2>&1)
    set -l rc $status
    if test $rc -eq 3
      echo
      printf '%s\n' $out
      commandline -f repaint
      return
    else if test $rc -eq 2
      echo
      read -l -n 1 -P "$out  Run it anyway? [y/N] " k
      if not string match -qi y -- $k
        commandline -f repaint
        return
      end
    end
  end
  commandline -f execute
end
bind \r __swarm_guard_execute
bind \n __swarm_guard_execute
"#
        )),
        _ => None,
    }
}
