//! The calls that go beyond the session basics: output triggers, coding agents,
//! notifications and HTTP, services, search and broadcast, badges. The Rust
//! side is in `raw`; the Lua prelude at the end builds the `swarm.*` API on it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use mlua::{Function, Lua, MultiValue, Table, Value};
use tokio::io::AsyncWriteExt;

use super::config::{self, Service};
use super::{exec, files};
use super::triggers::{self, Trigger};
use super::{event_table, ext, idle_until, from_lua, here, here_at, rt_err, seconds, to_lua, wait, Phase, Shared};

fn nil_and(lua: &Lua, msg: impl AsRef<str>) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(msg.as_ref())?)]))
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Starts watching output, once: the script's sessions, or every one with `--all`.
fn ensure_watching(st: &Shared) {
    let mut s = st.borrow_mut();
    if s.watch_add.is_some() {
        return;
    }
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let all = s.scope.is_none();
    let ids: Vec<String> = s.scope.iter().flatten().cloned().chain(s.here()).collect();
    triggers::start(s.conn.host.clone(), s.triggers.clone(), s.tx.clone(), all, ids, rx);
    s.watch_add = Some(tx);
}

/// A session query (id, prefix or name) as an id, on the script's daemon.
async fn resolve(st: &Shared, q: &str) -> mlua::Result<String> {
    let client = st.borrow().client().ok_or_else(|| rt_err("not connected to a daemon"))?;
    let list = client.list().await.map_err(ext)?;
    swarm_client::resolve(&list, q).map(|s| s.id.clone()).map_err(|e| rt_err(format!("{e:#}")))
}

struct TriggerOpts {
    re: regex::Regex,
    session: Option<String>,
}

async fn trigger_opts(st: &Shared, what: &str, pattern: Option<String>, text: Option<String>, opts: Option<&Table>) -> mlua::Result<TriggerOpts> {
    let flag = |k: &str| -> mlua::Result<bool> { Ok(opts.map(|t| t.get::<Option<bool>>(k)).transpose()?.flatten().unwrap_or(false)) };
    let (src, plain) = match (pattern, text) {
        (Some(p), None) => (p, flag("plain")?),
        (None, Some(t)) => (t, true),
        (Some(_), Some(_)) => return Err(rt_err(format!("{what}: give pattern or text, not both"))),
        (None, None) => return Err(rt_err(format!("{what}: a pattern (or text = …) is required"))),
    };
    let re = triggers::compile(&src, plain, flag("ignore_case")?).map_err(|e| rt_err(format!("{what}: pattern {src:?}: {e}")))?;
    let session = match opts.map(|t| t.get::<Option<String>>("session")).transpose()?.flatten() {
        Some(q) => Some(resolve(st, &q).await?),
        None => None,
    };
    Ok(TriggerOpts { re, session })
}

fn add_trigger(st: &Shared, t: TriggerOpts) -> u64 {
    let mut s = st.borrow_mut();
    let id = s.next_trigger;
    s.next_trigger += 1;
    s.triggers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Trigger { id, re: t.re, session: t.session.clone() });
    drop(s);
    ensure_watching(st);
    if let Some(sess) = t.session {
        if let Some(add) = &st.borrow().watch_add {
            let _ = add.send(sess);
        }
    }
    id
}

fn remove_trigger(st: &Shared, id: u64) -> bool {
    let mut s = st.borrow_mut();
    let had = s.trigger_fns.remove(&id).is_some();
    s.file_watches.remove(&id);
    let served = s.listeners.remove(&id).map(|(_, task)| task.abort()).is_some();
    let mut set = s.triggers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = set.len();
    set.retain(|t| t.id != id);
    had || served || set.len() != before
}

/// `swarm.wait_for{ pattern | text, session, timeout, screen, ignore_case }`.
async fn wait_for(lua: &Lua, st: &Shared, opts: Table) -> mlua::Result<MultiValue> {
    let pattern: Option<String> = opts.get("pattern")?;
    let text: Option<String> = opts.get("text")?;
    let mut t = trigger_opts(st, "swarm.wait_for", pattern, text, Some(&opts)).await?;
    let session = match t.session.clone().or_else(|| st.borrow().here()) {
        Some(s) => s,
        None => return Err(rt_err("swarm.wait_for: no session (pass session = …, run inside a Swarm session, or use swarmctl do -s)")),
    };
    t.session = Some(session.clone());
    let timeout: Option<f64> = opts.get("timeout")?;
    if let Some(secs) = timeout {
        seconds(secs).map_err(|_| rt_err(format!("swarm.wait_for: bad timeout {secs}")))?;
    }
    let re = t.re.clone();
    let id = add_trigger(st, t);
    // Already on the screen: done (unless screen = false).
    if opts.get::<Option<bool>>("screen")?.unwrap_or(true) {
        let client = st.borrow().client().ok_or_else(|| rt_err("not connected to a daemon"))?;
        if let Ok(screen) = client.screen(&session).await {
            let lines = crate::screen_lines(&screen, true);
            if let Some(ev) = lines.iter().rev().find_map(|l| triggers::matched(&session, "", id, &re, l.trim_end(), false)) {
                remove_trigger(st, id);
                return Ok(MultiValue::from_vec(vec![event_table(lua, &ev)?]));
            }
        }
    }
    let filter = lua.create_table()?;
    filter.set("trigger", id)?;
    let r = wait(lua, st, "output", Value::Table(filter), timeout.map(Value::Number).unwrap_or(Value::Nil)).await;
    remove_trigger(st, id);
    let mut r = r?;
    // `ev, ctx` → `ev` (a match carries what a caller needs).
    if matches!(r.front(), Some(Value::Table(_))) {
        r.truncate(1);
    }
    Ok(r)
}

/// What the agent hook saved about the conversation in session `id` (see `agents.rs`).
fn agent_info(id: &str) -> Option<serde_json::Value> {
    let p = swarm_proto::paths::runtime_dir().join(format!("agent-{id}.json"));
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// Runs `curl` for `swarm.http`: `(status, body)`, or why it failed.
pub async fn curl(method: &str, url: &str, headers: &[(String, String)], body: Option<Vec<u8>>, timeout: Duration, follow: bool) -> Result<(u16, Vec<u8>), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("{url:?}: only http:// and https:// URLs"));
    }
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-sS", "--proto", "=http,https", "-X", method, "--max-time"])
        .arg(format!("{}", timeout.as_secs_f64().max(1.0)))
        .args(["-w", "\n%{http_code}"]);
    if follow {
        cmd.arg("-L");
    }
    for (k, v) in headers {
        if k.contains([':', '\r', '\n']) || v.contains(['\r', '\n']) {
            return Err(format!("bad header {k:?}"));
        }
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    if body.is_some() {
        cmd.args(["--data-binary", "@-"]);
    }
    cmd.arg("--url").arg(url).stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("curl: {e}"))?;
    if let (Some(b), Some(mut stdin)) = (body, child.stdin.take()) {
        stdin.write_all(&b).await.map_err(|e| format!("curl: {e}"))?;
    }
    let out = tokio::time::timeout(timeout + Duration::from_secs(5), child.wait_with_output()).await.map_err(|_| "timed out".to_string())?.map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("curl: ").to_string();
        return Err(if err.is_empty() { format!("curl exited with {}", out.status) } else { err });
    }
    let mut stdout = out.stdout;
    let cut = stdout.iter().rposition(|b| *b == b'\n').ok_or("curl gave no status")?;
    let status: u16 = String::from_utf8_lossy(&stdout[cut + 1..]).trim().parse().map_err(|_| "curl gave no status".to_string())?;
    stdout.truncate(cut);
    Ok((status, stdout))
}

