//! Coding agents report their state to Swarm.
//!
//! `swarmctl agents install` adds hooks to Claude Code (`~/.claude/settings.json`), a notify
//! program to Codex (`~/.codex/config.toml`), a plugin to OpenCode and an extension to Pi, which
//! run `swarmctl agent-hook`. That command turns the agent's event into a Program Status Protocol
//! report (OSC 7501) written to the session's terminal, so the session shows the agent working,
//! waiting for you or done, and keeps its reply, its token use and how to resume it. Outside a
//! Swarm session it does nothing, so the agents work as before in other terminals.
//!
//! Codex (since 0.163), Pi (since 1.1) and coming versions of OpenCode send OSC 7501 themselves.
//! Theirs is the better report then, and the hook leaves it alone (`reports_itself`).

use std::future::Future;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use swarm_proto::{ProgramStatus, SessionInfo, StatusState};

/// Marks the hooks this command manages, so installing twice changes nothing and uninstalling
/// removes only them.
const MARK: &str = "agent-hook";

/// Claude Code events and what each one means for the session.
const CLAUDE_EVENTS: &[(&str, bool)] = &[
    // (event, needs a tool matcher)
    ("UserPromptSubmit", false),
    ("PostToolUse", true),
    ("Notification", false),
    ("Stop", false),
    ("SessionEnd", false),
];

/// A report for the session's terminal.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub state: &'static str,
    pub kind: Option<&'static str>,
    pub app: &'static str,
    pub msg: Option<String>,
}

impl Report {
    /// The OSC 7501 sequence.
    pub fn sequence(&self) -> String {
        let mut body = format!("state={}", self.state);
        if let Some(kind) = self.kind {
            body.push_str(&format!(":kind={kind}"));
        }
        body.push_str(&format!(":app={}", self.app));
        if let Some(msg) = self.msg.as_deref().map(clean).filter(|m| !m.is_empty()) {
            body.push_str(&format!(":msg={}", base64(msg.as_bytes())));
        }
        format!("\x1b]7501;{body}\x1b\\")
    }
}

/// What a Claude Code hook event (its JSON on stdin) means, if anything.
pub fn claude_report(event: &Value) -> Option<Report> {
    let app = "claude-code";
    let message = event.get("message").and_then(Value::as_str).map(str::to_string);
    match event.get("hook_event_name").and_then(Value::as_str)? {
        "UserPromptSubmit" | "PostToolUse" => Some(Report { state: "working", kind: None, app, msg: None }),
        "Notification" => {
            let text = message.unwrap_or_default();
            let lower = text.to_lowercase();
            // Sent a while after Claude finished; the session already shows that.
            if lower.contains("waiting for your input") {
                return None;
            }
            let kind = if lower.contains("permission") { "permission" } else { "question" };
            Some(Report { state: "blocked", kind: Some(kind), app, msg: Some(text) })
        }
        "Stop" => Some(Report { state: "done", kind: None, app, msg: None }),
        "SessionEnd" => Some(Report { state: "clear", kind: None, app, msg: None }),
        _ => None,
    }
}

/// What a Codex notification (its JSON, the last argument) means, if anything.
pub fn codex_report(event: &Value) -> Option<Report> {
    match event.get("type").and_then(Value::as_str)? {
        "agent-turn-complete" => Some(Report {
            state: "done",
            kind: None,
            app: "codex",
            msg: event.get("last-assistant-message").and_then(Value::as_str).map(first_line),
        }),
        _ => None,
    }
}

/// What an event of Swarm's own OpenCode plugin (`opencode-plugin.js`) means, if anything.
pub fn opencode_report(event: &Value) -> Option<Report> {
    let text = |k: &str| event.get(k).and_then(Value::as_str).map(str::to_string);
    let report = |state, kind, msg| Some(Report { state, kind, app: "opencode", msg });
    match event.get("event").and_then(Value::as_str)? {
        "working" => report("working", None, None),
        "waiting" if text("kind").as_deref() == Some("permission") => report("blocked", Some("permission"), text("message")),
        "waiting" => report("blocked", Some("question"), text("message")),
        "done" => report("done", None, text("reply").map(|t| first_line(&t))),
        "error" => report("error", None, text("message")),
        "idle" | "exit" => report("clear", None, None),
        _ => None,
    }
}

/// Whether `status` has a report that the agent `app` made itself, rather than this hook for it.
fn reports_itself(app: &str, status: &ProgramStatus) -> bool {
    let root = status.records.iter().find(|r| r.id.is_empty() && r.app.as_deref() == Some(app));
    match app {
        // Of Codex, this hook only knows that a turn is done, with the reply as the message.
        "codex" => root.is_some_and(|r| r.state != StatusState::Done || r.msg.is_none()),
        // OpenCode has a record for each of its sessions, and says when it's idle.
        "opencode" => root.is_some_and(|r| r.state == StatusState::Idle) || status.records.iter().any(|r| !r.id.is_empty() && status.app_of(r) == Some(app)),
        _ => false,
    }
}

