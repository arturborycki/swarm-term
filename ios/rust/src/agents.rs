//! Coding agents: which sessions are one, and what can be done with it and its work.
//!
//! What agents are called and which keys approve their prompts is also in `swarmctl`
//! (`watch.rs`, `lua/extras.rs`); the two have to agree.

use std::time::Duration;

use swarm_client::swarm_proto::{CreateOpts, ProgramStatus, SessionInfo, Size, StatusState};

use crate::diff::{self, DiffFile};
use crate::{Connection, ProgramState, SwarmError};

/// Coding agents by the app name they report.
const AGENTS: &[(&str, &str)] = &[
    ("claude-code", "claude"),
    ("claude", "claude"),
    ("codex", "codex"),
    ("opencode", "opencode"),
    ("pi", "pi"),
    ("gemini-cli", "gemini"),
    ("gemini", "gemini"),
    ("cursor-agent", "cursor-agent"),
    ("copilot", "copilot"),
    ("amp", "amp"),
    ("aider", "aider"),
    ("goose", "goose"),
];

/// The keys that approve a permission prompt, where that's known.
const APPROVE: &[(&str, &[u8])] = &[("claude", b"\r"), ("codex", b"y"), ("opencode", b"\r")];
/// The option an agent takes its task with, where it isn't the first argument.
const TASK_OPTION: &[(&str, &str)] = &[("opencode", "--prompt=")];
const STOP: &[u8] = b"\x1b";

const FIND_CTL: &str = include_str!("find-ctl.sh");
const WORK: &str = include_str!("work.sh");
const QUICK: Duration = Duration::from_secs(20);
/// A merge may run hooks, and a teardown anything.
const SLOW: Duration = Duration::from_secs(180);
const MAX_DIFF: usize = 4 * 1024 * 1024;
const MAX_TASK: usize = 1000;

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    /// `claude`, `codex`, …
    pub name: String,
    pub state: ProgramState,
    /// What it was asked to do, if Swarm started it.
    pub task: Option<String>,
    /// It works in a git worktree of its own, on `branch`, to go back into `base`.
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub base: Option<String>,
    /// It waits for a permission, and the keys that give it are known.
    pub can_approve: bool,
    /// When its state last changed.
    pub since_ms: u64,
}

fn agent_name(app: &str) -> Option<&'static str> {
    AGENTS.iter().find(|(a, _)| *a == app).map(|(_, name)| *name)
}

fn meta(info: &SessionInfo, key: &str) -> Option<String> {
    info.ui.get(key).filter(|v| !v.is_empty()).cloned()
}

/// The agent in a session, if one reports there or Swarm started one there.
pub fn agent(info: &SessionInfo, status: Option<&ProgramStatus>) -> Option<Agent> {
    let started_as = meta(info, "agent");
    let head = status.and_then(|s| s.headline().map(|r| (r, s.app_of(r))));
    // An agent Swarm doesn't know by its app name is taken at the word of who started it.
    let named = head.and_then(|(_, app)| app.and_then(agent_name).map(str::to_string));
    let named = named.or_else(|| head.and(started_as.clone().filter(|s| agent_name(s).is_none())));
    let (name, state, since_ms) = match (named, head) {
        (Some(name), Some((r, _))) => (name, r.state.into(), r.updated_ms),
        _ => (started_as?, ProgramState::Idle, info.created_ms),
    };
    let permission = head.is_some_and(|(r, _)| r.state == StatusState::Blocked && r.kind.is_some_and(|k| k.as_str() == "permission"));
    Some(Agent {
        can_approve: info.is_running() && permission && state == ProgramState::Blocked && keys(&name).is_some(),
        name,
        state,
        task: meta(info, "agent.task").map(|t| diff::visible(&t)),
        worktree: meta(info, "agent.worktree"),
        branch: meta(info, "agent.branch"),
        base: meta(info, "agent.base"),
        since_ms,
    })
}

fn keys(agent: &str) -> Option<&'static [u8]> {
    APPROVE.iter().find(|(a, _)| *a == agent).map(|(_, k)| *k)
}

/// What a session shows and says at one moment: what the user decides on.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// The screen's rows, without the empty ones at the end.
    pub rows: Vec<String>,
    pub cols: u16,
    pub state: Option<ProgramState>,
    pub message: Option<String>,
    pub since_ms: u64,
}