/// A notification on this computer's desktop.
async fn desktop(title: &str, body: &str) -> Result<(), String> {
    let out = if cfg!(target_os = "macos") {
        tokio::process::Command::new("osascript")
            .args(["-e", "on run argv\n display notification (item 2 of argv) with title (item 1 of argv)\nend run", title, body])
            .stdin(Stdio::null())
            .output()
            .await
    } else {
        tokio::process::Command::new("notify-send").args(["--app-name=Swarm", title, body]).stdin(Stdio::null()).output().await
    };
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(format!("no desktop notifications here ({e})")),
    }
}

/// `swarm.notify{ title, body, via, … }`: `true`, or `nil, why` when nothing got through.
async fn notify(lua: &Lua, st: &Shared, opts: Table) -> mlua::Result<MultiValue> {
    let settings = st.borrow().config.settings.clone();
    let setting = |k: &str| settings.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let get = |k: &str| -> mlua::Result<Option<String>> { opts.get::<Option<String>>(k) };
    let title = get("title")?.unwrap_or_else(|| "Swarm".into());
    let body = get("body")?.unwrap_or_default();
    let via: Vec<String> = match opts.get::<Value>("via")? {
        Value::Nil => match settings.get("notify.via") {
            Some(serde_json::Value::String(s)) => vec![s.clone()],
            Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            _ => vec!["desktop".into()],
        },
        Value::String(s) => vec![s.to_string_lossy()],
        Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<_>>()?,
        other => return Err(rt_err(format!("swarm.notify: via must be a name or a list, got {}", other.type_name()))),
    };
    let session = get("session")?.or_else(|| st.borrow().here());
    let urgent = opts.get::<Option<bool>>("urgent")?.unwrap_or(false);
    let quiet = !urgent && setting("notify.quiet").is_some_and(|q| config::is_quiet(&q, crate::cron::minute_of_day()));
    let mut held = false;
    let mut failed = Vec::new();
    let mut sent = 0;
    for v in &via {
        let r = match v.as_str() {
            "desktop" => {
                // The app shows it: it knows what's on screen, and a click opens the session.
                let args = serde_json::json!({ "title": title, "body": body, "urgent": urgent });
                let q = super::Queued { name: "notify".into(), session: session.clone(), args };
                if super::send_app_action(st, q).await.unwrap_or(0) > 0 {
                    Ok(())
                } else if quiet {
                    held = true;
                    Ok(())
                } else {
                    desktop(&title, &body).await
                }
            }
            "ntfy" if quiet => {
                held = true;
                Ok(())
            }
            "ntfy" => match get("topic")?.or_else(|| setting("notify.ntfy.topic")) {
                None => Err("no topic (topic = …, or swarm.set(\"notify.ntfy.topic\", …))".into()),
                Some(topic) => {
                    let server = get("server")?.or_else(|| setting("notify.ntfy.server")).unwrap_or_else(|| "https://ntfy.sh".into());
                    let mut headers = vec![("Title".to_string(), title.replace(['\r', '\n'], " "))];
                    if let Some(p) = get("priority")? {
                        headers.push(("Priority".into(), p));
                    }
                    if let Some(tags) = get("tags")? {
                        headers.push(("Tags".into(), tags));
                    }
                    if let Some(click) = get("click")? {
                        headers.push(("Click".into(), click));
                    }
                    if let Some(token) = setting("notify.ntfy.token") {
                        headers.push(("Authorization".into(), format!("Bearer {token}")));
                    }
                    let url = format!("{}/{}", server.trim_end_matches('/'), topic);
                    curl("POST", &url, &headers, Some(body.clone().into_bytes()), Duration::from_secs(15), false).await.and_then(|(code, _)| {
                        if (200..300).contains(&code) {
                            Ok(())
                        } else {
                            Err(format!("ntfy answered {code}"))
                        }
                    })
                }
            },
            "webhook" => match get("url")?.or_else(|| setting("notify.webhook.url")) {
                None => Err("no url (url = …, or swarm.set(\"notify.webhook.url\", …))".into()),
                Some(url) => {
                    let payload = serde_json::json!({ "title": title, "body": body, "session": session, "host": st.borrow().conn.host.clone() });
                    let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
                    curl("POST", &url, &headers, Some(payload.to_string().into_bytes()), Duration::from_secs(15), false).await.and_then(|(code, _)| {
                        if (200..300).contains(&code) {
                            Ok(())
                        } else {
                            Err(format!("the webhook answered {code}"))
                        }
                    })
                }
            },
            other => Err(format!("no way to notify called {other:?} (one of {})", config::NOTIFY_VIA.join(", "))),
        };
        match r {
            Ok(()) => sent += 1,
            Err(e) => failed.push(format!("{v}: {e}")),
        }
    }
    if sent == 0 {
        return nil_and(lua, failed.join("; "));
    }
    let mut out = MultiValue::new();
    out.push_back(Value::Boolean(true));
    if held && failed.is_empty() {
        out.push_back(Value::String(lua.create_string("held: quiet hours")?));
    }
    if !failed.is_empty() {
        out.push_back(Value::String(lua.create_string(failed.join("; "))?));
    }
    Ok(out)
}

/// `swarm.http{ url, method, headers, body, json, timeout, follow }`.
async fn http(lua: &Lua, opts: Table) -> mlua::Result<MultiValue> {
    let url: String = opts.get::<Option<String>>("url")?.ok_or_else(|| rt_err("swarm.http: url is required"))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(h) = opts.get::<Option<Table>>("headers")? {
        for pair in h.pairs::<String, String>() {
            headers.push(pair?);
        }
    }
    let body = match (opts.get::<Value>("body")?, opts.get::<Value>("json")?) {
        (Value::Nil, Value::Nil) => None,
        (Value::String(s), Value::Nil) => Some(s.as_bytes().to_vec()),
        (Value::Nil, j) => {
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                headers.push(("Content-Type".into(), "application/json".into()));
            }
            Some(serde_json::to_vec(&from_lua(lua, j)?).map_err(rt_err)?)
        }
        _ => return Err(rt_err("swarm.http: give body (text) or json, not both")),
    };
    let method = opts.get::<Option<String>>("method")?.unwrap_or_else(|| if body.is_some() { "POST".into() } else { "GET".into() }).to_uppercase();
    if !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(rt_err(format!("swarm.http: bad method {method:?}")));
    }
    let timeout = match opts.get::<Option<f64>>("timeout")? {
        Some(t) => seconds(t).map_err(|_| rt_err(format!("swarm.http: bad timeout {t}")))?,
        None => Duration::from_secs(30),
    };
    let follow = opts.get::<Option<bool>>("follow")?.unwrap_or(true);
    match curl(&method, &url, &headers, body, timeout, follow).await {
        Ok((status, body)) => {
            let t = lua.create_table()?;
            t.set("status", status)?;
            t.set("ok", (200..300).contains(&status))?;
            if let Ok(j) = serde_json::from_slice::<serde_json::Value>(&body) {
                t.set("json", to_lua(lua, &j)?)?;
            }
            t.set("body", lua.create_string(&body)?)?;
            Ok(MultiValue::from_vec(vec![Value::Table(t)]))
        }
        Err(e) => nil_and(lua, format!("swarm.http: {e}")),
    }
}

