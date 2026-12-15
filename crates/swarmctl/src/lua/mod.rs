//! Lua configuration and automation: `~/.config/swarm/init.lua` (key bindings,
//! modes, custom actions, settings) and scripts run with `swarmctl do`, which
//! can drive sessions and react to their events.
//!
//! The API is the `swarm` table. See `docs/LUA.md` for the reference.

pub mod config;
pub mod keyspec;
pub mod ui;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use mlua::{Function, Lua, LuaSerdeExt, MultiValue, Table, Value};
use swarm_client::Client;
use swarm_proto::{CreateOpts, MetaUpdate, SessionInfo, SessionState, Size};
use tokio::time::Instant;

use crate::watch::{self, Watcher};
use config::{Action, Config};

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
    f: Function,
}

struct State {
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
    client: Option<Client>,
    host: Option<String>,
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

type Shared = Rc<RefCell<State>>;

fn rt_err(msg: impl std::fmt::Display) -> mlua::Error {
    mlua::Error::runtime(msg)
}

/// `init.lua:3`: where the Lua code calling into Rust is.
fn here(lua: &Lua) -> String {
    lua.inspect_stack(1, |d| {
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
        "created_ms": s.created_ms,
        "last_output_ms": s.last_output_ms,
        "last_input_ms": s.last_input_ms,
        "host": host,
    })
}

impl Runtime {
    pub fn new(client: Option<Client>, host: Option<String>, session: Option<String>) -> Result<Runtime> {
        let lua = Lua::new();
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
            client,
            host,
        }));
        let rt = Runtime { lua, state };
        rt.install().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(rt)
    }

    /// Loads `path` as the configuration. Bad calls are recorded and skipped;
    /// a Lua error (a syntax error, say) fails the whole load, recorded too.
    pub async fn load_config(&self, path: &Path) -> Config {
        {
            let mut st = self.state.borrow_mut();
            st.phase = Phase::Config;
            st.config = Config { path: path.display().to_string(), ..Config::default() };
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
                    self.state.borrow_mut().config.error("", msg);
                    // Like a reload that fails: nothing from this load is kept.
                    let mut st = self.state.borrow_mut();
                    let diags = std::mem::take(&mut st.config.diagnostics);
                    st.config = Config { path: path.display().to_string(), exists: true, diagnostics: diags, ..Config::default() };
                    st.action_fns.clear();
                }
            }
        }
        let mut st = self.state.borrow_mut();
        st.config.finish();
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

    /// Runs custom action `name` with `args` (already checked), as `origin`.
    pub async fn run_action(&self, name: &str, args: serde_json::Value, origin: &str) -> Result<Option<serde_json::Value>> {
        let f = self.state.borrow().action_fns.get(name).cloned();
        let Some(f) = f else { bail!("no action named {name:?} in {}", config_path().display()) };
        let ctx = self.ctx(origin, None)?;
        let args = to_lua(&self.lua, &args).map_err(lua_anyhow)?;
        let args = match args {
            Value::Table(t) => t,
            _ => self.lua.create_table().map_err(lua_anyhow)?,
        };
        let out: Value = f.call_async((ctx, args)).await.map_err(lua_anyhow)?;
        if matches!(out, Value::Nil) {
            return Ok(None);
        }
        Ok(Some(from_lua(&self.lua, out).map_err(lua_anyhow)?))
    }

    fn ctx(&self, origin: &str, ev_session: Option<(&str, &str)>) -> Result<Table> {
        let t = self.lua.create_table().map_err(lua_anyhow)?;
        let st = self.state.borrow();
        let (id, name) = match ev_session {
            Some((id, name)) => (Some(id.to_string()), Some(name.to_string())),
            None => (st.session.clone(), None),
        };
        t.set("session_id", id).map_err(lua_anyhow)?;
        t.set("session_name", name).map_err(lua_anyhow)?;
        t.set("host", st.host.clone()).map_err(lua_anyhow)?;
        t.set("origin", origin).map_err(lua_anyhow)?;
        Ok(t)
    }

    /// Runs a script file; `args` become `swarm.args`.
    pub async fn run_script(&self, path: &Path, args: &[String]) -> Result<()> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let swarm: Table = self.lua.globals().get("swarm").map_err(lua_anyhow)?;
        let t = self.lua.create_table().map_err(lua_anyhow)?;
        for (i, a) in args.iter().enumerate() {
            t.set(i + 1, a.as_str()).map_err(lua_anyhow)?;
            if let Some((k, v)) = a.split_once('=') {
                t.set(k, v).map_err(lua_anyhow)?;
            }
        }
        swarm.set("args", t).map_err(lua_anyhow)?;
        if let Some(dir) = path.parent() {
            self.set_require_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir }).map_err(lua_anyhow)?;
        }
        self.lua
            .load(text)
            .set_name(format!("@{}", path.display()))
            .exec_async()
            .await
            .map_err(|e| anyhow::anyhow!("{}", short_error(&e)))
    }

    /// Whether the script asked to hear events or set timers, so it keeps running.
    pub fn has_work(&self) -> bool {
        let st = self.state.borrow();
        st.stop.is_none() && (!st.handlers.is_empty() || !st.timers.is_empty())
    }

    pub fn stopped(&self) -> Option<i32> {
        self.state.borrow().stop
    }

    /// Runs handlers and timers until the script stops. Returns the exit status.
    pub async fn listen(&self, opts: &DoOpts) -> Result<i32> {
        let client = self.state.borrow().client.clone().context("not connected")?;
        let scope = if opts.all { None } else { self.state.borrow().session.clone() };
        let mut watcher = Watcher::start(&client).await?;
        {
            let st = self.state.borrow();
            let n = st.handlers.len();
            let what = match &scope {
                Some(id) => format!("session {}", watcher.session(id).map(|s| s.display_name().to_string()).unwrap_or_else(|| id.clone())),
                None => "every session".to_string(),
            };
            if n > 0 {
                eprintln!("listening: {n} handler{}, {what}; Ctrl-C to stop", if n == 1 { "" } else { "s" });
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
            let no_handlers = self.state.borrow().handlers.is_empty();
            tokio::select! {
                _ = &mut ctrl_c => return Ok(130),
                _ = sleep => {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Ok(0);
                    }
                    self.run_due_timers(opts).await?;
                }
                evs = watcher.next(&client), if !no_handlers => {
                    for ev in evs? {
                        if scope.as_ref().is_some_and(|s| *s != ev.id) {
                            continue;
                        }
                        self.dispatch(&ev, opts).await?;
                        if ev.kind == "removed" && scope.is_some() {
                            return Ok(self.stopped().unwrap_or(0));
                        }
                        if self.stopped().is_some() {
                            break;
                        }
                    }
                }
            }
        }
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
            if let Err(e) = f.call_async::<()>(()).await {
                report(&e, opts)?;
            }
            if self.stopped().is_some() {
                break;
            }
        }
        Ok(())
    }

    async fn dispatch(&self, ev: &watch::Event, opts: &DoOpts) -> Result<()> {
        let handlers: Vec<Function> = self
            .state
            .borrow()
            .handlers
            .iter()
            .filter(|(k, _)| *k == "*" || *k == ev.kind)
            .map(|(_, f)| f.clone())
            .collect();
        if handlers.is_empty() {
            return Ok(());
        }
        let mut fields = ev.fields.clone();
        if let Some(obj) = fields.as_object_mut() {
            obj.insert("type".into(), ev.kind.into());
            obj.insert("session_id".into(), ev.id.clone().into());
            obj.insert("text".into(), ev.text.clone().into());
        }
        let ev_table = to_lua(&self.lua, &fields).map_err(lua_anyhow)?;
        let ctx = self.ctx("event", Some((&ev.id, &ev.name)))?;
        // API calls in a handler act on the event's session.
        let saved = self.state.borrow_mut().session.replace(ev.id.clone());
        for f in handlers {
            let r = f.call_async::<()>((ctx.clone(), ev_table.clone())).await;
            if let Err(e) = r {
                if let Err(fatal) = report(&e, opts) {
                    self.state.borrow_mut().session = saved;
                    return Err(fatal);
                }
            }
            if self.stopped().is_some() {
                break;
            }
        }
        self.state.borrow_mut().session = saved;
        Ok(())
    }

    fn install(&self) -> mlua::Result<()> {
        let lua = &self.lua;
        let swarm = lua.create_table()?;
        swarm.set("version", swarm_proto::VERSION)?;
        swarm.set("config_path", config_path().display().to_string())?;
        swarm.set("host", self.state.borrow().host.clone())?;
        swarm.set("args", lua.create_table()?)?;

        // ---- Configuration (init.lua only) ----
        let st = self.state.clone();
        swarm.set(
            "bind",
            lua.create_function(move |lua, args: MultiValue| {
                let at = here(lua);
                config_only(&st, "swarm.bind")?;
                let mut args = args.into_iter();
                let key = args.next().unwrap_or(Value::Nil);
                let target = args.next().unwrap_or(Value::Nil);
                let extra = args.next().unwrap_or(Value::Nil);
                let mut s = st.borrow_mut();
                let Value::String(key) = key else {
                    s.config.error(&at, format!("swarm.bind: expected a string, got {}", key.type_name()));
                    return Ok(());
                };
                let key = key.to_string_lossy();
                let spec = match config::parse_key(&key) {
                    Ok(spec) => spec,
                    Err(e) => {
                        s.config.error(&at, format!("swarm.bind: {e}"));
                        return Ok(());
                    }
                };
                let action = match target {
                    Value::String(a) => a.to_string_lossy(),
                    Value::Function(f) => {
                        if spec.mode.is_some() {
                            s.config.error(&at, "swarm.bind: a binding in a mode must name an action; define one with swarm.action");
                            return Ok(());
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
                        return Ok(());
                    }
                };
                if !matches!(extra, Value::Nil | Value::Table(_)) {
                    s.config.error(&at, format!("swarm.bind: arguments must be a table, got {}", extra.type_name()));
                    return Ok(());
                }
                drop(s);
                let args = match args_json(lua, extra) {
                    Ok(a) => a,
                    Err(e) => {
                        st.borrow_mut().config.error(&at, format!("swarm.bind: arguments: {e}"));
                        return Ok(());
                    }
                };
                st.borrow_mut().config.bind(spec, action, args, &at);
                Ok(())
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "unbind",
            lua.create_function(move |lua, (key, action): (Value, Value)| {
                let at = here(lua);
                config_only(&st, "swarm.unbind")?;
                // Everything is read before borrowing the state: a table's metamethods could
                // call back into swarm.*.
                enum Unbind {
                    Key(keyspec::KeySpec, Option<String>),
                    Mode(String),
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
                    Value::Table(t) => match t.get::<Option<String>>("mode") {
                        Ok(Some(m)) => Ok(Unbind::Mode(m)),
                        _ => Err("swarm.unbind: expected a key, or a table with mode = \"name\"".to_string()),
                    },
                    other => Err(format!("swarm.unbind: expected a string, got {}", other.type_name())),
                };
                let mut s = st.borrow_mut();
                match what {
                    Ok(Unbind::Key(spec, action)) => s.config.unbind(spec, action, &at),
                    Ok(Unbind::Mode(m)) => s.config.remove_mode(&m),
                    Err(e) => s.config.error(&at, e),
                }
                Ok(())
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "mode",
            lua.create_function(move |lua, (name, opts): (Value, Value)| {
                let at = here(lua);
                config_only(&st, "swarm.mode")?;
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
                config_only(&st, "swarm.action")?;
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

        // ---- Events and timers (scripts) ----
        let st = self.state.clone();
        swarm.set(
            "on",
            lua.create_function(move |lua, (name, f): (String, Function)| {
                if st.borrow().phase == Phase::Config {
                    let at = here(lua);
                    st.borrow_mut().config.warn(&at, "swarm.on: handlers belong in scripts run with swarmctl do, not init.lua");
                    return Ok(());
                }
                let kind = if name == "*" || name == "any" {
                    "*"
                } else {
                    match watch::canonical(&name) {
                        Some(k) => k,
                        None => {
                            eprintln!("swarmctl: warning {}: swarm.on: no event is named {name:?} (one of {})", here(lua), watch::KINDS.join(", "));
                            return Ok(());
                        }
                    }
                };
                st.borrow_mut().handlers.push((kind, f));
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
                    let id = s.next_timer;
                    s.next_timer += 1;
                    s.timers.push(Timer { id, due: Instant::now() + d, every: repeat.then_some(d), f });
                    Ok(id)
                })?,
            )?;
        }

        let st = self.state.clone();
        swarm.set(
            "cancel",
            lua.create_function(move |_, id: u64| {
                st.borrow_mut().timers.retain(|t| t.id != id);
                Ok(())
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "stop",
            lua.create_function(move |_, code: Option<i32>| {
                st.borrow_mut().stop = Some(code.unwrap_or(0));
                Ok(())
            })?,
        )?;

        swarm.set(
            "sleep",
            lua.create_async_function(|_, secs: f64| async move {
                let d = seconds(secs).map_err(|_| rt_err(format!("swarm.sleep: bad duration {secs}")))?;
                tokio::time::sleep(d).await;
                Ok(())
            })?,
        )?;

        // ---- Sessions ----
        let st = self.state.clone();
        swarm.set(
            "sessions",
            lua.create_async_function(move |lua, ()| {
                let st = st.clone();
                async move {
                    let (client, host) = live(&st, "swarm.sessions")?;
                    let list = client.list().await.map_err(ext)?;
                    let v: Vec<serde_json::Value> = list.iter().map(|s| session_json(s, host.as_deref())).collect();
                    to_lua(&lua, &serde_json::Value::Array(v))
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "session",
            lua.create_async_function(move |lua, q: Value| {
                let st = st.clone();
                async move {
                    let (client, host) = live(&st, "swarm.session")?;
                    let list = client.list().await.map_err(ext)?;
                    let query = match q {
                        Value::Nil => match st.borrow().session.clone() {
                            Some(id) => id,
                            None => return Ok(Value::Nil),
                        },
                        Value::String(s) => s.to_string_lossy(),
                        Value::Table(t) => t.get::<Option<String>>("session")?.unwrap_or_default(),
                        other => return Err(rt_err(format!("swarm.session: expected a session id or name, got {}", other.type_name()))),
                    };
                    match swarm_client::resolve(&list, &query) {
                        Ok(s) => to_lua(&lua, &session_json(s, host.as_deref())),
                        Err(_) => Ok(Value::Nil),
                    }
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "new",
            lua.create_async_function(move |lua, opts: Option<Table>| {
                let st = st.clone();
                async move {
                    let (client, host) = live(&st, "swarm.new")?;
                    let opts = match opts {
                        Some(t) => t,
                        None => lua.create_table()?,
                    };
                    let command = match opts.get::<Value>("command")? {
                        Value::Nil => Vec::new(),
                        Value::String(s) => vec!["/bin/sh".to_string(), "-c".to_string(), s.to_string_lossy()],
                        Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<Vec<_>>>()?,
                        other => return Err(rt_err(format!("swarm.new: command must be a string or a list, got {}", other.type_name()))),
                    };
                    let run: Option<String> = opts.get("run")?;
                    if let Some(r) = &run {
                        swarm_proto::check_restart_command(r).map_err(|why| rt_err(format!("swarm.new: run {r:?}: {why}")))?;
                    }
                    let mut env = Vec::new();
                    if let Some(t) = opts.get::<Option<Table>>("env")? {
                        for pair in t.pairs::<String, String>() {
                            env.push(pair?);
                        }
                    }
                    let mut ui: BTreeMap<String, String> = BTreeMap::new();
                    ui.insert("created_by".into(), "swarmctl".into());
                    if opts.get::<Option<bool>>("open")?.unwrap_or(true) {
                        ui.insert("auto_attach".into(), "true".into());
                    }
                    if let Some(g) = opts.get::<Option<String>>("group")? {
                        ui.insert("group".into(), g);
                    }
                    if let Some(t) = opts.get::<Option<Table>>("meta")? {
                        for pair in t.pairs::<String, String>() {
                            let (k, v) = pair?;
                            ui.insert(k, v);
                        }
                    }
                    if let Some(r) = &run {
                        ui.insert(swarm_proto::META_RESTART.into(), r.clone());
                    }
                    let cwd: Option<String> = opts.get("cwd")?;
                    let cwd = cwd.map(|c| match c.strip_prefix("~/") {
                        Some(rest) if host.is_none() => home().join(rest).display().to_string(),
                        _ => c,
                    });
                    let create = CreateOpts {
                        command,
                        cwd,
                        env,
                        size: Size { cols: 120, rows: 32 },
                        name: opts.get("name")?,
                        ui,
                    };
                    let info = client.create(create).await.map_err(ext)?;
                    if let Some(cmd) = run {
                        // Typed once the shell has drawn its prompt, as `swarmctl up` does.
                        let deadline = Instant::now() + Duration::from_secs(10);
                        while Instant::now() < deadline {
                            if client.list().await.is_ok_and(|v| v.iter().any(|s| s.id == info.id && s.last_output_ms > 0)) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        client.write(&info.id, format!("{cmd}\r").into_bytes()).await.map_err(ext)?;
                    }
                    to_lua(&lua, &session_json(&info, host.as_deref()))
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "send",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                async move {
                    let (text, enter, sess) = match v {
                        Value::String(s) => (s.to_string_lossy(), false, None),
                        Value::Table(t) => (
                            t.get::<Option<String>>("text")?.unwrap_or_default(),
                            t.get::<Option<bool>>("enter")?.unwrap_or(false),
                            t.get::<Option<String>>("session")?,
                        ),
                        other => return Err(rt_err(format!("swarm.send: expected text or a table, got {}", other.type_name()))),
                    };
                    let (client, id) = target(&st, "swarm.send", sess).await?;
                    let mut data = text.into_bytes();
                    if enter {
                        data.push(b'\r');
                    }
                    if !data.is_empty() {
                        client.write(&id, data).await.map_err(ext)?;
                    }
                    Ok(())
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "send_key",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                async move {
                    let (keys, sess) = match v {
                        Value::String(s) => (vec![s.to_string_lossy()], None),
                        Value::Table(t) => {
                            let mut keys: Vec<String> = match t.get::<Value>("keys")? {
                                Value::Table(k) => k.sequence_values::<String>().collect::<mlua::Result<_>>()?,
                                _ => Vec::new(),
                            };
                            if let Some(k) = t.get::<Option<String>>("key")? {
                                keys.push(k);
                            }
                            (keys, t.get::<Option<String>>("session")?)
                        }
                        other => return Err(rt_err(format!("swarm.send_key: expected a key or a table, got {}", other.type_name()))),
                    };
                    let (client, id) = target(&st, "swarm.send_key", sess).await?;
                    let app_cursor = if keys.iter().any(|k| crate::keys::mode_dependent(k)) {
                        client.screen(&id).await.map(|c| c.application_cursor).unwrap_or(false)
                    } else {
                        false
                    };
                    let mut data = Vec::new();
                    for k in &keys {
                        data.extend(crate::keys::encode(k, app_cursor).map_err(|e| rt_err(format!("swarm.send_key: {e}")))?);
                    }
                    client.write(&id, data).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "capture",
            lua.create_async_function(move |lua, v: Value| {
                let st = st.clone();
                async move {
                    let (sess, unwrap) = session_and_flag(&v, "unwrap")?;
                    let (client, id) = target(&st, "swarm.capture", sess).await?;
                    let screen = client.screen(&id).await.map_err(ext)?;
                    let lines = crate::screen_lines(&screen, unwrap);
                    let j = serde_json::json!({
                        "lines": lines,
                        "text": lines.join("\n"),
                        "cols": screen.size.cols,
                        "rows": screen.size.rows,
                        "cursor": { "row": screen.cursor.0, "col": screen.cursor.1 },
                        "alt_screen": screen.alt_screen,
                    });
                    to_lua(&lua, &j)
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "rename",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                async move {
                    let (name, sess) = match v {
                        Value::String(s) => (s.to_string_lossy(), None),
                        Value::Table(t) => (t.get::<Option<String>>("name")?.unwrap_or_default(), t.get::<Option<String>>("session")?),
                        other => return Err(rt_err(format!("swarm.rename: expected a name or a table, got {}", other.type_name()))),
                    };
                    let (client, id) = target(&st, "swarm.rename", sess).await?;
                    let name = if name.is_empty() { None } else { Some(name) };
                    client.set_meta(&id, MetaUpdate { name: Some(name), ui: BTreeMap::new() }).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "meta",
            lua.create_async_function(move |lua, v: Option<Table>| {
                let st = st.clone();
                async move {
                    let t = match v {
                        Some(t) => t,
                        None => lua.create_table()?,
                    };
                    let (client, id) = target(&st, "swarm.meta", t.get::<Option<String>>("session")?).await?;
                    let mut ui = BTreeMap::new();
                    if let Some(set) = t.get::<Option<Table>>("set")? {
                        for pair in set.pairs::<String, Value>() {
                            let (k, v) = pair?;
                            let v = match v {
                                Value::Nil | Value::Boolean(false) => String::new(),
                                Value::String(s) => s.to_string_lossy(),
                                other => other.to_string()?,
                            };
                            ui.insert(k, v);
                        }
                    }
                    let info = client.set_meta(&id, MetaUpdate { name: None, ui }).await.map_err(ext)?;
                    to_lua(&lua, &serde_json::to_value(&info.ui).map_err(rt_err)?)
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "kill",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                async move {
                    let (sess, signal) = match &v {
                        Value::Table(t) => (t.get::<Option<String>>("session")?, t.get::<Option<String>>("signal")?),
                        Value::String(s) => (Some(s.to_string_lossy()), None),
                        Value::Nil => (None, None),
                        other => return Err(rt_err(format!("swarm.kill: expected a session or a table, got {}", other.type_name()))),
                    };
                    let (client, id) = target(&st, "swarm.kill", sess).await?;
                    let sig = crate::parse_signal(signal.as_deref().unwrap_or("HUP")).map_err(|e| rt_err(format!("swarm.kill: {e}")))?;
                    client.kill(&id, sig).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "remove",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                async move {
                    let (sess, _) = session_and_flag(&v, "")?;
                    let (client, id) = target(&st, "swarm.remove", sess).await?;
                    client.remove(&id).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = self.state.clone();
        swarm.set(
            "status",
            lua.create_async_function(move |lua, v: Value| {
                let st = st.clone();
                async move {
                    let (sess, _) = session_and_flag(&v, "")?;
                    let (client, id) = target(&st, "swarm.status", sess).await?;
                    let all = client.status().await.map_err(ext)?;
                    let Some((_, status)) = all.into_iter().find(|(i, _)| *i == id) else { return Ok(Value::Nil) };
                    let headline = status.headline().map(|r| {
                        serde_json::json!({
                            "state": r.state.as_str(),
                            "kind": r.kind.map(|k| k.as_str()),
                            "progress": r.progress,
                            "app": status.app_of(r),
                            "title": r.title,
                            "msg": r.msg,
                        })
                    });
                    let j = serde_json::json!({
                        "state": headline.as_ref().and_then(|h| h.get("state").cloned()),
                        "headline": headline,
                        "bells": status.bells,
                        "last_exit": status.last_exit.map(|(c, _)| c),
                        "notification": status.notification.as_ref().map(|n| serde_json::json!({ "title": n.title, "body": n.body })),
                    });
                    to_lua(&lua, &j)
                }
            })?,
        )?;

        // swarm.run(name, args): another custom action.
        let st = self.state.clone();
        swarm.set(
            "run",
            lua.create_async_function(move |lua, (name, args): (String, Value)| {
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
                    let ctx = lua.create_table()?;
                    ctx.set("session_id", st.borrow().session.clone())?;
                    ctx.set("host", st.borrow().host.clone())?;
                    ctx.set("origin", "script")?;
                    let args = match args {
                        Value::Table(t) => t,
                        _ => lua.create_table()?,
                    };
                    f.call_async::<Value>((ctx, args)).await
                }
            })?,
        )?;

        // ---- Questions (swarm.ui) ----
        let ui_table = lua.create_table()?;
        for (fname, pick) in [("input", false), ("pick", true)] {
            let st = self.state.clone();
            ui_table.set(
                fname,
                lua.create_async_function(move |lua, opts: Table| {
                    let st = st.clone();
                    async move {
                        if st.borrow().phase == Phase::Config {
                            return Err(rt_err(format!("swarm.ui.{fname} isn't available while init.lua loads")));
                        }
                        let q = question(&opts, pick).map_err(|e| rt_err(format!("swarm.ui.{fname}: {e}")))?;
                        let mut out = MultiValue::new();
                        match ui::ask(q).await {
                            ui::Answer::Text(t) => out.push_back(Value::String(lua.create_string(&t)?)),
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
                    }
                })?,
            )?;
        }
        swarm.set("ui", ui_table)?;

        lua.globals().set("swarm", swarm)?;
        Ok(())
    }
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
    Ok(ui::Question { title, placeholder: s("placeholder")?, value: s("value")?, confirm: s("confirm")?, timeout, items, multiple })
}

/// The longest wait a timer or `swarm.sleep` takes: longer ones are cut to this.
const MAX_WAIT: Duration = Duration::from_secs(366 * 24 * 3600);

/// Seconds from Lua as a duration: not negative, NaN or infinite; at most [`MAX_WAIT`].
fn seconds(secs: f64) -> Result<Duration, ()> {
    if !(secs.is_finite() && secs >= 0.0) {
        return Err(());
    }
    Ok(Duration::try_from_secs_f64(secs).unwrap_or(MAX_WAIT).min(MAX_WAIT))
}

fn config_only(st: &Shared, what: &str) -> mlua::Result<()> {
    if st.borrow().phase != Phase::Config {
        return Err(rt_err(format!("{what} works only in init.lua")));
    }
    Ok(())
}

/// The connection, for a call that needs the daemon; refused while init.lua loads.
fn live(st: &Shared, what: &str) -> mlua::Result<(Client, Option<String>)> {
    let s = st.borrow();
    if s.phase == Phase::Config {
        return Err(rt_err(format!("{what} isn't available while init.lua loads; call it from an action or a script")));
    }
    let client = s.client.clone().ok_or_else(|| rt_err(format!("{what}: not connected to a daemon")))?;
    Ok((client, s.host.clone()))
}

/// The session a call acts on: `session` if given (id, id prefix or name), else the current one.
async fn target(st: &Shared, what: &str, session: Option<String>) -> mlua::Result<(Client, String)> {
    let (client, _) = live(st, what)?;
    let current = st.borrow().session.clone();
    let id = match session {
        Some(q) => {
            let list = client.list().await.map_err(ext)?;
            swarm_client::resolve(&list, &q).map_err(|e| rt_err(format!("{what}: {e}")))?.id.clone()
        }
        None => current.ok_or_else(|| {
            rt_err(format!("{what}: no session (pass session = …, run inside a Swarm session, or use swarmctl do -s)"))
        })?,
    };
    Ok((client, id))
}

/// `nil`, `"session"` or `{ session = …, <flag> = true }`.
fn session_and_flag(v: &Value, flag: &str) -> mlua::Result<(Option<String>, bool)> {
    Ok(match v {
        Value::Nil => (None, false),
        Value::String(s) => (Some(s.to_string_lossy()), false),
        Value::Table(t) => (
            t.get::<Option<String>>("session")?,
            if flag.is_empty() { false } else { t.get::<Option<bool>>(flag)?.unwrap_or(false) },
        ),
        other => return Err(rt_err(format!("expected a session or a table, got {}", other.type_name()))),
    })
}

fn ext(e: anyhow::Error) -> mlua::Error {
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