/// An agent to start.
#[derive(uniffi::Record, Clone, Debug)]
pub struct NewAgent {
    /// A folder in the repository.
    pub folder: String,
    pub agent: String,
    pub task: String,
    /// For its session, worktree and branch. Made from the task without one.
    pub name: Option<String>,
    /// A git worktree of its own, or the folder itself.
    pub worktree: bool,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub path: String,
    pub branch: String,
}

/// What changed in an agent's worktree since its base, or in a folder since its last commit.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    pub folder: String,
    pub branch: String,
    /// What it's compared with; `None`: the last commit.
    pub base: Option<String>,
    /// The commit these are the changes of. Merging names it, so nothing unseen is merged.
    pub head: String,
    pub commits: u32,
    /// Files with changes that aren't in a commit.
    pub uncommitted: u32,
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    /// It's an agent's worktree, which can be merged or discarded.
    pub can_finish: bool,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    pub files: Vec<DiffFile>,
    /// It was too big to show whole.
    pub cut: bool,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    pub commits: u32,
    pub into: String,
    /// What of the agent's is still there, and why.
    pub left: Option<String>,
}

fn failed(reason: impl Into<String>) -> SwarmError {
    SwarmError::Failed { reason: reason.into() }
}

/// `key value` lines.
fn value<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).unwrap_or_default()
}

fn number(text: &str) -> u32 {
    text.trim().parse().unwrap_or(0)
}

/// A short name for a task: its first telling words.
pub fn name_for(task: &str) -> String {
    const SMALL: &[&str] = &[
        "a", "an", "the", "to", "and", "or", "of", "for", "in", "on", "at", "with", "from", "by", "is", "are", "it", "its", "this", "that",
        "please", "can", "you", "so",
    ];
    let (mut words, mut length) = (Vec::new(), 0);
    let lower = task.to_lowercase();
    for w in lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty() && !SMALL.contains(w)) {
        length += w.len() + 1;
        if words.len() == 4 || (length > 28 && !words.is_empty()) {
            break;
        }
        words.push(&w[..w.len().min(24)]);
    }
    if words.is_empty() { "agent".into() } else { words.join("-") }
}

fn plain_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(['-', '.']) && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The line that starts an agent on a task, for the user's own shell. It's one line: `printf`
/// puts the task's other line ends back.
fn command_line(agent: &str, task: &str) -> String {
    let task = typed(task);
    if task.is_empty() {
        return agent.into();
    }
    let option = TASK_OPTION.iter().find(|(a, _)| *a == agent).map_or("", |(_, option)| option);
    if !task.contains('\n') {
        return format!("{agent} {option}{}", crate::ssh::quoted(&task));
    }
    let escaped = task.replace('\\', "\\\\").replace('\n', "\\n");
    format!("{agent} {option}\"$(printf %b {})\"", crate::ssh::quoted(&escaped))
}