/// `swarm.service{ name, script, args, all, restart }` in init.lua.
fn declare_service(lua: &Lua, st: &Shared, def: Table) -> mlua::Result<()> {
    let at = here(lua);
    if st.borrow().phase != Phase::Config {
        return Err(rt_err("swarm.service: services are declared in init.lua; start one with swarmctl service start"));
    }
    if st.borrow().project.is_some() {
        st.borrow_mut().config.warn(&at, "swarm.service: a project's .swarm.lua defines actions; services belong in init.lua");
        return Ok(());
    }
    let res: Result<Service, String> = (|| {
        let s = |k: &str| def.get::<Option<String>>(k).map_err(|_| format!("swarm.service: {k} must be text"));
        let name = s("name")?.ok_or("swarm.service: name is required")?;
        if !config::valid_service_name(&name) {
            return Err(format!("swarm.service: {name:?}: use lowercase letters, digits, - and _"));
        }
        let script = s("script")?.ok_or("swarm.service: script is required")?;
        // Relative to init.lua's folder.
        let base = Path::new(&st.borrow().config.path).parent().map(Path::to_path_buf).unwrap_or_default();
        let script = super::exec::expand_home(&script);
        let script = if Path::new(&script).is_absolute() { script } else { base.join(script).display().to_string() };
        let args: Vec<String> = match def.get::<Value>("args").map_err(|e| e.to_string())? {
            Value::Nil => vec![],
            Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<_>>().map_err(|_| "swarm.service: args is a list of words".to_string())?,
            _ => return Err("swarm.service: args is a list of words".into()),
        };
        let all = def.get::<Option<bool>>("all").map_err(|_| "swarm.service: all is true or false".to_string())?.unwrap_or(true);
        let restart = s("restart")?.unwrap_or_else(|| "on-failure".into());
        if !config::RESTART_POLICIES.contains(&restart.as_str()) {
            return Err(format!("swarm.service: restart is one of {}", config::RESTART_POLICIES.join(", ")));
        }
        for pair in def.pairs::<String, Value>() {
            let (k, _) = pair.map_err(|e| e.to_string())?;
            if !["name", "script", "args", "all", "restart"].contains(&k.as_str()) {
                return Err(format!("swarm.service: unknown field {k:?}"));
            }
        }
        Ok(Service { name, script, args, all, restart, source: at.clone() })
    })();
    let mut s = st.borrow_mut();
    match res {
        Ok(svc) => {
            if let Some(old) = s.config.services.get(&svc.name) {
                let msg = format!("service {} was declared at {}; this one replaces it", svc.name, old.source);
                s.config.warn(&at, msg);
            }
            s.config.services.insert(svc.name.clone(), svc);
        }
        Err(e) => s.config.error(&at, e),
    }
    Ok(())
}

/// `swarm.segment{ name, label, align }` while init.lua loads.
fn declare_segment(lua: &Lua, st: &Shared, def: Table) -> mlua::Result<()> {
    let at = here(lua);
    let res = (|| -> Result<config::Segment, String> {
        let s = |k: &str| def.get::<Option<String>>(k).map_err(|_| format!("swarm.segment: {k} must be text"));
        let name = s("name")?.ok_or("swarm.segment: name is required")?;
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') || name.is_empty() {
            return Err(format!("swarm.segment: name {name:?}: letters, digits, - and _"));
        }
        let align = s("align")?.unwrap_or_else(|| "right".into());
        if align != "left" && align != "right" {
            return Err(format!("swarm.segment: align {align:?}: left or right"));
        }
        Ok(config::Segment { name, label: s("label")?, align, source: at.clone() })
    })();
    let mut s = st.borrow_mut();
    match res {
        Ok(seg) => {
            if let Some(old) = s.config.segments.iter_mut().find(|x| x.name == seg.name) {
                *old = seg;
            } else {
                s.config.segments.push(seg);
            }
        }
        Err(e) => s.config.error(&at, e),
    }
    Ok(())
}

/// `swarm.link{ pattern, open, target }` while init.lua (or a project file) loads.
fn declare_link(lua: &Lua, st: &Shared, def: Table) -> mlua::Result<()> {
    let at = here(lua);
    let res = (|| -> Result<config::Link, String> {
        let s = |k: &str| def.get::<Option<String>>(k).map_err(|_| format!("swarm.link: {k} must be text"));
        let pattern = s("pattern")?.ok_or("swarm.link: pattern is required")?;
        regex::Regex::new(&pattern).map_err(|e| format!("swarm.link: pattern {pattern:?}: {e}"))?;
        let (open, target) = match (s("url")?, s("action")?, s("open")?.as_deref()) {
            (Some(u), None, None | Some("url")) => ("url".to_string(), Some(u)),
            (None, Some(a), None | Some("action")) => ("action".to_string(), Some(a)),
            (None, None, None | Some("file")) => ("file".to_string(), None),
            _ => return Err("swarm.link: give url = …, action = …, or neither (open the file the match names)".into()),
        };
        if open == "url" && !target.as_deref().is_some_and(|u| u.starts_with("https://") || u.starts_with("http://")) {
            return Err("swarm.link: url must start with https:// or http:// ($0, $1… are the match)".into());
        }
        Ok(config::Link { pattern, open, target, source: at.clone() })
    })();
    match res {
        Ok(l) => st.borrow_mut().config.links.push(l),
        Err(e) => st.borrow_mut().config.error(&at, e),
    }
    Ok(())
}