/// `swarmctl agent-setup <agent> <command>`: runs the command that prepares an agent's worktree
/// and returns its status. The session shows it as the agent working, or failed.
pub fn run_setup(agent: &str, command: &str) -> i32 {
    // The agent may be a path; an app name is a plain word.
    let app = agent.rsplit('/').next().unwrap_or(agent);
    let app: String = app.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).collect();
    let report = |state: &str, msg: &str| {
        let msg = if msg.is_empty() { String::new() } else { format!(":msg={}", base64(clean(msg).as_bytes())) };
        if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = tty.write_all(format!("\x1b]7501;state={state}:app={app}{msg}\x1b\\").as_bytes());
        }
    };
    report("working", &format!("setup: {command}"));
    let status = std::process::Command::new("/bin/sh").args(["-c", command]).status();
    let code = status.as_ref().map_or(127, |s| s.code().unwrap_or(1));
    if code == 0 {
        report("clear", "");
    } else {
        report("error", &format!("setup failed (exit {code}): {command}"));
    }
    code
}

/// `swarmctl agent-hook <agent> [json]`: reports the event to the session's terminal. Never
/// fails, so a problem here can't get in the agent's way.
pub fn run_hook(agent: &str, arg: Option<&str>) {
    let here = std::env::var("SWARM_SESSION_ID").ok();
    // One server of Codex's runs the turns of all its windows, and this with them.
    let shared = agent == "codex" && runs_in_codex_server();
    if here.is_none() && !shared {
        return;
    }
    let event: Option<Value> = match agent {
        "claude" | "opencode" | "pi" => {
            let mut input = String::new();
            if std::io::stdin().take(4 << 20).read_to_string(&mut input).is_err() {
                return;
            }
            serde_json::from_str(&input).ok()
        }
        "codex" => arg.and_then(|a| serde_json::from_str(a).ok()),
        _ => None,
    };
    let Some(event) = event else { return };
    if agent == "codex" && !is_codex_conversation(&event) {
        return;
    }
    let session = if shared { codex_session(&event) } else { here };
    let Some(session) = session else { return };
    // Before the report: whoever waits for "done" reads the reply next.
    remember_reply(agent, &event, &session);
    let report = match agent {
        "claude" => claude_report(&event),
        "codex" if !shared => codex_report(&event),
        "opencode" => opencode_report(&event),
        _ => None, // It says so itself.
    };
    if let Some(report) = report.filter(|r| agent == "claude" || !status_of(&session).is_some_and(|s| reports_itself(r.app, &s))) {
        if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = tty.write_all(report.sequence().as_bytes());
        }
    }
    if !shared {
        remember_resume(agent, &event, &session);
    }
    remember_usage(agent, &event, &session);
}

/// Runs `f` with a connection to the daemon, for a few seconds at most. Doesn't start one: a hook
/// may run outside Swarm.
fn with_daemon<T, F: Future<Output = Result<T>>>(f: impl FnOnce(swarm_client::Client) -> F) -> Option<T> {
    std::os::unix::net::UnixStream::connect(swarm_proto::paths::daemon_socket(&swarm_proto::paths::runtime_dir())).ok()?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let limit = std::time::Duration::from_secs(4);
    let all = async { f(swarm_client::Client::connect_local("swarmctl agent-hook").await?).await };
    rt.block_on(async { tokio::time::timeout(limit, all).await }).ok()?.ok()
}

fn status_of(session: &str) -> Option<ProgramStatus> {
    with_daemon(|client| async move { Ok(client.status().await?.into_iter().find(|(id, _)| id == session).map(|(_, s)| s)) })?
}

/// Whether Codex's background server started this, rather than the Codex in a session. What the
/// environment says is then about the session that happened to start the server.
fn runs_in_codex_server() -> bool {
    let mut pid = std::process::id();
    for _ in 0..6 {
        let Some((parent, argv)) = process_info(pid) else { return false };
        if is_codex_server(&argv) {
            return true;
        }
        pid = parent;
    }
    false
}

fn is_codex_server(argv: &[String]) -> bool {
    argv.first().is_some_and(|p| p.rsplit('/').next() == Some("codex")) && argv.iter().skip(1).any(|a| a == "app-server")
}

/// Whether the event is from a conversation with the user. Codex also has turns of its own, which
/// it keeps no record of (it has one write the conversation's title), and those of helper agents.
fn is_codex_conversation(event: &Value) -> bool {
    let Some((id, _, _)) = resume_info("codex", event) else { return true };
    // The record may still be on its way to the disk.
    for wait in [0, 100, 300, 600] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        if let Some(path) = codex_rollout(&id) {
            let mut first = String::new();
            let read = std::fs::File::open(path).and_then(|f| std::io::BufRead::read_line(&mut std::io::BufReader::new(f), &mut first));
            return read.is_err() || !is_helper_rollout(&first);
        }
    }
    false
}

/// Whether a conversation's record, by its first line, is that of a helper agent.
fn is_helper_rollout(first: &str) -> bool {
    serde_json::from_str::<Value>(first).is_ok_and(|v| v.pointer("/payload/source/subagent").is_some())
}