/// Text the user wrote, as it may be typed: line ends and tabs, and no other control characters.
fn typed(text: &str) -> String {
    text.trim_end().chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

#[uniffi::export(async_runtime = "tokio")]
impl Connection {
    /// What session `id` shows now. Doesn't attach, so nothing is resized.
    pub async fn look(&self, id: String) -> Result<Look, SwarmError> {
        let (screen, statuses) = tokio::try_join!(self.link.client.screen(&id), self.link.client.status())?;
        let status = statuses.into_iter().find(|(s, _)| *s == id).map(|(_, s)| s);
        let head = status.as_ref().and_then(ProgramStatus::headline);
        let mut rows: Vec<String> = screen.rows.iter().map(|r| diff::visible(r)).collect();
        while rows.last().is_some_and(|r| r.trim().is_empty()) {
            rows.pop();
        }
        Ok(Look {
            rows,
            cols: screen.size.cols,
            state: head.map(|r| r.state.into()),
            message: head.and_then(|r| r.msg.clone()),
            since_ms: head.map_or(0, |r| r.updated_ms),
        })
    }

    /// Approves the prompt the user saw as `seen`, unless the session shows something else by now.
    pub async fn approve(&self, id: String, seen: Look) -> Result<(), SwarmError> {
        let (info, status) = self.find(&id).await?;
        let agent = agent(&info, status.as_ref()).filter(|a| a.can_approve).ok_or_else(|| failed("it isn't waiting for a permission any more"))?;
        let keys = keys(&agent.name).ok_or_else(|| failed("which key approves isn't known for this agent"))?;
        if self.look(id.clone()).await? != seen {
            return Err(failed("the prompt changed: look again before approving"));
        }
        Ok(self.link.client.write(&id, keys.to_vec()).await?)
    }

    /// Interrupts the agent, as Esc does.
    pub async fn stop_agent(&self, id: String) -> Result<(), SwarmError> {
        Ok(self.link.client.write(&id, STOP.to_vec()).await?)
    }

    /// Types `text` into a session and presses Return.
    pub async fn reply(&self, id: String, text: String) -> Result<(), SwarmError> {
        let mut text = typed(&text);
        if text.contains('\n') {
            // As a paste, so that the first line isn't sent on its own.
            text = format!("\x1b[200~{text}\x1b[201~");
        }
        self.link.client.write(&id, text.into_bytes()).await?;
        // Programs take a Return that comes with the text for a part of it.
        tokio::time::sleep(Duration::from_millis(150)).await;
        Ok(self.link.client.write(&id, b"\r".to_vec()).await?)
    }

    /// Sends keys to a session without attaching, such as an arrow or a number for a menu.
    pub async fn press(&self, id: String, keys: Vec<u8>) -> Result<(), SwarmError> {
        Ok(self.link.client.write(&id, keys).await?)
    }

    /// Git repositories on the host to start agents in: those of its sessions, then those near the
    /// top of the home folder.
    pub async fn repositories(&self) -> Result<Vec<Repository>, SwarmError> {
        let sessions = self.link.client.list().await?;
        let mut folders: Vec<String> = Vec::new();
        for s in sessions.iter().rev() {
            for f in [meta(s, "agent.repo"), s.cwd.clone()].into_iter().flatten() {
                if !folders.contains(&f) && folders.len() < 40 {
                    folders.push(f);
                }
            }
        }
        let mut args = vec!["repos"];
        args.extend(folders.iter().map(String::as_str));
        let found = self.link.run(WORK, &args, None, 64 * 1024, QUICK).await?.text();
        Ok(found
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(path, branch)| Repository { path: path.into(), branch: branch.into() })
            .collect())
    }

    /// The coding agents the user's own shell finds on the host. Empty when it doesn't say.
    pub async fn installed_agents(&self) -> Result<Vec<String>, SwarmError> {
        let mut names: Vec<&str> = AGENTS.iter().map(|(_, n)| *n).collect();
        names.dedup();
        // Works in sh, zsh, bash and fish. An interactive shell, since many set PATH only there.
        let ask: Vec<String> = names.iter().map(|n| format!("command -v {n} >/dev/null && echo swarm-agent:{n}")).collect();
        let script = r#"exec "${SHELL:-/bin/sh}" -lic "$1" 2>/dev/null </dev/null"#;
        let ask = ask.join("; ") + "; true";
        let said = self.link.run(script, &[&ask], None, 64 * 1024, Duration::from_secs(10)).await?.text();
        Ok(names.into_iter().filter(|n| said.lines().any(|l| l.trim().ends_with(&format!("swarm-agent:{n}")))).map(String::from).collect())
    }

    /// Starts an agent in a new session, and returns the session's id.
    pub async fn start_agent(&self, new: NewAgent) -> Result<String, SwarmError> {
        if !plain_name(&new.agent) {
            return Err(failed("an agent's name has only letters, digits, - _ and ."));
        }
        let given = new.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
        if given.is_some_and(|n| !plain_name(n)) {
            return Err(failed("a name has only letters, digits, - _ and ."));
        }
        // A `swarmctl` with Lua knows the user's own settings for worktrees and agents.
        let mut args = vec![new.folder.as_str(), "--agent", &new.agent, "--cwd", &new.folder];
        if let Some(name) = given {
            args.extend(["--name", name]);
        }
        if !new.worktree {
            args.push("--here");
        }
        let task = typed(&new.task);
        args.extend(["--", &task]);
        let script = format!(
            "{FIND_CTL}ctl agent --help >/dev/null 2>&1 || {{ echo none; exit 0; }}\n\
             cd -- \"$1\" || exit 1\nshift\nctl --json agent \"$@\" </dev/null"
        );
        if !task.is_empty() {
            let said = self.link.run(&script, &args, None, 64 * 1024, SLOW).await?.text();
            if said.trim() != "none" {
                let made: serde_json::Value = serde_json::from_str(said.trim()).map_err(|e| failed(format!("swarmctl's answer: {e}")))?;
                return made["session"].as_str().map(String::from).ok_or_else(|| failed("swarmctl didn't say which session it made"));
            }
        }

        let made_name = name_for(&task);
        let mut opts = CreateOpts {
            size: Size { cols: 120, rows: 32 },
            name: Some(given.unwrap_or(&made_name).into()),
            cwd: Some(new.folder.clone()),
            ..Default::default()
        };
        let mut set = |k: &str, v: &str| {
            if !v.is_empty() {
                opts.ui.insert(k.into(), v.into());
            }
        };
        set("agent", &new.agent);
        set("group", "agents");
        set("agent.task", &task.chars().take(MAX_TASK).collect::<String>());
        if new.worktree {
            let args = ["start", &new.folder, given.unwrap_or(&made_name), if given.is_some() { "given" } else { "made" }];
            let said = self.link.run(WORK, &args, None, 64 * 1024, SLOW).await?.text();
            for key in ["worktree", "branch", "repo", "base"] {
                set(&format!("agent.{key}"), value(&said, key));
            }
            opts.name = Some(value(&said, "name").into());
            opts.cwd = Some(value(&said, "worktree").into());
        }
        let made = self.link.client.create(opts).await?;
        let line = command_line(&new.agent, &task) + "\r";
        self.link.client.write(&made.id, line.into_bytes()).await?;
        Ok(made.id)
    }

    /// What changed in session `id`: an agent's work since it started, or what isn't committed in
    /// the session's folder.
    pub async fn changes(&self, id: String) -> Result<Changes, SwarmError> {
        let (info, _) = self.find(&id).await?;
        let place = self.place(&info).await?;
        let said = self.link.run(WORK, &["changes", &place.folder, &place.base], None, 64 * 1024, QUICK).await?.text();
        let tracked: Vec<u32> = value(&said, "tracked").split(' ').map(number).collect();
        Ok(Changes {
            folder: value(&said, "folder").into(),
            branch: value(&said, "branch").into(),
            base: Some(place.base).filter(|b| !b.is_empty()),
            head: value(&said, "head").into(),
            commits: number(value(&said, "commits")),
            uncommitted: number(value(&said, "uncommitted")),
            files: tracked.first().unwrap_or(&0) + number(value(&said, "untracked")),
            added: *tracked.get(1).unwrap_or(&0),
            removed: *tracked.get(2).unwrap_or(&0),
            can_finish: place.agent,
        })
    }

    /// The changes themselves, with files git doesn't know yet.
    pub async fn diff(&self, id: String) -> Result<Diff, SwarmError> {
        let (info, _) = self.find(&id).await?;
        let place = self.place(&info).await?;
        let ran = self.link.run(WORK, &["diff", &place.folder, &place.base], None, MAX_DIFF, Duration::from_secs(60)).await?;
        let (text, cut) = (ran.text(), ran.cut);
        let files = tokio::task::spawn_blocking(move || diff::parse(&text)).await.map_err(|e| failed(e.to_string()))?;
        Ok(Diff { files, cut })
    }

    /// Merges an agent's branch, at the commit `head` that was reviewed, into the one it started
    /// from, in the repository on the host. Then ends the session and takes its worktree away.
    /// Nothing is pushed, and a conflict leaves everything as it was.
    pub async fn merge(&self, id: String, head: String) -> Result<Merged, SwarmError> {
        let (info, status) = self.find(&id).await?;
        if let Some(a) = agent(&info, status.as_ref()).filter(|_| info.is_running()) {
            match a.state {
                ProgramState::Working => return Err(failed("the agent is still working")),
                ProgramState::Blocked => return Err(failed("the agent is still waiting for you")),
                _ => {}
            }
        }
        let place = self.place(&info).await?.finishable()?;
        if meta(&info, "agent.check").is_some() {
            // Set by the Lua in swarmctl, which also keeps the check's result.
            if self.changes(id.clone()).await?.head != head {
                return Err(failed("there are new commits since you looked: review them first"));
            }
            let script = format!("{FIND_CTL}ctl --json do -e \"$2\" \"$1\" </dev/null");
            let lua = "local d, why = swarm.agent.merge(swarm.args[1]) if not d then error(why, 0) end return d";
            let said = self.link.run(&script, &[&id, lua], None, 64 * 1024, SLOW).await?.text();
            let done: serde_json::Value = serde_json::from_str(said.trim()).unwrap_or_default();
            return Ok(Merged {
                commits: done["merged"].as_u64().unwrap_or(0) as u32,
                into: place.base,
                left: done["left"].as_str().map(String::from),
            });
        }
        let args = ["merge", &place.folder, &place.repo, &place.branch, &place.base, &head];
        let said = self.link.run(WORK, &args, None, 64 * 1024, SLOW).await?.text();
        let left = self.finish(&info, &place, "finish").await;
        Ok(Merged { commits: number(value(&said, "commits")), into: place.base, left: left.err().map(|e| e.to_string()) })
    }

    /// Ends an agent and throws its work away: the worktree, what isn't committed, and the branch.
    pub async fn discard(&self, id: String) -> Result<(), SwarmError> {
        let (info, _) = self.find(&id).await?;
        let place = self.place(&info).await?.finishable()?;
        self.finish(&info, &place, "discard").await
    }
}

