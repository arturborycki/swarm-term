//! `swarmctl service`: Lua scripts the daemon keeps running, and `swarmctl project`.
//!
//! A service runs in a session of its own (named `service:<name>`, in the
//! `services` group, not opened as a tab), so it outlives the app and the
//! terminal that started it, its output is its log, and the daemon starts it
//! again after a reboot (`swarmctl daemon restore on`) like any session's
//! command. In that session `swarmctl service run <name>` runs the script and
//! runs it again when it ends, as the service's policy says, waiting longer
//! after each quick failure.
//!
//! What a service runs is kept in `<state dir>/services/<name>.json`, written
//! by `service start` and `service up`, so the session's command stays one
//! short line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use swarm_client::Client;
use swarm_proto::{CreateOpts, SessionInfo, Size};

use crate::lua::{self, config::Service, project};
use crate::{connect, print_json, Exit, GuardCmd, PkgCmd, ProjectCmd, ServiceCmd};

/// The metadata key that marks a service's session.
pub const META_SERVICE: &str = "service";

fn spec_dir() -> PathBuf {
    swarm_proto::paths::state_dir().join("services")
}

fn spec_path(name: &str) -> PathBuf {
    spec_dir().join(format!("{name}.json"))
}

fn read_spec(name: &str) -> Option<Service> {
    serde_json::from_str(&std::fs::read_to_string(spec_path(name)).ok()?).ok()
}

fn write_spec(s: &Service) -> Result<()> {
    std::fs::create_dir_all(spec_dir())?;
    let p = spec_path(&s.name);
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(s)?)?;
    std::fs::rename(tmp, p)?;
    Ok(())
}

fn specs() -> BTreeMap<String, Service> {
    let mut out = BTreeMap::new();
    if let Ok(dir) = std::fs::read_dir(spec_dir()) {
        for e in dir.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "json") {
                if let Some(s) = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Service>(&t).ok()) {
                    out.insert(s.name.clone(), s);
                }
            }
        }
    }
    out
}

/// The sessions running services, by service name.
fn running(list: &[SessionInfo]) -> BTreeMap<String, &SessionInfo> {
    list.iter().filter(|s| s.is_running()).filter_map(|s| Some((s.ui.get(META_SERVICE)?.clone(), s))).collect()
}

/// How the session runs swarmctl: by name when that's this program on PATH (so an
/// upgrade doesn't break it), else by its full path.
fn swarmctl_word() -> String {
    let me = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let on_path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path).map(|d| d.join("swarmctl")).find(|p| p.is_file()).and_then(|p| p.canonicalize().ok())
    });
    match (&me, &on_path) {
        (Some(a), Some(b)) if a == b => "swarmctl".into(),
        (Some(a), _) => crate::resume::quote(&a.display().to_string()),
        _ => "swarmctl".into(),
    }
}

/// Starts service `spec` in a new session (after writing down what it runs).
async fn start(client: &Client, spec: &Service) -> Result<SessionInfo> {
    if !Path::new(&spec.script).is_file() {
        bail!("{}: no such script", spec.script);
    }
    write_spec(spec)?;
    let line = format!("exec {} service run {}", swarmctl_word(), spec.name);
    swarm_proto::check_restart_command(&line).map_err(|why| anyhow::anyhow!("{line:?}: {why}"))?;
    let mut ui = BTreeMap::new();
    ui.insert("created_by".to_string(), "swarmctl".to_string());
    ui.insert(META_SERVICE.to_string(), spec.name.clone());
    ui.insert("group".to_string(), "services".to_string());
    ui.insert(swarm_proto::META_RESTART.to_string(), line.clone());
    let cwd = Path::new(&spec.script).parent().map(|p| p.display().to_string());
    let info = client
        .create(CreateOpts { command: Vec::new(), cwd, env: Vec::new(), size: Size { cols: 160, rows: 40 }, name: Some(format!("service:{}", spec.name)), ui })
        .await?;
    // Typed once the shell has drawn its prompt, as `swarmctl up` does.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if client.list().await.is_ok_and(|v| v.iter().any(|s| s.id == info.id && s.last_output_ms > 0)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    client.write(&info.id, format!("{line}\r").into_bytes()).await?;
    Ok(info)
}

