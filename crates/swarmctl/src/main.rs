//! `swarmctl`: list, create, attach to and manage swarm-term sessions.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use swarm_client::{resolve, Attachment, Client, StreamEvent};
use swarm_proto::{SearchOpts, 
    now_ms, AttachMode, CreateOpts, MetaUpdate, ProgramStatus, SessionInfo, SessionState, Size, StatusRecord, StatusState,
};
use tokio::sync::mpsc;

mod agents;
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
mod cron;
mod export;
mod layout;
mod mcp;
mod program;
mod resume;
#[cfg(feature = "lua")]
mod lua;
#[cfg(feature = "lua")]
mod testrun;
#[cfg(feature = "lua")]
mod tools;
#[cfg(feature = "lua")]
mod services;
#[cfg(not(feature = "lua"))]
mod services {
    pub async fn service_cmd(_: &Option<String>, _: super::ServiceCmd, _: bool) -> anyhow::Result<i32> {
        anyhow::bail!("this swarmctl was built without Lua")
    }
    pub async fn project_cmd(_: &super::ProjectCmd, _: bool) -> anyhow::Result<i32> {
        anyhow::bail!("this swarmctl was built without Lua")
    }
    pub async fn guard_cmd(_: &super::GuardCmd, _: bool) -> anyhow::Result<i32> {
        // Without Lua there are no guards: every command runs.
        Ok(0)
    }
    pub fn pkg_cmd(_: &super::PkgCmd, _: bool) -> anyhow::Result<i32> {
        anyhow::bail!("this swarmctl was built without Lua")
    }
}
mod watch;

/// Ctrl-\ detaches, as in dtach.
const DETACH_KEY: u8 = 0x1c;
/// For this long after replayed output, terminal responses in the input are
/// answers to replayed queries, not to the live program, and are dropped.
const REPLAY_INPUT_GUARD: Duration = Duration::from_millis(250);