/// The session whose Codex has the event's conversation open: the one where it told the terminal
/// how to resume it (OSC 7577). It does so when the first turn has ended, so perhaps not just yet.
fn codex_session(event: &Value) -> Option<String> {
    let (id, cwd, _) = resume_info("codex", event)?;
    with_daemon(|client| async move {
        for _ in 0..20 {
            if let Some(s) = client.list().await?.iter().find(|s| codex_conversation(s).as_deref() == Some(&id)) {
                return Ok(Some(s.id.clone()));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        // Not every Codex says so. Where there's only one it could be, it's that one.
        let status = client.status().await?;
        let runs_codex = |s: &SessionInfo| status.iter().any(|(id, st)| *id == s.id && reports_itself("codex", st));
        let list = client.list().await?;
        let mut could = list.iter().filter(|s| s.is_running() && runs_codex(s) && codex_conversation(s).is_none() && s.cwd == cwd);
        Ok(match (could.next(), could.next()) {
            (Some(s), None) => Some(s.id.clone()),
            _ => None,
        })
    })?
}

/// The conversation that Codex in session `s` says it can resume.
fn codex_conversation(s: &SessionInfo) -> Option<String> {
    let record = swarm_proto::ResumeRecord::decode(s.ui.get(swarm_proto::META_RESUME)?)?;
    let program = record.argv.first()?.rsplit('/').next()?;
    (program == "codex" && record.argv.get(1).map(String::as_str) == Some("resume")).then(|| record.argv.get(2).cloned())?
}

/// What an agent used, from its own record of the conversation: the tokens in its context now,
/// the size of that where it says, and those it wrote and read in all.
#[derive(serde::Serialize, serde::Deserialize, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct Usage {
    pub model: Option<String>,
    pub context: u64,
    pub window: Option<u64>,
    pub output: u64,
    pub input: u64,
    pub cached: u64,
}

/// From a Claude Code transcript (JSON lines). A message takes several lines, each with the
/// message's usage so far: its last one counts.
pub fn claude_usage(transcript: impl std::io::BufRead) -> Option<Usage> {
    let mut messages: std::collections::HashMap<String, [u64; 3]> = Default::default();
    let mut u = Usage::default();
    for line in transcript.lines().map_while(Result::ok) {
        // Most lines are something else, and can be long.
        if !line.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let (Some(id), Some(usage)) = (v.pointer("/message/id").and_then(Value::as_str), v.pointer("/message/usage")) else { continue };
        if v["type"] != "assistant" {
            continue;
        }
        let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
        let (input, cached) = (n("input_tokens") + n("cache_creation_input_tokens"), n("cache_read_input_tokens"));
        messages.insert(id.to_string(), [input, cached, n("output_tokens")]);
        // A helper agent has a context of its own.
        if v["isSidechain"] != true && input + cached > 0 {
            u.context = input + cached + n("output_tokens");
            u.model = v.pointer("/message/model").and_then(Value::as_str).map(str::to_string);
        }
    }
    for [input, cached, output] in messages.values() {
        u.input += input;
        u.cached += cached;
        u.output += output;
    }
    (u.output > 0).then_some(u)
}

/// From a Codex session file (JSON lines), which counts as it goes.
pub fn codex_usage(rollout: impl std::io::BufRead) -> Option<Usage> {
    let mut last = None;
    for line in rollout.lines().map_while(Result::ok).filter(|l| l.contains("token_count")) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(info) = v.pointer("/payload/info").filter(|i| i.is_object()) {
            last = Some(info.clone());
        }
    }
    let info = last?;
    let n = |p: &str| info.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    let cached = n("/total_token_usage/cached_input_tokens");
    Some(Usage {
        model: None,
        context: n("/last_token_usage/total_tokens"),
        window: info.get("model_context_window").and_then(Value::as_u64),
        output: n("/total_token_usage/output_tokens"),
        input: n("/total_token_usage/input_tokens").saturating_sub(cached),
        cached,
    })
}

/// The file Codex keeps conversation `id` in: `<codex home>/sessions/<y>/<m>/<d>/rollout-…-<id>.jsonl`.
fn codex_rollout(id: &str) -> Option<std::path::PathBuf> {
    let home = std::env::var_os("CODEX_HOME").map(std::path::PathBuf::from).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".codex")))?;
    let newest_first = |dir: &Path| {
        let mut all: Vec<_> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        all.sort();
        all.reverse();
        all
    };
    let end = format!("-{id}.jsonl");
    let days = newest_first(&home.join("sessions")).into_iter().flat_map(|y| newest_first(&y)).flat_map(|m| newest_first(&m));
    days.take(60).flat_map(|d| newest_first(&d)).find(|f| f.file_name().is_some_and(|n| n.to_string_lossy().ends_with(&end)))
}

/// Session metadata: what the agent used as of its last turn, and that it has ended one.
const META_USAGE: &str = "agent.usage";
const META_TURNS: &str = "agent.turns";

/// When a turn ends, puts what the agent used so far in the session's metadata.
fn remember_usage(agent: &str, event: &Value, session: &str) {
    if !ends_turn(agent, event) {
        return;
    }
    let open = |p: &Path| std::fs::File::open(p).ok().map(std::io::BufReader::new);
    let usage = match agent {
        "claude" => event.get("transcript_path").and_then(Value::as_str).and_then(|p| claude_usage(open(Path::new(p))?)),
        "codex" => resume_info(agent, event).and_then(|(id, _, _)| codex_usage(open(&codex_rollout(&id)?)?)),
        _ => event.get("usage").and_then(|u| serde_json::from_value::<Usage>(u.clone()).ok()),
    };
    let mut ui = std::collections::BTreeMap::from([(META_TURNS.to_string(), "1".to_string())]);
    if let Some(text) = usage.and_then(|u| serde_json::to_string(&u).ok()) {
        ui.insert(META_USAGE.to_string(), text);
    }
    with_daemon(|client| async move { client.set_meta(session, swarm_proto::MetaUpdate { name: None, ui }).await });
}