async fn stop(client: &Client, list: &[SessionInfo], name: &str) -> Result<bool> {
    let mut found = false;
    for s in list.iter().filter(|s| s.ui.get(META_SERVICE).map(String::as_str) == Some(name)) {
        client.remove(&s.id).await?;
        found = true;
    }
    Ok(found)
}

pub async fn service_cmd(host: &Option<String>, cmd: ServiceCmd, json: bool) -> Result<i32> {
    if host.is_some() {
        bail!("services run on this computer's daemon; run swarmctl service on the other host");
    }
    if let ServiceCmd::Run { name } = cmd {
        return run(&name).await;
    }
    let client = connect(host).await?;
    let list = client.list().await?;
    match cmd {
        ServiceCmd::Up => {
            let rt = lua::Runtime::new(None, None, None)?;
            let cfg = rt.load_config(&lua::config_path()).await;
            for d in cfg.diagnostics.iter().filter(|d| d.level == lua::config::Level::Error) {
                eprintln!("swarmctl: {d}");
            }
            let on = running(&list);
            let mut started = 0;
            for spec in cfg.services.values() {
                let changed = read_spec(&spec.name).as_ref().map(|old| Service { source: String::new(), ..old.clone() }) != Some(Service { source: String::new(), ..spec.clone() });
                match (on.get(&spec.name), changed) {
                    (Some(_), false) => continue,
                    (Some(_), true) => {
                        stop(&client, &list, &spec.name).await?;
                        println!("restarting {} (its declaration changed)", spec.name);
                    }
                    (None, _) => println!("starting {}", spec.name),
                }
                start(&client, spec).await?;
                started += 1;
            }
            if cfg.services.is_empty() {
                println!("init.lua declares no services (swarm.service{{ name = …, script = … }})");
            } else if started == 0 {
                println!("every service is running");
            }
            Ok(0)
        }
        ServiceCmd::Start { name, script, args, scoped, restart } => {
            if !lua::config::valid_service_name(&name) {
                return Err(Exit(2, format!("{name:?}: use lowercase letters, digits, - and _")).into());
            }
            if !lua::config::RESTART_POLICIES.contains(&restart.as_str()) {
                return Err(Exit(2, format!("--restart is one of {}", lua::config::RESTART_POLICIES.join(", "))).into());
            }
            if running(&list).contains_key(&name) {
                return Err(Exit(1, format!("{name} is already running (swarmctl service restart {name})")).into());
            }
            let script = std::fs::canonicalize(&script).with_context(|| format!("{}", script.display()))?;
            let spec = Service { name, script: script.display().to_string(), args, all: !scoped, restart, source: "swarmctl service start".into() };
            let info = start(&client, &spec).await?;
            println!("started {} in session {}", spec.name, &info.id[..info.id.len().min(10)]);
            Ok(0)
        }
        ServiceCmd::Stop { name } => {
            if !stop(&client, &list, &name).await? {
                return Err(Exit(1, format!("{name} isn't running")).into());
            }
            println!("stopped {name}");
            Ok(0)
        }
        ServiceCmd::Restart { name } => {
            let spec = read_spec(&name).ok_or_else(|| Exit(1, format!("no service named {name:?}")))?;
            stop(&client, &list, &name).await?;
            start(&client, &spec).await?;
            println!("restarted {name}");
            Ok(0)
        }
        ServiceCmd::Ls => {
            let on = running(&list);
            let all = specs();
            let rows: Vec<serde_json::Value> = all
                .values()
                .map(|s| {
                    let sess = on.get(&s.name);
                    serde_json::json!({
                        "name": s.name,
                        "running": sess.is_some(),
                        "session_id": sess.map(|x| x.id.clone()),
                        "script": s.script,
                        "args": s.args,
                        "restart": s.restart,
                        "all": s.all,
                    })
                })
                .collect();
            if json {
                print_json(&rows)?;
                return Ok(0);
            }
            if rows.is_empty() {
                println!("no services (swarmctl service start <name> <script.lua>, or swarm.service in init.lua)");
                return Ok(0);
            }
            let w = all.keys().map(|k| k.len()).max().unwrap_or(4).max(4);
            println!("{:<w$}  {:<7}  SCRIPT", "NAME", "STATE");
            for r in rows {
                let state = if r["running"].as_bool() == Some(true) { "running" } else { "stopped" };
                println!("{:<w$}  {state:<7}  {}", r["name"].as_str().unwrap_or_default(), r["script"].as_str().unwrap_or_default());
            }
            Ok(0)
        }
        ServiceCmd::Logs { name, lines } => {
            let s = list
                .iter()
                .filter(|s| s.ui.get(META_SERVICE).map(String::as_str) == Some(name.as_str()))
                .max_by_key(|s| s.created_ms)
                .ok_or_else(|| Exit(1, format!("no session for service {name:?}")))?;
            let screen = client.screen(&s.id).await?;
            let all = crate::screen_lines(&screen, true);
            let text: Vec<&String> = all.iter().rev().skip_while(|l| l.trim().is_empty()).collect::<Vec<_>>().into_iter().rev().collect();
            for l in text.iter().skip(text.len().saturating_sub(lines)) {
                println!("{l}");
            }
            Ok(0)
        }
        ServiceCmd::Run { .. } => unreachable!(),
    }
}

