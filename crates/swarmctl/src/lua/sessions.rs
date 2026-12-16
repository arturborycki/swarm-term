//! The session calls (`swarm.sessions`, `swarm.new`, `swarm.send`, …), on the
//! daemon of this machine (or `--host`'s), or on another host's through
//! `swarm.server(host)`.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use mlua::{Lua, Table, Value};
use swarm_client::Client;
use swarm_proto::{CreateOpts, MetaUpdate, SessionInfo, Size};
use tokio::time::Instant;

use super::{ext, home, rt_err, session_json, to_lua, Conn, Phase, Shared};

/// Puts the session calls in `tbl`, acting through `conn`.
pub fn install(lua: &Lua, tbl: &Table, st0: &Shared, conn0: &Rc<Conn>) -> mlua::Result<()> {
        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "sessions",
            lua.create_async_function(move |lua, ()| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (client, host) = live(&st, &conn, "swarm.sessions").await?;
                    let list = client.list().await.map_err(ext)?;
                    let v: Vec<serde_json::Value> = list.iter().map(|s| session_json(s, host.as_deref())).collect();
                    to_lua(&lua, &serde_json::Value::Array(v))
                }
            })?,
        )?;

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "session",
            lua.create_async_function(move |lua, q: Value| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (client, host) = live(&st, &conn, "swarm.session").await?;
                    let list = client.list().await.map_err(ext)?;
                    let query = match q {
                        Value::Nil => match st.borrow().here().filter(|_| conn.primary) {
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

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "new",
            lua.create_async_function(move |lua, opts: Option<Table>| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let opts = match opts {
                        Some(t) => t,
                        None => lua.create_table()?,
                    };
                    let opened = opts.get::<Option<bool>>("open")?.unwrap_or(true);
                    let (info, host, pending) = create_session(&lua, &st, &conn, &opts, "swarm.new", true).await?;
                    // The app shows it in a tab of its own, in the background.
                    let apps = if opened && conn.primary {
                        let args = serde_json::json!({ "focus": false });
                        super::send_app_action(&st, super::Queued { name: "tab.open".into(), session: Some(info.id.clone()), args })
                            .await
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    if let Some((client, cmd)) = pending {
                        let app_wait = if apps > 0 { Duration::from_secs(10) } else { Duration::ZERO };
                        super::idle_until(&st, type_when_ready(&client, &info.id, &cmd, app_wait), None).await.expect("no deadline")?;
                    }
                    to_lua(&lua, &session_json(&info, host.as_deref()))
                }
            })?,
        )?;

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "send",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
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
                    let (client, id) = target(&st, &conn, "swarm.send", sess).await?;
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

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "send_key",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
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
                    let (client, id) = target(&st, &conn, "swarm.send_key", sess).await?;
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

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "capture",
            lua.create_async_function(move |lua, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (sess, unwrap) = session_and_flag(&v, "unwrap")?;
                    let (client, id) = target(&st, &conn, "swarm.capture", sess).await?;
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

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "rename",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (name, sess) = match v {
                        Value::String(s) => (s.to_string_lossy(), None),
                        Value::Table(t) => (t.get::<Option<String>>("name")?.unwrap_or_default(), t.get::<Option<String>>("session")?),
                        other => return Err(rt_err(format!("swarm.rename: expected a name or a table, got {}", other.type_name()))),
                    };
                    let (client, id) = target(&st, &conn, "swarm.rename", sess).await?;
                    let name = if name.is_empty() { None } else { Some(name) };
                    client.set_meta(&id, MetaUpdate { name: Some(name), ui: BTreeMap::new() }).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "meta",
            lua.create_async_function(move |lua, v: Option<Table>| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let t = match v {
                        Some(t) => t,
                        None => lua.create_table()?,
                    };
                    let (client, id) = target(&st, &conn, "swarm.meta", t.get::<Option<String>>("session")?).await?;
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

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "kill",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (sess, signal) = match &v {
                        Value::Table(t) => (t.get::<Option<String>>("session")?, t.get::<Option<String>>("signal")?),
                        Value::String(s) => (Some(s.to_string_lossy()), None),
                        Value::Nil => (None, None),
                        other => return Err(rt_err(format!("swarm.kill: expected a session or a table, got {}", other.type_name()))),
                    };
                    let (client, id) = target(&st, &conn, "swarm.kill", sess).await?;
                    let sig = crate::parse_signal(signal.as_deref().unwrap_or("HUP")).map_err(|e| rt_err(format!("swarm.kill: {e}")))?;
                    client.kill(&id, sig).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "remove",
            lua.create_async_function(move |_, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (sess, _) = session_and_flag(&v, "")?;
                    let (client, id) = target(&st, &conn, "swarm.remove", sess).await?;
                    client.remove(&id).await.map_err(ext)?;
                    Ok(())
                }
            })?,
        )?;

        let st = st0.clone();
        let conn = conn0.clone();
        tbl.set(
            "status",
            lua.create_async_function(move |lua, v: Value| {
                let st = st.clone();
                let conn = conn.clone();
                async move {
                    let (sess, _) = session_and_flag(&v, "")?;
                    let (client, id) = target(&st, &conn, "swarm.status", sess).await?;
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

    Ok(())
}

/// The connection, for a call that needs the daemon; refused while init.lua loads.
pub async fn live(st: &Shared, conn: &Rc<Conn>, what: &str) -> mlua::Result<(Client, Option<String>)> {
    if st.borrow().phase == Phase::Config {
        return Err(rt_err(format!("{what} isn't available while init.lua loads; call it from an action or a script")));
    }
    let connected = conn.client.borrow().clone();
    let client = match connected {
        Some(c) => c,
        // Connecting (over ssh, to another host) can take a while.
        None => super::idle_until(st, conn.client(), None).await.expect("no deadline").map_err(|e| rt_err(format!("{what}: {e}")))?,
    };
    Ok((client, conn.host.clone()))
}

/// The session a call acts on: `session` if given (id, id prefix or name), else the current one.
pub async fn target(st: &Shared, conn: &Rc<Conn>, what: &str, session: Option<String>) -> mlua::Result<(Client, String)> {
    let (client, _) = live(st, conn, what).await?;
    let current = if conn.primary { st.borrow().here() } else { None };
    let id = match session {
        Some(q) => {
            let list = client.list().await.map_err(ext)?;
            swarm_client::resolve(&list, &q).map_err(|e| rt_err(format!("{what}: {e}")))?.id.clone()
        }
        None if !conn.primary => {
            return Err(rt_err(format!("{what}: name the session (session = …) on {}", conn.host.as_deref().unwrap_or("this machine"))));
        }
        None => current.ok_or_else(|| {
            rt_err(format!("{what}: no session (pass session = …, run inside a Swarm session, or use swarmctl do -s)"))
        })?,
    };
    Ok((client, id))
}

/// `nil`, `"session"` or `{ session = …, <flag> = true }`.
pub fn session_and_flag(v: &Value, flag: &str) -> mlua::Result<(Option<String>, bool)> {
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

/// How the app names itself in a session's client list ("Swarm on <host>").
const APP_CLIENT_PREFIX: &str = "Swarm on ";

/// Types `cmd` (and Enter) into session `id` once it is ready for it: its shell
/// has drawn a prompt and, if the app attaches within `app_wait`, the app has
/// set that shell up. The app types its own setup when it attaches, and output
/// from before that doesn't show in its pane, so a command typed earlier would
/// run unseen.
pub async fn type_when_ready(client: &Client, id: &str, cmd: &str, app_wait: Duration) -> mlua::Result<()> {
    let info = |list: Vec<SessionInfo>| list.into_iter().find(|s| s.id == id);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if client.list().await.ok().and_then(info).is_some_and(|s| s.last_output_ms > 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !app_wait.is_zero() {
        let mut attached_at = None;
        let deadline = Instant::now() + app_wait;
        while Instant::now() < deadline {
            let s = client.list().await.ok().and_then(info);
            if let Some(s) = s.filter(|s| s.clients.iter().any(|c| c.name.starts_with(APP_CLIENT_PREFIX))) {
                attached_at = Some(s.last_output_ms);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if let Some(mut last) = attached_at {
            // The app's setup echoes in the session: wait for it to start (briefly),
            // then for the session to go quiet.
            let started = Instant::now();
            let mut quiet_since = Instant::now();
            let mut moved = false;
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let Some(s) = client.list().await.ok().and_then(info) else { break };
                if s.last_output_ms != last {
                    last = s.last_output_ms;
                    moved = true;
                    quiet_since = Instant::now();
                } else if (moved || started.elapsed() >= Duration::from_secs(3))
                    && quiet_since.elapsed() >= Duration::from_millis(700)
                {
                    break;
                }
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    client.write(id, format!("{cmd}\r").into_bytes()).await.map_err(ext)
}

/// Starts a session from `swarm.new`'s options. The script hears its events
/// from then on (it joins the script's scope). `open`: whether the app may
/// open it as a tab by itself (`swarm.split` places it instead). Returns the
/// command still to type (`run` or `input`), which the caller types with
/// [`type_when_ready`] once the app has been asked to show the session.
pub async fn create_session(
    lua: &Lua,
    st: &Shared,
    conn: &Rc<Conn>,
    opts: &Table,
    what: &str,
    open_default: bool,
) -> mlua::Result<(SessionInfo, Option<String>, Option<(Client, String)>)> {
    let (client, host) = live(st, conn, what).await?;
    let command = match opts.get::<Value>("command")? {
        Value::Nil => Vec::new(),
        Value::String(s) => vec!["/bin/sh".to_string(), "-c".to_string(), s.to_string_lossy()],
        Value::Table(t) => t.sequence_values::<String>().collect::<mlua::Result<Vec<_>>>()?,
        other => return Err(rt_err(format!("{what}: command must be a string or a list, got {}", other.type_name()))),
    };
    let run: Option<String> = opts.get("run")?;
    if let Some(r) = &run {
        swarm_proto::check_restart_command(r).map_err(|why| rt_err(format!("{what}: run {r:?}: {why}")))?;
    }
    // Typed once like `run`, but not run again after a reboot (a coding agent's first
    // prompt, say: after a reboot the agent resumes its conversation instead).
    let input: Option<String> = opts.get("input")?;
    if run.is_some() && input.is_some() {
        return Err(rt_err(format!("{what}: give run or input, not both")));
    }
    if input.as_deref().is_some_and(|i| i.contains(['\r', '\n'])) {
        return Err(rt_err(format!("{what}: input is one line")));
    }
    let mut env = Vec::new();
    if let Some(t) = opts.get::<Option<Table>>("env")? {
        for pair in t.pairs::<String, String>() {
            env.push(pair?);
        }
    }
    let mut ui: BTreeMap<String, String> = BTreeMap::new();
    ui.insert("created_by".into(), "swarmctl".into());
    let opened = opts.get::<Option<bool>>("open")?.unwrap_or(open_default);
    if opened {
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
    let create = CreateOpts { command, cwd, env, size: Size { cols: 120, rows: 32 }, name: opts.get("name")?, ui };
    let info = client.create(create).await.map_err(ext)?;
    if conn.primary {
        st.borrow_mut().hear(&info.id);
    }
    let _ = (lua, opened);
    let pending = run.or(input).map(|cmd| (client, cmd));
    Ok((info, host, pending))
}