/// Where a session's work is.
struct Place {
    folder: String,
    /// Empty: compare with the last commit.
    base: String,
    branch: String,
    repo: String,
    /// It's the worktree Swarm made for an agent.
    agent: bool,
}

impl Place {
    fn finishable(self) -> Result<Place, SwarmError> {
        match &self {
            p if !p.agent => Err(failed("this session has no worktree of its own")),
            p if p.repo.is_empty() || p.base.is_empty() => Err(failed("the branch it started from isn't known")),
            p if p.branch.is_empty() => Err(failed("its branch isn't known")),
            _ => Ok(self),
        }
    }
}

impl Connection {
    async fn find(&self, id: &str) -> Result<(SessionInfo, Option<ProgramStatus>), SwarmError> {
        let (infos, statuses) = tokio::try_join!(self.link.client.list(), self.link.client.status())?;
        let info = infos.into_iter().find(|i| i.id == id).ok_or_else(|| failed("the session is gone"))?;
        Ok((info, statuses.into_iter().find(|(s, _)| s == id).map(|(_, s)| s)))
    }

    async fn place(&self, info: &SessionInfo) -> Result<Place, SwarmError> {
        let get = |k: &str| meta(info, k).unwrap_or_default();
        let Some(folder) = meta(info, "agent.worktree") else {
            let folder = info.cwd.clone().ok_or_else(|| failed("the session's folder isn't known"))?;
            return Ok(Place { folder, base: String::new(), branch: String::new(), repo: String::new(), agent: false });
        };
        let mut place = Place { folder, base: get("agent.base"), branch: get("agent.branch"), repo: get("agent.repo"), agent: true };
        if place.base.is_empty() || place.repo.is_empty() {
            // Made by an older swarmctl: the repository is the worktree's, the base what it's on.
            let said = self.link.run(WORK, &["where", &place.folder], None, 4096, QUICK).await?.text();
            for (have, key) in [(&mut place.repo, "repo"), (&mut place.base, "base")] {
                if have.is_empty() {
                    *have = value(&said, key).into();
                }
            }
        }
        Ok(place)
    }

