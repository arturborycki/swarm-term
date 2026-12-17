//! The commands built on the Lua features: `swarmctl test`, `secrets`, `ask`,
//! `workspace` and `repl`.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use swarm_proto::MetaUpdate;

use crate::lua::{self, config::Config, more, secrets};
use crate::{connect, find, print_json, testrun, Exit};

#[derive(Subcommand)]
pub enum SecretsCmd {
    /// Shell code that loads a folder's secrets on entering it: eval "$(swarmctl secrets init zsh)".
    Init { shell: String },
    /// Save a secret in the Keychain, typed at a hidden prompt; use it as keychain:NAME.
    Set { name: String },
    /// Run a command with this folder's secrets in its environment.
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// The variables that apply here and where each comes from (never the values).
    #[command(alias = "list")]
    Ls,
    /// What the shell code runs.
    #[command(hide = true)]
    Env {
        shell: String,
        #[arg(long)]
        cwd: PathBuf,
        #[arg(long, default_value = "", allow_hyphen_values = true)]
        loaded: String,
    },
}

#[derive(Subcommand)]
pub enum WorkspaceCmd {
    /// Save the app's open tabs, with their panes, folders and running commands.
    Save { name: String },
    /// Open a saved workspace: new sessions in the same folders, running the same commands.
    Restore {
        name: String,
        /// Only open the sessions; don't run their commands.
        #[arg(long)]
        no_run: bool,
    },
    /// The saved workspaces.
    #[command(alias = "list")]
    Ls,
    /// Delete a saved workspace (not its sessions).
    Rm { name: String },
}

async fn config_at(dir: &std::path::Path) -> Result<Config> {
    let rt = lua::Runtime::new(None, None, None)?;
    rt.load_config(&lua::config_path()).await;
    Ok(rt.load_project(dir).await)
}