/// Whether the event says that the agent's turn has ended.
fn ends_turn(agent: &str, event: &Value) -> bool {
    match agent {
        "claude" => event.get("hook_event_name").and_then(Value::as_str) == Some("Stop"),
        "codex" => event.get("type").and_then(Value::as_str) == Some("agent-turn-complete"),
        "opencode" | "pi" => event.get("event").and_then(Value::as_str) == Some("done"),
        _ => false,
    }
}

/// The agent's last reply, from its turn-ended event: Codex sends it along; Claude
/// Code's is the last assistant text in its transcript.
pub fn last_reply(agent: &str, event: &Value) -> Option<String> {
    match agent {
        "codex" => event.get("last-assistant-message").and_then(Value::as_str).map(str::to_string),
        "claude" => {
            if let Some(m) = event.get("last_assistant_message").and_then(Value::as_str) {
                return Some(m.to_string());
            }
            let path = event.get("transcript_path").and_then(Value::as_str)?;
            last_text_in_transcript(Path::new(path))
        }
        "opencode" | "pi" => event.get("reply").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

/// The last assistant text in a Claude Code transcript (JSON lines), reading its end only.
pub fn last_text_in_transcript(path: &Path) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let from = len.saturating_sub(1 << 20);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    f.take(1 << 20).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let content = v.pointer("/message/content")?;
        let parts: Vec<&str> = match content {
            Value::String(s) => vec![s.as_str()],
            Value::Array(items) => items.iter().filter(|i| i.get("type").and_then(Value::as_str) == Some("text")).filter_map(|i| i.get("text").and_then(Value::as_str)).collect(),
            _ => vec![],
        };
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

/// Saves what scripts read with `swarm.agent.last_reply`: `<runtime dir>/agent-<session>.json`.
fn remember_reply(agent: &str, event: &Value, session: &str) {
    if !ends_turn(agent, event) {
        return;
    }
    let Some(reply) = last_reply(agent, event) else { return };
    let (conversation, cwd) = resume_info(agent, event).map(|(id, cwd, _)| (Some(id), cwd)).unwrap_or((None, None));
    let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let info = serde_json::json!({ "agent": agent, "conversation": conversation, "cwd": cwd, "reply": reply, "at_ms": at_ms });
    let dir = swarm_proto::paths::runtime_dir();
    let path = dir.join(format!("agent-{session}.json"));
    let tmp = dir.join(format!(".agent-{session}.json.tmp"));
    if std::fs::write(&tmp, info.to_string()).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

/// What resuming the agent's conversation after a reboot takes, from its event: the
/// conversation's id, its folder, and whether the conversation has ended.
pub fn resume_info(agent: &str, event: &Value) -> Option<(String, Option<String>, bool)> {
    let s = |k: &str| event.get(k).and_then(Value::as_str).map(str::to_string);
    match agent {
        "claude" => {
            let ended = s("hook_event_name").as_deref() == Some("SessionEnd");
            Some((s("session_id")?, s("cwd"), ended))
        }
        "codex" => Some((s("thread-id").or_else(|| s("thread_id"))?, s("cwd"), false)),
        "opencode" => {
            let ended = s("event").as_deref() == Some("exit");
            // Which conversation it was doesn't matter once OpenCode is gone.
            Some((s("session_id").or_else(|| ended.then(String::new))?, s("cwd"), ended))
        }
        "pi" => Some((s("session_id")?, s("cwd"), false)),
        _ => None,
    }
}

/// Keeps the session's "run again after a reboot" command pointing at the agent's
/// conversation (see `resume.rs`), and clears it when the conversation ends. A command the
/// user set is left alone.
fn remember_resume(agent: &str, event: &Value, session: &str) {
    if !crate::resume::RULES.iter().any(|r| r.agent == agent) {
        return; // It tells the terminal itself.
    }
    let Some((id, cwd, ended)) = resume_info(agent, event) else { return };
    let marker = swarm_proto::paths::runtime_dir().join(format!("resume-{session}"));
    // `<conversation id>\n<command>` as last stored. Hooks run on every prompt and tool call:
    // once this conversation's command is stored, nothing more is looked up until it changes.
    let last = std::fs::read_to_string(&marker).unwrap_or_default();
    let (last_id, last_wanted) = last.split_once('\n').unwrap_or(("", ""));
    if !ended && last_id == id {
        return;
    }
    if ended && last_wanted.is_empty() {
        return;
    }
    let wanted = if ended {
        String::new()
    } else {
        let Some(argv) = agent_argv(agent) else { return };
        let home = std::env::var("HOME").unwrap_or_default();
        let trust = crate::resume::Trust::from_settings(&resume_settings());
        crate::resume::command(agent, &argv, &id, cwd.as_deref(), &trust, &home).unwrap_or_default()
    };
    let stored = with_daemon(|client| {
        let wanted = wanted.clone();
        async move {
            let list = client.list().await?;
            let Some(s) = list.iter().find(|s| s.id == session) else { return Ok(false) };
            let by = s.ui.get(META_RESTART_BY).map(String::as_str);
            let current = s.ui.get(swarm_proto::META_RESTART).map(String::as_str).unwrap_or("");
            if !current.is_empty() && by != Some(agent) {
                return Ok(true); // The user's own command.
            }
            let mut ui = std::collections::BTreeMap::new();
            ui.insert(META_RESTART_BY.to_string(), if wanted.is_empty() { String::new() } else { agent.to_string() });
            ui.insert(swarm_proto::META_RESTART.to_string(), wanted);
            client.set_meta(session, swarm_proto::MetaUpdate { name: None, ui }).await?;
            Ok(true)
        }
    });
    if stored == Some(true) {
        let _ = std::fs::write(&marker, format!("{id}\n{wanted}"));
    }
}

/// Session metadata: which agent set the session's restart command.
pub const META_RESTART_BY: &str = "restart.by";

/// The user's resume settings from init.lua (none without Lua).
pub(crate) fn resume_settings() -> std::collections::BTreeMap<String, Value> {
    #[cfg(feature = "lua")]
    {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return Default::default() };
        let Ok(lua) = crate::lua::Runtime::new(None, None, None) else { return Default::default() };
        let cfg = rt.block_on(lua.load_config(&crate::lua::config_path()));
        return cfg.settings.into_iter().filter(|(k, _)| k.starts_with("resume.")).collect();
    }
    #[allow(unreachable_code)]
    Default::default()
}

/// The agent's command line: the nearest ancestor of this hook that is the agent, if it runs
/// straight under a shell, or under the script npm installs to start it.
fn agent_argv(agent: &str) -> Option<Vec<String>> {
    let mut pid = std::process::id();
    for _ in 0..6 {
        let (ppid, _) = process_info(pid)?;
        let (grand, argv) = process_info(ppid)?;
        if crate::resume::program_args(agent, &argv).is_some() {
            let (above, parent_argv) = process_info(grand)?;
            let (_, parent_argv) = if crate::resume::program_args(agent, &parent_argv).is_some() { process_info(above)? } else { (above, parent_argv) };
            return crate::resume::is_shell(parent_argv.first()?).then_some(argv);
        }
        pid = ppid;
    }
    None
}

/// The process group in the foreground of `pid`'s terminal, by its leader.
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
pub fn foreground_of(pid: u32) -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        return stat.rsplit_once(')')?.1.split_whitespace().nth(5)?.parse().ok();
    }
    #[cfg(target_os = "macos")]
    return macos::info(pid).map(|i| i.e_tpgid).filter(|p| *p > 0);
    #[allow(unreachable_code)]
    None
}

