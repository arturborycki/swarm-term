//! Lua configuration and automation: `~/.config/swarm/init.lua` (key bindings,
//! modes, custom actions, settings) and scripts run with `swarmctl do`, which
//! can drive sessions and the app, run commands and react to events.
//!
//! The API is the `swarm` table. See `docs/LUA.md` for the reference.

pub mod config;
mod events;
mod exec;
mod extras;
mod files;
pub mod guards;
pub mod packages;
pub mod keyspec;
pub mod project;
mod sessions;
pub mod triggers;
pub mod ui;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use mlua::{Function, Lua, LuaSerdeExt, MultiValue, Table, Value};
use swarm_client::Client;
use swarm_proto::{AppMsg, AppMsgKind, SessionInfo, SessionState};
use tokio::time::Instant;

use crate::watch;
use config::{Action, Config};
use events::Item;

/// `$SWARM_CONFIG`, else `$XDG_CONFIG_HOME/swarm/init.lua`, else `~/.config/swarm/init.lua`.
pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("SWARM_CONFIG").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join("swarm").join("init.lua")
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// `init.lua` is loading: bindings and actions may be defined, sessions can't be touched.
    Config,
    /// A script or an action is running.
    Run,
}

struct Timer {
    id: u64,
    due: Instant,
    every: Option<Duration>,
    /// A `swarm.cron` timer: due again at the schedule's next minute.
    cron: Option<crate::cron::Schedule>,
    f: Function,
}

/// How long until `schedule` next matches.
fn until_next(schedule: &crate::cron::Schedule) -> Option<Duration> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    let next = schedule.next_after(now.as_secs() as i64)?;
    Some(Duration::from_secs(next as u64).saturating_sub(now))
}

/// A daemon that Lua calls go to: this machine's (or `--host`'s), or another
/// host's through `swarm.server`, connected when first used.
pub struct Conn {
    pub host: Option<String>,
    /// The daemon `swarmctl do` was started against: calls default to its current session.
    pub primary: bool,
    client: RefCell<Option<Client>>,
}

impl Conn {
    async fn client(&self) -> Result<Client, String> {
        if let Some(c) = self.client.borrow().clone() {
            return Ok(c);
        }
        if self.primary {
            return Err("not connected to a daemon".into());
        }
        let c = match &self.host {
            Some(h) => Client::connect_ssh(h, "swarmctl").await,
            None => Client::connect_local("swarmctl").await,
        }
        .map_err(|e| format!("{e:#}"))?;
        *self.client.borrow_mut() = Some(c.clone());
        Ok(c)
    }
}

/// An app action asked for with `swarm.app.queue` while an action the app
/// started runs: performed once it returns.
struct Queued {
    name: String,
    session: Option<String>,
    args: serde_json::Value,
}

pub(crate) struct State {
    phase: Phase,
    config: Config,
    action_fns: HashMap<String, Function>,
    key_fns: usize,
    handlers: Vec<(&'static str, Function)>,
    timers: Vec<Timer>,
    next_timer: u64,
    stop: Option<i32>,
    /// The session API calls act on by default.
    session: Option<String>,
    conn: Rc<Conn>,
    servers: HashMap<String, Rc<Conn>>,
    /// The sessions a script hears: its own and the ones it started. `None`: every session.
    scope: Option<HashSet<String>>,
    /// Events `swarm.wait` passed over, for the handlers.
    pending: events::Pending,
    tx: events::Tx,
    rx: Rc<tokio::sync::Mutex<events::Rx>>,
    following: bool,
    /// Resolve once following has subscribed; `listen` waits on them.
    follow_ready: Vec<tokio::sync::oneshot::Receiver<()>>,
    ports: Arc<AtomicBool>,
    lost: Option<String>,
    /// The app instance that started this action (`$SWARM_APP_ID`).
    app_id: Option<String>,
    /// The key that ran the action (`ctx.keybinding`), when the app ran it.
    keybinding: Option<String>,
    /// While an action the app started runs: what `swarm.app.queue` asked for.
    queued: Option<Vec<Queued>>,
    execs: HashMap<u64, Rc<exec::Exec>>,
    next_exec: u64,
    /// Output triggers (`swarm.on_output`, `swarm.wait_for`), shared with the watcher.
    triggers: triggers::Set,
    /// The functions of the triggers that have one, and whether they run once.
    trigger_fns: HashMap<u64, (Function, bool)>,
    /// `swarm.watch_files` watchers, by the id their events carry.
    file_watches: HashMap<u64, notify::RecommendedWatcher>,
    /// `swarm.guard` rules, for `swarmctl guard check`.
    guards: Vec<guards::Guard>,
    next_trigger: u64,
    /// While a project's `.swarm.lua` loads: its path. It adds actions, not keys or settings.
    project: Option<String>,
    /// Once output is watched: sessions to start watching (the script's new ones).
    watch_add: Option<tokio::sync::mpsc::UnboundedSender<String>>,
}

impl State {
    /// The script hears session `id` from now on.
    fn hear(&mut self, id: &str) {
        if let Some(s) = &mut self.scope {
            s.insert(id.to_string());
            if let Some(add) = &self.watch_add {
                let _ = add.send(id.to_string());
            }
        }
    }

    fn in_scope(&self, id: &str) -> bool {
        id.is_empty() || self.scope.as_ref().is_none_or(|s| s.contains(id))
    }

    fn client(&self) -> Option<Client> {
        self.conn.client.borrow().clone()
    }
}

/// One Lua state: the configuration, then maybe a script or an action.
pub struct Runtime {
    lua: Lua,
    state: Rc<RefCell<State>>,
}

/// How `swarmctl do` was asked to run.
pub struct DoOpts {
    pub all: bool,
    pub run_for: Option<Duration>,
    pub fail_fast: bool,
}

/// Where a script's code comes from.
pub enum Source {
    File(PathBuf),
    /// `-e`, or standard input with `-`.
    Text { name: String, code: String },
}

pub(crate) type Shared = Rc<RefCell<State>>;

pub(crate) fn rt_err(msg: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(msg)
}

/// What `swarm.stop` raises to end the Lua that called it; never reported.
const STOP: &str = "swarm.stop";

/// `init.lua:3`: where the Lua code calling into Rust is.
fn here(lua: &Lua) -> String {
    here_at(lua, 1)
}

fn here_at(lua: &Lua, level: usize) -> String {
    lua.inspect_stack(level, |d| {
        let src = d.source();
        let file = src.short_src.map(|s| s.to_string()).unwrap_or_default();
        let file = Path::new(&file).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(file);
        match d.current_line() {
            Some(line) => format!("{file}:{line}"),
            None => file,
        }
    })
    .unwrap_or_default()
}

fn json_opts() -> mlua::serde::SerializeOptions {
    mlua::serde::SerializeOptions::new().serialize_none_to_null(false).serialize_unit_to_null(false)
}

fn to_lua(lua: &Lua, v: &serde_json::Value) -> mlua::Result<Value> {
    lua.to_value_with(v, json_opts())
}

fn from_lua(lua: &Lua, v: Value) -> mlua::Result<serde_json::Value> {
    let v: serde_json::Value = lua.from_value_with(v, mlua::serde::DeserializeOptions::new().deny_unsupported_types(false))?;
    Ok(v)
}

/// Arguments as a JSON object: nil and `{}` are both no arguments.
fn args_json(lua: &Lua, v: Value) -> mlua::Result<serde_json::Value> {
    Ok(match v {
        Value::Nil => serde_json::json!({}),
        v => match from_lua(lua, v)? {
            serde_json::Value::Array(a) if a.is_empty() => serde_json::json!({}),
            serde_json::Value::Null => serde_json::json!({}),
            v => v,
        },
    })
}

/// `n=2` is a number, `on=true` a boolean, anything else a string.
pub fn typed_word(v: &str) -> serde_json::Value {
    match v {
        "true" => return true.into(),
        "false" => return false.into(),
        _ => {}
    }
    if let Ok(n) = v.parse::<i64>() {
        return n.into();
    }
    match v.parse::<f64>() {
        Ok(f) if f.is_finite() && !v.starts_with(['+', '.']) && !v.ends_with('.') => serde_json::json!(f),
        _ => v.into(),
    }
}

/// A session as Lua sees it.
pub fn session_json(s: &SessionInfo, host: Option<&str>) -> serde_json::Value {
    let (state, code, signal) = match &s.state {
        SessionState::Running => ("running", None, None),
        SessionState::Exited { code, signal, .. } => ("exited", *code, *signal),
    };
    serde_json::json!({
        "id": s.id,
        "name": s.display_name(),
        "title": s.title,
        "cwd": s.cwd,
        "command": s.command,
        "pid": s.pid,
        "foreground": s.foreground,
        "state": state,
        "exit_code": code,
        "signal": signal,
        "alt_screen": s.alt_screen,
        "clients": s.clients.len(),
        "meta": s.ui,
        "size": { "cols": s.size.cols, "rows": s.size.rows },
        "created_ms": s.created_ms,
        "last_output_ms": s.last_output_ms,
        "last_input_ms": s.last_input_ms,
        "host": host,
    })
}

/// The hosts the app connects to, as `swarm.servers()` lists them.
fn known_hosts() -> Vec<String> {
    std::fs::read_to_string(swarm_proto::paths::state_dir().join("hosts"))
        .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// The next thing for the script's Lua, waiting until `deadline` at most.
/// `None` when the deadline passed, or when someone else is reading (a
/// handler inside `swarm.wait`); then only `deadline` ends the wait.
async fn next_item(st: &Shared, deadline: Option<Instant>) -> Option<Item> {
    let rx = st.borrow().rx.clone();
    let wait = async {
        match rx.try_lock() {
            Ok(mut rx) => rx.recv().await,
            Err(_) => std::future::pending().await,
        }
    };
    match deadline {
        Some(d) => tokio::time::timeout_at(d, wait).await.ok().flatten(),
        None => wait.await,
    }
}

/// Runs a started command's output callback.
async fn on_output(lua: &Lua, st: &Shared, exec: u64, stderr: bool, data: Vec<u8>) {
    let f = st.borrow().execs.get(&exec).and_then(|e| if stderr { e.stderr_cb.clone() } else { e.stdout_cb.clone() });
    let Some(f) = f else { return };
    let Ok(s) = lua.create_string(&data) else { return };
    if let Err(e) = f.call_async::<()>(s).await {
        if st.borrow().stop.is_none() {
            eprintln!("Error: {}", short_error(&e));
        }
    }
}

/// Handles what arrives while Lua waits for something else: output goes to
/// its callbacks, events are kept for the handlers.
async fn absorb(lua: &Lua, st: &Shared, item: Item) {
    match item {
        Item::Output { exec, stderr, data } => on_output(lua, st, exec, stderr, data).await,
        Item::Event(ev) => st.borrow_mut().pending.push(ev),
        Item::Lost(why) => st.borrow_mut().lost = Some(why),
    }
}

/// Waits for `fut` (or `deadline`), running output callbacks meanwhile.
/// `None`: the deadline passed first.
pub(crate) async fn idle_until<T>(lua: &Lua, st: &Shared, fut: impl std::future::Future<Output = T>, deadline: Option<Instant>) -> mlua::Result<Option<T>> {
    tokio::pin!(fut);
    loop {
        let timeout = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            out = &mut fut => return Ok(Some(out)),
            _ = timeout => return Ok(None),
            item = next_item(st, None) => match item {
                Some(item) => absorb(lua, st, item).await,
                None => std::future::pending::<()>().await,
            },
        }
    }
}

impl Runtime {
    pub fn new(client: Option<Client>, host: Option<String>, session: Option<String>) -> Result<Runtime> {
        let lua = Lua::new();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let scope = session.as_ref().map(|s| HashSet::from([s.clone()]));
        let state = Rc::new(RefCell::new(State {
            phase: Phase::Config,
            config: Config::default(),
            action_fns: HashMap::new(),
            key_fns: 0,
            handlers: Vec::new(),
            timers: Vec::new(),
            next_timer: 1,
            stop: None,
            session,
            conn: Rc::new(Conn { host, primary: true, client: RefCell::new(client) }),
            servers: HashMap::new(),
            scope,
            pending: events::Pending::default(),
            tx,
            rx: Rc::new(tokio::sync::Mutex::new(rx)),
            following: false,
            follow_ready: Vec::new(),
            ports: Arc::new(AtomicBool::new(false)),
            lost: None,
            app_id: std::env::var("SWARM_APP_ID").ok().filter(|s| !s.is_empty()),
            keybinding: None,
            queued: None,
            execs: HashMap::new(),
            next_exec: 1,
            triggers: Arc::new(std::sync::Mutex::new(Vec::new())),
            trigger_fns: HashMap::new(),
            file_watches: HashMap::new(),
            guards: Vec::new(),
            next_trigger: 1,
            watch_add: None,
            project: None,
        }));
        let rt = Runtime { lua, state };
        rt.install().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(rt)
    }