/// Runs `cmd` with its output shown and kept.
async fn tee(cmd: &str) -> Result<(i32, String)> {
    let mut c = tokio::process::Command::new("/bin/sh");
    c.args(["-c", cmd]).stdin(Stdio::inherit()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if std::io::stdout().is_terminal() {
        // Their output goes through a pipe, but it's still for a terminal.
        for (k, v) in [("CARGO_TERM_COLOR", "always"), ("FORCE_COLOR", "1"), ("PY_COLORS", "1")] {
            if std::env::var_os(k).is_none() {
                c.env(k, v);
            }
        }
    }
    let mut child = c.spawn().context("run /bin/sh")?;
    let (out, err) = (child.stdout.take().context("stdout")?, child.stderr.take().context("stderr")?);
    async fn copy(mut from: impl tokio::io::AsyncRead + Unpin, mut to: impl Write) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut all = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = from.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let _ = to.write_all(&buf[..n]).and_then(|()| to.flush());
            all.extend_from_slice(&buf[..n]);
        }
        all
    }
    let (out, err) = tokio::join!(copy(out, std::io::stdout()), copy(err, std::io::stderr()));
    let status = child.wait().await?;
    let code = std::os::unix::process::ExitStatusExt::signal(&status).map_or(status.code().unwrap_or(1), |s| 128 + s);
    Ok((code, format!("{}\n{}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&err))))
}

/// Shows `text` on the tab of the session this runs in (`None` clears it).
async fn badge(text: Option<(&str, &str)>) {
    let Some(id) = std::env::var("SWARM_SESSION_ID").ok().filter(|s| !s.is_empty()) else { return };
    let Ok(client) = connect(&None).await else { return };
    let (t, c) = text.unwrap_or_default();
    let ui = BTreeMap::from([("badge".to_string(), t.to_string()), ("badge.color".to_string(), c.to_string())]);
    let _ = client.set_meta(&id, MetaUpdate { name: None, ui }).await;
}

pub async fn test_cmd(failed: bool, format: Option<&str>, words: &[String], json: bool) -> Result<i32> {
    let dir = std::env::current_dir()?;
    let given = match words {
        [] => None,
        // One word may be a whole line: swarmctl test "npm test".
        [one] => Some(one.clone()),
        many => Some(many.iter().map(|w| lua::shell_quote(w)).collect::<Vec<_>>().join(" ")),
    };
    let last = testrun::last(&dir);
    let (base, cmd) = if failed {
        let Some(last) = last else { return Err(Exit(2, "no tests have run here yet with swarmctl test".into()).into()) };
        if last.results.ok() {
            println!("Nothing failed last time ({}).", last.results.summary());
            return Ok(0);
        }
        let base = given.unwrap_or(last.cmd);
        let again = last.results.rerun(&base).unwrap_or_else(|| base.clone());
        eprintln!("$ {again}");
        (base, again)
    } else {
        let Some(cmd) = given.or(last.map(|l| l.cmd)) else {
            return Err(Exit(2, "which command? For example: swarmctl test cargo test".into()).into());
        };
        (cmd.clone(), cmd)
    };
    if let Some(f) = format.filter(|f| !testrun::FORMATS.contains(f)) {
        return Err(Exit(2, format!("no format {f:?} (one of {})", testrun::FORMATS.join(", "))).into());
    }
    badge(Some(("testing…", ""))).await;
    let (code, output) = tee(&cmd).await?;
    let Some(mut results) = testrun::parse(&output, format) else {
        badge(None).await;
        eprintln!("swarmctl: no test results in the output (cargo, pytest, jest, vitest and go test are understood)");
        return Ok(code);
    };
    if code != 0 && results.ok() {
        results.failed = 1; // It stopped before it could say what.
    }
    if results.ok() {
        badge(Some((&format!("{} passed", results.passed), "green"))).await;
    } else {
        badge(Some((&format!("{} failed", results.failed), "red"))).await;
    }
    if json {
        print_json(&results)?;
    } else {
        eprintln!("\n{}", results.summary());
        for l in results.list() {
            eprintln!("  {l}");
        }
        if !results.ok() {
            eprintln!("Run only these again: swarmctl test --failed");
        }
    }
    testrun::remember(&dir, &testrun::LastRun { cmd: base, results });
    Ok(code)
}

fn env_settings(all: &[secrets::Secrets], dir: &std::path::Path) -> BTreeMap<String, String> {
    secrets::for_folder(all, &dir.display().to_string())
}

/// Every value of `env`, and what couldn't be read.
async fn read_all(env: &BTreeMap<String, String>) -> (BTreeMap<String, String>, Vec<String>) {
    let (mut values, mut failed) = (BTreeMap::new(), Vec::new());
    for (k, reference) in env {
        match secrets::read(reference).await {
            Ok(v) => {
                values.insert(k.clone(), v);
            }
            Err(e) => failed.push(format!("{k}: {e:#}")),
        }
    }
    (values, failed)
}

pub async fn secrets_cmd(cmd: &SecretsCmd, json: bool) -> Result<i32> {
    match cmd {
        SecretsCmd::Init { shell } => {
            let exe = std::env::current_exe()?;
            let Some(code) = secrets::shell_init(shell, &exe.display().to_string()) else {
                return Err(Exit(2, format!("no setup for {shell:?} (zsh, bash or fish)")).into());
            };
            print!("{code}");
            Ok(0)
        }
        SecretsCmd::Set { name } => {
            secrets::check_reference(&format!("keychain:{name}"))?;
            if name.contains('/') || name.starts_with('-') {
                bail!("{name:?}: a name without / or a leading -");
            }
            let user = std::env::var("USER").unwrap_or_default();
            // `-w` last: security asks for the value itself, so it's never an argument.
            let status = std::process::Command::new("/usr/bin/security")
                .args(["add-generic-password", "-U", "-s", name, "-a", &user, "-w"])
                .status()
                .context("run security")?;
            if !status.success() {
                bail!("the Keychain didn't save it");
            }
            println!("Saved. Use it as keychain:{name}, for example in swarm.secrets.");
            Ok(0)
        }
        SecretsCmd::Run { command } => {
            let dir = std::env::current_dir()?;
            let env = env_settings(&config_at(&dir).await?.secrets, &dir);
            if env.is_empty() {
                eprintln!("swarmctl: no secrets are set up for {}", dir.display());
            }
            let (values, failed) = read_all(&env).await;
            if !failed.is_empty() {
                bail!("{}", failed.join("\n"));
            }
            let e = std::os::unix::process::CommandExt::exec(std::process::Command::new(&command[0]).args(&command[1..]).envs(values));
            bail!("{}: {e}", command[0]);
        }
        SecretsCmd::Ls => {
            let dir = std::env::current_dir()?;
            let cfg = config_at(&dir).await?;
            cfg.diagnostics.iter().for_each(|d| eprintln!("{d}"));
            let env = env_settings(&cfg.secrets, &dir);
            if json {
                print_json(&env)?;
            } else if env.is_empty() {
                println!("no secrets for {} (swarm.secrets in init.lua or a trusted .swarm.lua)", dir.display());
            }
            if !json {
                env.iter().for_each(|(k, v)| println!("{k}\t{v}"));
            }
            Ok(0)
        }
        SecretsCmd::Env { shell, cwd, loaded } => {
            let env = env_settings(&config_at(cwd).await?.secrets, cwd);
            let stamp = secrets::stamp(&env);
            if stamp == *loaded {
                return Ok(0);
            }
            let (values, failed) = read_all(&env).await;
            for f in failed {
                eprintln!("swarm: {f}");
            }
            if !values.is_empty() {
                let names: Vec<&str> = values.keys().map(String::as_str).collect();
                eprintln!("swarm: loaded {}", names.join(", "));
            }
            print!("{}", secrets::shell_code(shell, loaded, &values, &stamp));
            Ok(0)
        }
    }
}

pub async fn ask_cmd(host: &Option<String>, session: Option<String>, lines: Option<usize>, model: Option<String>, words: &[String]) -> Result<i32> {
    let session = session.or_else(|| std::env::var("SWARM_SESSION_ID").ok().filter(|s| host.is_none() && !s.is_empty()));
    let piped = if std::io::stdin().is_terminal() {
        None
    } else {
        let mut text = String::new();
        std::io::stdin().take(1 << 20).read_to_string(&mut text).context("read standard input")?;
        Some(text).filter(|t| !t.trim().is_empty())
    };
    let terminal = match (piped, session) {
        (Some(t), _) => Some(t),
        (None, Some(q)) => {
            let client = connect(host).await?;
            let s = find(&client, &q).await?;
            let text = crate::history_text(&client, &s.id).await?;
            let all: Vec<&str> = text.lines().collect();
            Some(all[all.len().saturating_sub(lines.unwrap_or(200))..].join("\n"))
        }
        (None, None) => None,
    };
    let (default_model, command) = more::ask_settings(&config_at(&std::env::current_dir()?).await?);
    let prompt = if words.is_empty() { "What went wrong here, and how do I fix it?".to_string() } else { words.join(" ") };
    if terminal.is_none() && words.is_empty() {
        return Err(Exit(2, "ask what? Run it inside a Swarm session, with -s, or pipe text to it".into()).into());
    }
    let q = more::Question { prompt, terminal, model: model.or(default_model), command, timeout: std::time::Duration::from_secs(180) };
    println!("{}", more::ask(q).await.map_err(|e| anyhow::anyhow!("{e}"))?);
    Ok(0)
}

/// The Lua behind `swarmctl agent`: its options are the first argument, as JSON.
pub const AGENT_SCRIPT: &str = r#"
local o = swarm.json.decode(swarm.args[1])
if swarm.host then error("swarmctl agent starts agents on this machine", 0) end
local kinds = {}
for kind in (o.agent or "claude"):gmatch("[^,]+") do kinds[#kinds + 1] = kind end
if o.queue then
  local id = swarm.agent.queue{ agent = kinds, cwd = o.cwd, name = o.name, prompt = o.task, here = o.here }
  if o.json then return { queued = id } end
  return print("queued as task " .. id .. (swarm.agent.queue_paused() and " (the queue is paused: swarmctl queue resume)" or " (the agent board starts it, or swarmctl queue run)"))
end
local function failed(e) error((tostring(e):gsub("^.-swarm%.agent%.%a+: ", "")), 0) end
local function short(path)
  local home = os.getenv("HOME")
  return home and path:sub(1, #home + 1) == home .. "/" and "~" .. path:sub(#home + 1) or path
end
if #kinds > 1 then
  if o.here then failed("several agents on one task each need a worktree: leave out --here") end
  local ok, all = pcall(swarm.agent.race, { agents = kinds, cwd = o.cwd, name = o.name, prompt = o.task })
  if not ok then failed(all) end
  if o.focus then swarm.focus(all[1].id) end
  local out = {}
  for i, s in ipairs(all) do
    local m = s.meta
    out[i] = { session = s.id, name = s.name, worktree = m["agent.worktree"], branch = m["agent.branch"] }
    if not o.json then print(s.name .. " works in " .. short(m["agent.worktree"]) .. " on " .. m["agent.branch"]) end
  end
  if o.json then return out end
  return
end
local name = o.name or swarm.agent.name_for(o.task, not o.here and o.cwd or nil)
local ok, s = pcall(swarm.agent.start, { agent = kinds[1], cwd = o.cwd, name = name, worktree = not o.here and name or nil, prompt = o.task })
if not ok then failed(s) end
if o.focus then swarm.focus(s.id) end
local m = s.meta
if o.json then return { session = s.id, name = s.name, worktree = m["agent.worktree"], branch = m["agent.branch"] } end
print(m["agent.worktree"] and s.name .. " works in " .. short(m["agent.worktree"]) .. " on " .. m["agent.branch"] or "started " .. s.name)
"#;

/// The Lua behind `swarmctl queue`.
pub const QUEUE_SCRIPT: &str = r#"
local cmd, a, b = swarm.args[1], swarm.args[2], swarm.args[3]
if swarm.host then error("swarmctl queue is for agents on this machine", 0) end
local function line(t) return (t.prompt:gsub("%s+", " ")) end
if cmd == "ls" then
  local l = swarm.agent.queued()
  if a == "json" then return l end
  if #l == 0 then print("no tasks waiting (swarmctl agent --queue TASK)") end
  if swarm.agent.queue_paused() then print("the queue is paused (swarmctl queue resume)") end
  for _, t in ipairs(l) do print(t.id, t.agent, t.cwd, line(t) .. (t.error and " (not started: " .. t.error .. ")" or "")) end
elseif cmd == "add" then
  local o = swarm.json.decode(b)
  local n = 0
  for l in (a .. "\n"):gmatch("([^\n]*)\n") do
    l = l:match("^%s*(.-)%s*$")
    if l ~= "" and l:sub(1, 1) ~= '#' then swarm.agent.queue{ prompt = l, agent = o.agent, cwd = o.cwd } n = n + 1 end
  end
  print("queued " .. n .. (n == 1 and " task" or " tasks"))
elseif cmd == "rm" then
  if not swarm.agent.unqueue(a) then error("no task " .. a .. " in the queue", 0) end
elseif cmd == "start" then
  local s, why = swarm.agent.start_queued(a)
  if not s then error(why, 0) end
elseif cmd == "pause" or cmd == "resume" then
  swarm.agent.pause_queue(cmd == "pause")
elseif cmd == "run" then
  if swarm.agent.queue_paused() then error("the queue is paused (swarmctl queue resume)", 0) end
  -- Until every task has been started; the agents go on.
  while true do
    swarm.agent.run_queue()
    local left = 0
    for _, t in ipairs(swarm.agent.queued()) do if t.error then print("not started: " .. line(t) .. ": " .. t.error) else left = left + 1 end end
    if left == 0 then break end
    swarm.wait("agent", nil, 5)
  end
end
"#;

/// Ends this process as Ctrl-C does once the one that started it is gone, however it went.
pub fn end_with_parent() {
    let parent = unsafe { libc::getppid() };
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if unsafe { libc::getppid() } != parent {
                unsafe { libc::raise(libc::SIGINT) };
                return;
            }
        }
    });
}

/// The Lua behind a workspace command.
pub fn workspace_script(cmd: &WorkspaceCmd) -> (&'static str, Vec<String>) {
    match cmd {
        WorkspaceCmd::Save { name } => (
            "local w, why = swarm.workspace.save(swarm.args[1]) if not w then error(why, 0) end \
             print(string.format('saved %s: %d session%s in %d tab%s', w.name, w.sessions, w.sessions == 1 and '' or 's', w.tabs, w.tabs == 1 and '' or 's'))",
            vec![name.clone()],
        ),
        WorkspaceCmd::Restore { name, no_run } => (
            "local l, why = swarm.workspace.restore(swarm.args[1], { run = swarm.args[2] ~= 'no' }) if not l then error(why, 0) end \
             print(string.format('started %d session%s', #l, #l == 1 and '' or 's'))",
            vec![name.clone(), if *no_run { "no" } else { "yes" }.into()],
        ),
        WorkspaceCmd::Ls => (
            "local l = swarm.workspace.list() if #l == 0 then print('no workspaces (swarmctl workspace save NAME)') end \
             for _, w in ipairs(l) do print(w.name, w.sessions .. ' sessions', w.tabs .. ' tabs', os.date('%Y-%m-%d %H:%M', w.saved or 0)) end",
            vec![],
        ),
        WorkspaceCmd::Rm { name } => ("if not swarm.workspace.remove(swarm.args[1]) then error('no workspace ' .. swarm.args[1], 0) end", vec![name.clone()]),
    }
}