#[cfg_attr(not(feature = "lua"), allow(dead_code))]
pub fn process_argv(pid: u32) -> Option<Vec<String>> {
    process_info(pid).map(|(_, argv)| argv)
}

/// A process's parent and command line.
fn process_info(pid: u32) -> Option<(u32, Vec<String>)> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = stat.rsplit_once(')')?.1;
        let ppid = after.split_whitespace().nth(1)?.parse().ok()?;
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        // NUL after each argument; an empty argument (`--append-system-prompt ""`) stays.
        let raw = raw.strip_suffix(&[0]).unwrap_or(&raw);
        if raw.is_empty() {
            return None; // A kernel thread, or a process that has exited.
        }
        let argv = raw.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        Some((ppid, argv))
    }
    #[cfg(target_os = "macos")]
    {
        Some((macos::parent(pid)?, macos::argv(pid)?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        // `ps` splits arguments on spaces: good enough for flags and their usual values.
        let out = std::process::Command::new("ps").args(["-o", "ppid=", "-o", "args=", "-p", &pid.to_string()]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.trim();
        let (ppid, args) = line.split_once(char::is_whitespace)?;
        Some((ppid.trim().parse().ok()?, args.split_whitespace().map(str::to_string).collect()))
    }
}

#[cfg(target_os = "macos")]
mod macos {
    /// The parent of `pid`.
    pub fn parent(pid: u32) -> Option<u32> {
        info(pid).map(|i| i.pbi_ppid)
    }

    /// The kernel's BSD info on `pid`.
    pub fn info(pid: u32) -> Option<libc::proc_bsdinfo> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let n = unsafe {
            libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size)
        };
        (n == size).then_some(info)
    }

    /// `pid`'s arguments as the kernel holds them (`KERN_PROCARGS2`), each one whole: unlike
    /// `ps`, a value with spaces stays one argument.
    pub fn argv(pid: u32) -> Option<Vec<String>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut size: libc::size_t = 0;
        let r = unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) };
        if r != 0 || size < 4 {
            return None;
        }
        let mut buf = vec![0u8; size];
        let r = unsafe {
            libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr() as *mut libc::c_void, &mut size, std::ptr::null_mut(), 0)
        };
        if r != 0 {
            return None;
        }
        buf.truncate(size);
        super::parse_procargs2(&buf)
    }
}