    /// `--all`: hear every session, not only the script's own.
    pub fn hear_all(&self) {
        self.state.borrow_mut().scope = None;
    }

    /// Loads `path` as the configuration. Bad calls are recorded and skipped;
    /// a Lua error (a syntax error, say) fails the whole load, recorded too.
    pub async fn load_config(&self, path: &Path) -> Config {
        {
            let mut st = self.state.borrow_mut();
            st.phase = Phase::Config;
            st.config = Config { path: path.display().to_string(), ..Config::default() };
            st.guards.clear();
        }
        match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.state.borrow_mut().config.error("", format!("read {}: {e}", path.display())),
            Ok(text) => {
                self.state.borrow_mut().config.exists = true;
                if let Some(dir) = path.parent() {
                    let _ = self.set_require_dir(dir);
                }
                let chunk = self.lua.load(text).set_name(format!("@{}", path.display()));
                if let Err(e) = chunk.exec_async().await {
                    let msg = short_error(&e);
                    let (src, msg) = split_source(&msg);
                    self.state.borrow_mut().config.error(&src, msg);
                    // Like a reload that fails: nothing from this load is kept.
                    let mut st = self.state.borrow_mut();
                    let diags = std::mem::take(&mut st.config.diagnostics);
                    st.config = Config { path: path.display().to_string(), exists: true, diagnostics: diags, ..Config::default() };
                    st.action_fns.clear();
                    st.guards.clear();
                }
            }
        }
        let mut st = self.state.borrow_mut();
        st.config.finish();
        st.phase = Phase::Run;
        st.config.clone()
    }

    /// Loads the project file for `dir` (`.swarm.lua` there or above) after init.lua, if
    /// the user trusted it: its actions join init.lua's. Returns the configuration.
    pub async fn load_project(&self, dir: &Path) -> Config {
        let Some(file) = project::find(dir) else { return self.state.borrow().config.clone() };
        let shown = file.display().to_string();
        let text = match std::fs::read(&file) {
            Ok(t) => t,
            Err(e) => {
                self.state.borrow_mut().config.warn("", format!("{shown}: {e}"));
                return self.state.borrow().config.clone();
            }
        };
        match project::trust_of(&file, &text) {
            project::Trust::Trusted => {}
            t => {
                let why = if t == project::Trust::Changed { "changed since you trusted it" } else { "not trusted" };
                self.state.borrow_mut().config.warn("", format!("{shown} is {why}; read it, then run swarmctl project trust"));
                return self.state.borrow().config.clone();
            }
        }
        {
            let mut st = self.state.borrow_mut();
            st.phase = Phase::Config;
            st.project = Some(shown.clone());
            st.config.project = Some(shown.clone());
        }
        if let Some(d) = file.parent() {
            let _ = self.set_require_dir(d);
        }
        if let Err(e) = self.lua.load(text).set_name(format!("@{shown}")).exec_async().await {
            let msg = short_error(&e);
            let (src, msg) = split_source(&msg);
            self.state.borrow_mut().config.error(&src, msg);
        }
        let mut st = self.state.borrow_mut();
        st.project = None;
        st.phase = Phase::Run;
        st.config.clone()
    }

    fn set_require_dir(&self, dir: &Path) -> mlua::Result<()> {
        let package: Table = self.lua.globals().get("package")?;
        let d = dir.display();
        package.set("path", format!("{d}/?.lua;{d}/?/init.lua"))?;
        package.set("cpath", "")?;
        Ok(())
    }

    /// The key that ran the action, for `ctx.keybinding`.
    pub fn set_keybinding(&self, key: Option<String>) {
        self.state.borrow_mut().keybinding = key;
    }

    /// Starts following the daemon's events, once.
    fn follow(&self) {
        follow(&self.state);
    }

    /// Runs custom action `name` with `args` (already checked), as `origin`:
    /// `api` (the command line), `key` or `palette` (the app), or `script`.
    pub async fn run_action(&self, name: &str, args: serde_json::Value, origin: &str) -> Result<Option<serde_json::Value>> {
        let f = self.state.borrow().action_fns.get(name).cloned();
        let Some(f) = f else { bail!("no action named {name:?} in {}", config_path().display()) };
        let from_app = matches!(origin, "key" | "palette" | "app");
        if from_app {
            self.state.borrow_mut().queued = Some(Vec::new());
        }
        let ctx = self.ctx(origin, None)?;
        let args = to_lua(&self.lua, &args).map_err(lua_anyhow)?;
        let args = match args {
            Value::Table(t) => t,
            _ => self.lua.create_table().map_err(lua_anyhow)?,
        };
        let out = f.call_async::<Value>((ctx, args)).await;
        let queued = self.state.borrow_mut().queued.take();
        let out = match out {
            Ok(v) => v,
            Err(_) if self.stopped().is_some() => Value::Nil,
            Err(e) => return Err(lua_anyhow(e)),
        };
        // What the action queued for the app, in order, now that it has returned.
        for q in queued.unwrap_or_default() {
            send_app_action(&self.state, q).await.map_err(lua_anyhow)?;
        }
        if matches!(out, Value::Nil) {
            return Ok(None);
        }
        Ok(Some(from_lua(&self.lua, out).map_err(lua_anyhow)?))
    }

    fn ctx(&self, origin: &str, ev_session: Option<(&str, &str)>) -> Result<Table> {
        ctx_table(&self.lua, &self.state, origin, ev_session).map_err(lua_anyhow)
    }

    /// Runs a script; `words` and `json` become `swarm.args`. Returns what the script returned.
    pub async fn run_script(&self, source: Source, words: &[String], json: Option<serde_json::Value>) -> Result<Option<serde_json::Value>> {
        let (name, text, dir) = match source {
            Source::File(path) => {
                let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
                let dir = path.parent().map(|d| if d.as_os_str().is_empty() { PathBuf::from(".") } else { d.to_path_buf() });
                (path.display().to_string(), text, dir)
            }
            Source::Text { name, code } => (name, code, Some(PathBuf::from("."))),
        };
        let swarm: Table = self.lua.globals().get("swarm").map_err(lua_anyhow)?;
        let t = self.lua.create_table().map_err(lua_anyhow)?;
        for (i, a) in words.iter().enumerate() {
            t.set(i + 1, a.as_str()).map_err(lua_anyhow)?;
            if let Some((k, v)) = a.split_once('=') {
                t.set(k, to_lua(&self.lua, &typed_word(v)).map_err(lua_anyhow)?).map_err(lua_anyhow)?;
            }
        }
        if let Some(serde_json::Value::Object(m)) = json {
            for (k, v) in m {
                t.set(k, to_lua(&self.lua, &v).map_err(lua_anyhow)?).map_err(lua_anyhow)?;
            }
        }
        swarm.set("args", t).map_err(lua_anyhow)?;
        if let Some(dir) = dir {
            self.set_require_dir(&dir).map_err(lua_anyhow)?;
        }
        if self.state.borrow().client().is_some() {
            self.follow();
        }
        let out = self.lua.load(text).set_name(format!("@{name}")).call_async::<Value>(()).await;
        match out {
            Ok(Value::Nil) => Ok(None),
            Ok(v) => Ok(Some(from_lua(&self.lua, v).map_err(lua_anyhow)?)),
            Err(_) if self.stopped().is_some() => Ok(None),
            Err(e) => Err(anyhow::anyhow!("{}", short_error(&e))),
        }
    }

    /// Whether the script asked to hear events or set timers, so it keeps running.
    pub fn has_work(&self) -> bool {
        let st = self.state.borrow();
        st.stop.is_none() && (!st.handlers.is_empty() || !st.timers.is_empty() || !st.trigger_fns.is_empty())
    }

    pub fn stopped(&self) -> Option<i32> {
        self.state.borrow().stop
    }

    /// Stops the commands the script started, unless they were detached.
    pub fn finish(&self) {
        for e in self.state.borrow().execs.values() {
            e.stop_unless_detached();
        }
    }

