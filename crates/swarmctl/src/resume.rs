//! Resume rules: which coding agents come back after a reboot, and with which flags.
//!
//! When an agent reports to Swarm (`swarmctl agent-hook`), the hook works out the command that
//! resumes that very conversation (`claude --resume <id>` and the flags that shape the session)
//! and stores it as the session's command to run again after a reboot. The daemon runs it when
//! it recreates the session (`swarmctl daemon restore on`).
//!
//! The agent's report is not trusted on its own: the command comes from the agent's real
//! command line, filtered through the rule, and only when the agent runs straight under the
//! session's shell.

use std::collections::BTreeMap;

/// How a flag is treated when the agent is resumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    /// Kept, with no value.
    Keep,
    /// Kept with its value (`--model opus`, `--model=opus`).
    KeepValue,
    /// Kept with every value up to the next flag (`--add-dir a b`).
    KeepValues,
    /// Dropped (it picks a session or starts a task: the resume command does that).
    Drop,
    /// Dropped with its value.
    DropValue,
    /// Dropped with a value if one follows (`--resume [id]`).
    DropOptionalValue,
    /// The agent isn't resumed at all (`--print`: it wasn't a conversation).
    Refuse,
}

pub struct Rule {
    pub agent: &'static str,
    /// The resume command; `{id}` is the conversation's id.
    pub command: &'static [&'static str],
    pub flags: &'static [(&'static str, Flag)],
}

use Flag::*;

pub const RULES: &[Rule] = &[
    Rule {
        agent: "claude",
        command: &["claude", "--resume", "{id}"],
        flags: &[
            ("--model", KeepValue),
            ("--fallback-model", KeepValue),
            ("--permission-mode", KeepValue),
            ("--dangerously-skip-permissions", Keep),
            ("--allow-dangerously-skip-permissions", Keep),
            ("--allowedTools", KeepValues),
            ("--allowed-tools", KeepValues),
            ("--disallowedTools", KeepValues),
            ("--disallowed-tools", KeepValues),
            ("--add-dir", KeepValues),
            ("--mcp-config", KeepValues),
            ("--strict-mcp-config", Keep),
            ("--append-system-prompt", KeepValue),
            ("--system-prompt", KeepValue),
            ("--settings", KeepValue),
            ("--setting-sources", KeepValue),
            ("--agents", KeepValue),
            ("--agent", KeepValue),
            ("--plugin-dir", KeepValues),
            ("--ide", Keep),
            ("--verbose", Keep),
            ("--debug", Keep),
            ("--continue", Drop),
            ("-c", Drop),
            ("--fork-session", Drop),
            ("--resume", DropOptionalValue),
            ("-r", DropOptionalValue),
            ("--session-id", DropValue),
            ("--print", Refuse),
            ("-p", Refuse),
        ],
    },
    Rule {
        agent: "codex",
        command: &["codex", "resume", "{id}"],
        flags: &[
            ("--model", KeepValue),
            ("-m", KeepValue),
            ("--profile", KeepValue),
            ("-p", KeepValue),
            ("--sandbox", KeepValue),
            ("-s", KeepValue),
            ("--ask-for-approval", KeepValue),
            ("-a", KeepValue),
            ("--full-auto", Keep),
            ("--dangerously-bypass-approvals-and-sandbox", Keep),
            ("--yolo", Keep),
            ("--search", Keep),
            ("--cd", KeepValue),
            ("-C", KeepValue),
            ("--add-dir", KeepValue),
            ("--config", KeepValue),
            ("-c", KeepValue),
            ("--oss", Keep),
            ("resume", Drop),
            ("--last", Drop),
        ],
    },
    // A coming version says itself how to resume it, which counts more. Pi does already.
    Rule {
        agent: "opencode",
        command: &["opencode", "--session", "{id}"],
        flags: &[
            ("--model", KeepValue),
            ("-m", KeepValue),
            ("--agent", KeepValue),
            ("--auto", Keep),
            ("--mini", Keep),
            ("--pure", Keep),
            ("--print-logs", Keep),
            ("--log-level", KeepValue),
            ("--port", KeepValue),
            ("--hostname", KeepValue),
            ("--mdns", Keep),
            ("--mdns-domain", KeepValue),
            ("--prompt", DropValue),
            ("--session", DropValue),
            ("-s", DropValue),
            ("--continue", Drop),
            ("-c", Drop),
            ("--fork", Drop),
        ],
    },
];

/// What the user's settings say about resuming (`swarm.set("resume.…", …)` in init.lua).
#[derive(Clone, Debug, Default)]
pub struct Trust {
    /// `resume.defaults = false`: no built-in rule applies.
    pub no_defaults: bool,
    /// `resume.trust.<agent> = false/true`.
    pub agents: BTreeMap<String, bool>,
    /// `resume.trust.<agent>.dir`: only in these folders (and below).
    pub dirs: BTreeMap<String, Vec<String>>,
}