/// The arguments in a `KERN_PROCARGS2` buffer: `argc`, the executable's path, padding, then
/// `argc` NUL-terminated arguments.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    if argc <= 0 {
        return None;
    }
    let rest = &buf[4..];
    let path_end = rest.iter().position(|b| *b == 0)?;
    let args_start = path_end + rest[path_end..].iter().position(|b| *b != 0)?;
    let argv: Vec<String> =
        rest[args_start..].split(|b| *b == 0).take(argc as usize).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    (argv.len() == argc as usize).then_some(argv)
}

/// Where each agent keeps its configuration.
pub struct Paths {
    pub claude_dir: PathBuf,
    pub codex_dir: PathBuf,
    pub opencode_dir: PathBuf,
    pub pi_dir: PathBuf,
}

impl Paths {
    pub fn from_home() -> Result<Paths> {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME isn't set")?);
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        Ok(Paths {
            claude_dir: home.join(".claude"),
            codex_dir: home.join(".codex"),
            opencode_dir: config.unwrap_or_else(|| home.join(".config")).join("opencode"),
            pi_dir: home.join(".pi/agent"),
        })
    }
}

/// What `install`, `uninstall` or `status` found or did, one line per agent.
pub type Outcome = Vec<(&'static str, String)>;

/// The command an agent runs: this swarmctl, by its full path.
fn hook_command(exe: &Path, agent: &str) -> Vec<String> {
    vec![exe.display().to_string(), MARK.to_string(), agent.to_string()]
}

pub fn install(paths: &Paths, exe: &Path) -> Result<Outcome> {
    let mut out = vec![("Claude Code", install_claude(&paths.claude_dir, exe)?), ("Codex", install_codex(&paths.codex_dir, exe)?)];
    for a in add_ons(paths) {
        out.push((a.agent, a.install(exe)?));
    }
    Ok(out)
}

pub fn uninstall(paths: &Paths) -> Result<Outcome> {
    let mut out = vec![("Claude Code", uninstall_claude(&paths.claude_dir)?), ("Codex", uninstall_codex(&paths.codex_dir)?)];
    for a in add_ons(paths) {
        out.push((a.agent, a.uninstall()?));
    }
    Ok(out)
}

/// An agent that loads a file of Swarm's: the file is this command's alone.
struct AddOn {
    agent: &'static str,
    /// The agent's folder, there once it's been used.
    dir: PathBuf,
    path: PathBuf,
    text: &'static str,
}

fn add_ons(paths: &Paths) -> [AddOn; 2] {
    [
        AddOn { agent: "OpenCode", dir: paths.opencode_dir.clone(), path: paths.opencode_dir.join("plugins/swarm.js"), text: include_str!("opencode-plugin.js") },
        AddOn { agent: "Pi", dir: paths.pi_dir.clone(), path: paths.pi_dir.join("extensions/swarm.ts"), text: include_str!("pi-extension.ts") },
    ]
}

/// Before OpenCode first loads a plugin it installs what plugins need, and shows nothing for most of
/// a minute. Has it do that now, in the background, if it's still to do. Returns whether it is.
pub fn prepare_opencode(paths: &Paths) -> bool {
    let [opencode, _] = add_ons(paths);
    if !matches!(opencode.ours(), Ok(Some(true))) || has_plugin_packages(&opencode.dir) {
        return false;
    }
    if let Err(e) = opencode_command(&opencode.dir).spawn() {
        eprintln!("swarmctl: couldn't start opencode: {e}");
    }
    true
}

fn has_plugin_packages(dir: &Path) -> bool {
    // The lock file is written last.
    dir.join("node_modules/@opencode-ai/plugin").is_dir() && ["package-lock.json", "bun.lock"].iter().any(|f| dir.join(f).is_file())
}

/// `opencode debug config`, which loads the configuration, plugins included, and exits. It outlives
/// this process, and is stopped if it uses far more processor time than it should need.
fn opencode_command(dir: &Path) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    // The app and ssh start this without the PATH of the user's shell.
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let usual = [home.join(".opencode/bin"), home.join(".local/bin"), home.join(".bun/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders: Vec<PathBuf> = std::env::split_paths(&path).chain(usual).collect();
    let mut command = match folders.iter().map(|d| d.join("opencode")).find(|p| p.is_file()) {
        Some(found) => {
            let mut c = std::process::Command::new(found);
            c.args(["debug", "config"]);
            c
        }
        None => {
            let mut c = std::process::Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
            c.args(["-l", "-i", "-c", "opencode debug config"]);
            c
        }
    };
    if let Ok(path) = std::env::join_paths(&folders) {
        command.env("PATH", path);
    }
    command.env("OPENCODE_DISABLE_AUTOUPDATE", "1").env_remove("SWARM_SESSION_ID").current_dir(dir);
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    // SAFETY: both calls are async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            let limit = libc::rlimit { rlim_cur: 600, rlim_max: 600 };
            libc::setrlimit(libc::RLIMIT_CPU, &limit);
            Ok(())
        });
    }
    command
}

impl AddOn {
    /// Whether the file is there: `Some(false)` if it's someone else's.
    fn ours(&self) -> Result<Option<bool>> {
        if std::fs::symlink_metadata(&self.path).is_err() {
            return Ok(None);
        }
        Ok(Some(read_text(&self.path)?.contains(MARK)))
    }