    /// Runs handlers and timers until the script stops. Returns the exit status.
    pub async fn listen(&self, opts: &DoOpts) -> Result<i32> {
        let client = self.state.borrow().client().context("not connected")?;
        self.follow();
        // Say "listening" only once the subscriptions are in place, so an
        // event sent right after it is heard.
        let ready = std::mem::take(&mut self.state.borrow_mut().follow_ready);
        for r in ready {
            let _ = tokio::time::timeout(Duration::from_secs(5), r).await;
        }
        let primary = self.state.borrow().session.clone().filter(|_| !opts.all);
        {
            let (n, timers) = {
                let st = self.state.borrow();
                (st.handlers.len() + st.trigger_fns.len(), st.timers.len())
            };
            let what = match &primary {
                Some(id) => {
                    let name = client.list().await.ok().and_then(|l| l.into_iter().find(|s| s.id == *id)).map(|s| s.display_name().to_string());
                    format!("session {}", name.unwrap_or_else(|| id.clone()))
                }
                None => "every session".to_string(),
            };
            if n > 0 {
                eprintln!("listening: {n} handler{}, {what}; Ctrl-C to stop", if n == 1 { "" } else { "s" });
            } else if timers > 0 {
                eprintln!("running: {timers} timer{}; Ctrl-C to stop", if timers == 1 { "" } else { "s" });
            }
        }
        let deadline = opts.run_for.map(|d| Instant::now() + d);
        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);
        loop {
            if let Some(code) = self.stopped() {
                return Ok(code);
            }
            if !self.has_work() {
                return Ok(0);
            }
            // Events swarm.wait passed over come first.
            let held = self.state.borrow_mut().pending.pop();
            if let Some(ev) = held {
                if let Some(code) = self.on_event(ev, primary.as_deref(), opts).await? {
                    return Ok(code);
                }
                continue;
            }
            if let Some(why) = self.state.borrow_mut().lost.take() {
                if !self.state.borrow().handlers.is_empty() {
                    bail!("{why}");
                }
            }
            let next_timer = self.state.borrow().timers.iter().map(|t| t.due).min();
            let wake = match (next_timer, deadline) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let sleep = async {
                match wake {
                    Some(w) => tokio::time::sleep_until(w).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = &mut ctrl_c => return Ok(130),
                _ = sleep => {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(0);
                    }
                    self.run_due_timers(opts).await?;
                }
                item = next_item(&self.state, None) => match item {
                    Some(Item::Event(ev)) => {
                        if let Some(code) = self.on_event(ev, primary.as_deref(), opts).await? {
                            return Ok(code);
                        }
                    }
                    Some(Item::Lost(why)) => {
                        if !self.state.borrow().handlers.is_empty() {
                            bail!("{why}");
                        }
                    }
                    Some(other) => absorb(&self.lua, &self.state, other).await,
                    None => {}
                },
            }
        }
    }

    /// An event for the handlers. `Some(code)`: the script is over.
    async fn on_event(&self, ev: watch::Event, primary: Option<&str>, opts: &DoOpts) -> Result<Option<i32>> {
        if !self.state.borrow().in_scope(&ev.id) {
            return Ok(None);
        }
        self.dispatch(&ev, opts).await?;
        if ev.kind == "removed" && primary == Some(ev.id.as_str()) {
            return Ok(Some(self.stopped().unwrap_or(0)));
        }
        Ok(self.stopped())
    }

    async fn run_due_timers(&self, opts: &DoOpts) -> Result<()> {
        let now = Instant::now();
        let due: Vec<(u64, Function)> = {
            let mut st = self.state.borrow_mut();
            let mut out = Vec::new();
            st.timers.retain_mut(|t| {
                if t.due > now {
                    return true;
                }
                out.push((t.id, t.f.clone()));
                if let Some(c) = &t.cron {
                    return match until_next(c) {
                        Some(d) => {
                            t.due = now + d.max(Duration::from_secs(1));
                            true
                        }
                        None => false,
                    };
                }
                match t.every {
                    Some(every) => {
                        t.due = now + every;
                        true
                    }
                    None => false,
                }
            });
            out
        };
        for (_, f) in due {
            let ctx = self.ctx("timer", None)?;
            if let Err(e) = f.call_async::<()>(ctx).await {
                if self.stopped().is_none() {
                    report(&e, opts)?;
                }
            }
            if self.stopped().is_some() {
                break;
            }
        }
        Ok(())
    }

    async fn dispatch(&self, ev: &watch::Event, opts: &DoOpts) -> Result<()> {
        let mut handlers: Vec<Function> = self
            .state
            .borrow()
            .handlers
            .iter()
            .filter(|(k, _)| *k == "*" || *k == ev.kind)
            .map(|(_, f)| f.clone())
            .collect();
        // An output match also goes to its trigger's own function.
        if ev.kind == "output" || ev.kind == "files" {
            if let Some(id) = ev.fields.get("trigger").and_then(|t| t.as_u64()) {
                let mut s = self.state.borrow_mut();
                if let Some((f, once)) = s.trigger_fns.get(&id).cloned() {
                    if once {
                        s.trigger_fns.remove(&id);
                        s.file_watches.remove(&id);
                        s.triggers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|t| t.id != id);
                    }
                    handlers.insert(0, f);
                }
            }
        }
        if handlers.is_empty() {
            return Ok(());
        }
        let ev_table = event_table(&self.lua, ev).map_err(lua_anyhow)?;
        let ctx = self.ctx("event", Some((&ev.id, &ev.name)))?;
        // API calls in a handler act on the event's session.
        let saved = if ev.id.is_empty() { None } else { Some(self.state.borrow_mut().session.replace(ev.id.clone())) };
        for f in handlers {
            let r = f.call_async::<()>((ctx.clone(), ev_table.clone())).await;
            if let Err(e) = r {
                if self.stopped().is_some() {
                    break;
                }
                if let Err(fatal) = report(&e, opts) {
                    if let Some(saved) = saved {
                        self.state.borrow_mut().session = saved;
                    }
                    return Err(fatal);
                }
            }
            if self.stopped().is_some() {
                break;
            }
        }
        if let Some(saved) = saved {
            self.state.borrow_mut().session = saved;
        }
        Ok(())
    }

    fn install(&self) -> mlua::Result<()> {
        let lua = &self.lua;
        let swarm = lua.create_table()?;
        swarm.set("version", swarm_proto::VERSION)?;
        swarm.set("config_path", config_path().display().to_string())?;
        swarm.set("host", self.state.borrow().conn.host.clone())?;
        swarm.set("args", lua.create_table()?)?;
        swarm.set("app_id", self.state.borrow().app_id.clone())?;

        // ---- Configuration (init.lua only) ----
        let st = self.state.clone();
        swarm.set(
            "bind",
            lua.create_function(move |lua, args: MultiValue| {
                let at = here(lua);
                if st.borrow().phase != Phase::Config {
                    return Ok(Value::Nil); // A script's bindings reach no keymap.
                }
                if project_refuses(&st, &at, "swarm.bind") {
                    return Ok(Value::Nil);
                }
                let mut args = args.into_iter();
                let key = args.next().unwrap_or(Value::Nil);
                let target = args.next().unwrap_or(Value::Nil);
                let extra = args.next().unwrap_or(Value::Nil);
                let mut s = st.borrow_mut();
                let Value::String(key) = key else {
                    s.config.error(&at, format!("swarm.bind: expected a string, got {}", key.type_name()));
                    return Ok(Value::Nil);
                };
                let key = key.to_string_lossy();
                let spec = match config::parse_key(&key) {
                    Ok(spec) => spec,
                    Err(e) => {
                        s.config.error(&at, format!("swarm.bind: {e}"));
                        return Ok(Value::Nil);
                    }
                };
                let action = match target {
                    Value::String(a) => a.to_string_lossy(),
                    Value::Function(f) => {
                        if spec.mode.is_some() {
                            s.config.error(&at, "swarm.bind: a binding in a mode must name an action; define one with swarm.action");
                            return Ok(Value::Nil);
                        }
                        s.key_fns += 1;
                        let name = format!("_key_{}", s.key_fns);
                        s.action_fns.insert(name.clone(), f);
                        s.config.define_action(Action {
                            name: name.clone(),
                            title: format!("Key {}", spec.text()),
                            description: None,
                            category: "Keys".into(),
                            keywords: vec![],
                            args: None,
                            schema: None,
                            repeats: false,
                            hidden: true,
                            source: at.clone(),
                        });
                        name
                    }
                    other => {
                        s.config.error(&at, format!("swarm.bind: expected an action name or a function, got {}", other.type_name()));
                        return Ok(Value::Nil);
                    }
                };
                if !matches!(extra, Value::Nil | Value::Table(_)) {
                    s.config.error(&at, format!("swarm.bind: arguments must be a table, got {}", extra.type_name()));
                    return Ok(Value::Nil);
                }
                drop(s);
                let args = match args_json(lua, extra) {
                    Ok(a) => a,
                    Err(e) => {
                        st.borrow_mut().config.error(&at, format!("swarm.bind: arguments: {e}"));
                        return Ok(Value::Nil);
                    }
                };
                st.borrow_mut().config.bind(spec, action, args, &at);
                Ok(Value::Nil)
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "unbind",
            lua.create_function(move |lua, (key, action): (Value, Value)| {
                let at = here(lua);
                if st.borrow().phase != Phase::Config || project_refuses(&st, &at, "swarm.unbind") {
                    return Ok(0);
                }
                // Everything is read before borrowing the state: a table's metamethods could
                // call back into swarm.*.
                enum Unbind {
                    Key(keyspec::KeySpec, Option<String>),
                    Mode(String),
                    One(String, Option<String>, String),
                }
                let what = match key {
                    Value::String(k) => match config::parse_key(&k.to_string_lossy()) {
                        Err(e) => Err(format!("swarm.unbind: {e}")),
                        Ok(spec) => match action {
                            Value::Nil => Ok(Unbind::Key(spec, None)),
                            Value::String(a) => Ok(Unbind::Key(spec, Some(a.to_string_lossy()))),
                            other => Err(format!("swarm.unbind: expected an action name, got {}", other.type_name())),
                        },
                    },
                    // A binding from swarm.bindings(): that one binding.
                    Value::Table(t) if t.contains_key("source").unwrap_or(false) => {
                        match (t.get::<Option<String>>("key"), t.get::<Option<String>>("mode"), t.get::<Option<String>>("source")) {
                            (Ok(Some(k)), Ok(m), Ok(Some(src))) => Ok(Unbind::One(k, m, src)),
                            _ => Err("swarm.unbind: expected a binding from swarm.bindings()".to_string()),
                        }
                    }
                    Value::Table(t) => match t.get::<Option<String>>("mode") {
                        Ok(Some(m)) => Ok(Unbind::Mode(m)),
                        _ => Err("swarm.unbind: expected a key, or a table with mode = \"name\"".to_string()),
                    },
                    other => Err(format!("swarm.unbind: expected a string, got {}", other.type_name())),
                };
                let mut s = st.borrow_mut();
                Ok(match what {
                    Ok(Unbind::Key(spec, action)) => s.config.unbind(spec, action, &at),
                    Ok(Unbind::Mode(m)) => {
                        s.config.remove_mode(&m);
                        0
                    }
                    Ok(Unbind::One(key, mode, src)) => {
                        let full = match &mode {
                            Some(m) => format!("{m}/{key}"),
                            None => key,
                        };
                        s.config.unbind_one(&full, mode.as_deref(), &src)
                    }
                    Err(e) => {
                        s.config.error(&at, e);
                        0
                    }
                })
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "mode",
            lua.create_function(move |lua, (name, opts): (Value, Value)| {
                let at = here(lua);
                if st.borrow().phase != Phase::Config || project_refuses(&st, &at, "swarm.mode") {
                    return Ok(());
                }
                let Value::String(name) = name else {
                    st.borrow_mut().config.error(&at, format!("swarm.mode: expected a mode name, got {}", name.type_name()));
                    return Ok(());
                };
                let name = name.to_string_lossy();
                if !keyspec::valid_mode_name(&name) {
                    st.borrow_mut().config.error(&at, format!("swarm.mode: {name:?}: use lowercase letters, digits, _ and -"));
                    return Ok(());
                }
                let mut unknown = Vec::new();
                let exclusive = match opts {
                    Value::Nil => false,
                    Value::Table(t) => {
                        for pair in t.pairs::<String, Value>() {
                            let (k, _) = pair?;
                            if k != "exclusive" {
                                unknown.push(k);
                            }
                        }
                        t.get::<Option<bool>>("exclusive").ok().flatten().unwrap_or(false)
                    }
                    other => {
                        st.borrow_mut().config.error(&at, format!("swarm.mode: options must be a table, got {}", other.type_name()));
                        return Ok(());
                    }
                };
                let mut s = st.borrow_mut();
                for k in unknown {
                    s.config.warn(&at, format!("swarm.mode: unknown option {k:?}"));
                }
                s.config.modes.entry(name).or_default().exclusive = exclusive;
                Ok(())
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "action",
            lua.create_function(move |lua, def: Value| {
                let at = here(lua);
                let Value::Table(def) = def else {
                    st.borrow_mut().config.error(&at, format!("swarm.action: expected a table, got {}", def.type_name()));
                    return Ok(());
                };
                let get_str = |k: &str| -> Result<Option<String>, String> {
                    match def.get::<Value>(k) {
                        Ok(Value::Nil) => Ok(None),
                        Ok(Value::String(v)) => Ok(Some(v.to_string_lossy())),
                        Ok(other) => Err(format!("swarm.action: {k} must be a string, got {}", other.type_name())),
                        Err(e) => Err(e.to_string()),
                    }
                };
                // The state is borrowed only once the table is read (see swarm.unbind).
                let res: Result<(Action, Function), String> = (|| {
                    let name = get_str("name")?.ok_or("swarm.action: name is required")?;
                    if name.contains('.') {
                        return Err(format!("swarm.action: {name:?}: custom action names have no dot (dotted names belong to the app)"));
                    }
                    if !config::valid_action_name(&name) {
                        return Err(format!("swarm.action: {name:?}: use lowercase letters, digits and _"));
                    }
                    let title = get_str("title")?.ok_or("swarm.action: title is required")?;
                    let run = match def.get::<Value>("run") {
                        Ok(Value::Function(f)) => f,
                        Ok(Value::Nil) => return Err("swarm.action: run is required".into()),
                        Ok(other) => return Err(format!("swarm.action: run must be a function, got {}", other.type_name())),
                        Err(e) => return Err(e.to_string()),
                    };
                    let keywords = match def.get::<Value>("keywords") {
                        Ok(Value::Nil) => vec![],
                        Ok(Value::Table(t)) => t.sequence_values::<String>().collect::<mlua::Result<Vec<_>>>().map_err(|_| "swarm.action: keywords must be a list of strings".to_string())?,
                        _ => return Err("swarm.action: keywords must be a list of strings".into()),
                    };
                    let repeats = match def.get::<Value>("repeats") {
                        Ok(Value::Nil) => false,
                        Ok(Value::Boolean(b)) => b,
                        _ => return Err("swarm.action: repeats must be true or false".into()),
                    };
                    let (args, schema) = match def.get::<Value>("args") {
                        Ok(Value::Nil) => (None, None),
                        Ok(Value::Table(t)) => {
                            if t.contains_key("type").unwrap_or(false) {
                                let schema = from_lua(lua, Value::Table(t)).map_err(|e| format!("swarm.action: args: {e}"))?;
                                (None, Some(schema))
                            } else {
                                let mut m = BTreeMap::new();
                                for pair in t.pairs::<String, String>() {
                                    let (k, v) = pair.map_err(|_| "swarm.action: args maps names to types, such as { file = \"string\" }".to_string())?;
                                    if !config::valid_arg_type(&v) {
                                        return Err(format!("swarm.action: argument {k}: unknown type {v:?} (one of {})", config::ARG_TYPES.join(", ")));
                                    }
                                    m.insert(k, v);
                                }
                                (Some(m), None)
                            }
                        }
                        _ => return Err("swarm.action: args must be a table".into()),
                    };
                    for pair in def.pairs::<String, Value>() {
                        let (k, _) = pair.map_err(|e| e.to_string())?;
                        if !["name", "title", "run", "description", "category", "keywords", "args", "repeats"].contains(&k.as_str()) {
                            return Err(format!("swarm.action: unknown field {k:?}"));
                        }
                    }
                    let action = Action {
                        name,
                        title,
                        description: get_str("description")?,
                        category: get_str("category")?.unwrap_or_else(|| "Actions".into()),
                        keywords,
                        args,
                        schema,
                        repeats,
                        hidden: false,
                        source: at.clone(),
                    };
                    Ok((action, run))
                })();
                let mut s = st.borrow_mut();
                match res {
                    Ok((a, run)) => {
                        s.action_fns.insert(a.name.clone(), run);
                        s.config.define_action(a);
                    }
                    Err(e) => s.config.error(&at, e),
                }
                Ok(())
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "set",
            lua.create_function(move |lua, (key, value): (Value, Value)| {
                let at = here(lua);
                if st.borrow().phase != Phase::Config {
                    return Err(rt_err("swarm.set: settings are only set while init.lua loads"));
                }
                if project_refuses(&st, &at, "swarm.set") {
                    return Ok(());
                }
                let Value::String(key) = key else {
                    st.borrow_mut().config.error(&at, format!("swarm.set: expected a setting name, got {}", key.type_name()));
                    return Ok(());
                };
                let value = match from_lua(lua, value) {
                    Ok(v) => v,
                    Err(e) => {
                        st.borrow_mut().config.error(&at, format!("swarm.set: {e}"));
                        return Ok(());
                    }
                };
                st.borrow_mut().config.set(&key.to_string_lossy(), value, &at);
                Ok(())
            })?,
        )?;


        // ---- Events, timers and waiting ----
        let st = self.state.clone();
        swarm.set(
            "on",
            lua.create_function(move |lua, (name, f): (String, Function)| {
                if st.borrow().phase == Phase::Config {
                    let at = here(lua);
                    st.borrow_mut().config.warn(&at, "swarm.on: handlers belong in scripts run with swarmctl do, not init.lua");
                    return Ok(());
                }
                let Some(kind) = event_kind(&name) else {
                    eprintln!("swarmctl: warning {}: swarm.on: no event is named {name:?} (one of {})", here(lua), watch::KINDS.join(", "));
                    return Ok(());
                };
                if kind == "ports" {
                    st.borrow().ports.store(true, Ordering::Relaxed);
                }
                st.borrow_mut().handlers.push((kind, f));
                follow(&st);
                Ok(())
            })?,
        )?;

        for (fname, repeat) in [("after", false), ("every", true)] {
            let st = self.state.clone();
            swarm.set(
                fname,
                lua.create_function(move |_, (secs, f): (f64, Function)| {
                    if st.borrow().phase == Phase::Config {
                        return Err(rt_err(format!("swarm.{fname} isn't available while init.lua loads")));
                    }
                    if repeat && secs < 0.01 {
                        return Err(rt_err(format!("swarm.{fname}: bad interval {secs}")));
                    }
                    let d = seconds(secs).map_err(|_| rt_err(format!("swarm.{fname}: bad interval {secs}")))?;
                    let mut s = st.borrow_mut();
                    if s.timers.len() >= MAX_TIMERS {
                        s.stop = Some(1);
                        eprintln!("swarmctl: more than {MAX_TIMERS} timers at once: stopping (a handler that sets a timer for every event?)");
                        return Err(rt_err(STOP));
                    }
                    let id = s.next_timer;
                    s.next_timer += 1;
                    s.timers.push(Timer { id, due: Instant::now() + d, every: repeat.then_some(d), cron: None, f });
                    Ok(id)
                })?,
            )?;
        }

        let st = self.state.clone();
        swarm.set(
            "cron",
            lua.create_function(move |_, (spec, f): (String, Function)| {
                if st.borrow().phase == Phase::Config {
                    return Err(rt_err("swarm.cron isn't available while init.lua loads (use it in a script or a service)"));
                }
                let schedule = crate::cron::Schedule::parse(&spec).map_err(|e| rt_err(format!("swarm.cron: {e}")))?;
                let d = until_next(&schedule).ok_or_else(|| rt_err(format!("swarm.cron: {spec:?} never comes")))?;
                let mut s = st.borrow_mut();
                let id = s.next_timer;
                s.next_timer += 1;
                s.timers.push(Timer { id, due: Instant::now() + d, every: None, cron: Some(schedule), f });
                Ok(id)
            })?,
        )?;
        swarm.set(
            "cron_next",
            lua.create_function(move |_, spec: String| {
                let schedule = crate::cron::Schedule::parse(&spec).map_err(|e| rt_err(format!("swarm.cron_next: {e}")))?;
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                Ok(schedule.next_after(now))
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "cancel",
            lua.create_function(move |_, id: u64| {
                let mut s = st.borrow_mut();
                let before = s.timers.len();
                s.timers.retain(|t| t.id != id);
                Ok(s.timers.len() < before)
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "active",
            lua.create_function(move |_, id: u64| Ok(st.borrow().timers.iter().any(|t| t.id == id)))?,
        )?;

        // swarm.stop ends the Lua that called it right away.
        let st = self.state.clone();
        swarm.set(
            "stop",
            lua.create_function(move |_, code: Option<i32>| -> mlua::Result<()> {
                st.borrow_mut().stop = Some(code.unwrap_or(0));
                Err(rt_err(STOP))
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "sleep",
            lua.create_async_function(move |lua, secs: f64| {
                let st = st.clone();
                async move {
                    let d = seconds(secs).map_err(|_| rt_err(format!("swarm.sleep: bad duration {secs}")))?;
                    idle_until(&lua, &st, tokio::time::sleep(d), None).await?;
                    Ok(())
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "wait",
            lua.create_async_function(move |lua, (name, a, b): (String, Value, Value)| {
                let st = st.clone();
                async move { wait(&lua, &st, &name, a, b).await }
            })?,
        )?;

        // ---- Sessions ----
        let conn = self.state.borrow().conn.clone();
        sessions::install(lua, &swarm, &self.state, &conn)?;

        // swarm.run(name, args): another custom action (swarm.invoke too, as in Rex).
        let st = self.state.clone();
        let run = lua.create_async_function(move |lua, (name, args): (String, Value)| {
            let st = st.clone();
            async move {
                let (f, action) = {
                    let s = st.borrow();
                    (s.action_fns.get(&name).cloned(), s.config.actions.get(&name).cloned())
                };
                let (Some(f), Some(action)) = (f, action) else {
                    return Err(rt_err(format!("swarm.run: no action named {name:?}")));
                };
                let j = args_json(&lua, args.clone())?;
                config::check_args(&action, &j).map_err(|e| rt_err(format!("swarm.run {name}: {e}")))?;
                let ctx = ctx_table(&lua, &st, "script", None)?;
                let args = match args {
                    Value::Table(t) => t,
                    _ => lua.create_table()?,
                };
                f.call_async::<Value>((ctx, args)).await
            }
        })?;
        swarm.set("run", run.clone())?;
        swarm.set("invoke", run)?;

        // ---- Questions (swarm.ui) ----
        let ui_table = lua.create_table()?;
        for (fname, pick) in [("input", false), ("pick", true)] {
            ui_table.set(
                fname,
                lua.create_async_function(move |lua, opts: Table| async move {
                    let q = question(&opts, pick).map_err(|e| rt_err(format!("swarm.ui.{fname}: {e}")))?;
                    let mut out = MultiValue::new();
                    match ui::ask(q).await {
                        ui::Answer::Text(t) => out.push_back(Value::String(lua.create_string(&t)?)),
                        ui::Answer::Other(t) => {
                            let r = lua.create_table()?;
                            r.set("text", t)?;
                            out.push_back(Value::Table(r));
                        }
                        ui::Answer::Picked(ids) => {
                            if opts.get::<Option<bool>>("multiple")?.unwrap_or(false) {
                                let t = lua.create_sequence_from(ids)?;
                                out.push_back(Value::Table(t));
                            } else if let Some(id) = ids.into_iter().next() {
                                out.push_back(Value::String(lua.create_string(&id)?));
                            } else {
                                out.push_back(Value::Nil);
                                out.push_back(Value::String(lua.create_string("cancelled")?));
                            }
                        }
                        ui::Answer::None(why) => {
                            out.push_back(Value::Nil);
                            out.push_back(Value::String(lua.create_string(why)?));
                        }
                    }
                    Ok(out)
                })?,
            )?;
        }
        swarm.set("ui", ui_table)?;

        // ---- JSON and logging ----
        let json = lua.create_table()?;
        json.set(
            "encode",
            lua.create_function(|lua, (v, opts): (Value, Option<Table>)| {
                let indent = opts.and_then(|o| o.get::<Option<bool>>("indent").ok().flatten()).unwrap_or(false);
                let strict = mlua::serde::DeserializeOptions::new().deny_unsupported_types(true).deny_recursive_tables(true);
                let v = match lua.from_value_with::<serde_json::Value>(v, strict) {
                    Ok(v) => v,
                    Err(e) => return Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(short_error(&e))?)])),
                };
                let text = if indent { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) };
                match text {
                    Ok(t) => Ok(MultiValue::from_vec(vec![Value::String(lua.create_string(&t)?)])),
                    Err(e) => Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(e.to_string())?)])),
                }
            })?,
        )?;
        json.set(
            "decode",
            lua.create_function(|lua, text: mlua::LuaString| match serde_json::from_slice::<serde_json::Value>(&text.as_bytes()) {
                Ok(v) => Ok(MultiValue::from_vec(vec![to_lua(lua, &v)?])),
                Err(e) => Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(format!("bad JSON: {e}"))?)])),
            })?,
        )?;
        swarm.set("json", json)?;

        let st = self.state.clone();
        swarm.set(
            "log",
            lua.create_function(move |_, args: MultiValue| {
                let mut v: Vec<Value> = args.into_iter().collect();
                let (level, msg) = match v.len() {
                    0 => return Ok(()),
                    1 => ("info".to_string(), v.remove(0)),
                    _ => (v.remove(0).to_string()?, v.remove(0)),
                };
                if !["debug", "info", "warn", "error"].contains(&level.as_str()) {
                    return Err(rt_err(format!("swarm.log: level is debug, info, warn or error, not {level:?}")));
                }
                if st.borrow().phase == Phase::Config {
                    return Ok(());
                }
                let msg = match msg {
                    Value::String(s) => s.to_string_lossy(),
                    other => other.to_string()?,
                };
                if level != "debug" || std::env::var_os("SWARM_DEBUG").is_some() {
                    eprintln!("[{level}] {msg}");
                }
                Ok(())
            })?,
        )?;

        // ---- What the configuration set up ----
        let st = self.state.clone();
        swarm.set(
            "bindings",
            lua.create_function(move |lua, filter: Option<Table>| {
                let get = |k: &str| filter.as_ref().and_then(|f| f.get::<Option<String>>(k).ok().flatten());
                let (key, mode, action) = (get("key"), get("mode"), get("action"));
                let list: Vec<serde_json::Value> = st
                    .borrow()
                    .config
                    .bindings
                    .iter()
                    .filter(|b| mode.as_ref().is_none_or(|m| b.mode.as_ref() == Some(m)))
                    .filter(|b| action.as_ref().is_none_or(|a| *a == b.action))
                    .filter(|b| key.as_ref().is_none_or(|k| *k == b.keys.join(">")))
                    .map(|b| {
                        let fn_binding = b.action.starts_with("_key_");
                        serde_json::json!({
                            "key": b.keys.join(">"),
                            "mode": b.mode,
                            "action": if fn_binding { None } else { Some(&b.action) },
                            "args": if b.args.as_object().is_some_and(|o| o.is_empty()) { None } else { Some(&b.args) },
                            "source": b.source,
                        })
                    })
                    .collect();
                let t = to_lua(lua, &serde_json::Value::Array(list))?;
                // Function bindings get their function back.
                if let Value::Table(t) = &t {
                    let s = st.borrow();
                    let fns: Vec<_> = s.config.bindings.iter().filter(|b| mode.as_ref().is_none_or(|m| b.mode.as_ref() == Some(m))).filter(|b| action.as_ref().is_none_or(|a| *a == b.action)).filter(|b| key.as_ref().is_none_or(|k| *k == b.keys.join(">"))).map(|b| s.action_fns.get(&b.action).filter(|_| b.action.starts_with("_key_")).cloned()).collect();
                    for (i, f) in fns.into_iter().enumerate() {
                        if let (Some(f), Ok(Value::Table(row))) = (f, t.get::<Value>(i + 1)) {
                            row.set("fn", f)?;
                        }
                    }
                }
                Ok(t)
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "modes",
            lua.create_function(move |lua, ()| {
                let s = st.borrow();
                let list: Vec<serde_json::Value> = s
                    .config
                    .modes
                    .iter()
                    .map(|(name, m)| {
                        let source = s.config.bindings.iter().find(|b| b.mode.as_ref() == Some(name)).map(|b| b.source.clone());
                        serde_json::json!({ "name": name, "exclusive": m.exclusive, "source": source })
                    })
                    .collect();
                to_lua(lua, &serde_json::Value::Array(list))
            })?,
        )?;

        // ---- Commands ----
        let raw = lua.create_table()?;
        let st = self.state.clone();
        raw.set(
            "exec",
            lua.create_async_function(move |lua, (cmd, opts): (Value, Option<Table>)| {
                let st = st.clone();
                async move {
                    let mut out = MultiValue::new();
                    let started = start_exec(&lua, &st, &cmd, opts.as_ref(), false, "swarm.exec");
                    let e = match started {
                        Ok(e) => e,
                        Err(msg) => {
                            out.push_back(Value::Nil);
                            out.push_back(Value::String(lua.create_string(msg)?));
                            return Ok(out);
                        }
                    };
                    let status = idle_until(&lua, &st, e.wait(), None).await?.expect("no deadline");
                    st.borrow_mut().execs.remove(&e.id);
                    out.push_back(Value::Table(e.result(&lua, status)?));
                    Ok(out)
                }
            })?,
        )?;
        let st = self.state.clone();
        raw.set(
            "exec_start",
            lua.create_function(move |lua, (cmd, opts): (Value, Option<Table>)| {
                let mut out = MultiValue::new();
                match start_exec(lua, &st, &cmd, opts.as_ref(), true, "swarm.exec.start") {
                    Ok(e) => out.push_back(Value::UserData(lua.create_userdata(exec::Handle { exec: e, state: st.clone() })?)),
                    Err(msg) => {
                        out.push_back(Value::Nil);
                        out.push_back(Value::String(lua.create_string(msg)?));
                    }
                }
                Ok(out)
            })?,
        )?;
        let st = self.state.clone();
        raw.set(
            "exec_session",
            lua.create_async_function(move |lua, (cmd, opts): (Value, Option<Table>)| {
                let st = st.clone();
                async move { exec_session(&lua, &st, cmd, opts).await }
            })?,
        )?;

        // ---- The app ----
        let st = self.state.clone();
        raw.set(
            "app_send",
            lua.create_async_function(move |lua, (name, args, queue): (String, Value, bool)| {
                let st = st.clone();
                async move { app_call(&lua, &st, name, args, queue).await }
            })?,
        )?;
        let st = self.state.clone();
        raw.set(
            "split",
            lua.create_async_function(move |lua, opts: Option<Table>| {
                let st = st.clone();
                async move { split(&lua, &st, opts).await }
            })?,
        )?;
        let st = self.state.clone();
        raw.set(
            "up",
            lua.create_async_function(move |lua, (spec, opts): (Value, Option<Table>)| {
                let st = st.clone();
                async move { up(&lua, &st, spec, opts).await }
            })?,
        )?;

        // ---- Other hosts ----
        raw.set("servers", lua.create_function(|_, ()| Ok(known_hosts()))?)?;
        let st = self.state.clone();
        raw.set(
            "server",
            lua.create_function(move |lua, host: String| {
                swarm_client::check_ssh_host(&host).map_err(|e| rt_err(format!("swarm.server: {e:#}")))?;
                let conn = {
                    let mut s = st.borrow_mut();
                    let primary = s.conn.clone();
                    if primary.host.as_deref() == Some(host.as_str()) {
                        primary
                    } else {
                        s.servers.entry(host.clone()).or_insert_with(|| Rc::new(Conn { host: Some(host.clone()), primary: false, client: RefCell::new(None) })).clone()
                    }
                };
                let t = lua.create_table()?;
                sessions::install(lua, &t, &st, &conn)?;
                t.set("host", host)?;
                Ok(t)
            })?,
        )?;

        // ---- The phase check every call that needs a daemon makes ----
        let st = self.state.clone();
        raw.set(
            "loadtime",
            lua.create_function(move |lua, name: String| {
                if st.borrow().phase != Phase::Config {
                    return Ok(false);
                }
                let at = here_at(lua, 2);
                st.borrow_mut().config.warn(&at, format!("{name} isn't available while init.lua loads; call it from an action, or run it in a script"));
                Ok(true)
            })?,
        )?;
        raw.set(
            "clean",
            lua.create_function(|_, e: Value| {
                Ok(match e {
                    Value::Error(e) => short_error(&e),
                    Value::String(s) => s.to_string_lossy(),
                    other => other.to_string().unwrap_or_default(),
                })
            })?,
        )?;
        raw.set("stop_marker", STOP)?;
        raw.set("app_actions", config::APP_ACTIONS.to_vec())?;

        extras::install(lua, &raw, &self.state)?;
        guards::install(lua, &raw, &self.state)?;
        packages::install(lua, &raw, &self.state)?;

        lua.globals().set("swarm", swarm)?;
        lua.load(PRELUDE).set_name("=swarm").call::<()>(raw.clone())?;
        lua.load(extras::PRELUDE).set_name("=swarm").call::<()>(raw)?;
        Ok(())
    }
}

/// Wraps the calls that need a daemon or a person: while init.lua loads they
/// return nil and a message (and the load goes on, with a warning at the
/// call's line); later, an error they raise reads `script.lua:3: message`.
const PRELUDE: &str = r#"
local raw = ...
local swarm = swarm
local pack, unpack = table.pack, table.unpack

local function wrap(name, f, keep_errors)
  return function(...)
    if raw.loadtime(name) then
      return nil, name .. " isn't available while init.lua loads"
    end
    if keep_errors then
      return f(...)
    end
    local r = pack(pcall(f, ...))
    if r[1] then
      return unpack(r, 2, r.n)
    end
    local msg = raw.clean(r[2])
    if msg == raw.stop_marker then
      error(msg, 0)
    end
    error(msg, 2)
  end
end
raw.wrap = wrap

for _, name in ipairs({ "sessions", "session", "new", "send", "send_key", "capture", "rename", "meta",
                        "kill", "remove", "status", "wait" }) do
  swarm[name] = wrap("swarm." .. name, swarm[name])
end
swarm.run = wrap("swarm.run", swarm.run, true)

-- Errors from the rest read `script.lua:3: message` too.
local function clean(name, f)
  return function(...)
    local r = pack(pcall(f, ...))
    if r[1] then
      return unpack(r, 2, r.n)
    end
    local msg = raw.clean(r[2])
    if msg == raw.stop_marker then
      error(msg, 0)
    end
    error(msg, 2)
  end
end
for _, name in ipairs({ "after", "every", "cancel", "active", "sleep", "log" }) do
  swarm[name] = clean("swarm." .. name, swarm[name])
end
swarm.json.encode = clean("swarm.json.encode", swarm.json.encode)
swarm.json.decode = clean("swarm.json.decode", swarm.json.decode)
swarm.invoke = swarm.run
swarm.ui.input = wrap("swarm.ui.input", swarm.ui.input)
swarm.ui.pick = wrap("swarm.ui.pick", swarm.ui.pick)

local exec = wrap("swarm.exec", raw.exec)
swarm.exec = setmetatable({
  start = clean("swarm.exec.start", raw.exec_start),
  session = wrap("swarm.exec.session", raw.exec_session),
}, { __call = function(_, ...) return exec(...) end })

local send = wrap("swarm.app", raw.app_send)
swarm.app = {
  perform = function(name, args) return send(name, args, false) end,
  queue = function(name, args) return send(name, args, true) end,
  actions = function() return { unpack(raw.app_actions) } end,
}
swarm.split = wrap("swarm.split", raw.split)
swarm.up = wrap("swarm.up", raw.up)
swarm.focus = function(s) return send("pane.focus", { session = s }, false) end
swarm.zoom = function(s) return send("pane.zoom", { session = s }, false) end

swarm.servers = raw.servers
local servers = {}
swarm.server = function(host)
  if servers[host] then return servers[host] end
  local t = raw.server(host)
  for k, f in pairs(t) do
    if type(f) == "function" then
      t[k] = wrap("swarm.server(" .. string.format("%q", host) .. ")." .. k, f)
    end
  end
  servers[host] = t
  return t
end
"#;

/// Timers a script may have at once: more almost always means a handler sets
/// one for every event and never cancels it.
const MAX_TIMERS: usize = 1024;

/// `swarm.on` / `swarm.wait` names: ours, Rex's, `*` (or `any`) for all.
fn event_kind(name: &str) -> Option<&'static str> {
    if name == "*" || name == "any" {
        return Some("*");
    }
    watch::canonical(name)
}

/// While a project file loads, calls that change keys or settings are skipped with a
/// warning: a repository shouldn't rebind your keys.
fn project_refuses(st: &Shared, at: &str, what: &str) -> bool {
    if st.borrow().project.is_none() {
        return false;
    }
    st.borrow_mut().config.warn(at, format!("{what}: a project's .swarm.lua defines actions; keys and settings belong in init.lua"));
    true
}

/// Starts following the daemon's events for `st`, once, if connected.
fn follow(st: &Shared) {
    let mut s = st.borrow_mut();
    if s.following {
        return;
    }
    let Some(client) = s.client() else { return };
    s.following = true;
    let ready = events::start(client, s.conn.host.clone(), s.tx.clone(), s.ports.clone());
    s.follow_ready.extend(ready);
}

/// `ctx`: where a handler, action or timer runs.
fn ctx_table(lua: &Lua, st: &Shared, origin: &str, ev_session: Option<(&str, &str)>) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let s = st.borrow();
    let (id, name) = match ev_session {
        Some((id, name)) if !id.is_empty() => (Some(id.to_string()), Some(name.to_string()).filter(|n| !n.is_empty())),
        _ => (s.session.clone(), None),
    };
    t.set("session_id", id)?;
    t.set("session_name", name)?;
    t.set("host", s.conn.host.clone())?;
    t.set("origin", origin)?;
    t.set("app_id", s.app_id.clone())?;
    if origin == "key" {
        t.set("keybinding", s.keybinding.clone())?;
    }
    Ok(t)
}

/// `ev` for a handler or `swarm.wait`.
fn event_table(lua: &Lua, ev: &watch::Event) -> mlua::Result<Value> {
    let mut fields = ev.fields.clone();
    if let Some(obj) = fields.as_object_mut() {
        obj.insert("type".into(), ev.kind.into());
        obj.insert("session_id".into(), if ev.id.is_empty() { serde_json::Value::Null } else { ev.id.clone().into() });
        obj.insert("text".into(), ev.text.clone().into());
    }
    to_lua(lua, &fields)
}

/// A Lua error from loading a file: `init.lua:3: msg` → (`init.lua:3`, `msg`).
fn split_source(msg: &str) -> (String, String) {
    let mut parts = msg.splitn(3, ':');
    if let (Some(file), Some(line), Some(rest)) = (parts.next(), parts.next(), parts.next()) {
        if file.ends_with(".lua") && line.chars().all(|c| c.is_ascii_digit()) && !line.is_empty() {
            return (format!("{file}:{line}"), rest.trim_start().to_string());
        }
    }
    (String::new(), msg.to_string())
}

/// `swarm.wait(event[, filter][, timeout])`: the next matching event, as
/// `ev, ctx`; or `nil, "timeout"`.
async fn wait(lua: &Lua, st: &Shared, name: &str, a: Value, b: Value) -> mlua::Result<MultiValue> {
    let kind = event_kind(name).ok_or_else(|| rt_err(format!("swarm.wait: no event is named {name:?} (one of {})", watch::KINDS.join(", "))))?;
    let (filter, timeout) = match (a, b) {
        (Value::Integer(n), Value::Nil) => (Value::Nil, Some(n as f64)),
        (Value::Number(n), Value::Nil) => (Value::Nil, Some(n)),
        (f, Value::Integer(n)) => (f, Some(n as f64)),
        (f, Value::Number(n)) => (f, Some(n)),
        (f, Value::Nil) => (f, None),
        (_, other) => return Err(rt_err(format!("swarm.wait: timeout must be a number of seconds, got {}", other.type_name()))),
    };
    let deadline = match timeout {
        Some(t) => Some(Instant::now() + seconds(t).map_err(|_| rt_err(format!("swarm.wait: bad timeout {t}")))?),
        None => None,
    };
    if kind == "ports" {
        st.borrow().ports.store(true, Ordering::Relaxed);
    }
    if st.borrow().client().is_none() {
        return Err(rt_err("swarm.wait: not connected to a daemon"));
    }
    follow(st);
    // A table's `session` names a session (id, prefix or name); its other
    // fields must equal the event's.
    let mut fields: Vec<(String, serde_json::Value)> = Vec::new();
    let mut session: Option<String> = None;
    let mut func: Option<Function> = None;
    match filter {
        Value::Nil => {}
        Value::Function(f) => func = Some(f),
        Value::Table(t) => {
            for pair in t.pairs::<String, Value>() {
                let (k, v) = pair?;
                if k == "session" || k == "session_id" {
                    let q = match v {
                        Value::String(s) => s.to_string_lossy(),
                        Value::Table(t) => t.get::<String>("id").map_err(|_| rt_err("swarm.wait: session must be a session id or name, or a session table"))?,
                        other => return Err(rt_err(format!("swarm.wait: session must be a session id or name, got {}", other.type_name()))),
                    };
                    let client = st.borrow().client().ok_or_else(|| rt_err("swarm.wait: not connected"))?;
                    let list = client.list().await.map_err(ext)?;
                    session = Some(swarm_client::resolve(&list, &q).map(|s| s.id.clone()).unwrap_or(q));
                } else {
                    fields.push((k, from_lua(lua, v)?));
                }
            }
        }
        other => return Err(rt_err(format!("swarm.wait: filter must be a table or a function, got {}", other.type_name()))),
    }
    // Events swarm.wait passed over before are looked at first.
    let mut held: Vec<watch::Event> = Vec::new();
    while let Some(ev) = st.borrow_mut().pending.pop() {
        held.push(ev);
    }
    let mut queue = held.into_iter();
    loop {
        let ev = match queue.next() {
            Some(ev) => ev,
            None => {
                let item = match deadline {
                    Some(d) if Instant::now() >= d => None,
                    d => next_item(st, d).await,
                };
                match item {
                    Some(Item::Event(ev)) => ev,
                    Some(Item::Lost(why)) => return Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(format!("lost: {why}"))?)])),
                    Some(other) => {
                        absorb(lua, st, other).await;
                        continue;
                    }
                    None => {
                        if deadline.is_some_and(|d| Instant::now() >= d) {
                            return Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string("timeout")?)]));
                        }
                        continue;
                    }
                }
            }
        };
        let kind_ok = kind == "*" || ev.kind == kind;
        let session_ok = match &session {
            Some(id) => ev.id == *id,
            None => st.borrow().in_scope(&ev.id),
        };
        let fields_ok = kind_ok && session_ok && fields.iter().all(|(k, v)| ev.fields.get(k) == Some(v) || (k == "type" && v.as_str() == Some(ev.kind)) || (k == "text" && v.as_str() == Some(&ev.text)));
        let mut matched = fields_ok;
        let ev_table = event_table(lua, &ev)?;
        let ctx = ctx_table(lua, st, "event", Some((&ev.id, &ev.name)))?;
        if matched {
            if let Some(f) = &func {
                matched = f.call_async::<bool>((ev_table.clone(), ctx.clone())).await.unwrap_or(false);
            }
        }
        if matched {
            // What's left of the passed-over events goes back, in order.
            let rest: Vec<watch::Event> = queue.collect();
            let mut s = st.borrow_mut();
            let mut later = Vec::new();
            while let Some(e) = s.pending.pop() {
                later.push(e);
            }
            for e in rest.into_iter().chain(later) {
                s.pending.push(e);
            }
            return Ok(MultiValue::from_vec(vec![ev_table, Value::Table(ctx)]));
        }
        st.borrow_mut().pending.push(ev);
    }
}