    /// Ends the session, then removes its worktree: `finish` only if that loses nothing.
    async fn finish(&self, info: &SessionInfo, place: &Place, how: &str) -> Result<(), SwarmError> {
        self.link.client.remove(&info.id).await?;
        let get = |k: &str| meta(info, k).unwrap_or_default();
        let (teardown, port) = (get("agent.teardown"), get("agent.port"));
        let args = [how, &place.folder, &place.repo, &place.branch, &teardown, &port];
        self.link.run(WORK, &args, None, 4096, SLOW).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_make_names_and_command_lines() {
        assert_eq!(name_for("Please fix the failing lexer tests in src"), "fix-failing-lexer-tests");
        assert_eq!(name_for("Überprüfen! …"), "berpr-fen");
        assert_eq!(name_for(" "), "agent");
        assert_eq!(command_line("claude", "it's $HOME\u{1b}[A"), r"claude 'it'\''s $HOME[A'");
        assert_eq!(command_line("codex", "one\\n\ntwo\n"), r#"codex "$(printf %b 'one\\n\ntwo')""#);
        assert_eq!(command_line("codex", " \n"), "codex");
        assert_eq!(command_line("opencode", "fix it"), "opencode --prompt='fix it'");
        assert_eq!(command_line("opencode", "a\nb"), r#"opencode --prompt="$(printf %b 'a\nb')""#);
        assert!(plain_name("fix-1.b") && !plain_name("-x") && !plain_name("a b") && !plain_name("../x") && !plain_name("a;b"));
    }
}