    fn install(&self, exe: &Path) -> Result<String> {
        if !self.dir.is_dir() {
            return Ok("not installed, skipped".to_string());
        }
        if self.ours()? == Some(false) {
            return Ok(format!("{} is another file; not changed", self.path.display()));
        }
        // A JSON string is one in JavaScript too.
        let text = self.text.replace("\"@SWARMCTL@\"", &serde_json::to_string(&exe.display().to_string())?);
        if read_text(&self.path)? != text {
            std::fs::create_dir_all(self.path.parent().unwrap_or(&self.dir)).with_context(|| format!("create the folder of {}", self.path.display()))?;
            std::fs::write(&self.path, text).with_context(|| format!("write {}", self.path.display()))?;
        }
        Ok(format!("added {}", self.path.display()))
    }

    fn uninstall(&self) -> Result<String> {
        if self.ours()? != Some(true) {
            return Ok("nothing to remove".to_string());
        }
        std::fs::remove_file(&self.path).with_context(|| format!("remove {}", self.path.display()))?;
        Ok(format!("removed {}", self.path.display()))
    }

    fn status(&self) -> Result<String> {
        Ok(match self.ours()? {
            _ if !self.dir.is_dir() => "not installed",
            Some(true) => "reports to Swarm",
            _ => "doesn't report to Swarm yet",
        }
        .to_string())
    }
}

pub fn status(paths: &Paths) -> Result<Outcome> {
    let claude = if !paths.claude_dir.is_dir() {
        "not installed".to_string()
    } else if claude_has_hooks(&read_json(&paths.claude_dir.join("settings.json"))?) {
        "reports to Swarm".to_string()
    } else {
        "doesn't report to Swarm yet".to_string()
    };
    let codex = if !paths.codex_dir.is_dir() {
        "not installed".to_string()
    } else {
        match codex_notify(&read_text(&paths.codex_dir.join("config.toml"))?) {
            Some(line) if line.contains(MARK) => "reports to Swarm".to_string(),
            Some(_) => "has another notify program, so Swarm doesn't get its replies".to_string(),
            None => "doesn't report to Swarm yet".to_string(),
        }
    };
    let mut out = vec![("Claude Code", claude), ("Codex", codex)];
    for a in add_ons(paths) {
        out.push((a.agent, a.status()?));
    }
    Ok(out)
}

fn install_claude(dir: &Path, exe: &Path) -> Result<String> {
    if !dir.is_dir() {
        return Ok("not installed, skipped".to_string());
    }
    let path = dir.join("settings.json");
    let mut settings = read_json(&path)?;
    if claude_has_hooks(&settings) {
        remove_claude_hooks(&mut settings);
    }
    let command = shell_join(&hook_command(exe, "claude"));
    let root = settings.as_object_mut().context("~/.claude/settings.json isn't a JSON object")?;
    let hooks = root.entry("hooks").or_insert_with(|| Value::Object(Map::new()));
    let hooks = hooks.as_object_mut().context("\"hooks\" in ~/.claude/settings.json isn't an object")?;
    for (event, matcher) in CLAUDE_EVENTS {
        let list = hooks.entry(*event).or_insert_with(|| Value::Array(Vec::new()));
        let list = list.as_array_mut().with_context(|| format!("hooks.{event} isn't a list"))?;
        let mut entry = json!({ "hooks": [{ "type": "command", "command": command }] });
        if *matcher {
            entry["matcher"] = json!("*");
        }
        list.push(entry);
    }
    write_with_backup(&path, &(serde_json::to_string_pretty(&settings)? + "\n"))?;
    Ok(format!("hooks added to {}", path.display()))
}

fn uninstall_claude(dir: &Path) -> Result<String> {
    let path = dir.join("settings.json");
    if !path.exists() {
        return Ok("nothing to remove".to_string());
    }
    let mut settings = read_json(&path)?;
    if !claude_has_hooks(&settings) {
        return Ok("nothing to remove".to_string());
    }
    remove_claude_hooks(&mut settings);
    write_with_backup(&path, &(serde_json::to_string_pretty(&settings)? + "\n"))?;
    Ok(format!("hooks removed from {}", path.display()))
}

fn is_ours(entry: &Value) -> bool {
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| hooks.iter().any(|h| h.get("command").and_then(Value::as_str).is_some_and(|c| c.contains(MARK) && c.contains("swarmctl"))))
}

fn claude_has_hooks(settings: &Value) -> bool {
    settings
        .get("hooks")
        .and_then(Value::as_object)
        .is_some_and(|hooks| hooks.values().filter_map(Value::as_array).flatten().any(is_ours))
}

/// Removes this command's hooks, and any event list or `hooks` object that leaves empty.
fn remove_claude_hooks(settings: &mut Value) {
    let Some(root) = settings.as_object_mut() else { return };
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return };
    for list in hooks.values_mut().filter_map(Value::as_array_mut) {
        list.retain(|entry| !is_ours(entry));
    }
    hooks.retain(|_, list| list.as_array().is_none_or(|l| !l.is_empty()));
    if hooks.is_empty() {
        root.remove("hooks");
    }
}