/// Starts a command from `swarm.exec` / `swarm.exec.start`.
fn start_exec(lua: &Lua, st: &Shared, cmd: &Value, opts: Option<&Table>, start: bool, what: &str) -> Result<Rc<exec::Exec>, String> {
    let argv = exec::argv(cmd, what)?;
    let (spec, warnings) = exec::spec(argv, opts, start, what)?;
    for w in warnings {
        if st.borrow().phase == Phase::Config {
            let at = here_at(lua, 2);
            st.borrow_mut().config.warn(&at, w);
        } else {
            eprintln!("swarmctl: warning {}: {w}", here_at(lua, 2));
        }
    }
    let (id, tx) = {
        let mut s = st.borrow_mut();
        s.next_exec += 1;
        (s.next_exec, s.tx.clone())
    };
    let e = exec::spawn(spec, id, tx)?;
    st.borrow_mut().execs.insert(id, e.clone());
    Ok(e)
}

/// `swarm.exec.session(argv, opts)`: runs a command in a session of its own
/// on the daemon's host, with the person's login shell setup, and returns
/// what it printed.
async fn exec_session(lua: &Lua, st: &Shared, cmd: Value, opts: Option<Table>) -> mlua::Result<MultiValue> {
    let what = "swarm.exec.session";
    let fail = |msg: String| -> mlua::Result<MultiValue> { Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(msg)?)])) };
    let argv = match exec::argv(&cmd, what) {
        Ok(a) => a,
        Err(e) => return fail(e),
    };
    let conn = st.borrow().conn.clone();
    let (client, _) = match sessions::live(st, &conn, what).await {
        Ok(c) => c,
        Err(e) => return fail(short_error(&e)),
    };
    let opts = match opts {
        Some(t) => t,
        None => lua.create_table()?,
    };
    let timeout = match opts.get::<Option<f64>>("timeout")? {
        Some(t) => seconds(t).map_err(|_| rt_err(format!("{what}: bad timeout {t}")))?,
        None => Duration::from_secs(10),
    };
    let max_bytes = opts.get::<Option<usize>>("max_bytes")?.unwrap_or(1024 * 1024);
    let interactive = opts.get::<Option<bool>>("interactive")?.unwrap_or(false);
    // The folder: cwd, else that of the program in `session` (Rex's `block`).
    let mut cwd: Option<String> = opts.get("cwd")?;
    let from: Option<String> = match opts.get::<Value>("session")? {
        Value::String(s) => Some(s.to_string_lossy()),
        Value::Nil => match opts.get::<Value>("block")? {
            Value::String(s) => Some(s.to_string_lossy()),
            _ => None,
        },
        _ => None,
    };
    if cwd.is_none() {
        if let Some(q) = from {
            let list = client.list().await.map_err(ext)?;
            match swarm_client::resolve(&list, &q) {
                Ok(s) => cwd = s.cwd.clone(),
                Err(e) => return fail(format!("{what}: {e}")),
            }
        }
    }
    let mut env = vec![("PAGER".to_string(), "cat".to_string()), ("GIT_PAGER".to_string(), "cat".to_string())];
    if let Some(t) = opts.get::<Option<Table>>("env")? {
        for pair in t.pairs::<String, String>() {
            let (k, v) = pair.map_err(|_| rt_err(format!("{what}: env maps names to strings")))?;
            env.retain(|(n, _)| *n != k);
            env.push((k, v));
        }
    }
    let marker = format!("__swarm_exec_{:x}{:x}__", std::process::id(), crate::now_ms());
    let script = exec::session_script(&argv, &marker);
    let shell = if interactive { "exec \"${SHELL:-/bin/sh}\" -i -l -c \"$1\"" } else { "exec \"${SHELL:-/bin/sh}\" -l -c \"$1\"" };
    let mut ui = BTreeMap::new();
    ui.insert("created_by".to_string(), "swarmctl".to_string());
    ui.insert("exec".to_string(), "true".to_string());
    let create = swarm_proto::CreateOpts {
        command: vec!["/bin/sh".into(), "-c".into(), shell.into(), "sh".into(), script],
        cwd,
        env,
        size: swarm_proto::Size { cols: 200, rows: 50 },
        name: Some(format!("exec: {}", argv.join(" ")).chars().take(60).collect()),
        ui,
    };
    let info = match client.create(create).await {
        Ok(i) => i,
        Err(e) => return fail(format!("{what}: {e:#}")),
    };
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let mut code = -1;
    loop {
        let list = client.list().await.map_err(ext)?;
        match list.iter().find(|s| s.id == info.id).map(|s| s.state.clone()) {
            Some(SessionState::Exited { code: c, .. }) => {
                code = c.unwrap_or(-1);
                break;
            }
            None => break,
            Some(SessionState::Running) => {}
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = client.kill(&info.id, libc::SIGTERM).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            break;
        }
        idle_until(lua, st, tokio::time::sleep(Duration::from_millis(40)), None).await?;
    }
    let text = crate::history_text(&client, &info.id).await.unwrap_or_default();
    let _ = client.remove(&info.id).await;
    let mut output = exec::after_marker(&text, &marker);
    let truncated = output.len() > max_bytes;
    if truncated {
        let mut cut = max_bytes;
        while !output.is_char_boundary(cut) {
            cut -= 1;
        }
        output.truncate(cut);
    }
    let r = lua.create_table()?;
    r.set("code", if timed_out { -1 } else { code })?;
    r.set("output", output)?;
    r.set("timed_out", timed_out)?;
    r.set("truncated", truncated)?;
    r.set("ok", code == 0 && !timed_out)?;
    Ok(MultiValue::from_vec(vec![Value::Table(r)]))
}