fn stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    crate::time_of_day(secs)
}

/// Runs service `name` until its policy says to stop.
async fn run(name: &str) -> Result<i32> {
    let mut backoff = Duration::from_secs(1);
    loop {
        let spec = read_spec(name).ok_or_else(|| Exit(1, format!("no service named {name:?} (its file in {} is gone)", spec_dir().display())))?;
        println!("{} starting {} {}", stamp(), spec.script, spec.args.join(" "));
        let began = Instant::now();
        let req = crate::DoRequest {
            script: Some(spec.script.clone()),
            args: spec.args.clone(),
            eval: None,
            json_args: None,
            origin: "service".into(),
            keybinding: None,
            session: None,
            all: spec.all,
            run_for: None,
            fail_fast: false,
            json: false,
        };
        let code = match Box::pin(crate::do_cmd(&None, req)).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{} error: {e:#}", stamp());
                e.downcast_ref::<Exit>().map_or(1, |x| x.0)
            }
        };
        let again = match spec.restart.as_str() {
            "always" => true,
            "never" => false,
            _ => code != 0,
        };
        if !again {
            println!("{} ended with status {code}", stamp());
            return Ok(code);
        }
        if began.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1);
        }
        println!("{} ended with status {code}; starting again in {}s", stamp(), backoff.as_secs());
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

pub async fn project_cmd(cmd: &ProjectCmd, json: bool) -> Result<i32> {
    let here = |d: &Option<PathBuf>| d.clone().or_else(|| std::env::current_dir().ok()).unwrap_or_default();
    let file_for = |d: &Option<PathBuf>| -> Result<PathBuf> {
        let dir = here(d);
        project::find(&dir).ok_or_else(|| Exit(1, format!("no {} in {} or a folder above it", project::FILE, dir.display())).into())
    };
    match cmd {
        ProjectCmd::Status { dir } => {
            let Some(file) = project::find(&here(dir)) else {
                if json {
                    print_json(&serde_json::json!({ "file": null }))?;
                } else {
                    println!("no {} here or above", project::FILE);
                }
                return Ok(0);
            };
            let text = std::fs::read(&file)?;
            let trust = match project::trust_of(&file, &text) {
                project::Trust::Trusted => "trusted",
                project::Trust::Untrusted => "not trusted",
                project::Trust::Changed => "changed since you trusted it",
            };
            let rt = lua::Runtime::new(None, None, None)?;
            rt.load_config(&lua::config_path()).await;
            let cfg = rt.load_project(file.parent().unwrap_or(Path::new("/"))).await;
            let actions: Vec<&str> = cfg.actions.values().filter(|a| !a.hidden && a.source.starts_with(project::FILE)).map(|a| a.name.as_str()).collect();
            if json {
                print_json(&serde_json::json!({ "file": file, "trust": trust, "actions": actions }))?;
            } else {
                println!("{}: {trust}", file.display());
                if !actions.is_empty() {
                    println!("actions: {}", actions.join(", "));
                }
                for d in cfg.diagnostics.iter().filter(|d| d.source.starts_with(project::FILE)) {
                    println!("{d}");
                }
            }
            Ok(0)
        }
        ProjectCmd::Trust { dir } => {
            let file = file_for(dir)?;
            project::trust(&file)?;
            println!("trusted {} as it is now; it loads when you work in {}", file.display(), file.parent().unwrap_or(Path::new("/")).display());
            Ok(0)
        }
        ProjectCmd::Untrust { dir } => {
            let file = file_for(dir)?;
            if project::untrust(&file)? {
                println!("{} is no longer trusted", file.display());
            } else {
                println!("{} wasn't trusted", file.display());
            }
            Ok(0)
        }
        ProjectCmd::List => {
            let all = project::trusted();
            if json {
                let rows: Vec<_> = all.iter().map(|(p, t)| serde_json::json!({ "file": p, "unchanged": *t == project::Trust::Trusted })).collect();
                print_json(&rows)?;
            } else if all.is_empty() {
                println!("no trusted projects");
            } else {
                for (p, t) in all {
                    println!("{p}{}", if t == project::Trust::Trusted { "" } else { "  (changed or gone)" });
                }
            }
            Ok(0)
        }
    }
}