impl Trust {
    pub fn from_settings(settings: &BTreeMap<String, serde_json::Value>) -> Trust {
        let mut t = Trust { no_defaults: settings.get("resume.defaults").and_then(|v| v.as_bool()) == Some(false), ..Trust::default() };
        for (k, v) in settings {
            let Some(rest) = k.strip_prefix("resume.trust.") else { continue };
            match rest.split_once('.') {
                None => {
                    if let Some(b) = v.as_bool() {
                        t.agents.insert(rest.to_string(), b);
                    }
                }
                Some((agent, "dir")) => {
                    let dirs = match v {
                        serde_json::Value::String(s) => vec![s.clone()],
                        serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                        _ => continue,
                    };
                    t.dirs.insert(agent.to_string(), dirs);
                }
                Some(_) => {}
            }
        }
        t
    }

    /// Whether `agent` (or another program, by its name) may be resumed in `cwd`.
    pub fn allows(&self, agent: &str, cwd: Option<&str>, home: &str) -> bool {
        let on = self.agents.get(agent).copied().unwrap_or(!self.no_defaults);
        if !on {
            return false;
        }
        match self.dirs.get(agent) {
            None => true,
            Some(dirs) => {
                let Some(cwd) = cwd else { return false };
                dirs.iter().any(|d| {
                    let d = if d == "~" {
                        home.to_string()
                    } else if let Some(rest) = d.strip_prefix("~/") {
                        format!("{home}/{rest}")
                    } else {
                        d.clone()
                    };
                    under(&d, cwd)
                })
            }
        }
    }
}

/// Whether folder `cwd` is `dir` or in it, as written or with symlinks followed
/// (`/tmp` is `/private/tmp` on macOS).
pub fn under(dir: &str, cwd: &str) -> bool {
    let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    std::path::Path::new(cwd).starts_with(dir) || real(cwd).starts_with(real(dir))
}

/// The resume command for `agent`'s conversation `id`, from the agent's own command line
/// (`argv`, program first), or `None` when it shouldn't come back.
pub fn command(agent: &str, argv: &[String], id: &str, cwd: Option<&str>, trust: &Trust, home: &str) -> Option<String> {
    let rule = RULES.iter().find(|r| r.agent == agent)?;
    if !trust.allows(agent, cwd, home) || !valid_id(id) {
        return None;
    }
    let args = program_args(agent, argv)?;
    let mut kept: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if !a.starts_with('-') {
            // A prompt, or a subcommand such as Codex's own `resume`.
            continue;
        }
        if a == "--" {
            break;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v)),
            _ => (a.as_str(), None),
        };
        let Some((_, how)) = rule.flags.iter().find(|(f, _)| *f == name) else {
            // A flag the rule doesn't know might change what the session is: don't guess.
            return None;
        };
        let takes_value = |i: usize| args.get(i).is_some_and(|v| !v.starts_with('-'));
        match how {
            Keep => kept.push(name.to_string()),
            KeepValue => {
                kept.push(name.to_string());
                match inline {
                    Some(v) => kept.push(v.to_string()),
                    None if takes_value(i) => {
                        kept.push(args[i].clone());
                        i += 1;
                    }
                    None => return None,
                }
            }
            KeepValues => {
                kept.push(name.to_string());
                if let Some(v) = inline {
                    kept.push(v.to_string());
                }
                while takes_value(i) {
                    kept.push(args[i].clone());
                    i += 1;
                }
            }
            Drop => {}
            DropValue => {
                if inline.is_none() && takes_value(i) {
                    i += 1;
                }
            }
            DropOptionalValue => {
                if inline.is_none() && takes_value(i) {
                    i += 1;
                }
            }
            Refuse => return None,
        }
    }
    let mut words: Vec<String> = rule.command.iter().map(|w| w.replace("{id}", id)).collect();
    words.extend(kept);
    let line = words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
    swarm_proto::check_restart_command(&line).ok()?;
    Some(line)
}

/// The agent's arguments when `argv` is the agent itself (`claude …`, `/opt/homebrew/bin/claude
/// …`, or `node …/claude …` as npm installs it).
pub fn program_args<'a>(agent: &str, argv: &'a [String]) -> Option<&'a [String]> {
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let first = base(argv.first()?);
    if first == agent {
        return Some(&argv[1..]);
    }
    if first == "node" || first == "bun" || first == "deno" {
        let script = argv.get(1)?;
        let b = base(script);
        let matches = b == agent || b == format!("{agent}.js") || (agent == "claude" && script.contains("claude-code") && b == "cli.js");
        if matches {
            return Some(&argv[2..]);
        }
    }
    None
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Single-quotes a word for the shell when it needs it.
pub fn quote(w: &str) -> String {
    if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:,@%+".contains(&b)) {
        return w.to_string();
    }
    format!("'{}'", w.replace('\'', "'\\''"))
}

