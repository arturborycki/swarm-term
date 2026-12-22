//! Session events, as `swarmctl events` prints them and Lua scripts hear them:
//! the daemon's session and status updates, turned into what changed.

use std::collections::HashMap;

use anyhow::{bail, Result};
use swarm_client::Client;
use swarm_proto::{ProgramStatus, SessionEvent, SessionInfo, SessionState};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::{exit_status, record_text};

/// Every kind of event, as named in `swarmctl events` and `swarm.on`.
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
pub const KINDS: &[&str] = &[
    "created",
    "removed",
    "exited",
    "renamed",
    "title",
    "cwd",
    "foreground",
    "attached",
    "detached",
    "status",
    "bell",
    "notification",
    "command",
    "agent",
    "output",
    "files",
    "resized",
    "ports",
    "focus",
    "keymap",
    "panel",
    "app",
];

/// One thing that happened to a session.
#[derive(Clone, Debug)]
pub struct Event {
    pub kind: &'static str,
    pub id: String,
    pub name: String,
    /// One line for people.
    pub text: String,
    /// The event's own fields, for JSON and Lua.
    pub fields: serde_json::Value,
}

/// Follows the daemon's sessions and statuses and reports what changes.
pub struct Watcher {
    infos: HashMap<String, SessionInfo>,
    statuses: HashMap<String, ProgramStatus>,
    events: broadcast::Receiver<SessionEvent>,
    changes: broadcast::Receiver<(String, ProgramStatus)>,
}

/// How long the daemon has for its first answer, over ssh too.
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl Watcher {
    pub async fn start(client: &Client) -> Result<Watcher> {
        // Asked first: a daemon too old for status fails here, not mid-stream. A very old one
        // doesn't even answer.
        let Ok(statuses) = tokio::time::timeout(ANSWER_TIMEOUT, client.status()).await else {
            let d = client.daemon();
            bail!("swarmd {} on {} doesn't answer; it may be too old for swarmctl {}: connect to it from the app, which updates it", d.version, d.hostname, swarm_proto::VERSION);
        };
        let statuses = statuses?.into_iter().collect();
        let changes = client.subscribe_status().await?;
        let events = client.subscribe().await?;
        let infos = client.list().await?.into_iter().map(|s| (s.id.clone(), s)).collect();
        Ok(Watcher { infos, statuses, events, changes })
    }

    /// Waits for the next update and returns its events (maybe none).
    pub async fn next(&mut self, client: &Client) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        tokio::select! {
            ev = self.events.recv() => match ev {
                Ok(SessionEvent::Created(s)) => {
                    out.push(event("created", &s, s.command.join(" "), serde_json::json!({ "command": s.command, "cwd": s.cwd })));
                    self.infos.insert(s.id.clone(), s);
                }
                Ok(SessionEvent::Updated(s)) => {
                    if let Some(old) = self.infos.get(&s.id) {
                        session_changes(old, &s, &mut out);
                    }
                    self.infos.insert(s.id.clone(), s);
                }
                Ok(SessionEvent::Removed { id }) => {
                    let name = self.infos.remove(&id).map(|s| s.display_name().to_string()).unwrap_or_default();
                    self.statuses.remove(&id);
                    out.push(Event { kind: "removed", id, name, text: String::new(), fields: serde_json::json!({}) });
                }
                Err(RecvError::Lagged(_)) => {
                    self.infos = client.list().await?.into_iter().map(|s| (s.id.clone(), s)).collect();
                }
                Err(RecvError::Closed) => bail!("connection to daemon lost"),
            },
            change = self.changes.recv() => match change {
                Ok((id, st)) => {
                    let info = self.infos.get(&id);
                    let name = info.map(|s| s.display_name().to_string()).unwrap_or_default();
                    let started_as = info.and_then(|s| s.ui.get(META_AGENT).cloned());
                    let old = self.statuses.insert(id.clone(), st.clone()).unwrap_or_default();
                    status_changes(&id, &name, started_as.as_deref(), &old, &st, &mut out);
                }
                Err(RecvError::Lagged(_)) => {
                    self.statuses = client.status().await?.into_iter().collect();
                }
                Err(RecvError::Closed) => bail!("connection to daemon lost"),
            },
        }
        Ok(out)
    }
}