pub fn install(lua: &Lua, raw: &Table, st0: &Shared) -> mlua::Result<()> {
    let st = st0.clone();
    raw.set("declare_segment", lua.create_function(move |lua, def: Table| declare_segment(lua, &st, def))?)?;
    let st = st0.clone();
    raw.set("declare_link", lua.create_function(move |lua, def: Table| declare_link(lua, &st, def))?)?;
    let st = st0.clone();
    raw.set("loading", lua.create_function(move |_, ()| Ok(st.borrow().phase == Phase::Config))?)?;
    let st = st0.clone();
    raw.set(
        "on_output",
        lua.create_async_function(move |lua, (pattern, f, opts): (Value, Value, Option<Table>)| {
            let st = st.clone();
            async move {
                if st.borrow().phase == Phase::Config {
                    let at = here(&lua);
                    st.borrow_mut().config.warn(&at, "swarm.on_output: triggers belong in scripts run with swarmctl do, not init.lua");
                    return Ok(Value::Nil);
                }
                let Value::Function(f) = f else { return Err(rt_err("swarm.on_output: expected a pattern and a function")) };
                let pattern = match pattern {
                    Value::String(s) => s.to_string_lossy(),
                    other => return Err(rt_err(format!("swarm.on_output: the pattern must be text, got {}", other.type_name()))),
                };
                let t = trigger_opts(&st, "swarm.on_output", Some(pattern), None, opts.as_ref()).await?;
                let once = opts.as_ref().map(|o| o.get::<Option<bool>>("once")).transpose()?.flatten().unwrap_or(false);
                let id = add_trigger(&st, t);
                st.borrow_mut().trigger_fns.insert(id, (f, once));
                Ok(Value::Integer(id as i64))
            }
        })?,
    )?;
    let st = st0.clone();
    raw.set(
        "watch_files",
        lua.create_function(move |lua, (globs, f, opts): (Value, Function, Table)| {
            if st.borrow().phase == Phase::Config {
                let at = here(lua);
                st.borrow_mut().config.warn(&at, "swarm.watch_files: watches belong in scripts run with swarmctl do, not init.lua");
                return Ok(Value::Nil);
            }
            let globs: Vec<String> = match globs {
                Value::String(s) => vec![s.to_string_lossy()],
                Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<_>>()?,
                other => return Err(rt_err(format!("swarm.watch_files: expected a glob or a list of globs, got {}", other.type_name()))),
            };
            if globs.is_empty() {
                return Err(rt_err("swarm.watch_files: no globs"));
            }
            let root: String = opts.get::<Option<String>>("cwd")?.ok_or_else(|| rt_err("swarm.watch_files: no directory"))?;
            let ignore: Vec<String> = match opts.get::<Value>("ignore")? {
                Value::Nil => files::DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect(),
                Value::Boolean(false) => Vec::new(),
                Value::String(s) => vec![s.to_string_lossy()],
                Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<_>>()?,
                other => return Err(rt_err(format!("swarm.watch_files: ignore is a glob, a list or false, got {}", other.type_name()))),
            };
            let debounce = match opts.get::<Option<f64>>("debounce")? {
                Some(d) => seconds(d).map_err(|_| rt_err(format!("swarm.watch_files: bad debounce {d}")))?,
                None => Duration::from_millis(200),
            };
            let once = opts.get::<Option<bool>>("once")?.unwrap_or(false);
            let id = {
                let mut s = st.borrow_mut();
                let id = s.next_trigger;
                s.next_trigger += 1;
                id
            };
            let root = PathBuf::from(exec::expand_home(&root));
            let tx = st.borrow().tx.clone();
            let w = files::start(files::Spec { id, root, globs, ignore, debounce }, tx).map_err(|e| rt_err(format!("swarm.watch_files: {e}")))?;
            let mut s = st.borrow_mut();
            s.file_watches.insert(id, w);
            s.trigger_fns.insert(id, (f, once));
            Ok(Value::Integer(id as i64))
        })?,
    )?;
    let st = st0.clone();
    raw.set("off", lua.create_function(move |_, id: u64| Ok(remove_trigger(&st, id)))?)?;
    raw.set("define_agent", lua.create_function(|_, (app, name): (String, String)| Ok(crate::watch::define_agent(&app, &name)))?)?;
    raw.set(
        "agent_in",
        lua.create_function(|_, (app, started_as): (Option<String>, Option<String>)| Ok(crate::watch::agent_in(app.as_deref(), started_as.as_deref())))?,
    )?;
    // A mistake in a declaration: reported with its line while init.lua loads, raised in a script.
    let st = st0.clone();
    raw.set(
        "mistake",
        lua.create_function(move |lua, msg: String| {
            if st.borrow().phase != Phase::Config {
                return Err(rt_err(msg));
            }
            // Past the prelude's own functions, to the line that called them.
            let at = (1..8).map(|level| here_at(lua, level)).find(|at| !at.is_empty() && !at.starts_with("swarm:")).unwrap_or_default();
            st.borrow_mut().config.error(&at, msg);
            Ok(())
        })?,
    )?;
    // The folder of the project file that is loading, if one is.
    let st = st0.clone();
    raw.set(
        "project_dir",
        lua.create_function(move |_, ()| {
            let s = st.borrow();
            let project = s.project.as_ref().filter(|_| s.phase == Phase::Config);
            Ok(project.and_then(|p| Path::new(p).parent()).map(|d| real(d).display().to_string()))
        })?,
    )?;
    // Where this process is: the PWD variable is the shell's word, and may be another place.
    raw.set("cwd", lua.create_function(|_, ()| Ok(std::env::current_dir().ok().map(|d| d.display().to_string())))?)?;
    raw.set("real_path", lua.create_function(|_, p: String| Ok(real(Path::new(&exec::expand_home(&p))).display().to_string()))?)?;
    raw.set("swarmctl", std::env::current_exe().map(|p| swarm_proto::paths::stable_exe(&p).display().to_string()).unwrap_or_else(|_| "swarmctl".into()))?;
    // A port nothing listens on now, for a program that is about to start.
    raw.set(
        "unused_port",
        lua.create_function(|_, ()| std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| ext(e.into())))?,
    )?;
    let st = st0.clone();
    raw.set(
        "wait_for",
        lua.create_async_function(move |lua, opts: Value| {
            let st = st.clone();
            async move {
                let opts = match opts {
                    Value::Table(t) => t,
                    Value::String(s) => {
                        let t = lua.create_table()?;
                        t.set("pattern", s)?;
                        t
                    }
                    other => return Err(rt_err(format!("swarm.wait_for: expected a table or a pattern, got {}", other.type_name()))),
                };
                wait_for(&lua, &st, opts).await
            }
        })?,
    )?;

    raw.set(
        "agent_info",
        lua.create_function(|lua, id: String| match agent_info(&id) {
            Some(j) => to_lua(lua, &j),
            None => Ok(Value::Nil),
        })?,
    )?;

    let st = st0.clone();
    raw.set(
        "notify",
        lua.create_async_function(move |lua, opts: Value| {
            let st = st.clone();
            async move {
                let opts = match opts {
                    Value::Table(t) => t,
                    Value::String(s) => {
                        let t = lua.create_table()?;
                        t.set("body", s)?;
                        t
                    }
                    other => return Err(rt_err(format!("swarm.notify: expected a table or text, got {}", other.type_name()))),
                };
                idle_until(&st, notify(&lua, &st, opts), None).await.expect("no deadline")
            }
        })?,
    )?;
    let st = st0.clone();
    raw.set(
        "http",
        lua.create_async_function(move |lua, opts: Value| {
            let st = st.clone();
            async move {
                let opts = match opts {
                    Value::Table(t) => t,
                    Value::String(s) => {
                        let t = lua.create_table()?;
                        t.set("url", s)?;
                        t
                    }
                    other => return Err(rt_err(format!("swarm.http: expected a table or a URL, got {}", other.type_name()))),
                };
                idle_until(&st, http(&lua, opts), None).await.expect("no deadline")
            }
        })?,
    )?;

    let st = st0.clone();
    raw.set("service", lua.create_function(move |lua, def: Table| declare_service(lua, &st, def))?)?;
    let st = st0.clone();
    raw.set(
        "services",
        lua.create_function(move |lua, ()| {
            let list: Vec<serde_json::Value> = st.borrow().config.services.values().map(|s| serde_json::to_value(s).unwrap_or_default()).collect();
            to_lua(lua, &serde_json::Value::Array(list))
        })?,
    )?;

    // Search: the daemon's own (plain text, every session's kept output).
    let st = st0.clone();
    raw.set(
        "search",
        lua.create_async_function(move |lua, (text, opts): (String, Option<Table>)| {
            let st = st.clone();
            async move {
                let client = st.borrow().client().ok_or_else(|| rt_err("swarm.search: not connected to a daemon"))?;
                let case = opts.as_ref().map(|o| o.get::<Option<bool>>("case_sensitive")).transpose()?.flatten();
                let max = opts.as_ref().map(|o| o.get::<Option<u32>>("max")).transpose()?.flatten().unwrap_or(100);
                let res = client
                    .search(swarm_proto::SearchOpts { text, case_sensitive: case, max_hits: max.min(swarm_proto::MAX_SEARCH_HITS) })
                    .await
                    .map_err(ext)?;
                let list = client.list().await.unwrap_or_default();
                let found: Vec<serde_json::Value> = res
                    .found
                    .iter()
                    .map(|f| {
                        let name = list.iter().find(|s| s.id == f.id).map(|s| s.display_name().to_string());
                        let hits: Vec<serde_json::Value> = f.hits.iter().map(|h| serde_json::json!({ "line": h.line, "offset": h.offset })).collect();
                        serde_json::json!({ "session_id": f.id, "name": name, "hits": hits })
                    })
                    .collect();
                to_lua(&lua, &serde_json::Value::Array(found))
            }
        })?,
    )?;
    Ok(())
}

/// The Lua side, run after the main prelude (its `raw.wrap` is there).
pub const PRELUDE: &str = r#"
local raw = ...
local wrap = raw.wrap

swarm.on_output = wrap("swarm.on_output", raw.on_output)
swarm.off = raw.off
swarm.wait_for = wrap("swarm.wait_for", raw.wait_for)
swarm.http = wrap("swarm.http", raw.http)
swarm.notify = wrap("swarm.notify", raw.notify)
swarm.service = raw.service
swarm.services = raw.services
swarm.search = wrap("swarm.search", raw.search)