/// Shells: an agent straight under one is the user's own; under anything else (a sandbox, a
/// wrapper) resuming the agent alone would leave that out.
pub fn is_shell(name: &str) -> bool {
    let b = name.rsplit('/').next().unwrap_or(name).trim_start_matches('-');
    matches!(b, "zsh" | "bash" | "sh" | "fish" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "xonsh" | "elvish")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    const ID: &str = "015d3962-aaaa-bbbb-cccc-000000000000";

    #[test]
    fn claude_keeps_the_flags_that_shape_the_session() {
        let t = Trust::default();
        let c = command("claude", &argv("claude --dangerously-skip-permissions --model opus -c fix-the-tests"), ID, None, &t, "/h");
        assert_eq!(c.unwrap(), format!("claude --resume {ID} --dangerously-skip-permissions --model opus"));
        let c = command("claude", &argv("node /opt/homebrew/bin/claude --model=sonnet --add-dir a b"), ID, None, &t, "/h");
        assert_eq!(c.unwrap(), format!("claude --resume {ID} --model sonnet --add-dir a b"));
        let c = command("claude", &argv("claude --resume old-id --permission-mode plan"), ID, None, &t, "/h");
        assert_eq!(c.unwrap(), format!("claude --resume {ID} --permission-mode plan"));
    }

    #[test]
    fn some_sessions_dont_come_back() {
        let t = Trust::default();
        assert!(command("claude", &argv("claude --print hi"), ID, None, &t, "/h").is_none());
        assert!(command("claude", &argv("claude --unknown-flag"), ID, None, &t, "/h").is_none());
        assert!(command("claude", &argv("sandbox-exec claude"), ID, None, &t, "/h").is_none());
        assert!(command("claude", &argv("claude"), "x; rm -rf /", None, &t, "/h").is_none());
        assert!(command("aider", &argv("aider"), ID, None, &t, "/h").is_none());
    }

    #[test]
    fn opencode_resumes_its_session_without_the_task() {
        let t = Trust::default();
        let c = command("opencode", &argv("opencode -m a/b --prompt=fix --session old"), "ses_1", None, &t, "/h");
        assert_eq!(c.unwrap(), "opencode --session ses_1 -m a/b");
        assert!(command("opencode", &argv("opencode --unknown"), "ses_1", None, &t, "/h").is_none());
    }

    #[test]
    fn codex_resumes_by_its_subcommand() {
        let t = Trust::default();
        let c = command("codex", &argv("codex --yolo -m gpt-5"), "abc", None, &t, "/h");
        assert_eq!(c.unwrap(), "codex resume abc --yolo -m gpt-5");
    }

    #[test]
    fn settings_limit_it() {
        let mut s = BTreeMap::new();
        s.insert("resume.trust.claude.dir".to_string(), serde_json::json!("~/code"));
        s.insert("resume.trust.codex".to_string(), serde_json::json!(false));
        let t = Trust::from_settings(&s);
        assert!(command("claude", &argv("claude"), ID, Some("/h/code/app"), &t, "/h").is_some());
        assert!(command("claude", &argv("claude"), ID, Some("/h/codex"), &t, "/h").is_none());
        assert!(command("claude", &argv("claude"), ID, None, &t, "/h").is_none());
        assert!(command("codex", &argv("codex"), "abc", None, &t, "/h").is_none());
        let mut s = BTreeMap::new();
        s.insert("resume.defaults".to_string(), serde_json::json!(false));
        s.insert("resume.trust.codex".to_string(), serde_json::json!(true));
        let t = Trust::from_settings(&s);
        assert!(command("claude", &argv("claude"), ID, None, &t, "/h").is_none());
        assert!(command("codex", &argv("codex"), "abc", None, &t, "/h").is_some());
    }

    #[test]
    fn a_tilde_is_home_only_on_its_own_or_before_a_slash() {
        let mut s = BTreeMap::new();
        s.insert("resume.trust.claude.dir".to_string(), serde_json::json!(["~", "~other/x"]));
        let t = Trust::from_settings(&s);
        assert!(command("claude", &argv("claude"), ID, Some("/h/anything"), &t, "/h").is_some());
        // `~other` is someone else's home, not `/hother`.
        let mut s = BTreeMap::new();
        s.insert("resume.trust.claude.dir".to_string(), serde_json::json!("~other/x"));
        let t = Trust::from_settings(&s);
        assert!(command("claude", &argv("claude"), ID, Some("/hother/x"), &t, "/h").is_none());
    }

    #[test]
    fn a_value_with_spaces_stays_one_word() {
        let t = Trust::default();
        let argv: Vec<String> = ["claude", "--append-system-prompt", "be brief", "--model", "opus"].map(String::from).to_vec();
        let c = command("claude", &argv, ID, None, &t, "/h").unwrap();
        assert_eq!(c, format!("claude --resume {ID} --append-system-prompt 'be brief' --model opus"));
    }

    #[test]
    fn words_are_quoted() {
        assert_eq!(quote("opus"), "opus");
        assert_eq!(quote("be brief"), "'be brief'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert!(is_shell("-zsh"));
        assert!(!is_shell("sandbox-exec"));
    }
}