/// Sends an app action now, through the daemon.
async fn send_app_action(st: &Shared, q: Queued) -> mlua::Result<u32> {
    let (client, app) = {
        let s = st.borrow();
        (s.client(), s.app_id.clone())
    };
    let client = client.ok_or_else(|| rt_err("swarm.app: not connected to a daemon"))?;
    let args = serde_json::to_string(&q.args).map_err(rt_err)?;
    let msg = AppMsg { kind: AppMsgKind::Action, name: q.name, session: q.session, app, args };
    client.send_app(msg).await.map_err(|e| rt_err(format!("swarm.app: {e:#}")))
}

/// `swarm.app.perform` / `swarm.app.queue`: asks the app to perform one of its actions.
async fn app_call(lua: &Lua, st: &Shared, name: String, args: Value, queue: bool) -> mlua::Result<MultiValue> {
    if !(config::APP_ACTIONS.contains(&name.as_str()) || name.contains(':')) {
        return Err(rt_err(format!("swarm.app: the app has no action {name:?} (swarm.app.actions() lists them)")));
    }
    let mut args = args_json(lua, args)?;
    if !args.is_object() {
        return Err(rt_err("swarm.app: arguments must be a table"));
    }
    // `session` names the pane the action is for: the current session by default.
    let session = match args.as_object_mut().and_then(|o| o.remove("session")) {
        Some(serde_json::Value::String(q)) => {
            let client = st.borrow().client().ok_or_else(|| rt_err("swarm.app: not connected to a daemon"))?;
            let list = client.list().await.map_err(ext)?;
            Some(swarm_client::resolve(&list, &q).map_err(|e| rt_err(format!("swarm.app {name}: {e}")))?.id.clone())
        }
        Some(serde_json::Value::Object(o)) => o.get("id").and_then(|v| v.as_str()).map(str::to_string),
        Some(_) => return Err(rt_err(format!("swarm.app {name}: session must be a session id or name"))),
        None => st.borrow().session.clone(),
    };
    let q = Queued { name, session, args };
    if queue {
        if let Some(list) = st.borrow_mut().queued.as_mut() {
            list.push(q);
            return Ok(MultiValue::from_vec(vec![Value::Boolean(true)]));
        }
    }
    let n = send_app_action(st, q).await?;
    if n == 0 {
        let place = st.borrow().conn.host.clone().unwrap_or_else(|| "this machine".into());
        return Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(format!("no app is connected to the daemon on {place}"))?)]));
    }
    Ok(MultiValue::from_vec(vec![Value::Boolean(true)]))
}