#[derive(Parser)]
#[command(name = "swarmctl", version = swarm_client::swarm_proto::VERSION, about = "Manage swarm-term sessions")]
struct Cli {
    /// Talk to the daemon on this host over ssh instead of the local one.
    #[arg(long, global = true)]
    host: Option<String>,
    /// Print JSON instead of text (ls, info, new, capture, wait).
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[cfg(feature = "lua")]
#[derive(Subcommand, Debug)]
enum QueueCmd {
    /// List the tasks, in order (the default).
    Ls,
    /// Add the tasks in a file, one per line (- for standard input). Lines with # are left out.
    Add {
        file: String,
        /// Which agent works on them, or several as claude,codex.
        #[arg(short, long)]
        agent: Option<String>,
        /// The repository to work in (the current folder by default).
        #[arg(long)]
        cwd: Option<String>,
    },
    /// Remove a task by its number.
    Rm { id: u64 },
    /// Start a task now, however many agents are working.
    Start { id: u64 },
    /// Start no tasks on their own until it's resumed; start still does.
    Pause,
    /// Start tasks on their own again.
    Resume,
    /// Start the tasks as agents finish, without the agent board, until none is left.
    Run,
}

#[derive(Subcommand)]
enum Cmd {
    /// List sessions.
    Ls,
    /// Create a session and attach to it.
    New {
        #[arg(short, long)]
        name: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        /// Don't attach; print the new session's id.
        #[arg(short, long)]
        detached: bool,
        /// Don't attach; wait for the command to exit and exit with its status.
        #[arg(long)]
        wait: bool,
        /// With --wait: give up after this long (like 90s, 10m, 2h) and exit 1.
        #[arg(long = "for", value_name = "DURATION", value_parser = parse_duration, requires = "wait")]
        wait_for: Option<Duration>,
        /// Command to run instead of your login shell.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Attach to a session (by id, id prefix or name). Ctrl-\ detaches.
    Attach {
        session: String,
        /// Watch without typing or resizing.
        #[arg(long)]
        readonly: bool,
        /// Skip the replay of buffered output.
        #[arg(long)]
        live: bool,
    },
    /// Send a signal to a session's process (default HUP).
    Kill {
        session: String,
        #[arg(short, long, default_value = "HUP")]
        signal: String,
    },
    /// End a session if needed and drop it for good.
    Rm { session: String },
    /// Rename a session ("" clears the name).
    Rename { session: String, name: String },
    /// Set UI metadata keys (empty value removes a key).
    Meta {
        session: String,
        #[arg(value_parser = parse_kv)]
        pairs: Vec<(String, String)>,
    },
    /// Show everything known about a session (default: the one this runs in).
    Info { session: Option<String> },
    /// Start the sessions a layout describes (~/.config/swarm/layouts/<name>.toml,
    /// or a path): its tabs and panes, each in its folder, running its
    /// command. The Swarm app opens them as tabs with their panes split.
    /// With --host, every tab is on that host. Without a layout, lists them.
    Up { layout: Option<String> },
    /// Watch a session without typing or resizing: a session here (id, id
    /// prefix or name), or the socket path another user shared with you.
    Watch {
        session: String,
        /// Start with what it prints from now on, not what's on its screen.
        #[arg(long)]
        live: bool,
    },
    /// Let another user on this machine watch a session, read-only, for a
    /// while (`swarmctl watch <path>` on their side). Without a session,
    /// lists what's shared.
    Share {
        session: Option<String>,
        /// Their user name.
        #[arg(short, long)]
        user: Option<String>,
        /// How long, in minutes (at most a day).
        #[arg(short, long, default_value_t = 60)]
        minutes: u32,
        /// Stop sharing the session (or everything, without one).
        #[arg(long)]
        stop: bool,
    },
    /// Run a command again in a session when it's recreated after a reboot
    /// (needs `swarmctl daemon restore on`). Without --run or --clear, shows it.
    OnReboot {
        #[command(flatten)]
        target: Target,
        /// The command, one line, such as "npm run dev".
        #[arg(long, conflicts_with = "clear")]
        run: Option<String>,
        /// Don't run anything again.
        #[arg(long)]
        clear: bool,
    },
    /// Type text into a session (standard input if no text is given). Enter
    /// is pressed only with --enter or a newline in the text.
    Send {
        #[command(flatten)]
        target: Target,
        /// Press Enter after the text.
        #[arg(short, long)]
        enter: bool,
        text: Option<String>,
    },
    /// Press keys in a session: enter, tab, esc, backspace, up, f5, ctrl+c,
    /// alt+b, shift+tab, ctrl+left, or a single character.
    SendKey {
        #[command(flatten)]
        target: Target,
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Print what a session's screen shows now (the visible rows; `dump`
    /// prints the scrollback).
    Capture {
        #[command(flatten)]
        target: Target,
        /// Keep colors and styles as escape sequences.
        #[arg(long)]
        ansi: bool,
        /// Join lines the terminal wrapped.
        #[arg(long)]
        unwrap: bool,
    },
    /// Wait for a session's program to exit, and exit with its status.
    Wait {
        #[command(flatten)]
        target: Target,
        /// Give up after this long (like 90s, 10m, 2h) and exit 1.
        #[arg(long = "for", value_name = "DURATION", value_parser = parse_duration)]
        wait_for: Option<Duration>,
        /// Instead, wait until the program reports one of these states
        /// (working, blocked, done, error, idle), and exit 0. Exits with the
        /// program's status if it ends first.
        #[arg(long, value_delimiter = ',', value_parser = parse_state)]
        until: Vec<StatusState>,
    },
    /// What programs report about themselves: working, blocked (waiting for
    /// you), done or error, with a message. Every session, or one with -s.
    Status {
        /// Session id, id prefix or name.
        #[arg(short, long)]
        session: Option<String>,
        /// Mark the session seen: drop its done and error reports and its
        /// last notification.
        #[arg(long, requires = "session")]
        clear: bool,
    },
    /// TCP ports that programs in sessions listen on, such as a development
    /// server. Every session, or one with -s.
    Ports {
        /// Session id, id prefix or name.
        #[arg(short, long)]
        session: Option<String>,
        /// Stop the program listening on this port instead.
        #[cfg(feature = "lua")]
        #[arg(long, value_name = "PORT", conflicts_with = "session")]
        free: Option<u16>,
        /// With --free: kill it if it doesn't end when asked.
        #[cfg(feature = "lua")]
        #[arg(long, requires = "free")]
        force: bool,
    },
    /// Find text in sessions' output: every session's scrollback, spilled
    /// output included, newest lines first. Plain text, case-insensitive
    /// unless it has a capital letter. Exits 1 when nothing matches.
    Grep {
        text: String,
        /// Only this session: id, id prefix or name.
        #[arg(short, long)]
        session: Option<String>,
        /// Ignore case even when the text has capitals.
        #[arg(short, long, conflicts_with = "case_sensitive")]
        ignore_case: bool,
        /// Match case even when the text has no capitals.
        #[arg(short = 'S', long)]
        case_sensitive: bool,
        /// Most lines shown per session, the most recent ones.
        #[arg(short, long, default_value_t = 20)]
        max: u32,
    },
    /// Print changes as they happen: sessions created, exited, renamed or
    /// removed, clients attaching, program status, bells and notifications.
    Events,
    /// Print a session's output: everything still kept, including what was
    /// spilled to disk (`swarmd spill on`), oldest first.
    Dump {
        session: String,
        /// The bytes as written, escape sequences included.
        #[arg(long, conflicts_with = "html")]
        raw: bool,
        /// A web page with the output's colors.
        #[arg(long)]
        html: bool,
    },
    /// Record a session as an asciinema recording (asciicast v2): what's on
    /// its screen now, then everything it prints, until Ctrl-C or it exits.
    /// Play it with `asciinema play`.
    Record {
        session: String,
        /// Write to this file instead of standard output.
        #[arg(short, long)]
        output: Option<std::path::PathBuf>,
        /// Start with what it prints from now on, not what's on its screen.
        #[arg(long)]
        live: bool,
    },
    /// Daemon control.
    Daemon {
        #[command(subcommand)]
        cmd: DaemonCmd,
    },
    /// Have coding agents (Claude Code, Codex) show in Swarm when they're working, waiting for
    /// you or done.
    Agents {
        #[command(subcommand)]
        cmd: AgentsCmd,
    },
    /// Run a Lua script, or a custom action from init.lua (`swarmctl do scratch`).
    /// A script that calls swarm.on or sets timers keeps running until it stops.
    Do {
        /// A .lua file, `-` for standard input, or the name of an action defined in init.lua.
        #[arg(required_unless_present = "eval")]
        script: Option<String>,
        /// name=value arguments (n=2 is a number, on=true a boolean). A script also gets every word in swarm.args.
        args: Vec<String>,
        /// Run this Lua instead of a file.
        #[arg(short = 'e', long = "eval", value_name = "CODE", conflicts_with = "script")]
        eval: Option<String>,
        /// Arguments as a JSON object, or @file to read them from a file.
        #[arg(long = "args", value_name = "JSON")]
        json_args: Option<String>,
        /// Who runs an action: the app passes key or palette.
        #[arg(long, hide = true, default_value = "api")]
        origin: String,
        /// The key that ran the action, for ctx.keybinding (the app passes it).
        #[arg(long = "key", hide = true, value_name = "KEY")]
        keybinding: Option<String>,
        #[command(flatten)]
        target: Target,
        /// Hear events from every session, not only this one (or -s's).
        #[arg(long)]
        all: bool,
        /// Stop after this long (like 90s, 10m, 2h).
        #[arg(long = "for", value_name = "DURATION", value_parser = parse_duration)]
        run_for: Option<Duration>,
        /// Exit with status 1 at the first error in a handler or timer.
        #[arg(long)]
        fail_fast: bool,
    },
    /// The configuration file, ~/.config/swarm/init.lua (or $SWARM_CONFIG).
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// List the custom actions defined in init.lua (and this folder's trusted .swarm.lua).
    Actions,
    /// Lua scripts the daemon keeps running: declared in init.lua (swarm.service) or started here.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Command guards (swarm.guard): what the shell asks before running a command line.
    Guard {
        #[command(subcommand)]
        cmd: GuardCmd,
    },
    /// Shared Lua packages for swarm.require: add (and so trust) them from git.
    Pkg {
        #[command(subcommand)]
        cmd: PkgCmd,
    },
    /// A Model Context Protocol server on standard input and output, so coding
    /// agents can see and drive sessions and run your actions.
    Mcp,
    /// A repository's own .swarm.lua: trust it so its actions load when you work there.
    Project {
        #[command(subcommand)]
        cmd: ProjectCmd,
    },
    /// Run tests, show the number of failures on this session's tab and list
    /// them; --failed runs only those again. Understands cargo, pytest, jest,
    /// vitest and go test. Without a command, the last one used here.
    #[cfg(feature = "lua")]
    Test {
        /// Only the tests that failed last time.
        #[arg(long)]
        failed: bool,
        /// What the output is, when it isn't recognized.
        #[arg(long)]
        format: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Environment variables from the Keychain or 1Password for a project's folder (swarm.secrets).
    #[cfg(feature = "lua")]
    Secrets {
        #[command(subcommand)]
        cmd: tools::SecretsCmd,
    },
    /// Ask Claude about this session's output, or about text piped in: swarmctl ask why did this fail.
    /// Uses Claude Code, and sends it that text.
    #[cfg(feature = "lua")]
    Ask {
        /// Session id, id prefix or name (the one this runs in by default).
        #[arg(short, long)]
        session: Option<String>,
        /// How many of its last lines to send (200).
        #[arg(long)]
        lines: Option<usize>,
        #[arg(long)]
        model: Option<String>,
        question: Vec<String>,
    },
    /// Save the tabs open in the app under a name, and open them again later.
    #[cfg(feature = "lua")]
    Workspace {
        #[command(subcommand)]
        cmd: tools::WorkspaceCmd,
    },
    /// Start a coding agent on a task, in a git worktree of its own.
    #[cfg(feature = "lua")]
    Agent {
        /// What it should do.
        #[arg(required = true)]
        task: Vec<String>,
        /// A name for its tab, worktree and branch (made from the task by default).
        #[arg(short, long)]
        name: Option<String>,
        /// claude (the default), codex, or another agent's command. Several, as claude,codex,
        /// work on the task at once, each in its own worktree: keep the best one's work.
        #[arg(short, long)]
        agent: Option<String>,
        /// Start it when fewer than agents.limit (3) agents are working.
        #[arg(long)]
        queue: bool,
        /// The repository, or folder, to work in (the current one by default).
        #[arg(long)]
        cwd: Option<String>,
        /// Work in the folder itself instead of a worktree.
        #[arg(long)]
        here: bool,
        /// Show its tab right away.
        #[arg(long)]
        focus: bool,
    },
    /// Tasks waiting for a coding agent. The agent board starts them in order while fewer than
    /// agents.limit (3) agents are working.
    #[cfg(feature = "lua")]
    Queue {
        #[command(subcommand)]
        cmd: Option<QueueCmd>,
    },
    /// Show the coding agents in a panel in the app, with buttons to approve and stop them,
    /// until Ctrl-C.
    #[cfg(feature = "lua")]
    Board {
        /// End when the program that started it does (the app's View → Agent Board).
        #[arg(long, hide = true)]
        with_parent: bool,
        /// No panel while there are no agents.
        #[arg(long)]
        hide_empty: bool,
    },
    /// A Lua prompt connected to your sessions, for trying things out.
    #[cfg(feature = "lua")]
    Repl {
        /// The session calls act on by default: id, id prefix or name.
        #[arg(short, long)]
        session: Option<String>,
    },
    /// Run by a coding agent's hook: reports the agent's event to the session it runs in.
    #[command(hide = true)]
    AgentHook {
        /// claude or codex.
        agent: String,
        /// The event as JSON (Codex passes it here; Claude Code on standard input).
        event: Option<String>,
    },
    /// Typed into a session that came back after a reboot: runs the program that was in it, as
    /// the program said to.
    #[command(hide = true)]
    ResumeProgram,
    /// Run by `swarm.agent.start`: prepares a worktree in the agent's session, shown as the
    /// agent's state.
    #[command(hide = true)]
    AgentSetup { agent: String, command: String },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Load the file without changing anything and report its mistakes and
    /// what it sets up (--json: everything, as the app reads it).
    Check {
        /// Another file to check, such as a draft.
        path: Option<std::path::PathBuf>,
    },
    /// Print where the file is.
    Path,
    /// Give your editor completion and checks for the `swarm` table: writes types for the Lua
    /// language server beside init.lua.
    Types {
        /// Print them instead.
        #[arg(long)]
        print: bool,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Start the services init.lua declares (restarting ones whose declaration changed).
    Up,
    /// Run a script as a service: kept running in a session of its own, and after a reboot.
    Start {
        name: String,
        /// The script (a .lua file).
        script: std::path::PathBuf,
        /// Words for swarm.args.
        args: Vec<String>,
        /// Hear only the sessions the script starts, not every session.
        #[arg(long)]
        scoped: bool,
        /// When to start it again: on-failure (the default), always, never.
        #[arg(long, default_value = "on-failure")]
        restart: String,
    },
    /// Stop a service (it won't start again until you start it).
    Stop { name: String },
    /// Stop and start a service.
    Restart { name: String },
    /// The services, and whether each runs.
    #[command(alias = "list")]
    Ls,
    /// What a service printed lately.
    Logs {
        name: String,
        /// How many lines.
        #[arg(short = 'n', long, default_value_t = 40)]
        lines: usize,
    },
    /// Runs a service, starting it again as its policy says (what its session runs).
    #[command(hide = true)]
    Run { name: String },
}

#[derive(Subcommand)]
enum ProjectCmd {
    /// Which .swarm.lua applies here, and whether it's trusted.
    Status { dir: Option<std::path::PathBuf> },
    /// Trust the .swarm.lua that applies here, as it is now (read it first).
    Trust { dir: Option<std::path::PathBuf> },
    /// Stop trusting it.
    Untrust { dir: Option<std::path::PathBuf> },
    /// Every trusted project file.
    #[command(alias = "ls")]
    List,
}

#[derive(Subcommand)]
enum GuardCmd {
    /// Shell code that checks each command line first: eval "$(swarmctl guard init zsh)".
    Init { shell: String },
    /// Check a command line: exit 0 runs it, 2 asks first, 3 stops it.
    Check {
        /// Where it runs (the current directory by default).
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
        /// The session it runs in ($SWARM_SESSION_ID by default).
        #[arg(long)]
        session: Option<String>,
        /// Ask on the terminal instead of exiting 2.
        #[arg(long)]
        ask: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        line: Vec<String>,
    },
    /// The guards that apply here.
    #[command(alias = "list")]
    Ls { dir: Option<std::path::PathBuf> },
}

#[derive(Subcommand)]
enum PkgCmd {
    /// Clone a package and trust it at its current commit (github:owner/repo[@ref], or a git URL).
    Add {
        source: String,
        /// Call it this instead of the repository's name.
        #[arg(long)]
        name: Option<String>,
    },
    /// Take a package's (or every package's) latest commit.
    Update { name: Option<String> },
    /// Remove a package.
    #[command(alias = "remove")]
    Rm { name: String },
    /// The packages.
    #[command(alias = "list")]
    Ls,
}

#[derive(Subcommand, Clone, Copy)]
enum AgentsCmd {
    /// Add hooks to Claude Code and a notify program to Codex (the files are backed up first).
    Install,
    /// Remove them again.
    Uninstall,
    /// Show whether each agent reports to Swarm.
    Status,
}

/// The session a command acts on: `-s`, or else the session it runs in.
#[derive(clap::Args)]
struct Target {
    /// Session id, id prefix or name. Default: the session this command
    /// runs in ($SWARM_SESSION_ID).
    #[arg(short, long)]
    session: Option<String>,
}

#[derive(Subcommand)]
enum DaemonCmd {
    Status,
    Start,
    /// Stop the daemon; sessions keep running.
    Stop,
    /// Start the daemon at login (launchd agent / systemd user unit).
    InstallService,
    /// Start the daemon only when needed again.
    UninstallService,
    /// Show whether the daemon starts at login.
    ServiceStatus,
    /// Move running sessions to the daemon's shim program without
    /// restarting them (the daemon does this itself when it starts).
    UpgradeShims {
        /// Also redo sessions whose shim already runs the daemon's build.
        #[arg(long)]
        force: bool,
    },
    /// Recreate sessions whose processes are gone (after a reboot) when the
    /// daemon starts: on, off, or status.
    Restore {
        #[arg(value_parser = ["on", "off", "status"], default_value = "status")]
        state: String,
    },
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or_else(|| format!("expected key=value, got {s}"))
}

/// Exit statuses besides 0 (done) and the waited-for program's own:
/// 1 failed, 2 bad command line, 3 no such session (or more than one
/// matches), 4 the daemon couldn't be reached.
const EXIT_NOT_FOUND: i32 = 3;
const EXIT_UNREACHABLE: i32 = 4;

/// An error that ends swarmctl with a particular status.
#[derive(Debug)]
struct Exit(i32, String);

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for Exit {}

fn main() {
    let cli = Cli::parse();
    // Runs on every agent event: no runtime and no daemon connection.
    if let Some(Cmd::AgentHook { agent, event }) = &cli.cmd {
        agents::run_hook(agent, event.as_deref());
        return;
    }
    if let Some(Cmd::ResumeProgram) = &cli.cmd {
        let Err(e) = program::resume() else { return };
        eprintln!("swarmctl: {e:#}");
        std::process::exit(1);
    }
    if let Some(Cmd::AgentSetup { agent, command }) = &cli.cmd {
        std::process::exit(agents::run_setup(agent, command));
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let code = match rt.block_on(run(cli)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("swarmctl: {e:#}");
            e.downcast_ref::<Exit>().map_or(1, |x| x.0)
        }
    };
    rt.shutdown_timeout(Duration::from_millis(100));
    std::process::exit(code);
}

async fn connect(host: &Option<String>) -> Result<Client> {
    let client = match host {
        Some(h) => Client::connect_ssh(h, "swarmctl").await,
        None => Client::connect_local("swarmctl").await,
    };
    client.map_err(|e| Exit(EXIT_UNREACHABLE, format!("{e:#}")).into())
}

/// A daemon from before a request existed drops the connection when it
/// gets one: say so instead of "connection lost".
fn older_daemon(client: &Client, e: anyhow::Error) -> anyhow::Error {
    let daemon = &client.daemon().version;
    if daemon != swarm_client::swarm_proto::VERSION
        && format!("{e:#}").contains("connection to daemon lost")
    {
        return anyhow::anyhow!(
            "swarmd {daemon} on {} is older than this swarmctl ({}) and doesn't support this. \
             Update it: connect to the host from the Swarm app, or run `swarmctl daemon stop` there \
             so the next command starts the installed swarmd (sessions keep running)",
            client.daemon().hostname,
            swarm_client::swarm_proto::VERSION
        );
    }
    e
}

/// `swarmctl agents …`, here or, with `--host`, by the host's own swarmctl over ssh.
async fn agents_cmd(host: &Option<String>, cmd: AgentsCmd, json: bool) -> Result<i32> {
    let sub = match cmd {
        AgentsCmd::Install => "install",
        AgentsCmd::Uninstall => "uninstall",
        AgentsCmd::Status => "status",
    };
    if let Some(host) = host {
        let remote = format!(
            "bin=\"$HOME/.local/share/swarm/bin/swarmctl\"; [ -x \"$bin\" ] || bin=swarmctl; exec \"$bin\" agents {sub}{}",
            if json { " --json" } else { "" }
        );
        swarm_client::check_ssh_host(host)?;
        let status = tokio::process::Command::new("ssh")
            .args(["--", host, &remote])
            .status()
            .await
            .context("run ssh")?;
        return Ok(status.code().unwrap_or(1));
    }
    let paths = agents::Paths::from_home()?;
    let outcome = match cmd {
        AgentsCmd::Install => {
            let exe = std::env::current_exe().context("find this swarmctl")?;
            agents::install(&paths, &swarm_proto::paths::stable_exe(&exe.canonicalize().unwrap_or(exe)))?
        }
        AgentsCmd::Uninstall => agents::uninstall(&paths)?,
        AgentsCmd::Status => agents::status(&paths)?,
    };
    if json {
        let map: serde_json::Map<String, serde_json::Value> =
            outcome.into_iter().map(|(agent, what)| (agent.to_string(), what.into())).collect();
        println!("{}", serde_json::Value::Object(map));
    } else {
        for (agent, what) in outcome {
            println!("{agent}: {what}");
        }
    }
    Ok(0)
}

async fn run(cli: Cli) -> Result<i32> {
    let cmd = cli.cmd.unwrap_or(Cmd::Ls);
    let remote = cli.host.is_some();
    if let Cmd::Daemon { cmd: DaemonCmd::Restore { state } } = &cmd {
        return service(&cli.host, &format!("restore {state}")).await;
    }
    if let Cmd::Daemon { cmd: c @ (DaemonCmd::InstallService | DaemonCmd::UninstallService | DaemonCmd::ServiceStatus) } =
        &cmd
    {
        let args = match c {
            DaemonCmd::InstallService => "service install",
            DaemonCmd::UninstallService => "service uninstall",
            _ => "service status",
        };
        return service(&cli.host, args).await;
    }
    if let Cmd::Agents { cmd } = cmd {
        return agents_cmd(&cli.host, cmd, cli.json).await;
    }
    if let Cmd::Config { cmd } = &cmd {
        return config_cmd(cmd, cli.json).await;
    }
    if let Cmd::Actions = &cmd {
        return actions_cmd(cli.json).await;
    }
    if let Cmd::Service { cmd } = cmd {
        return services::service_cmd(&cli.host, cmd, cli.json).await;
    }
    if let Cmd::Guard { cmd } = &cmd {
        return services::guard_cmd(cmd, cli.json).await;
    }
    if let Cmd::Pkg { cmd } = &cmd {
        return services::pkg_cmd(cmd, cli.json);
    }
    if let Cmd::Mcp = &cmd {
        return mcp::serve().await;
    }
    if let Cmd::Project { cmd } = &cmd {
        return services::project_cmd(cmd, cli.json).await;
    }
    if let Cmd::Do { script, args, eval, json_args, origin, keybinding, target, all, run_for, fail_fast } = cmd {
        let req = DoRequest { script, args, eval, json_args, origin, keybinding, session: target.session, all, run_for, fail_fast, json: cli.json };
        return do_cmd(&cli.host, req).await;
    }
    #[cfg(feature = "lua")]
    match &cmd {
        Cmd::Test { failed, format, command } => return tools::test_cmd(*failed, format.as_deref(), command, cli.json).await,
        Cmd::Secrets { cmd } => return tools::secrets_cmd(cmd, cli.json).await,
        Cmd::Ask { session, lines, model, question } => return tools::ask_cmd(&cli.host, session.clone(), *lines, model.clone(), question).await,
        Cmd::Agent { task, name, agent, cwd, here, focus, queue } => {
            // Where it was run, which the session's own folder needn't be.
            let cwd = cwd.clone().or_else(|| std::env::current_dir().ok().map(|d| d.display().to_string()));
            let o = serde_json::json!({
                "task": task.join(" "), "name": name, "agent": agent, "cwd": cwd, "here": here, "focus": focus, "queue": queue, "json": cli.json,
            });
            let req = DoRequest {
                script: None,
                args: vec![o.to_string()],
                eval: Some(tools::AGENT_SCRIPT.into()),
                json_args: None,
                origin: "api".into(),
                keybinding: None,
                session: None,
                all: true,
                run_for: None,
                fail_fast: false,
                json: cli.json,
            };
            return do_cmd(&cli.host, req).await;
        }
        Cmd::Queue { cmd } => {
            let args = match cmd.as_ref().unwrap_or(&QueueCmd::Ls) {
                QueueCmd::Ls => vec!["ls".to_string(), if cli.json { "json" } else { "" }.into()],
                QueueCmd::Add { file, agent, cwd } => {
                    let tasks = match file.as_str() {
                        "-" => std::io::read_to_string(std::io::stdin())?,
                        f => std::fs::read_to_string(f).with_context(|| format!("read {f}"))?,
                    };
                    let cwd = cwd.clone().or_else(|| std::env::current_dir().ok().map(|d| d.display().to_string()));
                    vec!["add".into(), tasks, serde_json::json!({ "agent": agent, "cwd": cwd }).to_string()]
                }
                QueueCmd::Rm { id } => vec!["rm".into(), id.to_string()],
                QueueCmd::Start { id } => vec!["start".into(), id.to_string()],
                QueueCmd::Pause => vec!["pause".into()],
                QueueCmd::Resume => vec!["resume".into()],
                QueueCmd::Run => vec!["run".into()],
            };
            let req = DoRequest {
                script: None,
                args,
                eval: Some(tools::QUEUE_SCRIPT.into()),
                json_args: None,
                origin: "api".into(),
                keybinding: None,
                session: None,
                all: true,
                run_for: None,
                fail_fast: false,
                json: cli.json,
            };
            return do_cmd(&cli.host, req).await;
        }
        Cmd::Board { with_parent, hide_empty } => {
            if *with_parent {
                tools::end_with_parent();
            }
            let req = DoRequest {
                script: None,
                args: Vec::new(),
                eval: Some(format!("swarm.agent.board{{ hide_empty = {hide_empty} }}")),
                json_args: None,
                origin: "api".into(),
                keybinding: None,
                session: None,
                all: true,
                run_for: None,
                fail_fast: false,
                json: false,
            };
            return do_cmd(&cli.host, req).await;
        }
        Cmd::Workspace { cmd } => {
            let (code, args) = tools::workspace_script(cmd);
            let req = DoRequest {
                script: None,
                args,
                eval: Some(code.into()),
                json_args: None,
                origin: "api".into(),
                keybinding: None,
                session: None,
                all: true,
                run_for: None,
                fail_fast: false,
                json: cli.json,
            };
            return do_cmd(&cli.host, req).await;
        }
        Cmd::Repl { session } => {
            let client = connect(&cli.host).await?;
            let here = std::env::var("SWARM_SESSION_ID").ok().filter(|s| !remote && !s.is_empty());
            let session = match session {
                Some(q) => Some(find(&client, q).await?.id),
                None => here,
            };
            let rt = lua::Runtime::new(Some(client), cli.host.clone(), session)?;
            rt.hear_all();
            report_config_errors(&rt.load_config(&lua::config_path()).await);
            let code = rt.repl().await?;
            rt.close_panels().await;
            rt.finish();
            return Ok(code);
        }
        Cmd::Ports { free: Some(port), force, .. } => {
            if remote {
                bail!("--free works on this machine only");
            }
            return match lua::more::free_port(*port, *force).await {
                Ok(Some((pid, program))) => {
                    println!("stopped {program} ({pid})");
                    Ok(0)
                }
                Ok(None) => Err(Exit(1, format!("nothing of yours listens on port {port}")).into()),
                Err(e) => bail!("{e}"),
            };
        }
        _ => {}
    }
    if let Cmd::Up { layout } = &cmd {
        return up(layout.as_deref(), cli.host.as_deref()).await;
    }
    // A session another user shared: its own socket, not a daemon of ours.
    if let Cmd::Watch { session, live } = &cmd {
        if session.contains('/') {
            let shared = Client::connect_shared(std::path::Path::new(session), "swarmctl").await?;
            let Some(s) = shared.list().await?.into_iter().next() else { bail!("nothing is shared there") };
            return attach(&shared, &s.id, true, *live).await;
        }
    }
    let client = connect(&cli.host).await?;
    let json = cli.json;
    match cmd {
        Cmd::Ls => {
            let sessions = client.list().await?;
            if json {
                print_json(&sessions)?;
            } else {
                // A daemon from before program status drops the connection
                // on this request; it's the last one, so that's harmless.
                let statuses: HashMap<String, ProgramStatus> = if client.daemon().version == swarm_client::swarm_proto::VERSION {
                    client.status().await.map(|v| v.into_iter().collect()).unwrap_or_default()
                } else {
                    HashMap::new()
                };
                print_table(&sessions, &statuses);
            }
            Ok(0)
        }
        Cmd::New {
            name,
            cwd,
            detached,
            wait,
            wait_for,
            command,
        } => {
            // A local folder means nothing on another host: start in its home there.
            let cwd = cwd.or_else(|| {
                if remote {
                    return None;
                }
                std::env::current_dir().ok().map(|p| p.display().to_string())
            });
            let mut ui = BTreeMap::new();
            ui.insert("created_by".into(), "swarmctl".into());
            let opts = CreateOpts { command, cwd, env: Vec::new(), size: terminal_size(), name, ui };
            let info = client.create(opts).await?;
            if wait {
                return wait_and_report(&client, &info.id, wait_for, json).await;
            }
            if detached {
                if json {
                    print_json(&info)?;
                } else {
                    println!("{}", info.id);
                }
                return Ok(0);
            }
            attach(&client, &info.id, false, false).await
        }
        Cmd::Attach { session, readonly, live } => {
            let id = find(&client, &session).await?.id;
            attach(&client, &id, readonly, live).await
        }
        Cmd::Kill { session, signal } => {
            let id = find(&client, &session).await?.id;
            client.kill(&id, parse_signal(&signal)?).await?;
            Ok(0)
        }
        Cmd::Rm { session } => {
            let id = find(&client, &session).await?.id;
            client.remove(&id).await?;
            Ok(0)
        }
        Cmd::Rename { session, name } => {
            let id = find(&client, &session).await?.id;
            client.set_meta(&id, MetaUpdate { name: Some(Some(name)), ui: BTreeMap::new() }).await?;
            Ok(0)
        }
        Cmd::Meta { session, pairs } => {
            let id = find(&client, &session).await?.id;
            let info = client.set_meta(&id, MetaUpdate { name: None, ui: pairs.into_iter().collect() }).await?;
            for (k, v) in &info.ui {
                println!("{k}={v}");
            }
            Ok(0)
        }
        Cmd::Watch { session, live } => {
            let id = find(&client, &session).await?.id;
            attach(&client, &id, true, live).await
        }
        Cmd::Share { session, user, minutes, stop } => share(&client, session, user, minutes, stop).await,
        Cmd::OnReboot { target: t, run, clear } => {
            let s = target(&client, t.session, remote).await?;
            let value = match (run, clear) {
                (Some(cmd), _) => {
                    swarm_proto::check_restart_command(&cmd).map_err(|why| Exit(2, why))?;
                    Some(cmd)
                }
                (None, true) => Some(String::new()),
                (None, false) => None,
            };
            let info = match value {
                Some(v) => {
                    let mut ui = BTreeMap::from([(swarm_proto::META_RESTART.to_string(), v.clone()), (agents::META_RESTART_BY.to_string(), String::new())]);
                    if v.is_empty() {
                        ui.insert(swarm_proto::META_RESUME.to_string(), String::new());
                    }
                    client.set_meta(&s.id, MetaUpdate { name: None, ui }).await?
                }
                None => s,
            };
            // As the daemon chooses: the user's command, the program's own, then a hook's.
            let set = info.ui.get(swarm_proto::META_RESTART);
            let by_user = set.filter(|_| !info.ui.contains_key(agents::META_RESTART_BY)).cloned();
            let own = info.ui.get(swarm_proto::META_RESUME).and_then(|r| swarm_proto::ResumeRecord::decode(r)).map(|r| r.shown());
            match by_user.or(own).or(set.cloned()) {
                Some(cmd) => println!("after a reboot, {} runs: {cmd}", info.display_name()),
                None => println!("after a reboot, {} comes back as a shell", info.display_name()),
            }
            Ok(0)
        }
        Cmd::Info { session } => {
            let s = target(&client, session, remote).await?;
            if json {
                print_json(&s)?;
            } else {
                print_info(&s);
            }
            Ok(0)
        }
        Cmd::Send {
            target: t,
            enter,
            text,
        } => {
            let s = target(&client, t.session, remote).await?;
            let mut data = match text {
                Some(t) => t.into_bytes(),
                None => {
                    let mut buf = Vec::new();
                    std::io::stdin()
                        .read_to_end(&mut buf)
                        .context("read standard input")?;
                    buf
                }
            };
            if enter {
                data.push(b'\r');
            }
            if !data.is_empty() {
                client
                    .write(&s.id, data)
                    .await
                    .map_err(|e| older_daemon(&client, e))?;
            }
            Ok(0)
        }
        Cmd::SendKey { target: t, keys } => {
            let s = target(&client, t.session, remote).await?;
            // Arrow, Home and End keys depend on the program's cursor key mode.
            let app_cursor = if keys.iter().any(|k| keys::mode_dependent(k)) {
                client
                    .screen(&s.id)
                    .await
                    .map(|c| c.application_cursor)
                    .unwrap_or(false)
            } else {
                false
            };
            let mut data = Vec::new();
            for k in &keys {
                data.extend(keys::encode(k, app_cursor).map_err(|e| Exit(2, e))?);
            }
            client
                .write(&s.id, data)
                .await
                .map_err(|e| older_daemon(&client, e))?;
            Ok(0)
        }
        Cmd::Capture {
            target: t,
            ansi,
            unwrap,
        } => {
            let s = target(&client, t.session, remote).await?;
            let screen = client
                .screen(&s.id)
                .await
                .map_err(|e| older_daemon(&client, e))?;
            let lines = screen_lines(&screen, unwrap);
            let mut out = std::io::stdout().lock();
            if json {
                let v = serde_json::json!({
                    "id": s.id,
                    "cols": screen.size.cols,
                    "rows": screen.size.rows,
                    "cursor": { "row": screen.cursor.0, "col": screen.cursor.1 },
                    "alt_screen": screen.alt_screen,
                    "lines": lines,
                });
                writeln!(out, "{}", serde_json::to_string_pretty(&v)?)?;
            } else if ansi {
                out.write_all(&screen.formatted)?;
                out.write_all(b"\x1b[0m\n")?;
            } else {
                for l in &lines {
                    writeln!(out, "{l}")?;
                }
            }
            out.flush()?;
            Ok(0)
        }
        Cmd::Wait { target: t, wait_for, until } => {
            let s = target(&client, t.session, remote).await?;
            if until.is_empty() {
                wait_and_report(&client, &s.id, wait_for, json).await
            } else {
                wait_for_state(&client, &s.id, &until, wait_for, json).await.map_err(|e| older_daemon(&client, e))
            }
        }
        Cmd::Status { session, clear } => {
            let statuses = client.status().await.map_err(|e| older_daemon(&client, e))?;
            let sessions = client.list().await?;
            if let Some(q) = session {
                let s = resolve(&sessions, &q).map_err(|e| Exit(EXIT_NOT_FOUND, format!("{e:#}")))?;
                if clear {
                    client.clear_status(&s.id).await?;
                    return Ok(0);
                }
                let status = statuses.into_iter().find(|(id, _)| *id == s.id).map(|(_, st)| st).unwrap_or_default();
                if json {
                    print_json(&serde_json::json!({ "id": s.id, "name": s.display_name(), "status": status }))?;
                } else {
                    print_status(s, &status);
                }
            } else if json {
                let all: Vec<_> = statuses
                    .iter()
                    .filter_map(|(id, st)| {
                        let s = sessions.iter().find(|s| s.id == *id)?;
                        Some(serde_json::json!({ "id": id, "name": s.display_name(), "status": st }))
                    })
                    .collect();
                print_json(&all)?;
            } else {
                print_status_table(&sessions, &statuses);
            }
            Ok(0)
        }
        Cmd::Ports { session, .. } => {
            let mut ports = client.ports().await.map_err(|e| older_daemon(&client, e))?;
            let sessions = client.list().await?;
            if let Some(q) = session {
                let s = resolve(&sessions, &q).map_err(|e| Exit(EXIT_NOT_FOUND, format!("{e:#}")))?;
                ports.retain(|(id, _)| *id == s.id);
            }
            if json {
                let all: Vec<_> = ports
                    .iter()
                    .flat_map(|(id, list)| {
                        let name = sessions.iter().find(|s| s.id == *id).map(|s| s.display_name());
                        list.iter().map(move |p| {
                            serde_json::json!({
                                "id": id, "name": name, "port": p.port, "pid": p.pid,
                                "program": p.program, "loopback_only": p.loopback_only,
                            })
                        })
                    })
                    .collect();
                print_json(&all)?;
            } else {
                if ports.is_empty() {
                    println!("No session has a program listening on a port.");
                    return Ok(0);
                }
                #[cfg(feature = "lua")]
                let names = {
                    let rt = lua::Runtime::new(None, None, None)?;
                    rt.load_config(&lua::config_path()).await;
                    rt.load_project(&std::env::current_dir().unwrap_or_default()).await.ports
                };
                println!("{:<10}  {:<20}  {:>5}  {:<8}  {:<16}  ADDRESS", "ID", "NAME", "PORT", "PID", "PROGRAM");
                for (id, list) in &ports {
                    let id_short: String = id.chars().take(10).collect();
                    let name: String = sessions
                        .iter()
                        .find(|s| s.id == *id)
                        .map(|s| s.display_name().chars().take(20).collect())
                        .unwrap_or_default();
                    for p in list {
                        let addr = if p.loopback_only { "localhost" } else { "all interfaces" };
                        #[cfg(feature = "lua")]
                        let known = names.iter().find(|n| n.port == p.port).and_then(|n| n.name.as_ref()).map(|n| format!("  ({n})")).unwrap_or_default();
                        #[cfg(not(feature = "lua"))]
                        let known = "";
                        println!("{id_short:<10}  {name:<20}  {:>5}  {:<8}  {:<16}  {addr}{known}", p.port, p.pid, p.program);
                    }
                }
            }
            Ok(0)
        }
        Cmd::Grep { text, session, ignore_case, case_sensitive, max } => {
            let case_sensitive = match (ignore_case, case_sensitive) {
                (true, _) => Some(false),
                (_, true) => Some(true),
                _ => None,
            };
            let opts = SearchOpts { text, case_sensitive, max_hits: max.clamp(1, swarm_proto::MAX_SEARCH_HITS) };
            let results = client.search(opts).await.map_err(|e| older_daemon(&client, e))?;
            let (mut found, mut skipped) = (results.found, results.skipped);
            let sessions = client.list().await?;
            if let Some(q) = session {
                let s = resolve(&sessions, &q).map_err(|e| Exit(EXIT_NOT_FOUND, format!("{e:#}")))?;
                found.retain(|f| f.id == s.id);
                skipped.retain(|(id, _)| *id == s.id);
            }
            // Sessions with the most recent output first.
            let last_output = |id: &str| sessions.iter().find(|s| s.id == id).map_or(0, |s| s.last_output_ms);
            found.sort_by_key(|f| std::cmp::Reverse(last_output(&f.id)));
            // Output from sessions is cleaned where it's read, but a host may
            // run an older build: nothing that could start an escape sequence.
            let name = |id: &str| {
                sessions.iter().find(|s| s.id == id).map(|s| swarm_proto::clean_text(s.display_name())).unwrap_or_default()
            };
            for (id, why) in &skipped {
                eprintln!("swarmctl: {} ({}) wasn't searched: {}", name(id), id.chars().take(10).collect::<String>(), swarm_proto::clean_text(why));
            }
            if json {
                let all: Vec<_> = found
                    .iter()
                    .map(|f| serde_json::json!({ "id": f.id, "name": name(&f.id), "total": f.total, "hits": f.hits }))
                    .collect();
                print_json(&all)?;
            } else {
                let mut out = std::io::stdout().lock();
                for f in &found {
                    let more = f.total.saturating_sub(f.hits.len() as u64);
                    let id_short: String = f.id.chars().take(10).collect();
                    let extra = if more > 0 { format!(", {more} older not shown") } else { String::new() };
                    writeln!(out, "{} ({id_short}): {} matching line{}{extra}", name(&f.id), f.total, if f.total == 1 { "" } else { "s" })?;
                    for hit in &f.hits {
                        writeln!(out, "  {}", swarm_proto::clean_text(&hit.line))?;
                    }
                }
            }
            // As grep: 1 for no match, 2 when some sessions couldn't be searched.
            Ok(if !found.is_empty() { 0 } else if skipped.is_empty() { 1 } else { 2 })
        }
        Cmd::Events => events(&client, json).await.map_err(|e| older_daemon(&client, e)),
        Cmd::Record { session, output, live } => {
            let s = find(&client, &session).await?;
            record(&client, &s, output, live).await
        }
        Cmd::Dump { session, raw, html } => {
            let s = find(&client, &session).await?;
            let mut att = client.attach(&s.id, AttachMode::History, None, true).await?;
            let end = att.live_from;
            let mut text = TextFilter::default();
            let mut out = std::io::stdout().lock();
            let mut at = att.replay_from;
            // A page needs all of it first; it's at most the kept output.
            let mut page = Vec::new();
            while at < end {
                match att.recv().await {
                    Some(StreamEvent::Output { offset, data, .. }) => {
                        let keep = &data[..data.len().min(end.saturating_sub(offset) as usize)];
                        if html {
                            page.extend_from_slice(keep);
                        } else if raw {
                            out.write_all(keep)?;
                        } else {
                            out.write_all(&text.feed(keep))?;
                        }
                        at = offset + data.len() as u64;
                    }
                    Some(StreamEvent::Exited { .. }) => {}
                    Some(StreamEvent::Lagged { .. } | StreamEvent::Closed { .. }) | None => break,
                }
            }
            if html {
                out.write_all(export::to_html(&page, &swarm_proto::clean_text(s.display_name())).as_bytes())?;
            }
            out.flush()?;
            drop(out);
            let _ = att.detach().await;
            Ok(0)
        }
        // Handled before connecting.
        Cmd::Agents { .. } | Cmd::AgentHook { .. } | Cmd::AgentSetup { .. } | Cmd::ResumeProgram | Cmd::Up { .. } | Cmd::Do { .. } | Cmd::Config { .. } | Cmd::Actions | Cmd::Service { .. } | Cmd::Project { .. } | Cmd::Guard { .. } | Cmd::Pkg { .. } | Cmd::Mcp => Ok(0),
        #[cfg(feature = "lua")]
        Cmd::Test { .. } | Cmd::Secrets { .. } | Cmd::Ask { .. } | Cmd::Workspace { .. } | Cmd::Agent { .. } | Cmd::Queue { .. } | Cmd::Board { .. } | Cmd::Repl { .. } => Ok(0),
        Cmd::Daemon { cmd } => match cmd {
            DaemonCmd::Status | DaemonCmd::Start => {
                client.ping().await?;
                let d = client.daemon();
                println!("swarmd {} running on {} ({})", d.version, d.hostname, d.os);
                Ok(0)
            }
            DaemonCmd::Stop => {
                client.shutdown_daemon().await?;
                println!("swarmd stopped; sessions keep running");
                Ok(0)
            }
            DaemonCmd::UpgradeShims { force } => {
                use swarm_proto::ShimUpgradeOutcome::*;
                let results = client.upgrade_shims(force).await?;
                let mut failed = false;
                for r in &results {
                    let what = match &r.outcome {
                        Upgraded => "updated in place".to_string(),
                        UpToDate => "already up to date".to_string(),
                        Skipped(why) => format!("skipped: {why}"),
                        Failed(why) => {
                            failed = true;
                            format!("failed: {why}")
                        }
                    };
                    println!("{}  {what}", &r.id[..r.id.len().min(10)]);
                }
                if results.is_empty() {
                    println!("no sessions");
                }
                Ok(if failed { 1 } else { 0 })
            }
            DaemonCmd::InstallService
            | DaemonCmd::UninstallService
            | DaemonCmd::ServiceStatus
            | DaemonCmd::Restore { .. } => unreachable!(),
        },
    }
}

/// Runs `swarmd service ...` here or on `host` (it manages the login
/// service of the machine it runs on).
async fn service(host: &Option<String>, args: &str) -> Result<i32> {
    let mut cmd = match host {
        Some(h) => {
            swarm_client::check_ssh_host(h)?;
            let mut c = tokio::process::Command::new("ssh");
            c.args(["-o", "BatchMode=yes", "--", h, &swarm_client::remote_swarmd_command(args)]);
            c
        }
        None => {
            let mut c = tokio::process::Command::new(swarm_client::daemon_exe());
            c.args(args.split(' '));
            c
        }
    };
    let status = cmd.status().await.context("run swarmd service")?;
    Ok(status.code().unwrap_or(1))
}

/// `swarmctl up`.
async fn up(name: Option<&str>, host: Option<&str>) -> Result<i32> {
    let Some(name) = name else {
        let names = layout::names();
        if names.is_empty() {
            println!("no layouts in {}", layout::dir()?.display());
        }
        for n in names {
            println!("{n}");
        }
        return Ok(0);
    };
    let path = layout::path_of(name)?;
    let text = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let plan = layout::plan(&layout::parse(&text)?, host)?;
    let title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string());
    let started = start_layout(&plan, &title, None).await?;
    let tabs = plan.iter().map(|p| p.tab).max().map_or(0, |t| t + 1);
    let title = swarm_proto::clean_text(&title);
    println!("started {title}: {} session{} in {tabs} tab{}", started.len(), plural(started.len()), plural(tabs));
    Ok(0)
}

/// Starts a layout's sessions, each on its host, and types each one's command
/// once its shell is ready. The app opens them as tabs with their panes split.
/// `local` is the connection to use for sessions on this machine (or `--host`'s).
pub(crate) async fn start_layout(plan: &[layout::Planned], title: &str, local: Option<(&Option<String>, Client)>) -> Result<Vec<(layout::Planned, SessionInfo)>> {
    let title = swarm_proto::clean_text(title);
    let token = format!("{:x}{:x}", now_ms(), std::process::id());
    let mut clients: HashMap<Option<String>, Client> = HashMap::new();
    if let Some((host, c)) = local {
        clients.insert(host.clone(), c);
    }
    let mut started = Vec::new();
    for p in plan {
        if !clients.contains_key(&p.host) {
            clients.insert(p.host.clone(), connect(&p.host).await?);
        }
        let client = &clients[&p.host];
        let opts = CreateOpts {
            command: Vec::new(),
            cwd: p.cwd.clone(),
            env: Vec::new(),
            size: Size { cols: 120, rows: 32 },
            name: p.name.clone(),
            ui: layout::metadata(p, &title, &token),
        };
        let info = client.create(opts).await.with_context(|| format!("start {}", p.name.as_deref().unwrap_or("a session")))?;
        started.push((p.clone(), info));
    }
    // Commands are typed once each shell has drawn its prompt and, where an app
    // is connected to open the layout, once its pane shows the session.
    let mut app_wait: HashMap<Option<String>, Duration> = HashMap::new();
    let mut runs = Vec::new();
    for (p, info) in &started {
        let Some(cmd) = p.run.clone() else { continue };
        let client = clients[&p.host].clone();
        if !app_wait.contains_key(&p.host) {
            let wait = if app_listens(&client).await { Duration::from_secs(10) } else { Duration::ZERO };
            app_wait.insert(p.host.clone(), wait);
        }
        let (id, wait) = (info.id.clone(), app_wait[&p.host]);
        runs.push(tokio::spawn(async move { type_when_ready(&client, &id, &cmd, wait).await }));
    }
    for r in runs {
        r.await??;
    }
    Ok(started)
}

/// Whether an app is connected to `client`'s daemon. Asks with an action meant
/// for no app in particular, which every app ignores. (No: also for a daemon
/// from before apps listened.)
async fn app_listens(client: &Client) -> bool {
    use swarm_proto::{AppMsg, AppMsgKind};
    let msg = AppMsg { kind: AppMsgKind::Action, name: "ping".into(), session: None, app: Some(String::new()), args: "{}".into() };
    client.send_app(msg).await.is_ok_and(|n| n > 0)
}

/// How the app names itself in a session's client list ("Swarm on <host>").
const APP_CLIENT_PREFIX: &str = "Swarm on ";

/// Types `cmd` (and Enter) into session `id` once it is ready for it: its shell
/// has drawn a prompt and, if the app attaches within `app_wait`, the app has
/// set that shell up. The app types its own setup when it attaches, and output
/// from before that doesn't show in its pane, so a command typed earlier would
/// run unseen.
pub(crate) async fn type_when_ready(client: &Client, id: &str, cmd: &str, app_wait: Duration) -> Result<()> {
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
    client.write(id, format!("{cmd}\r").into_bytes()).await
}

/// Everything a session's output still holds, as plain text (escapes taken out).
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
pub(crate) async fn history_text(client: &Client, id: &str) -> Result<String> {
    let mut att = client.attach(id, AttachMode::History, None, true).await?;
    let end = att.live_from;
    let mut text = TextFilter { marks: true, ..Default::default() };
    let mut out = Vec::new();
    let mut at = att.replay_from;
    while at < end {
        match att.recv().await {
            Some(StreamEvent::Output { offset, data, .. }) => {
                let keep = &data[..data.len().min(end.saturating_sub(offset) as usize)];
                out.extend(text.feed(keep));
                at = offset + data.len() as u64;
            }
            Some(StreamEvent::Exited { .. }) => {}
            Some(StreamEvent::Lagged { .. } | StreamEvent::Closed { .. }) | None => break,
        }
    }
    let _ = att.detach().await;
    Ok(last_written(&String::from_utf8_lossy(&out)))
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// `swarmctl share`.
async fn share(client: &Client, session: Option<String>, user: Option<String>, minutes: u32, stop: bool) -> Result<i32> {
    let id = match &session {
        Some(q) => Some(find(client, q).await?.id),
        None => None,
    };
    if stop {
        client.unshare(id.as_deref()).await?;
        println!("{}", if id.is_some() { "stopped sharing it" } else { "stopped sharing everything" });
        return Ok(0);
    }
    let sessions = client.list().await?;
    let name_of = |sid: &str| {
        sessions.iter().find(|s| s.id == sid).map(|s| swarm_proto::clean_text(s.display_name())).unwrap_or_default()
    };
    let Some(id) = id else {
        let shares = client.shares().await?;
        if shares.is_empty() {
            println!("nothing is shared");
        }
        for sh in shares {
            println!("{}  with {} until {}  {}", name_of(&sh.session), user_name(sh.uid), clock(sh.expires_ms), sh.path);
        }
        return Ok(0);
    };
    let user = user.context("say who with --user")?;
    let uid = user_id(&user).map_err(|why| Exit(2, why))?;
    let info = client.share(&id, uid, minutes).await?;
    println!("{} can watch {} until {} with:", user, name_of(&id), clock(info.expires_ms));
    println!("  swarmctl watch {}", info.path);
    println!("They can't type into it. Stop with: swarmctl share --stop {}", name_of(&id));
    Ok(0)
}

fn user_id(name: &str) -> Result<u32, String> {
    let cname = std::ffi::CString::new(name).map_err(|_| format!("{name:?} isn't a user name"))?;
    let pw = unsafe { libc::getpwnam(cname.as_ptr()) };
    if pw.is_null() {
        return Err(format!("no user {name:?} on this machine"));
    }
    Ok(unsafe { (*pw).pw_uid })
}

fn user_name(uid: u32) -> String {
    let pw = unsafe { libc::getpwuid(uid) };
    if pw.is_null() {
        return uid.to_string();
    }
    unsafe { std::ffi::CStr::from_ptr((*pw).pw_name) }.to_string_lossy().into_owned()
}

/// "15:42" for a time in ms since the epoch, in local time.
fn clock(ms: u64) -> String {
    let t = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return String::new();
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// `swarmctl record`: an asciicast v2 recording of session `s`.
async fn record(client: &Client, s: &SessionInfo, output: Option<std::path::PathBuf>, live: bool) -> Result<i32> {
    let mode = if live { AttachMode::Live } else { AttachMode::Full };
    let mut att = client.attach(&s.id, mode, None, true).await?;
    let mut out: Box<dyn Write> = match &output {
        Some(path) => Box::new(std::io::BufWriter::new(
            std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?,
        )),
        None => Box::new(std::io::stdout().lock()),
    };
    let size = att.info.size;
    let title = swarm_proto::clean_text(att.info.display_name());
    writeln!(out, "{}", export::cast_header(size.cols, size.rows, &title, swarm_proto::now_ms() / 1000))?;
    let started = Instant::now();
    let mut text = export::Utf8Chunks::default();
    // After catching up (Lagged), replayed output is new to the recording.
    let mut resumed = false;
    if output.is_some() {
        eprintln!("swarmctl: recording {title}; Ctrl-C to stop");
    }
    loop {
        tokio::select! {
            ev = att.recv() => match ev {
                Some(StreamEvent::Output { data, replay, .. }) => {
                    // What was on screen before the recording started is at 0.
                    let at = if replay && !resumed { 0.0 } else { started.elapsed().as_secs_f64() };
                    let chunk = text.push(&data);
                    if !chunk.is_empty() {
                        writeln!(out, "{}", export::cast_event(at, &chunk))?;
                    }
                }
                Some(StreamEvent::Lagged { resume_at }) => {
                    att = client.attach(&s.id, AttachMode::ResumeFrom(resume_at), None, true).await?;
                    resumed = true;
                }
                Some(StreamEvent::Exited { .. } | StreamEvent::Closed { .. }) | None => break,
            },
            _ = tokio::signal::ctrl_c() => break,
        }
        out.flush()?;
    }
    out.flush()?;
    drop(out);
    let _ = att.detach().await;
    if let Some(path) = output {
        eprintln!("swarmctl: saved {}", path.display());
    }
    Ok(0)
}

/// Terminal output as plain text: escape sequences (colors, cursor moves,
/// titles, Warp's shell hooks) and carriage returns removed. Keeps its state
/// across chunks, which can split a sequence.
#[derive(Default)]
struct TextFilter {
    state: FilterState,
    /// The start of a UTF-8 character cut off at the end of the last chunk.
    carry: Vec<u8>,
    /// Mark where a line is written over (as progress bars do) with a `\r`, for `last_written`.
    marks: bool,
    /// After a `\r` that nothing followed yet.
    returned: bool,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum FilterState {
    #[default]
    Text,
    /// After ESC, and the intermediate bytes of a sequence such as `ESC ( B`.
    Escape,
    /// In a CSI sequence (`ESC [`), until its final byte.
    Csi,
    /// In a string (OSC, DCS, APC, PM, SOS) until BEL or `ESC \`.
    Str,
    /// ESC seen inside a string.
    StrEscape,
}

impl TextFilter {
    fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        use FilterState::*;
        let mut out = std::mem::take(&mut self.carry);
        out.reserve(bytes.len());
        for &b in bytes {
            self.state = match (self.state, b) {
                (Text, 0x1b) => Escape,
                (Text, b'\r') => {
                    self.returned = self.marks;
                    Text
                }
                (Text, b) if b >= 0x20 || b == b'\n' || b == b'\t' => {
                    if std::mem::take(&mut self.returned) && b != b'\n' {
                        out.push(b'\r');
                    }
                    out.push(b);
                    Text
                }
                (Text, _) => Text,
                (Escape, b'[') => Csi,
                (Escape, b']' | b'P' | b'_' | b'^' | b'X') => Str,
                (Escape, 0x20..=0x2f) => Escape,
                (Escape, _) => Text,
                (Csi, 0x40..=0x7e) => Text,
                (Csi, _) => Csi,
                (Str, 0x07) => Text,
                (Str, 0x1b) => StrEscape,
                (Str, _) => Str,
                (StrEscape, b'\\') => Text,
                (StrEscape, 0x1b) => StrEscape,
                (StrEscape, _) => Str,
            };
        }
        self.text_only(out)
    }

    /// Keeps whole UTF-8 characters that aren't control or invisible ones:
    /// a byte that isn't part of one (an 8-bit C1 control such as 0x9b,
    /// which some terminals read as CSI) and characters like U+009B or the
    /// bidi overrides are dropped.
    fn text_only(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        let mut out = String::with_capacity(bytes.len());
        let mut rest = &bytes[..];
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    push_safe(&mut out, text);
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    push_safe(&mut out, std::str::from_utf8(good).unwrap_or_default());
                    match e.error_len() {
                        Some(n) => rest = &bad[n..],
                        None => {
                            self.carry = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        out.into_bytes()
    }
}

/// Text with marks, as it stands in the end: of a line written over, what came last.
fn last_written(text: &str) -> String {
    text.split('\n').map(|l| l.rsplit('\r').next().unwrap_or(l)).collect::<Vec<_>>().join("\n")
}

fn push_safe(out: &mut String, text: &str) {
    out.extend(text.chars().filter(|&c| c == '\n' || c == '\t' || c == '\r' || !swarm_proto::is_unsafe_char(c)));
}

async fn find(client: &Client, query: &str) -> Result<SessionInfo> {
    let sessions = client.list().await?;
    resolve(&sessions, query)
        .cloned()
        .map_err(|e| Exit(EXIT_NOT_FOUND, format!("{e:#}")).into())
}

/// The named session, or else the session this command runs in.
async fn target(client: &Client, session: Option<String>, remote: bool) -> Result<SessionInfo> {
    if let Some(q) = session {
        return find(client, &q).await;
    }
    match std::env::var("SWARM_SESSION_ID") {
        Ok(id) if !id.is_empty() && !remote => {
            let sessions = client.list().await?;
            sessions.into_iter().find(|s| s.id == id).ok_or_else(|| {
                Exit(
                    EXIT_NOT_FOUND,
                    format!("this session ({id}) isn't on this daemon"),
                )
                .into()
            })
        }
        _ => Err(Exit(
            2,
            "name a session with -s (outside a Swarm session there's no default)".into(),
        )
        .into()),
    }
}

pub(crate) fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// The screen's rows, without the blank ones at the bottom; with `unwrap`,
/// rows the terminal wrapped are joined.
fn screen_lines(screen: &swarm_proto::ScreenCapture, unwrap: bool) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut joining = false;
    for (i, row) in screen.rows.iter().enumerate() {
        match lines.last_mut() {
            Some(last) if joining => last.push_str(row),
            _ => lines.push(row.clone()),
        }
        joining = unwrap && screen.wrapped.get(i).copied().unwrap_or(false);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// Like 90, 90s, 10m, 2h.
fn parse_duration(s: &str) -> Result<Duration, String> {
    let (num, unit) = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .map_or((s, ""), |i| s.split_at(i));
    let n: f64 = num
        .parse()
        .map_err(|_| format!("not a duration: {s} (use 90s, 10m or 2h)"))?;
    let secs = match unit {
        "" | "s" => n,
        "ms" => n / 1000.0,
        "m" => n * 60.0,
        "h" => n * 3600.0,
        _ => return Err(format!("not a duration: {s} (use 90s, 10m or 2h)")),
    };
    Ok(Duration::from_secs_f64(secs))
}

/// A program's end: the status a shell would report (the exit code, or
/// 128 + the signal), its exit code and its signal.
type ExitInfo = (i32, Option<i32>, Option<i32>);

/// The status a shell would report: the exit code, or 128 + the signal.
fn exit_status(state: &SessionState) -> Option<ExitInfo> {
    match state {
        SessionState::Running => None,
        SessionState::Exited { code, signal, .. } => {
            Some((code.unwrap_or(128 + signal.unwrap_or(0)), *code, *signal))
        }
    }
}

/// Waits for the session's program to exit; returns its status.
async fn wait_exit(client: &Client, id: &str, limit: Option<Duration>) -> Result<ExitInfo> {
    use tokio::sync::broadcast::error::RecvError;
    // Subscribe first, then look: an exit between the two isn't missed.
    let mut events = client.subscribe().await?;
    let current = |sessions: Vec<SessionInfo>| -> Result<Option<ExitInfo>> {
        match sessions.into_iter().find(|s| s.id == id) {
            Some(s) => Ok(exit_status(&s.state)),
            None => bail!("the session was removed"),
        }
    };
    if let Some(done) = current(client.list().await?)? {
        return Ok(done);
    }
    let watch = async {
        loop {
            match events.recv().await {
                Ok(swarm_proto::SessionEvent::Updated(s)) if s.id == id => {
                    if let Some(done) = exit_status(&s.state) {
                        return Ok(done);
                    }
                }
                Ok(swarm_proto::SessionEvent::Removed { id: gone }) if gone == id => {
                    bail!("the session was removed")
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => {
                    if let Some(done) = current(client.list().await?)? {
                        return Ok(done);
                    }
                }
                Err(RecvError::Closed) => bail!("connection to daemon lost"),
            }
        }
    };
    match limit {
        Some(d) => tokio::time::timeout(d, watch)
            .await
            .map_err(|_| anyhow::anyhow!("timed out"))?,
        None => watch.await,
    }
}

async fn wait_and_report(
    client: &Client,
    id: &str,
    limit: Option<Duration>,
    json: bool,
) -> Result<i32> {
    let (status, code, signal) = wait_exit(client, id, limit).await?;
    if json {
        print_json(
            &serde_json::json!({ "id": id, "status": status, "code": code, "signal": signal }),
        )?;
    }
    Ok(status)
}

fn parse_state(s: &str) -> Result<StatusState, String> {
    Ok(match s.trim() {
        "idle" => StatusState::Idle,
        "working" => StatusState::Working,
        "done" => StatusState::Done,
        "error" => StatusState::Error,
        "blocked" => StatusState::Blocked,
        other => return Err(format!("unknown state {other:?} (working, blocked, done, error, idle)")),
    })
}

/// Waits until the session's headline status is one of `states`; exits 0,
/// or with the program's status if it ends first.
async fn wait_for_state(
    client: &Client,
    id: &str,
    states: &[StatusState],
    limit: Option<Duration>,
    json: bool,
) -> Result<i32> {
    use tokio::sync::broadcast::error::RecvError;
    let mut changes = client.subscribe_status().await?;
    let mut events = client.subscribe().await?;
    let reached = |st: &ProgramStatus| st.headline().filter(|r| states.contains(&r.state)).cloned();
    let report = |r: &StatusRecord| -> Result<i32> {
        if json {
            print_json(&serde_json::json!({ "id": id, "state": r.state.as_str(), "record": r }))?;
        }
        Ok(0)
    };
    let current = client.status().await?;
    if let Some(r) = current.iter().find(|(sid, _)| sid == id).and_then(|(_, st)| reached(st)) {
        return report(&r);
    }
    if let Some(done) = client.list().await?.iter().find(|s| s.id == id).and_then(|s| exit_status(&s.state)) {
        return Ok(done.0);
    }
    let watch = async {
        loop {
            tokio::select! {
                change = changes.recv() => match change {
                    Ok((sid, st)) if sid == id => {
                        if let Some(r) = reached(&st) {
                            return report(&r);
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {
                        if let Some(r) = client.status().await?.iter().find(|(sid, _)| sid == id).and_then(|(_, st)| reached(st)) {
                            return report(&r);
                        }
                    }
                    Err(RecvError::Closed) => bail!("connection to daemon lost"),
                },
                ev = events.recv() => match ev {
                    Ok(swarm_proto::SessionEvent::Updated(s)) if s.id == id => {
                        if let Some(done) = exit_status(&s.state) {
                            return Ok(done.0);
                        }
                    }
                    Ok(swarm_proto::SessionEvent::Removed { id: gone }) if gone == id => bail!("the session was removed"),
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => bail!("connection to daemon lost"),
                },
            }
        }
    };
    match limit {
        Some(d) => tokio::time::timeout(d, watch).await.map_err(|_| anyhow::anyhow!("timed out"))?,
        None => watch.await,
    }
}

/// `blocked (permission): Apply 3 changes?`, `working 40%: Building`.
fn record_text(r: &StatusRecord) -> String {
    let mut text = r.state.as_str().to_string();
    if let Some(k) = r.kind {
        text.push_str(&format!(" ({})", k.as_str()));
    }
    if let Some(p) = r.progress {
        text.push_str(&format!(" {p}%"));
    }
    if let Some(m) = r.msg.as_deref().or(r.title.as_deref()) {
        text.push_str(": ");
        text.push_str(m);
    }
    text
}

/// `now` or `5m ago`.
fn when(ms: u64) -> String {
    match ago(ms) {
        now if now == "now" => now,
        t => format!("{t} ago"),
    }
}

fn print_status_table(sessions: &[SessionInfo], statuses: &[(String, ProgramStatus)]) {
    if sessions.is_empty() {
        println!("No sessions.");
        return;
    }
    println!("{:<10}  {:<20}  {:<12}  STATUS", "ID", "NAME", "APP");
    for s in sessions {
        let st = statuses.iter().find(|(id, _)| *id == s.id).map(|(_, st)| st);
        let (app, text) = match st.and_then(|st| st.headline().map(|r| (st, r))) {
            Some((st, r)) => (st.app_of(r).unwrap_or("-").to_string(), record_text(r)),
            None => match st.and_then(|st| st.notification.as_ref()) {
                Some(n) => ("-".to_string(), format!("notified: {}", if n.body.is_empty() { &n.title } else { &n.body })),
                None => ("-".to_string(), "-".to_string()),
            },
        };
        let id: String = s.id.chars().take(10).collect();
        let name: String = s.display_name().chars().take(20).collect();
        let app: String = app.chars().take(12).collect();
        println!("{id:<10}  {name:<20}  {app:<12}  {text}");
    }
}

fn print_status(s: &SessionInfo, st: &ProgramStatus) {
    println!("session     {} ({})", s.display_name(), s.id);
    if st.records.is_empty() {
        println!("status      - (nothing reported)");
    }
    for r in &st.records {
        let id = if r.id.is_empty() { "(program)" } else { r.id.as_str() };
        let app = st.app_of(r).map(|a| format!(" [{a}]")).unwrap_or_default();
        println!("status      {id}{app}  {}  ({})", record_text(r), when(r.updated_ms));
    }
    if let Some(n) = &st.notification {
        println!("notified    {}{}  ({})", n.title, if n.title.is_empty() { n.body.clone() } else { format!(": {}", n.body) }, when(n.at_ms));
    }
    if st.bells > 0 {
        println!("bells       {} (last {})", st.bells, when(st.bell_ms));
    }
    if let Some((code, at)) = st.last_exit {
        println!("last exit   {code} ({})", when(at));
    }
}

/// Streams changes, as text lines or one JSON object per line.
async fn events(client: &Client, json: bool) -> Result<i32> {
    let mut watcher = watch::Watcher::start(client).await?;
    loop {
        for ev in watcher.next(client).await? {
            if json {
                let mut v = serde_json::json!({ "type": ev.kind, "id": ev.id, "name": ev.name, "at_ms": now_ms() });
                if let (Some(obj), serde_json::Value::Object(extra)) = (v.as_object_mut(), ev.fields) {
                    obj.extend(extra);
                }
                println!("{}", serde_json::to_string(&v)?);
            } else {
                let local = time_of_day(now_ms() / 1000);
                let short: String = ev.id.chars().take(10).collect();
                let text = if ev.text.is_empty() { String::new() } else { format!("  {}", ev.text) };
                println!("{local}  {:<12}  {short}  {}{text}", ev.kind, ev.name);
            }
            std::io::stdout().flush()?;
        }
    }
}

/// `HH:MM:SS` in local time.
fn time_of_day(secs: u64) -> String {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn terminal_size() -> Size {
    // Some ptys report 0x0 until someone sets a size.
    match crossterm::terminal::size() {
        Ok((cols, rows)) if cols > 0 && rows > 0 => Size { cols, rows },
        _ => Size::default(),
    }
}

pub(crate) fn parse_signal(s: &str) -> Result<i32> {
    if let Ok(n) = s.parse::<i32>() {
        return Ok(n);
    }
    let name = s.trim_start_matches("SIG").to_ascii_uppercase();
    Ok(match name.as_str() {
        "HUP" => libc::SIGHUP,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "KILL" => libc::SIGKILL,
        "TERM" => libc::SIGTERM,
        "USR1" => libc::SIGUSR1,
        "USR2" => libc::SIGUSR2,
        "CONT" => libc::SIGCONT,
        "STOP" => libc::SIGSTOP,
        _ => bail!("unknown signal {s}"),
    })
}

// ---------------------------------------------------------------------------
// Listing

fn ago(ms: u64) -> String {
    let secs = now_ms().saturating_sub(ms) / 1000;
    match secs {
        0..=4 => "now".into(),
        5..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

fn state_text(s: &SessionInfo) -> String {
    match &s.state {
        SessionState::Running => match (&s.foreground, main_program(s)) {
            (Some(fg), _) => format!("running {fg}"),
            (None, Some(prog)) if !is_shell(prog) => format!("running {prog}"),
            _ => "idle".into(),
        },
        SessionState::Exited { code: Some(c), .. } => format!("exited {c}"),
        SessionState::Exited { signal: Some(sig), .. } => format!("killed ({sig})"),
        SessionState::Exited { .. } => "exited".into(),
    }
}

fn main_program(s: &SessionInfo) -> Option<&str> {
    let argv0 = s.command.first()?;
    Some(argv0.rsplit('/').next().unwrap_or(argv0).trim_start_matches('-'))
}

fn is_shell(name: &str) -> bool {
    matches!(name, "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "pwsh" | "elvish" | "xonsh")
}

fn print_table(sessions: &[SessionInfo], statuses: &HashMap<String, ProgramStatus>) {
    if sessions.is_empty() {
        println!("No sessions. Start one with `swarmctl new`.");
        return;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let rows: Vec<[String; 6]> = sessions
        .iter()
        .map(|s| {
            let cwd = s.cwd.clone().unwrap_or_default();
            let cwd = if !home.is_empty() && cwd.starts_with(&home) { format!("~{}", &cwd[home.len()..]) } else { cwd };
            [
                s.id.chars().take(10).collect(),
                s.display_name().to_string(),
                match statuses.get(&s.id).and_then(|st| st.headline()) {
                    Some(r) if r.state != StatusState::Idle => record_text(r),
                    _ => state_text(s),
                },
                cwd,
                s.clients.len().to_string(),
                ago(s.last_output_ms.max(s.last_input_ms)),
            ]
        })
        .collect();
    let header = ["ID", "NAME", "STATE", "CWD", "ATTACHED", "ACTIVE"];
    let mut widths = header.map(|h| h.len());
    for r in &rows {
        for (w, c) in widths.iter_mut().zip(r.iter()) {
            *w = (*w).max(c.chars().count()).min(40);
        }
    }
    let line = |cells: Vec<&str>| {
        let parts: Vec<String> = cells
            .iter()
            .zip(widths.iter())
            .map(|(c, w)| {
                let c: String = c.chars().take(*w).collect();
                format!("{c:<w$}")
            })
            .collect();
        println!("{}", parts.join("  ").trim_end());
    };
    line(header.to_vec());
    for r in &rows {
        line(r.iter().map(|s| s.as_str()).collect());
    }
}

fn print_info(s: &SessionInfo) {
    println!("id          {}", s.id);
    println!("name        {}", s.name.as_deref().unwrap_or("-"));
    println!("title       {}", s.title);
    println!("command     {}", s.command.join(" "));
    println!("pid         {}", s.pid);
    println!("state       {}", state_text(s));
    println!("cwd         {}", s.cwd.as_deref().unwrap_or("-"));
    println!("size        {}x{}", s.size.cols, s.size.rows);
    println!("alt screen  {}", s.alt_screen);
    println!("buffer      {}..{} ({} bytes)", s.buffer_start, s.buffer_end, s.buffer_end - s.buffer_start);
    println!("created     {} ago", ago(s.created_ms));
    for c in &s.clients {
        println!("client      {} ({}){}", c.name, c.client_id, if c.readonly { " read-only" } else { "" });
    }
    for (k, v) in &s.ui {
        println!("ui          {k}={v}");
    }
}

// ---------------------------------------------------------------------------
// Attaching

struct RawMode;

impl RawMode {
    fn enable() -> Result<RawMode> {
        crossterm::terminal::enable_raw_mode().context("stdin is not a terminal")?;
        Ok(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // Undo modes a full-screen app may have left on.
        let mut out = std::io::stdout();
        let _ = out.write_all(
            b"\x1b[?1049l\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1004l\x1b>\x1b[0m",
        );
        let _ = out.flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

async fn attach(client: &Client, id: &str, readonly: bool, live: bool) -> Result<i32> {
    let mode = if live { AttachMode::Live } else { AttachMode::Full };
    let mut att = client.attach(id, mode, Some(terminal_size()), readonly).await?;
    let name = att.info.display_name().to_string();

    let raw = RawMode::enable()?;
    let mut stdout = std::io::stdout();
    // Start from a clean screen; a replay that doesn't begin at the very
    // first byte may begin mid-state, so fully reset in that case.
    stdout.write_all(if att.replay_from > 0 { b"\x1bc" } else { b"\x1b[H\x1b[2J" })?;
    stdout.flush()?;

    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if in_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut winch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let mut guard_until = Instant::now() + REPLAY_INPUT_GUARD;
    let mut replies = swarm_client::ReplyFilter::default();
    let mut last_offset = att.replay_from;

    let outcome = loop {
        tokio::select! {
            ev = att.recv() => match ev {
                Some(StreamEvent::Output { offset, data, replay }) => {
                    stdout.write_all(&data)?;
                    stdout.flush()?;
                    last_offset = offset + data.len() as u64;
                    if replay {
                        guard_until = Instant::now() + REPLAY_INPUT_GUARD;
                    }
                }
                Some(StreamEvent::Exited { code, signal }) => {
                    break match (code, signal) {
                        (Some(c), _) => format!("session exited with code {c}"),
                        (_, Some(s)) => format!("session killed by signal {s}"),
                        _ => "session exited".into(),
                    };
                }
                Some(StreamEvent::Lagged { resume_at }) => {
                    // Too slow to keep up: pick up exactly where we stopped.
                    let resume = resume_at.min(last_offset);
                    att = reattach(client, id, resume, readonly).await?;
                }
                Some(StreamEvent::Closed { reason }) => break reason,
                None => break "connection closed".into(),
            },
            input = in_rx.recv() => {
                let Some(mut data) = input else { break "stdin closed".into() };
                if Instant::now() < guard_until {
                    data = replies.push(&data);
                } else if replies.is_holding() {
                    data = [replies.flush(), data].concat();
                }
                let detach_at = data.iter().position(|&b| b == DETACH_KEY);
                if let Some(i) = detach_at {
                    data.truncate(i);
                }
                if !data.is_empty() && !readonly {
                    att.input(data).await?;
                }
                if detach_at.is_some() {
                    att.detach().await?;
                    break format!("detached from {name}");
                }
            }
            // The guard ended with a reply's start held: it was typing.
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(guard_until)), if replies.is_holding() => {
                let held = replies.flush();
                if !readonly {
                    att.input(held).await?;
                }
            }
            _ = winch.recv() => {
                att.resize(terminal_size()).await?;
            }
        }
    };
    drop(raw);
    println!("\r\n[{outcome}]");
    Ok(0)
}

async fn reattach(client: &Client, id: &str, from: u64, readonly: bool) -> Result<Attachment> {
    client.attach(id, AttachMode::ResumeFrom(from), Some(terminal_size()), readonly).await
}

#[cfg(test)]
mod tests {
    use super::{last_written, parse_duration, screen_lines, TextFilter};
    use std::time::Duration;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_duration("1.5h").unwrap(), Duration::from_secs(5400));
        assert!(parse_duration("soon").is_err());
    }

    #[test]
    fn screen_lines_trim_and_unwrap() {
        let screen = swarm_proto::ScreenCapture {
            rows: vec![
                "$ echo".into(),
                "hello".into(),
                " world".into(),
                "".into(),
                "".into(),
            ],
            wrapped: vec![false, true, false, false, false],
            ..Default::default()
        };
        assert_eq!(screen_lines(&screen, false), ["$ echo", "hello", " world"]);
        assert_eq!(screen_lines(&screen, true), ["$ echo", "hello world"]);
    }

    #[test]
    fn text_filter_drops_escapes_split_across_chunks() {
        let mut f = TextFilter::default();
        let mut out = f.feed(b"\x1b[1;32mgreen\x1b[0m\r\nhook:\x1bP$d7b2268");
        out.extend(f.feed(b"6f6f6b\x1b"));
        out.extend(f.feed(b"\\done \x1b]0;title\x07!\n"));
        assert_eq!(String::from_utf8(out).unwrap(), "green\nhook:done !\n");
    }

    #[test]
    fn text_filter_knows_character_sets_and_lines_written_over() {
        let mut f = TextFilter { marks: true, ..Default::default() };
        let mut out = f.feed(b"\x1b[31mFAILED\x1b(B\x1b[m. 1\r\nBuilding 1/3\rBuilding 2/3\r");
        out.extend(f.feed(b"\x1b[K    Finished\r\n"));
        assert_eq!(last_written(&String::from_utf8(out).unwrap()), "FAILED. 1\n    Finished\n");
        assert_eq!(TextFilter::default().feed(b"a\rb\r\n"), b"ab\n");
    }

    #[test]
    fn text_filter_drops_c1_and_invisible_characters() {
        let mut f = TextFilter::default();
        // A raw 0x9b (8-bit CSI), U+009B, a bidi override, and "é" cut in two.
        let mut out = f.feed(b"a\x9b31mb\xc2\x9bc\xe2\x80\xaed\xc3");
        out.extend(f.feed(b"\xa9\n"));
        assert_eq!(String::from_utf8(out).unwrap(), "a31mbcd\u{e9}\n");
    }
}

mod keys {
    //! Key names to the bytes an xterm-compatible terminal sends.

    /// Keys whose bytes change with the cursor key mode (DECCKM).
    pub fn mode_dependent(name: &str) -> bool {
        let key = name.rsplit('+').next().unwrap_or(name).to_ascii_lowercase();
        let plain = !name.contains('+');
        plain
            && matches!(
                key.as_str(),
                "up" | "down" | "left" | "right" | "home" | "end"
            )
    }

    pub fn encode(name: &str, app_cursor: bool) -> Result<Vec<u8>, String> {
        let bad = || format!("unknown key {name:?} (like enter, tab, esc, up, f5, ctrl+c, alt+b)");
        let parts: Vec<&str> = name.split('+').collect();
        // `+` itself, and `ctrl++`.
        let (mods, key) = match parts.as_slice() {
            [.., "", ""] => (&parts[..parts.len() - 2], "+"),
            [mods @ .., key] => (mods, *key),
            [] => return Err(bad()),
        };
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
        for m in mods {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "opt" | "option" | "meta" => alt = true,
                "shift" => shift = true,
                _ => return Err(bad()),
            }
        }
        // xterm's modifier parameter: 1 + shift 1 + alt 2 + ctrl 4.
        let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
        let lower = key.to_ascii_lowercase();
        let csi_letter = |c: char| -> Vec<u8> {
            if m > 1 {
                format!("\x1b[1;{m}{c}").into_bytes()
            } else if app_cursor {
                format!("\x1bO{c}").into_bytes()
            } else {
                format!("\x1b[{c}").into_bytes()
            }
        };
        let tilde = |n: u8| -> Vec<u8> {
            if m > 1 {
                format!("\x1b[{n};{m}~").into_bytes()
            } else {
                format!("\x1b[{n}~").into_bytes()
            }
        };
        let special = match lower.as_str() {
            "up" => Some(csi_letter('A')),
            "down" => Some(csi_letter('B')),
            "right" => Some(csi_letter('C')),
            "left" => Some(csi_letter('D')),
            "home" => Some(csi_letter('H')),
            "end" => Some(csi_letter('F')),
            "insert" => Some(tilde(2)),
            "delete" | "del" => Some(tilde(3)),
            "pageup" | "pgup" => Some(tilde(5)),
            "pagedown" | "pgdn" => Some(tilde(6)),
            "f1" | "f2" | "f3" | "f4" => {
                let c = (b'P' + lower.as_bytes()[1] - b'1') as char;
                Some(if m > 1 {
                    format!("\x1b[1;{m}{c}").into_bytes()
                } else {
                    format!("\x1bO{c}").into_bytes()
                })
            }
            "f5" => Some(tilde(15)),
            "f6" => Some(tilde(17)),
            "f7" => Some(tilde(18)),
            "f8" => Some(tilde(19)),
            "f9" => Some(tilde(20)),
            "f10" => Some(tilde(21)),
            "f11" => Some(tilde(23)),
            "f12" => Some(tilde(24)),
            _ => None,
        };
        if let Some(bytes) = special {
            return Ok(bytes);
        }
        let mut bytes = match lower.as_str() {
            "enter" | "return" | "cr" => vec![b'\r'],
            "tab" if shift => b"\x1b[Z".to_vec(),
            "tab" => vec![b'\t'],
            "esc" | "escape" => vec![0x1b],
            "backspace" | "bs" => vec![if ctrl { 0x08 } else { 0x7f }],
            "space" => vec![if ctrl { 0 } else { b' ' }],
            _ => {
                let mut chars = key.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    return Err(bad());
                };
                let c = if shift { c.to_ascii_uppercase() } else { c };
                if ctrl {
                    let b = match c.to_ascii_lowercase() {
                        c @ 'a'..='z' => c as u8 - b'a' + 1,
                        '@' | '2' | ' ' => 0,
                        '[' | '3' => 0x1b,
                        '\\' | '4' => 0x1c,
                        ']' | '5' => 0x1d,
                        '^' | '6' => 0x1e,
                        '_' | '7' | '/' | '-' => 0x1f,
                        '?' | '8' => 0x7f,
                        _ => return Err(bad()),
                    };
                    vec![b]
                } else {
                    c.to_string().into_bytes()
                }
            }
        };
        if alt {
            bytes.insert(0, 0x1b);
        }
        Ok(bytes)
    }

    #[cfg(test)]
    mod tests {
        use super::encode;

        #[test]
        fn names_become_xterm_bytes() {
            let k = |n: &str| encode(n, false).unwrap();
            assert_eq!(k("enter"), b"\r");
            assert_eq!(k("ctrl+c"), [3]);
            assert_eq!(k("alt+b"), b"\x1bb");
            assert_eq!(k("shift+tab"), b"\x1b[Z");
            assert_eq!(k("up"), b"\x1b[A");
            assert_eq!(encode("up", true).unwrap(), b"\x1bOA");
            assert_eq!(k("ctrl+left"), b"\x1b[1;5D");
            assert_eq!(k("f5"), b"\x1b[15~");
            assert_eq!(k("shift+f5"), b"\x1b[15;2~");
            assert_eq!(k("f1"), b"\x1bOP");
            assert_eq!(k("q"), b"q");
            assert_eq!(k("shift+a"), b"A");
            assert_eq!(k("+"), b"+");
            assert!(encode("hyper+x", false).is_err());
            assert!(encode("nope", false).is_err());
        }
    }
}

#[cfg(feature = "lua")]
async fn config_cmd(cmd: &ConfigCmd, json: bool) -> Result<i32> {
    match cmd {
        ConfigCmd::Path => {
            println!("{}", lua::config_path().display());
            Ok(0)
        }
        ConfigCmd::Types { print } => {
            if *print {
                print!("{}", lua::TYPES);
                return Ok(0);
            }
            let config = lua::config_path();
            let dir = config.parent().context("no configuration folder")?;
            let (types, settings) = lua::write_types(dir)?;
            println!("wrote {}", types.display());
            match settings {
                lua::EditorSettings::Written(p) => println!("wrote {}", p.display()),
                lua::EditorSettings::Ready => {}
                lua::EditorSettings::Yours(p) => {
                    println!("{} is yours: add \"types\" to its workspace.library", p.display())
                }
            }
            Ok(0)
        }
        ConfigCmd::Check { path } => {
            let path = path.clone().unwrap_or_else(lua::config_path);
            let rt = lua::Runtime::new(None, None, None)?;
            let cfg = rt.load_config(&path).await;
            if json {
                print_json(&cfg)?;
            } else {
                print!("{}", cfg.summary());
                for d in &cfg.diagnostics {
                    println!("{d}");
                }
            }
            if cfg.has_errors() {
                return Err(Exit(1, "the configuration has errors".into()).into());
            }
            Ok(0)
        }
    }
}

#[cfg(feature = "lua")]
async fn actions_cmd(json: bool) -> Result<i32> {
    let rt = lua::Runtime::new(None, None, None)?;
    rt.load_config(&lua::config_path()).await;
    let cfg = rt.load_project(&std::env::current_dir().unwrap_or_default()).await;
    report_config_errors(&cfg);
    let actions: Vec<_> = cfg.actions.values().filter(|a| !a.hidden).collect();
    if json {
        return print_json(&actions).map(|_| 0);
    }
    if actions.is_empty() {
        println!("no actions in {}", cfg.path);
        return Ok(0);
    }
    let w = actions.iter().map(|a| a.name.len()).max().unwrap_or(4).max(4);
    let tw = actions.iter().map(|a| a.title.len()).max().unwrap_or(5).max(5);
    println!("{:<w$}  {:<tw$}  ARGS", "NAME", "TITLE");
    for a in actions {
        let args = match (&a.args, &a.schema) {
            (Some(m), _) => m.iter().map(|(k, t)| if t.ends_with('?') { format!("{k}?") } else { k.clone() }).collect::<Vec<_>>().join(", "),
            (None, Some(_)) => "(schema)".into(),
            (None, None) => String::new(),
        };
        println!("{:<w$}  {:<tw$}  {args}", a.name, a.title);
    }
    Ok(0)
}

#[cfg(feature = "lua")]
fn report_config_errors(cfg: &lua::config::Config) {
    for d in cfg.diagnostics.iter().filter(|d| d.level == lua::config::Level::Error) {
        eprintln!("swarmctl: {d}");
    }
}

/// What `swarmctl do` was asked.
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
struct DoRequest {
    script: Option<String>,
    args: Vec<String>,
    eval: Option<String>,
    json_args: Option<String>,
    origin: String,
    keybinding: Option<String>,
    session: Option<String>,
    all: bool,
    run_for: Option<Duration>,
    fail_fast: bool,
    json: bool,
}

/// `--args`: a JSON object, or `@file` holding one.
#[cfg_attr(not(feature = "lua"), allow(dead_code))]
fn json_args(text: Option<&str>) -> Result<Option<serde_json::Value>> {
    let Some(text) = text else { return Ok(None) };
    let text = match text.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).with_context(|| format!("read {path}"))?,
        None => text.to_string(),
    };
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Exit(2, format!("--args: bad JSON: {e}")))?;
    if !v.is_object() {
        return Err(Exit(2, "--args: expected a JSON object, like {\"name\": \"x\"}".into()).into());
    }
    Ok(Some(v))
}

#[cfg(feature = "lua")]
async fn do_cmd(host: &Option<String>, req: DoRequest) -> Result<i32> {
    let client = connect(host).await?;
    let session = match req.session {
        Some(q) => Some(find(&client, &q).await?.id),
        None if host.is_none() => std::env::var("SWARM_SESSION_ID").ok().filter(|s| !s.is_empty()),
        None => None,
    };
    // The project whose .swarm.lua applies: the session's folder, else this one (on this Mac).
    let project_dir = match (host, &session) {
        (Some(_), _) => None,
        (None, Some(id)) => client.list().await.ok().and_then(|l| l.into_iter().find(|s| s.id == *id)).and_then(|s| s.cwd).map(std::path::PathBuf::from),
        (None, None) => std::env::current_dir().ok(),
    };
    let rt = lua::Runtime::new(Some(client), host.clone(), session.clone())?;
    if req.all || session.is_none() {
        rt.hear_all();
    }
    rt.set_keybinding(req.keybinding.clone());
    rt.set_fail_fast(req.fail_fast);
    let mut cfg = rt.load_config(&lua::config_path()).await;
    if let Some(dir) = &project_dir {
        cfg = rt.load_project(dir).await;
    }
    let extra = json_args(req.json_args.as_deref())?;
    let source = match (&req.eval, &req.script) {
        (Some(code), _) => Some(lua::Source::Text { name: "-e".into(), code: code.clone() }),
        (None, Some(s)) if s == "-" => {
            let mut code = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut code).context("read the script from standard input")?;
            Some(lua::Source::Text { name: "stdin".into(), code })
        }
        (None, Some(s)) => {
            let path = std::path::Path::new(s);
            // An action defined in init.lua wins over a file of the same name in this folder.
            let is_script = s.ends_with(".lua") || s.contains('/') || (!cfg.actions.contains_key(s) && path.is_file());
            is_script.then(|| lua::Source::File(path.to_path_buf()))
        }
        (None, None) => None,
    };
    let result = match source {
        Some(source) => rt.run_script(source, &req.args, extra).await,
        None => {
            let name = req.script.unwrap_or_default();
            report_config_errors(&cfg);
            let Some(action) = cfg.actions.get(&name) else {
                // It may well be in the project's file, which only loads once it's trusted.
                let untrusted = std::env::current_dir().ok().and_then(|d| lua::project::untrusted(&d));
                let hint = match untrusted {
                    Some((file, why)) => format!("no action named {name:?}: {file} is {why}; read it, then run swarmctl project trust"),
                    None => format!("no action named {name:?} in {} (see swarmctl actions)", cfg.path),
                };
                return Err(Exit(2, hint).into());
            };
            let mut args = lua::config::parse_cli_words(action, &req.args).map_err(|e| Exit(2, e))?;
            if let (Some(serde_json::Value::Object(extra)), Some(obj)) = (extra, args.as_object_mut()) {
                obj.extend(extra);
            }
            // A function bound to a key gets the key as ev.keybinding.
            if let (true, Some(key), Some(obj)) = (name.starts_with("_key_"), &req.keybinding, args.as_object_mut()) {
                obj.entry("keybinding").or_insert_with(|| key.clone().into());
            }
            lua::config::check_args(action, &args).map_err(|e| Exit(2, e))?;
            rt.run_action(&name, args, &req.origin).await
        }
    };
    let out = match result {
        Ok(out) => out,
        Err(e) => {
            rt.finish();
            return Err(e);
        }
    };
    if let Some(out) = out {
        if req.json {
            print_json(&out)?;
        } else {
            println!("{}", serde_json::to_string(&out)?);
        }
    }
    // A script or an action that set handlers or timers keeps running until they're done.
    let code = if let Some(code) = rt.stopped() {
        Ok(code)
    } else if !rt.has_work() {
        Ok(0)
    } else {
        rt.listen(&lua::DoOpts { all: req.all, run_for: req.run_for }).await
    };
    rt.close_panels().await;
    let code = code?;
    rt.finish();
    Ok(code)
}

#[cfg(not(feature = "lua"))]
async fn config_cmd(_: &ConfigCmd, _: bool) -> Result<i32> {
    bail!("this swarmctl was built without Lua")
}

#[cfg(not(feature = "lua"))]
async fn actions_cmd(_: bool) -> Result<i32> {
    bail!("this swarmctl was built without Lua")
}

#[cfg(not(feature = "lua"))]
async fn do_cmd(_: &Option<String>, _: DoRequest) -> Result<i32> {
    bail!("this swarmctl was built without Lua")
}