/// `swarmctl guard …`: command guards from init.lua and the project's .swarm.lua.
pub async fn guard_cmd(cmd: &GuardCmd, json: bool) -> Result<i32> {
    use lua::guards::Verdict;
    match cmd {
        GuardCmd::Init { shell } => {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "swarmctl".into());
            let Some(code) = lua::guards::shell_init(shell, &exe) else { bail!("no guard setup for {shell:?}: zsh, bash or fish") };
            print!("{code}");
            Ok(0)
        }
        GuardCmd::Ls { dir } => {
            let dir = dir.clone().or_else(|| std::env::current_dir().ok()).unwrap_or_default();
            let rt = lua::Runtime::new(None, None, None)?;
            rt.load_config(&lua::config_path()).await;
            let cfg = rt.load_project(&dir).await;
            if json {
                print_json(&cfg.guards)?;
                return Ok(0);
            }
            if cfg.guards.is_empty() {
                println!("no guards (swarm.guard in {})", cfg.path);
            }
            for g in &cfg.guards {
                let action = serde_json::to_value(g.action).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                println!("{action}\t{}\t{}", g.pattern, g.source);
            }
            Ok(0)
        }
        GuardCmd::Check { cwd, session, ask, line } => {
            let line = line.join(" ");
            let cwd = cwd.clone().or_else(|| std::env::current_dir().ok()).unwrap_or_default();
            let rt = lua::Runtime::new(None, None, None)?;
            let cfg = rt.load_config(&lua::config_path()).await;
            if cfg.guards.is_empty() && crate::lua::project::find(&cwd).is_none() {
                return Ok(0);
            }
            rt.load_project(&cwd).await;
            let session = session.clone().or_else(|| std::env::var("SWARM_SESSION_ID").ok());
            let d = rt.check_command(&line, &cwd.display().to_string(), session.as_deref()).await;
            if json {
                print_json(&d)?;
            } else {
                for m in &d.messages {
                    eprintln!("swarm: {m}");
                }
            }
            Ok(match d.verdict {
                Verdict::Allow | Verdict::Warn => 0,
                Verdict::Deny => 3,
                Verdict::Confirm if *ask => {
                    if confirm_on_tty("Run it anyway? [y/N] ") {
                        0
                    } else {
                        3
                    }
                }
                Verdict::Confirm => 2,
            })
        }
    }
}

fn confirm_on_tty(question: &str) -> bool {
    use std::io::{BufRead, Write};
    let Ok(tty) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty") else { return false };
    let mut w = &tty;
    let _ = write!(w, "{question}");
    let _ = w.flush();
    let mut answer = String::new();
    let _ = std::io::BufReader::new(&tty).read_line(&mut answer);
    matches!(answer.trim(), "y" | "Y" | "yes")
}

/// `swarmctl pkg …`.
pub fn pkg_cmd(cmd: &PkgCmd, json: bool) -> Result<i32> {
    match cmd {
        PkgCmd::Add { source, name } => lua::packages::pkg_cmd("add", Some(source), name.as_deref(), json),
        PkgCmd::Update { name } => lua::packages::pkg_cmd("update", name.as_deref(), None, json),
        PkgCmd::Rm { name } => lua::packages::pkg_cmd("rm", Some(name), None, json),
        PkgCmd::Ls => lua::packages::pkg_cmd("ls", None, None, json),
    }
}