/// `swarm.split{ direction, … }`: a new session in a pane beside the current one.
async fn split(lua: &Lua, st: &Shared, opts: Option<Table>) -> mlua::Result<MultiValue> {
    let opts = match opts {
        Some(t) => t,
        None => lua.create_table()?,
    };
    let direction = opts.get::<Option<String>>("direction")?.unwrap_or_else(|| "right".into());
    if !["left", "right", "up", "down"].contains(&direction.as_str()) {
        return Err(rt_err(format!("swarm.split: direction is left, right, up or down, not {direction:?}")));
    }
    let focus = opts.get::<Option<bool>>("focus")?.unwrap_or(true);
    let beside = match opts.get::<Value>("beside")? {
        Value::Nil => st.borrow().session.clone(),
        Value::String(s) => {
            let client = st.borrow().client().ok_or_else(|| rt_err("swarm.split: not connected"))?;
            let list = client.list().await.map_err(ext)?;
            Some(swarm_client::resolve(&list, &s.to_string_lossy()).map_err(|e| rt_err(format!("swarm.split: {e}")))?.id.clone())
        }
        Value::Table(t) => t.get::<Option<String>>("id")?,
        other => return Err(rt_err(format!("swarm.split: beside must be a session, got {}", other.type_name()))),
    };
    let conn = st.borrow().conn.clone();
    let (info, host, pending) = sessions::create_session(lua, st, &conn, &opts, "swarm.split", false).await?;
    let mut args = serde_json::json!({ "direction": direction, "focus": focus });
    if let Some(b) = beside {
        args["beside"] = b.into();
    }
    let n = send_app_action(st, Queued { name: "pane.open".into(), session: Some(info.id.clone()), args }).await?;
    if let Some((client, cmd)) = pending {
        // Typed once the app shows the pane, so the command's output shows in it.
        let app_wait = if n > 0 { std::time::Duration::from_secs(10) } else { std::time::Duration::ZERO };
        sessions::type_when_ready(&client, &info.id, &cmd, app_wait).await?;
    }
    let mut out = vec![to_lua(lua, &session_json(&info, host.as_deref()))?];
    if n == 0 {
        out.push(Value::String(lua.create_string("no app is connected to show it")?));
    }
    Ok(MultiValue::from_vec(out))
}