fn event(kind: &'static str, s: &SessionInfo, text: String, fields: serde_json::Value) -> Event {
    Event { kind, id: s.id.clone(), name: s.display_name().to_string(), text, fields }
}

pub fn session_changes(old: &SessionInfo, new: &SessionInfo, out: &mut Vec<Event>) {
    if let (SessionState::Running, Some((status, code, signal))) = (&old.state, exit_status(&new.state)) {
        let text = match signal {
            Some(sig) if code.is_none() => format!("killed by signal {sig}"),
            _ => format!("exit {status}"),
        };
        out.push(event("exited", new, text, serde_json::json!({ "status": status, "code": code, "signal": signal })));
    }
    if old.name != new.name {
        out.push(event("renamed", new, String::new(), serde_json::json!({ "old": old.name, "new": new.name })));
    }
    if old.title != new.title {
        out.push(event("title", new, new.title.clone(), serde_json::json!({ "title": new.title })));
    }
    if old.cwd != new.cwd {
        let cwd = new.cwd.clone().unwrap_or_default();
        out.push(event("cwd", new, cwd.clone(), serde_json::json!({ "cwd": cwd })));
    }
    if old.foreground != new.foreground {
        let fg = new.foreground.clone().unwrap_or_default();
        out.push(event("foreground", new, fg, serde_json::json!({ "foreground": new.foreground })));
    }
    if old.size != new.size {
        let (cols, rows) = (new.size.cols, new.size.rows);
        out.push(event("resized", new, format!("{cols}x{rows}"), serde_json::json!({ "cols": cols, "rows": rows })));
    }
    // Output triggers watch sessions through their own client: that's not someone attaching.
    for c in new.clients.iter().filter(|c| c.name != WATCH_CLIENT && !old.clients.iter().any(|o| o.client_id == c.client_id)) {
        out.push(event("attached", new, c.name.clone(), serde_json::json!({ "client": c.name, "readonly": c.readonly })));
    }
    for c in old.clients.iter().filter(|c| c.name != WATCH_CLIENT && !new.clients.iter().any(|n| n.client_id == c.client_id)) {
        out.push(event("detached", new, c.name.clone(), serde_json::json!({ "client": c.name })));
    }
}

/// `started_as`: the agent `swarm.agent.start` started in the session, if it did.
pub fn status_changes(id: &str, name: &str, started_as: Option<&str>, old: &ProgramStatus, new: &ProgramStatus, out: &mut Vec<Event>) {
    let mut push = |kind, text, fields| out.push(Event { kind, id: id.to_string(), name: name.to_string(), text, fields });
    let key = |st: &ProgramStatus| st.headline().map(|r| (r.id.clone(), r.state, r.kind, r.progress, r.msg.clone()));
    if key(old) != key(new) {
        match new.headline() {
            Some(r) => push(
                "status",
                record_text(r),
                serde_json::json!({ "state": r.state.as_str(), "record": r, "app": new.app_of(r) }),
            ),
            None => push("status", "-".into(), serde_json::json!({ "state": null })),
        }
    }
    // A coding agent's state, from the status it reports.
    let agent = |st: &ProgramStatus| {
        let r = st.headline()?;
        let name = agent_in(st.app_of(r), started_as)?;
        Some((name, agent_state(r.state), r.kind.map(|k| k.as_str()), r.msg.clone()))
    };
    let (was, now) = (agent(old), agent(new));
    if was != now {
        match (&now, &was) {
            (Some((name, state, kind, msg)), _) => push(
                "agent",
                format!("{name} {state}"),
                serde_json::json!({ "agent": name, "state": state, "kind": kind, "msg": msg }),
            ),
            (None, Some((name, ..))) => push("agent", format!("{name} idle"), serde_json::json!({ "agent": name, "state": "idle" })),
            (None, None) => {}
        }
    }
    if new.bells > old.bells {
        push("bell", String::new(), serde_json::json!({ "bells": new.bells }));
    }
    if let Some(n) = new.notification.as_ref().filter(|n| old.notification.as_ref().map(|o| o.at_ms) != Some(n.at_ms)) {
        let text = if n.title.is_empty() { n.body.clone() } else { format!("{}: {}", n.title, n.body) };
        push("notification", text, serde_json::json!({ "title": n.title, "body": n.body }));
    }
    if new.last_exit.is_some() && new.last_exit != old.last_exit {
        let code = new.last_exit.map(|(c, _)| c);
        push("command", format!("exit {}", code.unwrap_or_default()), serde_json::json!({ "code": code }));
    }
}