fn install_codex(dir: &Path, exe: &Path) -> Result<String> {
    if !dir.is_dir() {
        return Ok("not installed, skipped".to_string());
    }
    let path = dir.join("config.toml");
    let text = read_text(&path)?;
    let line = format!(
        "notify = [{}]",
        hook_command(exe, "codex").iter().map(|a| toml_string(a)).collect::<Vec<_>>().join(", ")
    );
    let new = match codex_notify(&text) {
        Some(existing) if existing.contains(MARK) => text.replacen(&existing, &line, 1),
        Some(_) => {
            return Ok(format!(
                "{} already runs another notify program; not changed. Codex runs only one.",
                path.display()
            ));
        }
        // Top-level keys must come before the first [table].
        None => format!("{line}\n{text}"),
    };
    write_with_backup(&path, &new)?;
    Ok(format!("notify program set in {}", path.display()))
}

fn uninstall_codex(dir: &Path) -> Result<String> {
    let path = dir.join("config.toml");
    let text = read_text(&path)?;
    match codex_notify(&text) {
        Some(line) if line.contains(MARK) => {
            let new = text.replacen(&format!("{line}\n"), "", 1).replacen(&line, "", 1);
            write_with_backup(&path, &new)?;
            Ok(format!("notify program removed from {}", path.display()))
        }
        _ => Ok("nothing to remove".to_string()),
    }
}

/// The top-level `notify = …` line of a Codex config, if it has one on a single line.
fn codex_notify(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            return None;
        }
        let key = trimmed.split('=').next().unwrap_or("").trim();
        if key == "notify" && trimmed.contains('=') {
            return Some(line.to_string());
        }
    }
    None
}

fn read_json(path: &Path) -> Result<Value> {
    let text = read_text(path)?;
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(&text).with_context(|| format!("{} isn't valid JSON; not changed", path.display()))
}

fn read_text(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Writes `text` to `path` through a temporary file, after copying the old file to
/// `<path>.swarm-backup`.
fn write_with_backup(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // A settings file that is a symlink (into a dotfiles repo, say) stays one:
    // the file it points to is the one rewritten.
    let real = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(_) => path.to_path_buf(),
    };
    // The rewritten file keeps the mode it had; a new one is private.
    let mode = match std::fs::metadata(&real) {
        Ok(m) => {
            let backup = PathBuf::from(format!("{}.swarm-backup", path.display()));
            let _ = std::fs::remove_file(&backup);
            std::fs::copy(&real, &backup)
                .with_context(|| format!("back up {} to {}", path.display(), backup.display()))?;
            m.permissions().mode() & 0o7777
        }
        Err(_) => 0o600,
    };
    let tmp = PathBuf::from(format!("{}.swarm-tmp", real.display()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .with_context(|| format!("write {}", tmp.display()))?;
    // The umask may have taken bits off; set the mode the file had.
    f.set_permissions(std::fs::Permissions::from_mode(mode)).with_context(|| format!("write {}", tmp.display()))?;
    f.write_all(text.as_bytes()).and_then(|_| f.sync_all()).with_context(|| format!("write {}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, &real).with_context(|| format!("replace {}", real.display()))?;
    Ok(())
}

/// Quotes arguments for the shell Claude Code runs hook commands with.
fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Text without control characters, which reports refuse, and at most 300 characters.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect::<String>().trim().to_string()
}

fn first_line(text: &str) -> String {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
}

pub(crate) fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "agents_tests.rs"]
mod tests;

#[cfg(test)]
mod usage_tests {
    use super::*;
    #[test]
    fn usage_counts_each_message_once() {
        let line = |id: &str, side: bool, input: u64, cached: u64, out: u64| {
            serde_json::json!({ "type": "assistant", "isSidechain": side, "message": { "id": id, "model": "m", "usage": {
                "input_tokens": 2, "cache_creation_input_tokens": input, "cache_read_input_tokens": cached, "output_tokens": out } } })
            .to_string()
        };
        // A message comes in several lines; a helper's doesn't fill this conversation's context.
        let text = [line("a", false, 100, 0, 5), line("a", false, 100, 0, 50), "not json \"usage\"".into(), line("b", false, 10, 100, 20), line("c", true, 900, 0, 7)].join("\n");
        let u = claude_usage(text.as_bytes()).unwrap();
        assert_eq!((u.context, u.output, u.input, u.cached, u.model.as_deref()), (132, 77, 1016, 100, Some("m")));
        assert_eq!(claude_usage("{}".as_bytes()), None);

        let count = |total: u64, last: u64| {
            serde_json::json!({ "type": "event_msg", "payload": { "type": "token_count", "info": { "model_context_window": 1000,
                "total_token_usage": { "input_tokens": total, "cached_input_tokens": 40, "output_tokens": 9, "total_tokens": total + 9 },
                "last_token_usage": { "total_tokens": last } } } })
            .to_string()
        };
        let text = [count(50, 59), "{\"payload\":{\"type\":\"token_count\",\"info\":null}}".into(), count(90, 200)].join("\n");
        let u = codex_usage(text.as_bytes()).unwrap();
        assert_eq!((u.context, u.window, u.output, u.input, u.cached), (200, Some(1000), 9, 50, 40));
    }
}