/// `swarm.up(layout[, opts])`: starts a layout (a name from
/// ~/.config/swarm/layouts, or a table shaped like one) and returns its sessions.
async fn up(lua: &Lua, st: &Shared, spec: Value, opts: Option<Table>) -> mlua::Result<Value> {
    let (layout, title) = match spec {
        Value::String(name) => {
            let name = name.to_string_lossy();
            let path = crate::layout::path_of(&name).map_err(ext)?;
            let text = std::fs::read_to_string(&path).map_err(|e| rt_err(format!("swarm.up: read {}: {e}", path.display())))?;
            let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name);
            (crate::layout::parse(&text).map_err(ext)?, title)
        }
        Value::Table(t) => {
            let mut j = from_lua(lua, Value::Table(t))?;
            let title = j.get("name").and_then(|v| v.as_str()).unwrap_or("lua").to_string();
            if let Some(o) = j.as_object_mut() {
                o.remove("name");
                if let Some(tabs) = o.remove("tabs") {
                    o.insert("tab".into(), tabs);
                }
                if let Some(serde_json::Value::Array(tabs)) = o.get_mut("tab") {
                    for tab in tabs {
                        if let Some(t) = tab.as_object_mut() {
                            if let Some(p) = t.remove("panes") {
                                t.insert("pane".into(), p);
                            }
                        }
                    }
                }
            }
            let layout: crate::layout::Layout = serde_json::from_value(j).map_err(|e| rt_err(format!("swarm.up: {e}")))?;
            (layout, title)
        }
        other => return Err(rt_err(format!("swarm.up: expected a layout name or table, got {}", other.type_name()))),
    };
    let host: Option<String> = match &opts {
        Some(o) => o.get("host")?,
        None => None,
    };
    let (primary_host, client) = {
        let s = st.borrow();
        (s.conn.host.clone(), s.client())
    };
    let host = host.or(primary_host.clone());
    let plan = crate::layout::plan(&layout, host.as_deref()).map_err(ext)?;
    let local = client.map(|c| (&primary_host, c));
    let started = crate::start_layout(&plan, &title, local).await.map_err(ext)?;
    let list: Vec<serde_json::Value> = started
        .iter()
        .map(|(p, info)| {
            if p.host == primary_host {
                st.borrow_mut().hear(&info.id);
            }
            session_json(info, p.host.as_deref())
        })
        .collect();
    to_lua(lua, &serde_json::Value::Array(list))
}