/// The name of the client that output triggers attach with (see `lua/triggers.rs`); apps
/// and `attached` events leave it out.
pub const WATCH_CLIENT: &str = "swarm-watch";

/// Session metadata: the agent `swarm.agent.start` started there.
pub const META_AGENT: &str = "agent";

/// Coding agents by the app name they report with OSC 7501. Others are added with
/// `swarm.agent.define`, or by starting them with `swarm.agent.start`.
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

/// App names declared with `swarm.agent.define`, and the agents' names.
static DEFINED: std::sync::Mutex<std::collections::BTreeMap<String, String>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg_attr(not(feature = "lua"), allow(dead_code))]
pub fn define_agent(app: &str, name: &str) {
    DEFINED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(app.into(), name.into());
}

/// The agent that reports as `app`, if it is one.
pub fn agent_name(app: &str) -> Option<String> {
    let defined = DEFINED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(app).cloned();
    defined.or_else(|| AGENTS.iter().find(|(a, _)| *a == app).map(|(_, name)| name.to_string()))
}

/// The agent behind a report from `app` in a session where `swarm.agent.start` started
/// `started_as`. An agent Swarm doesn't know by its app name is taken at that word; a known
/// one reports under its own, so anything else there is another program.
pub fn agent_in(app: Option<&str>, started_as: Option<&str>) -> Option<String> {
    app.and_then(agent_name).or_else(|| started_as.filter(|s| agent_name(s).is_none()).map(str::to_string))
}

/// A coding agent's state in words scripts match on.
pub fn agent_state(s: swarm_proto::StatusState) -> &'static str {
    use swarm_proto::StatusState::*;
    match s {
        Idle => "idle",
        Working => "working",
        Done => "done",
        Error => "error",
        Blocked => "waiting",
    }
}

/// `swarm.on` names: ours, plus aliases for them.
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
pub fn canonical(name: &str) -> Option<&'static str> {
    if let Some(k) = KINDS.iter().find(|k| **k == name) {
        return Some(k);
    }
    Some(match name {
        "session_created" => "created",
        "session_destroyed" | "session_removed" => "removed",
        "terminal.child_exited" | "child_exited" => "exited",
        "terminal.pwd_changed" | "pwd_changed" => "cwd",
        "terminal.title_changed" | "title_changed" => "title",
        "terminal.bell" => "bell",
        "program.status" | "status_changed" => "status",
        "command_finished" => "command",
        "terminal.size_changed" | "size_changed" => "resized",
        "terminal.ports_changed" | "ports_changed" => "ports",
        "focus_changed" | "active_window_changed" | "focused" => "focus",
        // The app attaches a client for each pane that shows a session.
        "block_created" | "pane_created" | "pane_opened" => "attached",
        "block_closed" | "pane_closed" => "detached",
        "keymap_changed" | "config_reloaded" => "keymap",
        "agent_status" | "agent.status" | "agent_changed" => "agent",
        "terminal.output" | "output_matched" => "output",
        _ => return None,
    })
}