-- Globs are relative to opts.cwd, the session's directory, or the current one.
swarm.watch_files = wrap("swarm.watch_files", function(globs, fn, opts)
  opts = opts or {}
  if not opts.cwd then
    local ok, here = pcall(swarm.session)
    opts.cwd = (ok and here and here.cwd) or raw.cwd()
  end
  return raw.watch_files(globs, fn, opts)
end)

-- Shell quoting for a command line typed into a session.
local function q(s)
  s = tostring(s)
  if s:match("^[%w%-_./=:,@%%+]+$") then return s end
  return "'" .. s:gsub("'", "'\\''") .. "'"
end
swarm.quote = q

-- ---- Badges: text on a session's tab, set from scripts ----
local function badge(api)
  return function(o)
    if type(o) == "string" or o == nil or o == false then o = { text = o or nil } end
    local set = { badge = o.text or false, ["badge.color"] = o.color or false }
    return api.meta{ session = o.session, set = set }
  end
end
swarm.badge = badge(swarm)

-- ---- Many sessions at once ----
local function matches(s, o)
  if o.running ~= false and s.state ~= "running" then return false end
  if o.group and (s.meta or {}).group ~= o.group then return false end
  if o.sessions then
    local hit = false
    for _, want in ipairs(o.sessions) do
      if s.id == want or s.name == want or s.id:sub(1, #want) == want then hit = true break end
    end
    if not hit then return false end
  end
  if o.filter and not o.filter(s) then return false end
  return true
end

-- The APIs for `hosts`: this daemon (`false` or "local") and others by name.
local function apis(hosts)
  local out = {}
  for _, h in ipairs(hosts or { false }) do
    if h == false or h == "local" then
      table.insert(out, { host = nil, api = swarm })
    else
      table.insert(out, { host = h, api = swarm.server(h) })
    end
  end
  return out
end

function swarm.broadcast(o)
  if type(o) == "string" then o = { text = o } end
  local sent = {}
  for _, a in ipairs(apis(o.hosts)) do
    for _, s in ipairs(a.api.sessions()) do
      if matches(s, o) then
        if o.keys then
          a.api.send_key{ session = s.id, keys = o.keys }
        else
          a.api.send{ session = s.id, text = o.text or "", enter = o.enter }
        end
        table.insert(sent, { host = a.host, id = s.id, name = s.name })
      end
    end
  end
  return sent
end

function swarm.find(o)
  if type(o) == "string" then o = { text = o } end
  local out = {}
  for _, a in ipairs(apis(o.hosts)) do
    for _, s in ipairs(a.api.sessions()) do
      if matches(s, { running = false, group = o.group, sessions = o.sessions, filter = o.filter }) then
        local screen = a.api.capture{ session = s.id }
        for _, line in ipairs(screen.lines) do
          local hit
          if o.pattern then hit = line:find(o.pattern) else hit = line:find(o.text, 1, true) end
          if hit then table.insert(out, { host = a.host, session_id = s.id, name = s.name, line = line }) end
        end
      end
    end
  end
  return out
end

-- ---- Coding agents ----
-- What Swarm knows about an agent: its command, the option it takes a task with (the first
-- argument when nil), and the keys that approve a prompt and stop it. Pi asks for permission only
-- through its extensions, each in its own way, so no key is known to approve.
local agents = { claude = { approve = { "enter" } }, codex = { approve = { "y" } }, opencode = { approve = { "enter" }, prompt = "--prompt" } }
local agent_states = { blocked = "waiting", working = "working", done = "done", error = "error", idle = "idle" }

local agent = {}
swarm.agent = agent

-- The state of the agent in `session` (nil when none reports there).
function agent.state(session)
  local s = swarm.session(session)
  if not s then return nil end
  local st = swarm.status(s.id)
  local h = st and st.headline
  local started_as = s.meta and s.meta.agent
  local name = h and raw.agent_in(h.app, started_as)
  if name then
    return { agent = name, state = agent_states[h.state] or h.state, kind = h.kind, msg = h.msg, session_id = s.id, name = s.name }
  end
  if started_as then
    return { agent = started_as, state = "idle", session_id = s.id, name = s.name }
  end
  return nil
end

-- Adds an agent, or changes what is known of one.
function agent.define(o)
  if type(o) ~= "table" or type(o.name) ~= "string" or not o.name:match("^[%w%-_.]+$") then
    return raw.mistake("swarm.agent.define: name is required: letters, digits, - _ and .")
  end
  local function keys(k)
    if o[k] == nil then return nil end
    return type(o[k]) == "table" and o[k] or { tostring(o[k]) }
  end
  local known = agents[o.name] or {}
  agents[o.name] = { command = o.command or known.command, approve = keys("approve") or known.approve, stop = keys("stop") or known.stop, prompt = known.prompt }
  local apps = o.app or o.name
  for _, app in ipairs(type(apps) == "table" and apps or { apps }) do raw.define_agent(tostring(app), o.name) end
end

-- The keys that approve a prompt of `name` (nil when not known), and those that stop it.
function raw.agent_keys(name)
  local a = agents[name] or {}
  return a.approve, a.stop or { "escape" }
end

function agent.list()
  local out = {}
  for _, s in ipairs(swarm.sessions()) do
    local a = agent.state(s.id)
    if a then
      a.cwd = s.cwd
      a.worktree = s.meta and s.meta["agent.worktree"]
      a.branch = s.meta and s.meta["agent.branch"]
      a.task = s.meta and s.meta["agent.task"]
      table.insert(out, a)
    end
  end
  return out
end

-- Options for worktrees from init.lua and project files: the last one that covers a repository counts.
local worktrees = {}
local worktree_options = { copy = true, setup = true, check = true, teardown = true, port = true, base = true }

function agent.worktrees(o)
  if type(o) ~= "table" then return raw.mistake("swarm.agent.worktrees: expected a table of options") end
  local def = {}
  for k, v in pairs(o) do
    if worktree_options[k] then def[k] = v
    elseif k ~= "dir" then return raw.mistake("swarm.agent.worktrees: no option " .. tostring(k) .. " (dir, copy, setup, check, teardown, port, base)") end
  end
  -- A repository's file speaks for that repository only.
  def.dir = raw.project_dir() or (o.dir and raw.real_path(o.dir))
  table.insert(worktrees, def)
end

local function worktree_defaults(root)
  for i = #worktrees, 1, -1 do
    local d = worktrees[i]
    if not d.dir or root == d.dir or root:sub(1, #d.dir + 1) == d.dir .. "/" then return d end
  end
  return {}
end

local function trim(s) return (tostring(s or ""):gsub("%s+$", "")) end

-- Why git refused: its last fatal or error line, not the progress it prints before.
local function git_error(r)
  local text = trim(r and r.stderr)
  local why
  for line in text:gmatch("[^\n]+") do why = line:match("^fatal: (.*)") or line:match("^error: (.*)") or why end
  return why or text
end

-- Copies files git leaves out (.env and the like) from the repository to its new worktree.
local function copy_files(list, root, path)
  for _, f in ipairs(type(list) == "table" and list or { list }) do
    if f:sub(1, 1) == "/" or ("/" .. f .. "/"):find("/../", 1, true) then
      error("swarm.agent.start: copy " .. f .. ": a path inside the repository", 0)
    end
    if swarm.exec({ "test", "-e", root .. "/" .. f }).ok then
      local dir = (path .. "/" .. f):match("^(.*)/[^/]+/?$")
      swarm.exec({ "mkdir", "-p", dir })
      local r = swarm.exec({ "cp", "-Rp", root .. "/" .. f, path .. "/" .. f })
      if not r.ok then error("swarm.agent.start: copy " .. f .. ": " .. trim(r.stderr), 0) end
    end
  end
end

-- A short name for a task: its first telling words. With `cwd`, one that no worktree or
-- branch of the repository there has yet.
local small_words = {}
for w in ("a an the to and or of for in on at with from by is are it its this that please can you so"):gmatch("%a+") do small_words[w] = true end
function agent.name_for(task, cwd)
  if cwd == true then cwd = raw.cwd() end
  local words, length = {}, 0
  for w in tostring(task or ""):lower():gmatch("[%w]+") do
    if not small_words[w] then
      length = length + #w + 1
      if #words == 4 or (length > 28 and #words > 0) then break end
      words[#words + 1] = w:sub(1, 24)
    end
  end
  local base = #words > 0 and table.concat(words, "-") or "agent"
  local top = cwd and swarm.exec({ "git", "rev-parse", "--show-toplevel" }, { cwd = cwd })
  if not (top and top.ok) then return base end
  local root, name, n = trim(top.stdout), base, 1
  while swarm.exec({ "git", "show-ref", "--verify", "--quiet", "refs/heads/swarm/" .. name }, { cwd = root }).ok
    or swarm.exec({ "test", "-e", root .. "-" .. name }).ok do
    n = n + 1
    name = base .. "-" .. n
  end
  return name
end

function agent.start(o)
  o = o or {}
  local kind = o.agent or "claude"
  local program = (agents[kind] or {}).command or kind
  local setup
  local here = swarm.session()
  local cwd = o.cwd or (here and here.cwd) or raw.cwd()
  local name = o.name
  local meta = { agent = kind }
  for k, v in pairs(o.meta or {}) do meta[k] = v end
  if o.worktree then
    local wt = type(o.worktree) == "string" and o.worktree or name or (kind .. "-" .. os.date("%H%M%S"))
    if not wt:match("^[%w%-_.]+$") then error("swarm.agent.start: worktree " .. wt .. ": letters, digits, - _ and . only", 2) end
    local top = swarm.exec({ "git", "rev-parse", "--show-toplevel" }, { cwd = cwd })
    if not top.ok then error("swarm.agent.start: " .. tostring(cwd) .. " isn't in a git repository", 2) end
    local root = top.stdout:gsub("%s+$", "")
    local def = worktree_defaults(root)
    local function opt(k) if o[k] ~= nil then return o[k] end return def[k] end
    local path = o.path or (root .. "-" .. wt)
    local branch = o.branch or ("swarm/" .. wt)
    if swarm.exec({ "git", "show-ref", "--verify", "--quiet", "refs/heads/" .. branch }, { cwd = root }).ok then
      error("swarm.agent.start: the branch " .. branch .. " exists already, maybe from an earlier agent: use another name, or delete it if you don't need it (git branch -D " .. branch .. ")", 2)
    end
    local cmd = { "git", "worktree", "add", "-b", branch, path }
    if opt("base") then table.insert(cmd, opt("base")) end
    local r = swarm.exec(cmd, { cwd = root })
    if not r.ok then error("swarm.agent.start: git worktree add: " .. git_error(r), 2) end
    cwd = path
    name = name or wt
    meta["agent.worktree"] = path
    meta["agent.branch"] = branch
    meta["agent.repo"] = root
    -- Where its work goes back to: the branch it starts from, or the one that's checked out.
    local from = opt("base")
    if from and not swarm.exec({ "git", "show-ref", "--verify", "--quiet", "refs/heads/" .. from }, { cwd = root }).ok then from = nil end
    from = from or trim(swarm.exec({ "git", "branch", "--show-current" }, { cwd = root }).stdout)
    if from ~= "" then meta["agent.base"] = from end
    if opt("copy") then copy_files(opt("copy"), root, path) end
    if opt("check") then meta["agent.check"] = opt("check") end
    if opt("teardown") then meta["agent.teardown"] = opt("teardown") end
    setup = opt("setup")
    local env = { SWARM_REPO = root }
    if opt("port") then
      env.PORT = tostring(opt("port") == true and raw.unused_port() or opt("port"))
      meta["agent.port"] = env.PORT
    end
    for k, v in pairs(o.env or {}) do env[k] = v end
    o = setmetatable({ env = env }, { __index = o })
  end
  if o.quiet then meta.quiet = "1" end
  if o.prompt then
    local task = trim(o.prompt)
    meta["agent.task"] = #task > 1000 and task:sub(1, utf8.offset(task, 0, 1001) - 1) or task
  end
  local words = { program }
  for _, a in ipairs(o.args or {}) do table.insert(words, q(a)) end
  if o.prompt then
    local prompt = trim(o.prompt)
    local option = (agents[kind] or {}).prompt
    option = option and option .. "=" or ""
    -- A command line is one line: printf puts the others back.
    if prompt:find("\n", 1, true) then
      prompt = prompt:gsub("\r", ""):gsub("\\", "\\\\"):gsub("\n", "\\n")
      table.insert(words, option .. '"$(printf %b ' .. q(prompt) .. ')"')
    else table.insert(words, option .. q(prompt)) end
  end
  local line = table.concat(words, " ")
  -- The setup runs in the session, where its output can be seen; the agent starts if it worked.
  if setup then line = q(raw.swarmctl) .. " agent-setup " .. q(kind) .. " " .. q(setup) .. " && " .. line end
  local s = swarm.new{ name = name, cwd = cwd, input = line, open = o.open,
                       group = o.group or "agents", meta = meta, env = o.env }
  return s
end

function agent.send(session, text)
  if type(session) == "table" then text = session.text; session = session.session end
  text = trim(text):gsub("[%c]", function(c) return (c == "\n" or c == "\t") and c or "" end)
  if text:find("\n", 1, true) then
    -- As a paste, so that the first line isn't sent on its own.
    text = "\27[200~" .. text .. "\27[201~"
  end
  swarm.send{ session = session, text = text }
  swarm.sleep(0.15)
  swarm.send{ session = session, text = "", enter = true }
end

-- Waits until the agent in `session` is in `state` ("waiting", "done", …; any change when nil).
function agent.wait(o)
  if type(o) == "string" then o = { session = o } end
  local s = swarm.session(o.session)
  if not s then return nil, "no such session" end
  local want = o.state
  if type(want) == "string" then want = { want } end
  local function ok(state)
    if not want then return true end
    for _, w in ipairs(want) do if w == state then return true end end
    return false
  end
  local now = agent.state(s.id)
  if want and now and ok(now.state) then return now end
  local ev, err = swarm.wait("agent", function(ev) return ev.session_id == s.id and ok(ev.state) end, o.timeout)
  if not ev then return nil, err end
  return ev
end

function agent.last_reply(session)
  local s = swarm.session(session)
  if not s then return nil, "no such session" end
  local info = raw.agent_info(s.id)
  -- An agent that says itself that it's done may do so a moment before its reply is stored.
  local st = swarm.status(s.id)
  local h = st and st.headline
  if h and h.state == "done" and h.updated_ms then
    local function old() return not info or info.at_ms < h.updated_ms - 1000 end
    while old() and os.time() * 1000 < h.updated_ms + 4000 do
      swarm.sleep(0.1)
      info = raw.agent_info(s.id)
    end
  end
  if not info then return nil, "no reply recorded yet (swarmctl agents install sets up the hooks)" end
  return info.reply, info
end

-- The session, worktree, branch, repository and base of an agent given as a session, a name
-- or id, or a result; the options may come in the result's table.
local function work_of(session, o)
  if type(session) == "table" and session.session then
    o = o or session
    session = session.session
  end
  local s = swarm.session(type(session) == "table" and session.id or session)
  if not s then return nil, "no such session" end
  local m = s.meta or {}
  local w = { session = s, path = m["agent.worktree"], branch = m["agent.branch"], root = m["agent.repo"], base = m["agent.base"], options = o or {} }
  if w.path and not w.root then
    local r = swarm.exec({ "git", "rev-parse", "--path-format=absolute", "--git-common-dir" }, { cwd = w.path })
    w.root = r and r.ok and trim(r.stdout):match("^(.*)/%.git$")
    if not w.root then return nil, "can't find the repository of " .. w.path end
  end
  if w.path and not w.base then
    local on = trim(swarm.exec({ "git", "branch", "--show-current" }, { cwd = w.root }).stdout)
    w.base = on ~= "" and on or nil
  end
  return w
end

local function count(n, what) return n .. " " .. what .. (n == 1 and "" or "s") end
raw.agent_work = { of = work_of, git_error = git_error, trim = trim, count = count }

-- What an agent did in its worktree, against the branch it started from.
function agent.changes(session)
  local w, why = work_of(session)
  if not w then return nil, why end
  if not w.path then return nil, (w.session.name or "the session") .. " has no worktree" end
  if not w.base then return nil, w.root .. " has no branch checked out" end
  local left = swarm.exec({ "git", "status", "--porcelain" }, { cwd = w.path })
  if not (left and left.ok) then return nil, "git status in " .. w.path .. ": " .. git_error(left) end
  local c = { worktree = w.path, branch = w.branch, base = w.base, repo = w.root, commits = 0, files = 0, added = 0, removed = 0, uncommitted = {}, paths = {} }
  local seen = {}
  local function touched(f) if not seen[f] then seen[f] = true table.insert(c.paths, f) end end
  for line in left.stdout:gmatch("[^\n]+") do
    table.insert(c.uncommitted, line:sub(4))
    touched(line:sub(4))
  end
  local ahead = swarm.exec({ "git", "rev-list", "--count", w.base .. "..HEAD" }, { cwd = w.path })
  if not ahead.ok then return nil, "git rev-list: " .. git_error(ahead) end
  c.commits = math.tointeger(tonumber(trim(ahead.stdout))) or 0
  for added, removed, file in swarm.exec({ "git", "diff", "--no-renames", "--numstat", w.base .. "...HEAD" }, { cwd = w.path }).stdout:gmatch("([%d-]+)\t([%d-]+)\t([^\n]+)") do
    touched(file)
    c.files = c.files + 1
    c.added = c.added + (math.tointeger(tonumber(added)) or 0)
    c.removed = c.removed + (math.tointeger(tonumber(removed)) or 0)
  end
  local parts = {}
  if c.commits > 0 then parts[1] = count(c.commits, "commit") .. ", " .. count(c.files, "file") .. " +" .. c.added .. " −" .. c.removed end
  if #c.uncommitted > 0 then parts[#parts + 1] = count(#c.uncommitted, "file") .. " not committed" end
  c.summary = #parts > 0 and table.concat(parts, ", ") or "no changes"
  return c
end

-- Merges an agent's branch into the one it started from, in the repository on this machine,
-- then finishes the agent. Nothing is pushed, and a conflict leaves everything as it was.
function agent.merge(session, o)
  local w, why = work_of(session, o)
  if not w then return nil, why end
  local c
  c, why = agent.changes(w.session.id)
  if not c then return nil, why end
  local now = agent.state(w.session.id)
  if now and (now.state == "working" or now.state == "waiting") then return nil, (w.session.name or "the agent") .. " is still " .. now.state end
  if #c.uncommitted > 0 then return nil, count(#c.uncommitted, "file") .. " not committed in " .. w.path end
  if c.commits == 0 then return nil, "nothing to merge" end
  local on = trim(swarm.exec({ "git", "branch", "--show-current" }, { cwd = w.root }).stdout)
  if w.session.meta["agent.check"] and not w.options.unchecked then
    local checked = agent.checked(w.session.id)
    if not checked then return nil, "its check hasn't run (swarm.agent.check, or unchecked = true)" end
    if not checked.current then return nil, "its files changed since its check ran" end
    if not checked.ok then return nil, "its check " .. checked.summary end
  end
  if on ~= w.base then return nil, w.root .. " is on " .. (on ~= "" and on or "no branch") .. ", not " .. w.base end
  local quiet = { GIT_TERMINAL_PROMPT = "0", GIT_EDITOR = "true" }
  local r = swarm.exec({ "git", "merge", "--no-edit", w.branch }, { cwd = w.root, env = quiet })
  if not r.ok then
    local files = trim(swarm.exec({ "git", "diff", "--name-only", "--diff-filter=U" }, { cwd = w.root }).stdout)
    if swarm.exec({ "git", "rev-parse", "--verify", "--quiet", "MERGE_HEAD" }, { cwd = w.root }).ok then
      swarm.exec({ "git", "merge", "--abort" }, { cwd = w.root })
    end
    if files ~= "" then return nil, "conflicts in " .. files:gsub("\n", ", ") .. "; nothing was merged" end
    return nil, "git merge: " .. git_error(r)
  end
  local done
  done, why = agent.finish(w.session.id, w.options)
  done = done or { session = w.session.name, worktree = w.path, branch = w.branch, left = why }
  done.merged, done.into = c.commits, w.base
  return done
end

-- Ends an agent and throws its work away: the worktree, what isn't committed, and the branch.
function agent.discard(session, o)
  local w, why = work_of(session, o)
  if not w then return nil, why end
  local opts = { force = true, delete_branch = true, teardown = w.options.teardown }
  return agent.finish(w.session.id, opts)
end

-- Ends an agent's session and takes its worktree away, unless that would lose work.
function agent.finish(session, o)
  local w, why = work_of(session, o)
  if not w then return nil, why end
  o = w.options
  local s, path, branch, root = w.session, w.path, w.branch, w.root
  if not path then
    swarm.remove(s.id)
    return { session = s.name }
  end
  local left = swarm.exec({ "git", "status", "--porcelain" }, { cwd = path })
  if not (left and left.ok) then return nil, "git status in " .. path .. ": " .. git_error(left) end
  if trim(left.stdout) ~= "" and not o.force then
    return nil, "uncommitted changes in " .. path .. ":\n" .. trim(left.stdout)
  end
  swarm.remove(s.id)
  local teardown = o.teardown
  if teardown == nil then teardown = s.meta["agent.teardown"] end
  if teardown then
    local env = { SWARM_REPO = root, PORT = s.meta["agent.port"] }
    local r = swarm.exec(teardown, { cwd = path, env = env })
    if not (r and r.ok) then return nil, "teardown failed, the worktree is still there: " .. trim(r and (r.stderr ~= "" and r.stderr or r.stdout)) end
  end
  local cmd = { "git", "worktree", "remove", path }
  if o.force then table.insert(cmd, 4, "--force") end
  local r = swarm.exec(cmd, { cwd = root })
  if not r.ok then return nil, "git worktree remove: " .. git_error(r) end
  -- -d keeps a branch whose commits aren't merged anywhere.
  local gone = branch and swarm.exec({ "git", "branch", o.delete_branch and "-D" or "-d", branch }, { cwd = root }).ok or false
  return { session = s.name, worktree = path, branch = branch, branch_deleted = gone }
end

for _, k in ipairs({ "state", "list", "start", "send", "wait", "last_reply", "name_for", "changes", "merge", "discard", "finish" }) do
  agent[k] = wrap("swarm.agent." .. k, agent[k])
end
for _, k in ipairs({ "badge", "broadcast", "find" }) do
  swarm[k] = wrap("swarm." .. k, swarm[k])
end

-- ---- Guards, packages, links and segments ----
swarm.guard = raw.guard
swarm.require = wrap("swarm.require", raw.require)
swarm.link = raw.declare_link

-- In init.lua: declares a segment the app shows. In a script: sets its text.
local function segment(api)
  return function(o, text, session)
    if raw.loading() then return raw.declare_segment(o) end
    if type(o) == "string" then o = { name = o, text = text, session = session } end
    if not o.name then error("swarm.segment: name is required", 2) end
    if not tostring(o.name):match("^[%w_%-]+$") then error("swarm.segment: name " .. tostring(o.name) .. ": letters, digits, - and _", 2) end
    local set = { ["segment." .. o.name] = o.text and tostring(o.text) or false }
    return api.meta{ session = o.session, set = set }
  end
end
swarm.segment = segment(swarm)

-- Every `seconds`, sets segment `name` on each session to fn(session) (nil clears).
function swarm.segment_every(name, seconds, fn, opts)
  opts = opts or {}
  local last = {}
  local function tick()
    for _, s in ipairs(swarm.sessions()) do
      if s.state == "running" and (not opts.filter or opts.filter(s)) then
        local ok, text = pcall(fn, s)
        if not ok then swarm.log("warn", "segment " .. name .. ": " .. tostring(text)) text = nil end
        local key = text == nil and "\0" or tostring(text)
        if last[s.id] ~= key then
          last[s.id] = key
          pcall(swarm.segment, { name = name, text = text and tostring(text) or false, session = s.id })
        end
      end
    end
  end
  tick()
  return swarm.every(seconds, tick)
end

-- ---- Agent pipelines ----
local finished = { done = true, error = true }

local function approves(rule, ev, s)
  if rule == true then return true end
  if type(rule) == "function" then return rule(ev, s) and true or false end
  if type(rule) == "table" then
    local msg = ev.msg or ""
    for _, pat in ipairs(rule) do
      if msg:find(pat) then return true end
    end
  end
  return false
end

-- Waits until every agent in `list` (sessions or ids) is done or failed.
function agent.drive(list, o)
  o = o or {}
  local pending, order, results = {}, {}, {}
  for _, x in ipairs(list) do
    local s = swarm.session(type(x) == "table" and x.id or x)
    if not s then error("swarm.agent.drive: no session " .. tostring(type(x) == "table" and x.id or x), 2) end
    pending[s.id] = s
    table.insert(order, s.id)
  end
  local approvals = 0
  local function finish(id, state)
    local s = pending[id]
    pending[id] = nil
    local reply = agent.last_reply(id)
    results[id] = { session = s, name = s.name, state = state, ok = state == "done", reply = reply,
                    worktree = s.meta and s.meta["agent.worktree"], branch = s.meta and s.meta["agent.branch"] }
    if o.on_done then o.on_done(results[id]) end
  end
  local function waiting(ev)
    local s = pending[ev.session_id]
    local max = o.max_approvals
    local yes = raw.agent_keys(ev.agent)
    if o.approve and yes and (not max or approvals < max) and approves(o.approve, ev, s) then
      -- An agent says that it waits as it draws the prompt, and may not take a key that soon.
      swarm.sleep(0.4)
      local now = agent.state(s.id)
      if now and finished[now.state] then return finish(s.id, now.state) end
      if not now or now.state ~= "waiting" then return end
      approvals = approvals + 1
      swarm.log("info", "approved for " .. s.name .. ": " .. (ev.msg or ev.kind or "?"))
      swarm.send_key{ session = s.id, keys = yes }
    elseif o.on_waiting then
      o.on_waiting(ev, s)
    elseif o.notify ~= false then
      pcall(swarm.notify, { title = s.name .. " is waiting", body = ev.msg or "the agent needs you", session = s.id })
    end
  end
  for _, id in ipairs(order) do
    local now = agent.state(id)
    if now and finished[now.state] then finish(id, now.state)
    elseif now and now.state == "waiting" then waiting({ session_id = id, agent = now.agent, state = "waiting", kind = now.kind, msg = now.msg }) end
  end
  local deadline = o.timeout and os.time() + o.timeout
  while next(pending) do
    local left
    if deadline then
      left = deadline - os.time()
      if left <= 0 then break end
    end
    local ev = swarm.wait("agent", function(ev) return pending[ev.session_id] ~= nil end, left)
    if not ev then break end
    if finished[ev.state] then finish(ev.session_id, ev.state)
    elseif ev.state == "waiting" then waiting(ev) end
  end
  for id, s in pairs(pending) do
    if o.interrupt ~= false then
      local a = agent.state(id)
      local _, stop = raw.agent_keys(a and a.agent)
      pcall(swarm.send_key, { session = id, keys = stop })
    end
    pending[id] = nil
    results[id] = { session = s, name = s.name, state = "timeout", ok = false, reply = agent.last_reply(id),
                    worktree = s.meta and s.meta["agent.worktree"], branch = s.meta and s.meta["agent.branch"] }
  end
  local out = {}
  for i, id in ipairs(order) do out[i] = results[id] end
  return out
end

local function copy(t) local c = {} for k, v in pairs(t or {}) do c[k] = v end return c end
local step_opts = { "approve", "max_approvals", "timeout", "on_waiting", "on_done", "notify", "interrupt" }

-- Starts one agent and waits for it: the result has ok, state, reply, session.
function agent.run(o)
  o = copy(o)
  -- The script gets the result: no "finished" notification for each helper.
  if o.quiet == nil then o.quiet = true end
  local s = agent.start(o)
  return agent.drive({ s }, o)[1]
end

-- Starts several agents at once and waits for all of them.
function agent.parallel(list, o)
  o = o or {}
  local started = {}
  for i, def in ipairs(list) do
    local d = copy(def)
    for _, k in ipairs({ "agent", "cwd", "args", "group", "quiet" }) do if d[k] == nil then d[k] = o[k] end end
    if d.quiet == nil then d.quiet = true end
    if d.worktree == true then d.worktree = (d.name or ("agent" .. i)) .. "-" .. os.date("%H%M%S") end
    started[i] = agent.start(d)
  end
  return agent.drive(started, o)
end

-- Runs steps in order: a step is one agent's table, or a list of them run at
-- once. A prompt can be a function of the previous step's result(s).
function agent.pipeline(steps, o)
  o = o or {}
  local prev
  for i, step in ipairs(steps) do
    local function prep(def, j)
      local d = copy(def)
      if type(d.prompt) == "function" then d.prompt = d.prompt(prev, j) end
      for _, k in ipairs({ "agent", "cwd", "args", "quiet" }) do if d[k] == nil then d[k] = o[k] end end
      for _, k in ipairs(step_opts) do if d[k] == nil then d[k] = o[k] end end
      return d
    end
    if step[1] then
      local defs = {}
      for j, def in ipairs(step) do defs[j] = prep(def, j) end
      local po = copy(o)
      for _, k in ipairs(step_opts) do if step[k] ~= nil then po[k] = step[k] end end
      prev = agent.parallel(defs, po)
      for _, r in ipairs(prev) do
        if not r.ok and o.keep_going ~= true then return prev, "step " .. i .. ": " .. r.name .. " " .. r.state end
      end
    else
      local d = prep(step)
      if d.worktree == true then d.worktree = (d.name or ("step" .. i)) .. "-" .. os.date("%H%M%S") end
      prev = agent.run(d)
      if not prev.ok and o.keep_going ~= true then return prev, "step " .. i .. ": " .. prev.name .. " " .. prev.state end
    end
    if o.on_step then o.on_step(i, prev) end
  end
  return prev
end

for _, k in ipairs({ "drive", "run", "parallel", "pipeline" }) do
  agent[k] = wrap("swarm.agent." .. k, agent[k])
end

-- Hosts get badges, segments and broadcast too.
local server = swarm.server
swarm.server = function(host)
  local t = server(host)
  if not t.badge then
    t.badge = wrap("swarm.server(" .. string.format("%q", host) .. ").badge", badge(t))
    t.segment = wrap("swarm.server(" .. string.format("%q", host) .. ").segment", segment(t))
  end
  return t
end
"#;