/// A `swarm.ui` question from its table.
fn question(t: &Table, pick: bool) -> Result<ui::Question, String> {
    let s = |k: &str| -> Result<Option<String>, String> { t.get::<Option<String>>(k).map_err(|_| format!("{k} must be a string")) };
    let title = s("title")?.ok_or("title is required")?;
    let timeout = match t.get::<Option<f64>>("timeout").map_err(|_| "timeout must be a number of seconds".to_string())? {
        None => ui::DEFAULT_TIMEOUT,
        Some(secs) if secs > 0.0 => seconds(secs).map_err(|_| format!("bad timeout {secs}"))?.min(ui::MAX_TIMEOUT),
        Some(secs) => return Err(format!("bad timeout {secs}")),
    };
    let multiple = t.get::<Option<bool>>("multiple").map_err(|_| "multiple must be true or false".to_string())?.unwrap_or(false);
    let items = if pick {
        let list: Table = t.get("items").map_err(|_| "items is required: a list".to_string())?;
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for v in list.sequence_values::<Value>() {
            let v = v.map_err(|e| e.to_string())?;
            let item = match v {
                Value::String(x) => {
                    let x = x.to_string_lossy();
                    ui::Item { id: x.clone(), title: x, subtitle: None, detail: None, selected: false }
                }
                Value::Table(it) => {
                    let g = |k: &str| it.get::<Option<String>>(k).map_err(|_| format!("item {k} must be a string"));
                    let id = g("id")?.ok_or("every item needs an id")?;
                    let selected = it.get::<Option<bool>>("selected").ok().flatten().unwrap_or(false);
                    if selected && !multiple {
                        return Err("selected only goes with multiple = true".into());
                    }
                    ui::Item { title: g("title")?.unwrap_or_else(|| id.clone()), id, subtitle: g("subtitle")?, detail: g("detail")?, selected }
                }
                other => return Err(format!("an item must be a string or a table, not {}", other.type_name())),
            };
            if !seen.insert(item.id.clone()) {
                return Err(format!("two items have the id {:?}", item.id));
            }
            items.push(item);
        }
        if items.is_empty() {
            return Err("items is empty: there's nothing to pick".into());
        }
        if items.len() > ui::MAX_ITEMS {
            return Err(format!("at most {} items", ui::MAX_ITEMS));
        }
        Some(items)
    } else {
        None
    };
    let allow_other = pick && t.get::<Option<bool>>("allow_other").map_err(|_| "allow_other must be true or false".to_string())?.unwrap_or(false);
    if allow_other && multiple {
        return Err("allow_other doesn't go with multiple = true".into());
    }
    Ok(ui::Question { title, placeholder: s("placeholder")?, value: s("value")?, confirm: s("confirm")?, timeout, items, multiple, allow_other })
}

/// The longest wait a timer or `swarm.sleep` takes: longer ones are cut to this.
const MAX_WAIT: Duration = Duration::from_secs(366 * 24 * 3600);

/// Seconds from Lua as a duration: not negative, NaN or infinite; at most [`MAX_WAIT`].
pub(crate) fn seconds(secs: f64) -> Result<Duration, ()> {
    if !(secs.is_finite() && secs >= 0.0) {
        return Err(());
    }
    Ok(Duration::try_from_secs_f64(secs).unwrap_or(MAX_WAIT).min(MAX_WAIT))
}

pub(crate) fn ext(e: anyhow::Error) -> mlua::Error {
    rt_err(format!("{e:#}"))
}

fn lua_anyhow(e: mlua::Error) -> anyhow::Error {
    anyhow::anyhow!("{}", short_error(&e))
}

/// A Lua error as one line: the message, without Rust's wrapping and the traceback.
pub fn short_error(e: &mlua::Error) -> String {
    match e {
        mlua::Error::CallbackError { cause, .. } => short_error(cause),
        mlua::Error::WithContext { cause, .. } => short_error(cause),
        mlua::Error::RuntimeError(m) | mlua::Error::SyntaxError { message: m, .. } => {
            let first = m.lines().next().unwrap_or(m);
            shorten_paths(first)
        }
        other => {
            let s = other.to_string();
            shorten_paths(s.lines().next().unwrap_or(&s))
        }
    }
}

/// `/Users/me/.config/swarm/keys.lua:2: …` → `keys.lua:2: …`.
fn shorten_paths(msg: &str) -> String {
    let Some((head, rest)) = msg.split_once(':') else { return msg.to_string() };
    if head.contains('/') && rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        let file = Path::new(head).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        return format!("{file}:{rest}");
    }
    msg.to_string()
}

/// A handler or timer failed: printed, and fatal only with --fail-fast.
fn report(e: &mlua::Error, opts: &DoOpts) -> Result<()> {
    eprintln!("Error: {}", short_error(e));
    if opts.fail_fast {
        return Err(crate::Exit(1, "stopped at the first failure (--fail-fast)".into()).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
