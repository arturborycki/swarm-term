//! Lua scripts end to end: `swarmctl do` and `swarmctl config` run as a user runs them,
//! against a real `swarmd` with real shells, each test in its own folders.
//!
//! The daemon and the shim are the workspace's own builds, found beside swarmctl
//! (`cargo test --workspace`, or `cargo build -p swarmd -p swarm-shim` first).

#![cfg(feature = "lua")]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

struct Env {
    dir: tempfile::TempDir,
    daemon: Child,
}

fn sibling(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_BIN_EXE_swarmctl")).with_file_name(name);
    assert!(p.exists(), "{} isn't built: run `cargo build -p swarmd -p swarm-shim` first", p.display());
    p
}

impl Env {
    fn new() -> Env {
        // Short path: the daemon's socket must fit in sun_path.
        // Resolved, as programs report it: /tmp is /private/tmp on macOS.
        let dir = tempfile::Builder::new().prefix("swl").tempdir_in(std::fs::canonicalize("/tmp").unwrap()).unwrap();
        std::fs::create_dir_all(dir.path().join("config/swarm")).unwrap();
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        let mut cmd = Command::new(sibling("swarmd"));
        cmd.arg("run").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        Env::vars(&mut cmd, dir.path());
        let daemon = cmd.spawn().unwrap();
        let env = Env { dir, daemon };
        let sock = env.dir.path().join("run/swarmd.sock");
        let start = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(start.elapsed() < Duration::from_secs(10), "the daemon didn't start");
            std::thread::sleep(Duration::from_millis(20));
        }
        env
    }

    fn vars(cmd: &mut Command, dir: &Path) {
        cmd.env("SWARM_RUNTIME_DIR", dir.join("run"))
            .env("SWARM_STATE_DIR", dir.join("state"))
            .env("SWARM_SHIM_PATH", sibling("swarm-shim"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("SHELL", "/bin/sh")
            .env_remove("SWARM_CONFIG")
            .env_remove("SWARM_SESSION_ID");
    }

    fn swarmctl(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarmctl"));
        cmd.args(args).current_dir(self.dir.path().join("scripts")).stdin(Stdio::null());
        Env::vars(&mut cmd, self.dir.path());
        cmd
    }

    /// Runs swarmctl to the end (at most 60 s).
    fn run(&self, args: &[&str]) -> Run {
        self.run_env(args, &[])
    }

    /// Runs swarmctl to the end with extra environment variables.
    fn run_env(&self, args: &[&str], vars: &[(&str, &str)]) -> Run {
        let mut cmd = self.swarmctl(args);
        cmd.envs(vars.iter().copied());
        let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(60) {
                let _ = child.kill();
                panic!("swarmctl {args:?} didn't finish");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Run(child.wait_with_output().unwrap())
    }

    /// Writes a script into the folder swarmctl runs in.
    fn script(&self, name: &str, text: &str) -> String {
        std::fs::write(self.dir.path().join("scripts").join(name), text).unwrap();
        name.to_string()
    }

    fn init_lua(&self, text: &str) {
        self.config_file("init.lua", text);
    }

    fn config_file(&self, name: &str, text: &str) {
        std::fs::write(self.dir.path().join("config/swarm").join(name), text).unwrap();
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Every session goes, so no shell outlives the test.
        let cleanup = self.script("_cleanup.lua", "for _, s in ipairs(swarm.sessions()) do swarm.remove(s.id) end\n");
        let _ = self.swarmctl(&["do", &cleanup]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = Command::new("pkill").args(["-f", &format!("runtime-dir {}", self.dir.path().join("run").display())]).status();
    }
}

struct Run(Output);

impl Run {
    fn code(&self) -> i32 {
        self.0.status.code().unwrap_or(-1)
    }
    fn out(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }
    fn err(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.0.stdout).unwrap_or_else(|e| panic!("{e}: {}\n{}", self.out(), self.err()))
    }
    #[track_caller]
    fn ok(&self) -> &Run {
        assert_eq!(self.code(), 0, "stdout:\n{}\nstderr:\n{}", self.out(), self.err());
        self
    }
}

impl std::fmt::Debug for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit {}\nstdout:\n{}\nstderr:\n{}", self.code(), self.out(), self.err())
    }
}

#[test]
fn a_script_drives_a_session() {
    let env = Env::new();
    let script = env.script(
        "drive.lua",
        r#"
local s = swarm.new{ name = "work", command = { "/bin/sh" }, open = false, meta = { project = "web" } }
assert(s.name == "work" and s.state == "running", "new: " .. tostring(s.name))

swarm.send{ session = "work", text = "echo hello-$((6*7))", enter = true }
local seen = false
for _ = 1, 100 do
  local screen = swarm.capture("work")
  -- The echo itself shows `$((6*7))`; only the output has 42.
  if screen.text:find("hello%-42") then seen = true break end
  swarm.sleep(0.05)
end
assert(seen, "the shell's output never showed up")

swarm.rename{ session = "work", name = "renamed" }
local again = swarm.session("renamed")
assert(again and again.id == s.id, "rename")

local meta = swarm.meta{ session = s.id, set = { stage = "two", count = 3 } }
assert(meta.project == "web" and meta.stage == "two" and meta.count == "3", "meta")
meta = swarm.meta{ session = s.id, set = { stage = false } }
assert(meta.stage == nil, "a meta value set to false goes")

print("sessions", #swarm.sessions())
print("missing", swarm.session("no-such-session"))

swarm.kill{ session = s.id, signal = "KILL" }
for _ = 1, 100 do
  if swarm.session(s.id).state == "exited" then break end
  swarm.sleep(0.05)
end
print("state", swarm.session(s.id).state)
swarm.remove(s.id)
print("after remove", swarm.session(s.id))
"#,
    );
    let r = env.run(&["do", &script]);
    r.ok();
    assert_eq!(r.out(), "sessions\t1\nmissing\tnil\nstate\texited\nafter remove\tnil\n");
}

#[test]
fn script_arguments() {
    let env = Env::new();
    let script = env.script("args.lua", "print(#swarm.args, swarm.args[1], swarm.args.name, swarm.args[2])\n");
    let r = env.run(&["do", &script, "first", "name=artur"]);
    assert_eq!(r.ok().out(), "2\tfirst\tartur\tname=artur\n");
}

#[test]
fn handlers_hear_events_and_stop_sets_the_exit_status() {
    let env = Env::new();
    let script = env.script(
        "events.lua",
        r#"
swarm.on("created", function(ctx, ev)
  print("created", ctx.session_name, ev.type, ev.session_id == ctx.session_id)
end)
swarm.on("terminal.child_exited", function(ctx, ev)
  -- Calls in a handler act on the event's session.
  print("exited", ctx.session_name, ev.code, swarm.session().name)
  swarm.stop(ev.code)
end)
swarm.after(0.2, function()
  swarm.new{ name = "short", command = { "/bin/sh", "-c", "sleep 0.3; exit 3" }, open = false }
end)
"#,
    );
    let r = env.run(&["do", &script, "--all", "--for", "30s"]);
    assert_eq!(r.code(), 3, "{r:?}");
    assert_eq!(r.out(), "created\tshort\tcreated\ttrue\nexited\tshort\t3\tshort\n");
    assert!(r.err().contains("listening: 2 handlers, every session"), "{r:?}");
}

#[test]
fn timers_repeat_and_cancel() {
    let env = Env::new();
    let script = env.script(
        "timers.lua",
        r#"
local ticks = 0
local id
id = swarm.every(0.05, function()
  ticks = ticks + 1
  if ticks == 3 then swarm.cancel(id) end
end)
local never = swarm.after(0.1, function() print("cancelled timer ran") end)
swarm.cancel(never)
swarm.after(0.5, function() print("ticks", ticks) end)
"#,
    );
    // No handlers and no timers left: the script ends by itself.
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "ticks\t3\n");
}

#[test]
fn for_ends_a_script_that_keeps_listening() {
    let env = Env::new();
    let script = env.script("forever.lua", "swarm.every(0.1, function() end)\n");
    let start = Instant::now();
    env.run(&["do", &script, "--for", "1s"]).ok();
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(900) && took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn a_failing_handler_is_reported_and_fail_fast_stops() {
    let env = Env::new();
    let script = env.script(
        "fails.lua",
        r#"
local n = 0
swarm.every(0.05, function()
  n = n + 1
  if n == 1 then error("first tick broke") end
  if n == 3 then print("still running"); swarm.stop(0) end
end)
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "still running\n");
    assert!(r.err().contains("fails.lua:5: first tick broke"), "{r:?}");

    let r = env.run(&["do", &script, "--fail-fast"]);
    assert_eq!(r.code(), 1, "{r:?}");
    assert_eq!(r.out(), "");
    assert!(r.err().contains("--fail-fast"), "{r:?}");
}

#[test]
fn a_scoped_script_hears_only_its_session_and_ends_with_it() {
    let env = Env::new();
    let setup = env.script(
        "setup.lua",
        r#"for _, n in ipairs({ "a", "b" }) do swarm.new{ name = n, command = { "/bin/sh" }, open = false } end"#,
    );
    env.run(&["do", &setup]).ok();
    let listen = env.script(
        "listen.lua",
        r#"
swarm.on("renamed", function(ctx, ev) print("renamed", ev.old, ev.new) end)
swarm.on("removed", function(ctx) print("removed", ctx.session_name) end)
"#,
    );
    let mut child = env.swarmctl(&["do", &listen, "-s", "a", "--for", "30s"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // Wait until it listens.
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert!(line.contains("listening: 2 handlers, session a"), "{line}");

    let poke = env.script(
        "poke.lua",
        r#"
swarm.rename{ session = "b", name = "b2" }
swarm.rename{ session = "a", name = "a2" }
swarm.remove("b2")
swarm.remove("a2")
"#,
    );
    env.run(&["do", &poke]).ok();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(20), "the scoped script didn't end with its session");
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "renamed\ta\ta2\nremoved\ta2\n");
}

#[test]
fn actions_run_from_the_command_line_and_from_scripts() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.action{
  name = "greet",
  title = "Greet someone",
  args = { who = "string", times = "integer?" },
  run = function(ctx, args)
    local words = {}
    for _ = 1, args.times or 1 do table.insert(words, "hello " .. args.who) end
    return { text = table.concat(words, ", "), origin = ctx.origin, session = ctx.session_id }
  end,
}
swarm.action{ name = "quiet", title = "Returns nothing", run = function() end }
"#,
    );
    let r = env.run(&["do", "greet", "who=artur", "times=2"]);
    assert_eq!(r.ok().json(), serde_json::json!({ "text": "hello artur, hello artur", "origin": "api" }));

    // Nothing returned: nothing printed.
    assert_eq!(env.run(&["do", "quiet"]).ok().out(), "");

    let r = env.run(&["do", "greet"]);
    assert_eq!(r.code(), 2, "{r:?}");
    assert!(r.err().contains("missing argument who"), "{r:?}");
    let r = env.run(&["do", "greet", "who=artur", "times=two"]);
    assert_eq!(r.code(), 2, "{r:?}");
    assert!(r.err().contains("times"), "{r:?}");
    let r = env.run(&["do", "nope"]);
    assert_eq!(r.code(), 2, "{r:?}");
    assert!(r.err().contains("no action named \"nope\""), "{r:?}");

    let script = env.script(
        "calls.lua",
        r#"
local out = swarm.run("greet", { who = "lua" })
print(out.text, out.origin)
local ok, err = pcall(swarm.run, "greet", { who = 3 })
print(ok, tostring(err):match("argument who must be string") ~= nil)
"#,
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "hello lua\tscript\nfalse\ttrue\n");

    // A file named like an action doesn't take its place.
    env.script("greet", "print('the file ran')\n");
    assert_eq!(env.run(&["do", "greet", "who=x"]).ok().json()["text"], "hello x");

    let actions = env.run(&["--json", "actions"]).ok().json();
    let names: Vec<&str> = actions.as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["greet", "quiet"]);
}

#[test]
fn an_action_acts_on_the_session_it_is_given() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.action{
  name = "tag",
  title = "Tag the session",
  args = { label = "string" },
  run = function(ctx, args)
    swarm.meta{ set = { label = args.label } }
    return swarm.session().meta.label
  end,
}
"#,
    );
    let setup = env.script("setup.lua", r#"swarm.new{ name = "box", command = { "/bin/sh" }, open = false }"#);
    env.run(&["do", &setup]).ok();
    assert_eq!(env.run(&["do", "tag", "-s", "box", "label=blue"]).ok().json(), "blue");

    // No session: the call says how to give one.
    let r = env.run(&["do", "tag", "label=red"]);
    assert_eq!(r.code(), 1, "{r:?}");
    assert!(r.err().contains("swarm.meta: no session"), "{r:?}");
}

#[test]
fn an_action_that_sets_timers_keeps_running() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.action{
  name = "later",
  title = "Answers later",
  run = function() swarm.after(0.2, function() print("later") end) end,
}
"#,
    );
    assert_eq!(env.run(&["do", "later"]).ok().out(), "later\n");
}

#[test]
fn config_check_reports_what_init_lua_sets_up() {
    let env = Env::new();
    env.config_file("keys.lua", "swarm.bind(\"ctrl+b>c\", \"tab.new\")\n");
    env.init_lua(
        r#"
require("keys")
swarm.bind("Cmd+D", "pane.split", { direction = "down" })
swarm.mode("resize", { exclusive = true })
swarm.bind("cmd+r", "client.mode.enter", { name = "resize" })
swarm.bind("resize/left", "pane.resize", { direction = "left" })
swarm.unbind("cmd+k")
swarm.bind("cmd+g", function() end)
swarm.action{ name = "scratch", title = "Scratch pane", run = function() end }
swarm.bind("cmd+shift+s", "scratch")
swarm.set("keys.prefix", "ctrl-b")
swarm.set("resume.trust.claude.dir", { "~/Apps" })
"#,
    );
    let r = env.run(&["--json", "config", "check"]);
    let j = r.ok().json();
    assert_eq!(j["exists"], true);
    let keys: Vec<&str> = j["bindings"].as_array().unwrap().iter().map(|b| b["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["ctrl+b>c", "cmd+d", "cmd+r", "resize/left", "cmd+g", "shift+cmd+s"]);
    assert_eq!(j["bindings"][1]["args"], serde_json::json!({ "direction": "down" }));
    assert_eq!(j["bindings"][0]["source"], "keys.lua:1");
    assert_eq!(j["bindings"][4]["action"], "_key_1");
    assert_eq!(j["modes"]["resize"]["exclusive"], true);
    assert_eq!(j["removals"][0]["key"], "cmd+k");
    assert_eq!(j["actions"]["scratch"]["title"], "Scratch pane");
    assert_eq!(j["actions"]["_key_1"]["hidden"], true);
    assert_eq!(j["settings"]["keys.prefix"], "ctrl-b");
    assert_eq!(j["diagnostics"], serde_json::json!([]));

    let r = env.run(&["config", "check"]);
    assert!(r.ok().out().contains("bindings: 6\n"), "{r:?}");
}

#[test]
fn config_check_finds_mistakes_and_keeps_the_rest() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.bind("cmd+d", "pane.split")
swarm.bind("hyper+x", "pane.split")
swarm.bind("cmd+e", "not_defined")
swarm.set("keys.prefix", "ctrl-z")
swarm.set("someday.setting", true)
swarm.mode("Bad Name")
swarm.action{ name = "x", run = function() end }
swarm.on("created", function() end)
swarm.new{}
"#,
    );
    let r = env.run(&["--json", "config", "check"]);
    assert_eq!(r.code(), 1, "{r:?}");
    let j = r.json();
    let diags: Vec<String> = j["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| format!("{} {} {}", d["level"].as_str().unwrap(), d["source"].as_str().unwrap(), d["message"].as_str().unwrap()))
        .collect();
    let has = |needle: &str| diags.iter().any(|d| d.contains(needle));
    assert!(has("error init.lua:3 swarm.bind: \"hyper+x\": unknown modifier"), "{diags:#?}");
    assert!(has("error init.lua:5 swarm.set: keys.prefix takes one of off, ctrl-b, ctrl-a"), "{diags:#?}");
    assert!(has("warning init.lua:6 swarm.set: this version doesn't know the setting \"someday.setting\""), "{diags:#?}");
    assert!(has("error init.lua:7 swarm.mode"), "{diags:#?}");
    assert!(has("error init.lua:8 swarm.action: title is required"), "{diags:#?}");
    assert!(has("warning init.lua:9 swarm.on: handlers belong in scripts"), "{diags:#?}");
    // swarm.new is skipped with a warning at its line; the rest of the file is kept.
    assert!(has("warning init.lua:10 swarm.new isn't available while init.lua loads"), "{diags:#?}");
    assert_eq!(j["bindings"].as_array().unwrap().len(), 2);

    // A mistake Lua itself can't get past stops the file, and nothing from it is kept.
    env.init_lua("swarm.bind(\"cmd+d\", \"pane.split\")\nerror(\"boom\")\n");
    let r = env.run(&["--json", "config", "check"]);
    assert_eq!(r.code(), 1, "{r:?}");
    let j = r.json();
    assert_eq!(j["bindings"], serde_json::json!([]));
    assert_eq!(j["diagnostics"][0]["source"], "init.lua:2", "{j}");

    // Without the Lua error: what's right is kept, and bindings to actions that don't
    // exist are pointed out.
    env.init_lua(
        r#"
swarm.bind("cmd+d", "pane.split")
swarm.bind("hyper+x", "pane.split")
swarm.bind("cmd+e", "not_defined")
"#,
    );
    let r = env.run(&["--json", "config", "check"]);
    assert_eq!(r.code(), 1, "{r:?}");
    let j = r.json();
    assert_eq!(j["bindings"].as_array().unwrap().len(), 2);
    let last = j["diagnostics"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["level"], "warning");
    assert_eq!(last["source"], "init.lua:4");
    assert!(last["message"].as_str().unwrap().contains("cmd+e is bound to not_defined"), "{last}");
}

#[test]
fn config_check_of_a_missing_file_is_empty_and_fine() {
    let env = Env::new();
    let j = env.run(&["--json", "config", "check"]).ok().json();
    assert_eq!(j["exists"], false);
    assert_eq!(j["bindings"], serde_json::json!([]));
}

#[test]
fn script_mistakes_say_where_they_are() {
    let env = Env::new();
    let script = env.script("broken.lua", "local x = 1\nthis is not lua\n");
    let r = env.run(&["do", &script]);
    assert_eq!(r.code(), 1, "{r:?}");
    assert!(r.err().contains("broken.lua:2:"), "{r:?}");

    // A script's bindings reach no keymap: no effect.
    let script = env.script("bind.lua", "swarm.bind(\"cmd+d\", \"pane.split\")\nprint('ok')\n");
    assert_eq!(env.run(&["do", &script]).ok().out(), "ok\n");

    let script = env.script("send.lua", "\nswarm.send('hi')\n");
    let r = env.run(&["do", &script]);
    assert_eq!(r.code(), 1, "{r:?}");
    assert!(r.err().contains("send.lua:2: swarm.send: no session"), "{r:?}");

    // Caught with pcall, the message is one clean line.
    let script = env.script("pcall.lua", "local ok, e = pcall(swarm.send, { session = 'nope', text = 'x' })\nprint(ok, e)\n");
    let out = env.run(&["do", &script]).ok().out();
    assert!(out.starts_with("false\t") && out.contains("swarm.send: no session matches") && !out.contains("traceback"), "{out}");

    let script = env.script("timer.lua", "swarm.after(-1, function() end)\n");
    let r = env.run(&["do", &script]);
    assert!(r.err().contains("swarm.after: bad interval -1"), "{r:?}");

    // A huge wait is cut down rather than overflowing the clock.
    let script = env.script("far.lua", "swarm.after(1e300, function() end)\nprint('ok')\n");
    assert_eq!(env.run(&["do", &script, "--for", "0.2s"]).ok().out(), "ok\n");
}

#[test]
fn questions_without_a_terminal_have_no_answer() {
    // swarmctl's stdin isn't a terminal here, and Linux has no dialog to show.
    if cfg!(target_os = "macos") {
        return;
    }
    let env = Env::new();
    let script = env.script(
        "ask.lua",
        r#"
print(swarm.ui.input{ title = "Name?" })
print(swarm.ui.pick{ title = "Which?", items = { "a", "b" } })
local ok, err = pcall(swarm.ui.pick, { title = "Which?", items = {} })
print(ok, tostring(err):match("items is empty") ~= nil)
ok, err = pcall(swarm.ui.input, {})
print(ok, tostring(err):match("title is required") ~= nil)
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "nil\tunavailable\nnil\tunavailable\nfalse\ttrue\nfalse\ttrue\n");
}

// ---------------------------------------------------------------------------
// Commands, waiting, JSON, the app, layouts, other hosts.

impl Env {
    /// Runs swarmctl in the background (to talk to it while it runs).
    fn spawn(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Child {
        let mut cmd = self.swarmctl(args);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }

    /// A client of the test's daemon, as the app would be.
    fn client(&self, rt: &tokio::runtime::Runtime) -> swarm_client::Client {
        self.client_named(rt, "test-app")
    }

    fn client_named(&self, rt: &tokio::runtime::Runtime, name: &str) -> swarm_client::Client {
        let sock = self.dir.path().join("run/swarmd.sock");
        rt.block_on(async {
            let s = tokio::net::UnixStream::connect(&sock).await.unwrap();
            let (rd, wr) = s.into_split();
            swarm_client::Client::handshake(rd, wr, name).await.unwrap()
        })
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

/// Reads `child`'s stderr until a line contains `needle` (at most 20 s).
fn wait_for_stderr(child: &mut Child, needle: &str) -> Vec<String> {
    let err = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(err).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(100)) {
            let hit = line.contains(needle);
            seen.push(line);
            if hit {
                return seen;
            }
        }
    }
    panic!("never saw {needle:?} on stderr: {seen:?}");
}

fn finish(child: Child) -> Run {
    let start = Instant::now();
    let mut child = child;
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            panic!("swarmctl didn't finish");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Run(child.wait_with_output().unwrap())
}

#[test]
fn commands_run_without_a_shell_and_without_blocking() {
    let env = Env::new();
    let script = env.script(
        "exec.lua",
        r#"
local r = swarm.exec{ "sh", "-c", "echo out; echo err >&2; exit 3" }
print("exec", r.code, r.ok, r.stdout, r.stderr)
r = swarm.exec({ "cat" }, { stdin = "piped in", env = { WHO = "x" } })
print("stdin", r.stdout)
r = swarm.exec({ "sh", "-c", "echo $WHO-$HOME" }, { env = { WHO = "y", HOME = false } })
print("env", r.stdout)
r = swarm.exec({ "pwd" }, { cwd = "/" })
print("cwd", r.stdout)
r = swarm.exec({ "sleep", "5" }, { timeout = 0.2 })
print("timeout", r.timed_out, r.ok, r.signal)
print("missing", swarm.exec{ "/no/such/program" })

local chunks = {}
local h = assert(swarm.exec.start({ "sh", "-c", "for i in 1 2 3; do echo line$i; sleep 0.05; done" },
  { stdout = function(data) chunks[#chunks + 1] = data end }))
print("running", h:running(), type(h.pid))
local done = h:wait()
print("streamed", done.code, (table.concat(chunks):gsub("\n", " ")))
print("running after", h:running())

local cat = swarm.exec.start({ "cat" }, { stdin = true })
cat:write("abc")
cat:close_stdin()
print("cat", cat:wait().stdout)

local slow = swarm.exec.start({ "sleep", "10" })
print("wait 0.1", slow:wait(0.1))
print("kill", slow:kill("INT"))
print("signal", slow:wait().signal)

-- A timer fires while a command runs.
local fired = false
swarm.after(0.1, function() fired = true end)
local t = swarm.exec.start({ "sleep", "0.4" })
t:wait()
print("fired", fired)
"#,
    );
    let r = env.run(&["do", &script]);
    r.ok();
    assert_eq!(
        r.out(),
        "exec\t3\tfalse\tout\n\terr\n\n\
         stdin\tpiped in\n\
         env\ty-\n\n\
         cwd\t/\n\n\
         timeout\ttrue\tfalse\tSIGTERM\n\
         missing\tnil\t/no/such/program: No such file or directory (os error 2)\n\
         running\ttrue\tnumber\n\
         streamed\t0\tline1 line2 line3 \n\
         running after\tfalse\n\
         cat\tabc\n\
         wait 0.1\tnil\ttimeout\n\
         kill\ttrue\n\
         signal\tSIGINT\n\
         fired\ttrue\n"
    );
}

#[test]
fn a_command_runs_in_a_session_of_its_own() {
    let env = Env::new();
    let script = env.script(
        "on_host.lua",
        r#"
local r = assert(swarm.exec.session({ "sh", "-c", "pwd; echo 'two words'; exit 4" }, { cwd = "/usr" }))
print(r.code, r.ok, r.timed_out)
print(r.output)
local slow = swarm.exec.session({ "sleep", "5" }, { timeout = 0.3 })
print("slow", slow.timed_out, slow.ok)
print("left", #swarm.sessions())
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "4\tfalse\tfalse\n/usr\ntwo words\nslow\ttrue\tfalse\nleft\t0\n");
}

#[test]
fn wait_returns_the_next_matching_event() {
    let env = Env::new();
    let script = env.script(
        "wait.lua",
        r#"
local s = swarm.new{ name = "job", command = { "sh", "-c", "sleep 0.3; exit 5" }, open = false }
local ev, ctx = swarm.wait("terminal.child_exited", { session = s.id }, 10)
print("exited", ev.code, ctx.session_name, ev.session_id == s.id)
print("timeout", swarm.wait("bell", 0.2))
local t = swarm.new{ name = "t2", open = false }
swarm.send{ session = t.id, text = "printf '\\a'", enter = true }
local bell = swarm.wait("bell", function(ev) return ev.session_id == t.id end, 10)
print("bell", bell.bells)
-- What wait passed over still reaches the handlers: the `created` of job first.
swarm.on("created", function(ctx, ev) print("handler", ctx.session_name) swarm.stop(0) end)
"#,
    );
    let r = env.run(&["do", &script, "--for", "20s"]);
    assert_eq!(r.ok().out(), "exited\t5\tjob\ttrue\ntimeout\tnil\ttimeout\nbell\t1\nhandler\tjob\n");
}

#[test]
fn handlers_and_timers_go_on_while_a_script_waits() {
    let env = Env::new();
    let script = env.script(
        "meanwhile.lua",
        r#"
local ticks = 0
local id = swarm.every(0.05, function() ticks = ticks + 1 end)
swarm.sleep(0.5)
print("sleep", ticks >= 4)
ticks = 0
swarm.exec({ "sleep", "0.5" })
print("exec", ticks >= 4)
swarm.cancel(id)

-- A timer causes what the script waits for.
swarm.after(0.2, function() swarm.new{ name = "short", command = { "/bin/sh", "-c", "sleep 0.3; exit 4" }, open = false } end)
local heard = 0
swarm.on("exited", function(ctx, ev) heard = heard + 1 print("handler", swarm.session().name, ev.code) end)
local ev = swarm.wait("exited", 10)
print("waited", ev and ev.code)
swarm.sleep(0.2)
print("heard", heard)

-- In a handler's wait too, and calls between waits aren't interrupted.
local order = {}
swarm.after(0, function() order[#order + 1] = "a1" swarm.sessions() order[#order + 1] = "a2" swarm.sleep(0.3) order[#order + 1] = "a3" end)
swarm.after(0.01, function() order[#order + 1] = "b1" swarm.sessions() order[#order + 1] = "b2" end)
swarm.sleep(0.6)
print(table.concat(order, " "))

-- A timer that takes longer than its interval doesn't run twice at once.
local running, most, runs = 0, 0, 0
id = swarm.every(0.05, function()
  running = running + 1
  most = math.max(most, running)
  runs = runs + 1
  swarm.sleep(0.2)
  running = running - 1
end)
swarm.sleep(0.7)
swarm.cancel(id)
print("overlap", most, runs >= 2 and runs <= 4)

swarm.after(0.1, function() swarm.stop(7) end)
swarm.sleep(20)
print("never")
"#,
    );
    let start = Instant::now();
    let r = env.run(&["do", &script, "--all"]);
    assert_eq!(r.code(), 7, "{r:?}");
    assert_eq!(r.out(), "sleep\ttrue\nexec\ttrue\nhandler\tshort\t4\nwaited\t4\nheard\t1\na1 a2 b1 b2 a3\noverlap\t1\ttrue\n");
    assert!(start.elapsed() < Duration::from_secs(15));
}

#[test]
fn a_handler_takes_the_events_it_waits_for() {
    let env = Env::new();
    let script = env.script(
        "own.lua",
        r#"
local calls = 0
-- Each call causes and waits for another event of the kind it handles: it must not hear that one as well.
swarm.on("renamed", function(ctx, ev)
  calls = calls + 1
  swarm.rename{ session = ctx.session_id, name = ev.new .. "+" }
  local next = swarm.wait("renamed", 10)
  print("call", calls, ev.new, next.new)
end)
local s = swarm.new{ name = "a", command = { "/bin/sh" }, open = false }
swarm.sleep(0.3)
swarm.rename{ session = s.id, name = "b" }
swarm.after(1, function() print("calls", calls) swarm.stop() end)
"#,
    );
    let r = env.run(&["do", &script, "--all"]);
    assert_eq!(r.ok().out(), "call\t1\tb\tb+\ncalls\t1\n", "{r:?}");
}

#[test]
fn scripts_return_values_take_json_and_stop_at_once() {
    let env = Env::new();
    let r = env.run(&["do", "-e", "return { a = 1, list = { 1, 2 } }"]);
    assert_eq!(r.ok().json(), serde_json::json!({ "a": 1, "list": [1, 2] }));

    let mut child = env
        .swarmctl_piped(&["do", "-", "n=2", "on=true", "who=bob", "--args", "{\"j\": [1, 2]}"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap_or_else(|| panic!("no stdin"));
        stdin.write_all(b"local a = swarm.args\nreturn { n = a.n + 1, on = a.on, who = a.who, j = a.j[2] }\n").unwrap();
    }
    assert_eq!(finish(child).ok().json(), serde_json::json!({ "n": 3, "on": true, "who": "bob", "j": 2 }));

    let r = env.run(&["do", "-e", "print('before') swarm.stop(4) print('after')"]);
    assert_eq!(r.code(), 4, "{r:?}");
    assert_eq!(r.out(), "before\n");

    let script = env.script(
        "json.lua",
        r#"
print(swarm.json.encode({ list = { 1, 2 } }))
local v = swarm.json.decode('{"a": {"b": [true, 2.5]}, "n": null}')
print(v.a.b[1], v.a.b[2], v.n)
print(swarm.json.decode("{bad") == nil)
print(swarm.json.encode({ f = print }) == nil)
swarm.log("warn", "careful")
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "{\"list\":[1,2]}\ntrue\t2.5\tnil\ntrue\ntrue\n");
    assert!(r.err().contains("[warn] careful"), "{r:?}");
}

impl Env {
    /// Like `swarmctl`, with standard input piped.
    fn swarmctl_piped(&self, args: &[&str]) -> Command {
        let mut c = self.swarmctl(args);
        c.stdin(Stdio::piped());
        c
    }
}

#[test]
fn actions_get_arguments_from_the_app_and_json() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.action{ name = "hello", title = "Hello", args = { who = "string", n = "integer?" },
  run = function(ctx, args) return { hi = args.who, n = args.n, origin = ctx.origin } end }
swarm.bind("cmd+j", function(ctx, ev) return { key = ev.keybinding, origin = ctx.origin } end)
"#,
    );
    let r = env.run(&["do", "hello", "--args", "{\"who\": \"bob\", \"n\": 2}", "--origin", "key"]);
    assert_eq!(r.ok().json(), serde_json::json!({ "hi": "bob", "n": 2, "origin": "key" }));
    let r = env.run(&["do", "hello", "--args", "{\"n\": 2}"]);
    assert_eq!(r.code(), 2, "{r:?}");
    assert!(r.err().contains("missing argument who"), "{r:?}");
    let r = env.run(&["do", "_key_1", "--args", "{\"keybinding\": \"cmd+j\"}", "--origin", "key"]);
    assert_eq!(r.ok().json(), serde_json::json!({ "key": "cmd+j", "origin": "key" }));
    // The app passes the key apart from the arguments.
    let r = env.run(&["do", "_key_1", "--key", "cmd+j", "--origin", "key"]);
    assert_eq!(r.ok().json(), serde_json::json!({ "key": "cmd+j", "origin": "key" }));
    env.init_lua(
        r#"
swarm.action{ name = "which", title = "Which", args = { n = "integer?" },
  run = function(ctx, args) return { key = ctx.keybinding, origin = ctx.origin, app = ctx.app_id } end }
"#,
    );
    let r = env.run_env(&["do", "which", "--key", "cmd+w", "--origin", "key"], &[("SWARM_APP_ID", "app-1")]);
    assert_eq!(r.ok().json(), serde_json::json!({ "key": "cmd+w", "origin": "key", "app": "app-1" }));
    let r = env.run(&["do", "which", "--key", "cmd+w"]);
    assert_eq!(r.ok().json(), serde_json::json!({ "origin": "api" }));
}

#[test]
fn bindings_and_modes_can_be_read_and_taken_back() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.bind("cmd+d", "pane.split", { direction = "right" })
swarm.bind("resize/left", "pane.resize", { direction = "left" })
swarm.bind("cmd+j", function() end)
swarm.bind("cmd+k", "pane_group:add_right")
swarm.bind("cmd+l", "pane.nonsense")
local list = swarm.bindings()
assert(#list == 5, "five bindings")
assert(list[1].key == "cmd+d" and list[1].action == "pane.split" and list[1].args.direction == "right" and list[1].source == "init.lua:2")
assert(list[2].mode == "resize" and list[2].key == "left")
assert(type(list[3].fn) == "function" and list[3].action == nil)
assert(#swarm.bindings{ mode = "resize" } == 1)
assert(swarm.modes()[1].name == "resize")
assert(swarm.unbind(list[1]) == 1)
assert(swarm.unbind("cmd+j") == 1)
"#,
    );
    let r = env.run(&["--json", "config", "check"]);
    let j = r.json();
    let keys: Vec<&str> = j["bindings"].as_array().unwrap().iter().map(|b| b["key"].as_str().unwrap()).collect();
    assert_eq!(keys, vec!["resize/left", "cmd+k", "cmd+l"], "{r:?}");
    let diags: Vec<String> = j["diagnostics"].as_array().unwrap().iter().map(|d| d["message"].as_str().unwrap().to_string()).collect();
    // The app's own binding names are fine; a dotted name the app doesn't have isn't.
    assert_eq!(diags, vec!["cmd+l is bound to pane.nonsense, which isn't one of the app's actions"], "{r:?}");
}

#[test]
fn scripts_ask_the_app_and_hear_from_it() {
    let env = Env::new();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    env.init_lua(
        r#"
swarm.action{ name = "layout", title = "Layout", run = function(ctx)
  swarm.app.queue("tab.new")
  swarm.app.perform("pane.zoom")
  return "ok"
end }
swarm.action{ name = "broken", title = "Broken", run = function(ctx)
  swarm.app.queue("tab.new")
  error("no")
end }
"#,
    );
    let script = env.script(
        "app.lua",
        r#"
local s = swarm.new{ name = "here", open = false }
print(swarm.app.perform("pane.focus", { session = s.id }))
local split = swarm.split{ direction = "down", command = { "sh" }, beside = s.id, focus = false }
print(split.name ~= nil, split.meta.auto_attach)
print(pcall(swarm.app.perform, "pane.bogus"))
"#,
    );
    let r = env.run(&["do", &script]);
    r.ok();
    let out = r.out();
    assert!(out.starts_with("true\ntrue\tnil\nfalse\t"), "{out}");
    assert!(out.contains("the app has no action \"pane.bogus\""), "{out}");

    let mut got = Vec::new();
    rt.block_on(async {
        while let Ok(Ok(m)) = tokio::time::timeout(Duration::from_millis(500), msgs.recv()).await {
            got.push(m);
        }
    });
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0].name, "pane.focus");
    assert!(got[0].session.is_some());
    assert_eq!(got[1].name, "pane.open");
    let args: Value = serde_json::from_str(&got[1].args).unwrap();
    assert_eq!(args["direction"], "down");
    assert_eq!(args["focus"], false);
    assert_eq!(Some(args["beside"].as_str().unwrap()), got[0].session.as_deref());

    // From the app: queued actions come after run returns, after what it performed;
    // and never when the action fails.
    let mut cmd = env.swarmctl(&["do", "layout", "--origin", "key"]);
    cmd.env("SWARM_APP_ID", "app-1");
    let out = Run(cmd.output().unwrap());
    out.ok();
    let mut cmd = env.swarmctl(&["do", "broken", "--origin", "key"]);
    cmd.env("SWARM_APP_ID", "app-1");
    assert_eq!(Run(cmd.output().unwrap()).code(), 1);
    let mut got = Vec::new();
    rt.block_on(async {
        while let Ok(Ok(m)) = tokio::time::timeout(Duration::from_millis(500), msgs.recv()).await {
            got.push(m);
        }
    });
    let names: Vec<&str> = got.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, vec!["pane.zoom", "tab.new"], "{got:?}");
    assert!(got.iter().all(|m| m.app.as_deref() == Some("app-1")));

    // What the app reports reaches handlers.
    let script = env.script(
        "hear.lua",
        r#"
swarm.on("focus", function(ctx, ev) print("focus", ev.session_id, ev.window, ev.name) swarm.stop(0) end)
"#,
    );
    let mut child = env.spawn(&["do", &script, "--all", "--for", "20s"], &[]);
    wait_for_stderr(&mut child, "listening");
    rt.block_on(app.send_app(swarm_client::swarm_proto::AppMsg {
        kind: swarm_client::swarm_proto::AppMsgKind::Event,
        name: "focus".into(),
        session: Some("S1".into()),
        app: Some("app-1".into()),
        args: "{\"window\": 2}".into(),
    }))
    .unwrap();
    assert_eq!(finish(child).ok().out(), "focus\tS1\t2\tfocus\n");

    // With no app connected, perform says so.
    drop(msgs);
    app.close();
    std::thread::sleep(Duration::from_millis(200));
    let r = env.run(&["do", "-e", "return { swarm.app.perform('tab.new') }"]);
    assert_eq!(r.ok().json(), serde_json::json!([null, "no app is connected to the daemon on this machine"]));
}

#[test]
fn layouts_start_from_lua() {
    let env = Env::new();
    let script = env.script(
        "up.lua",
        r#"
local list = swarm.up{ name = "web", tabs = {
  { name = "server", cwd = "/tmp", panes = { { name = "tests", split = "down" } } },
  { name = "logs" },
} }
local out = {}
for _, s in ipairs(list) do
  out[#out + 1] = s.name .. ":" .. s.meta["layout.tab"] .. "." .. s.meta["layout.pane"] .. ":" .. s.meta["layout.split"]
end
print(table.concat(out, " "))
"#,
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "server:0.0:right tests:0.1:down logs:1.0:right\n");
}

/// A layout's command is typed once the app shows its pane: typed before, the
/// app would find a program running and couldn't set the shell up.
#[test]
fn layout_commands_wait_for_the_app() {
    let env = Env::new();
    let layout = env.script("web.toml", "[[tab]]\nname = \"server\"\nrun = \"echo started-$((40+2))\"\n");
    let layout = format!("./{layout}");
    let has_run = |name: &str| env.run(&["dump", name]).ok().out().contains("started-42");

    // No app: nothing to wait for.
    let began = std::time::Instant::now();
    env.run(&["up", &layout]).ok();
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    std::thread::sleep(Duration::from_millis(500));
    assert!(has_run("server"));
    env.run(&["do", "-e", "for _, s in ipairs(swarm.sessions()) do swarm.remove(s.id) end"]).ok();

    let rt = runtime();
    let app = env.client_named(&rt, "Swarm on test");
    let _msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let child = env.spawn(&["up", &layout], &[]);
    let id = loop {
        if let Some(s) = rt.block_on(app.list()).unwrap().first() {
            break s.id.clone();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // The app opens a layout's panes a moment after its sessions appear.
    std::thread::sleep(Duration::from_secs(2));
    assert!(!has_run("server"), "typed before the app showed the pane");
    let attached = rt.block_on(app.attach(&id, swarm_proto::AttachMode::Full, None, false)).unwrap();
    assert_eq!(finish(child).code(), 0);
    std::thread::sleep(Duration::from_millis(500));
    assert!(has_run("server"));
    drop(attached);
}

#[test]
fn another_host_through_ssh() {
    let env = Env::new();
    // An ssh that runs the command here: the "other host" is this machine.
    let bin = env.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ssh = bin.join("ssh");
    std::fs::write(&ssh, "#!/bin/sh\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift; shift\nexec sh -c \"$1\"\n").unwrap();
    std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}:{}", bin.display(), sibling("swarmd").parent().unwrap().display(), std::env::var("PATH").unwrap_or_default());
    let script = env.script(
        "hosts.lua",
        r#"
local box = swarm.server("devbox")
local s = box.new{ name = "remote", open = false }
print(box.host, s.name, s.host)
print(#box.sessions())
print(pcall(box.send, "x"))
box.remove(s.id)
"#,
    );
    let mut cmd = env.swarmctl(&["do", &script]);
    cmd.env("PATH", path);
    let r = Run(cmd.output().unwrap());
    let out = r.ok().out();
    assert!(out.starts_with("devbox\tremote\tdevbox\n1\nfalse\t"), "{out}");
    assert!(out.contains("name the session (session = …) on devbox"), "{out}");
}

// ---- Output triggers, agents, notifications, many sessions, services, projects ----

#[test]
fn output_triggers_fire_on_matching_lines() {
    let env = Env::new();
    let script = env.script(
        "triggers.lua",
        r#"
local s = swarm.new{ name = "web", command = { "/bin/sh" }, open = false }
swarm.on_output([[listening on (?P<host>\w+):(\d+)]], function(ctx, m)
  print("matched", ctx.session_name, m.groups[2], m.named.host, m.partial)
  swarm.stop(0)
end)
swarm.after(0.3, function()
  -- The typed line itself doesn't match ($(( isn't a digit); its output does.
  swarm.send{ session = s.id, text = "echo listening on local:$((3000+1))", enter = true }
end)
"#,
    );
    let r = env.run(&["do", &script, "--for", "20s"]);
    assert_eq!(r.ok().out(), "matched\tweb\t3001\tlocal\tfalse\n");
}

#[test]
fn wait_for_sees_new_output_the_screen_and_prompts() {
    let env = Env::new();
    let script = env.script(
        "wait_for.lua",
        r#"
local s = swarm.new{ name = "w", command = { "/bin/sh" }, open = false }
swarm.sleep(0.3)
swarm.send{ session = s.id, text = "sleep 0.5; echo build ok-$((1+1))", enter = true }
local m = swarm.wait_for{ session = s.id, pattern = [[build ok-(\d)]], timeout = 10 }
print("new", m and m.groups[1])
-- Already on the screen: found at once.
m = swarm.wait_for{ session = s.id, text = "ok-2", timeout = 1 }
print("screen", m ~= nil)
-- Not there, and screen = false ignores what's shown: a timeout.
local none, why = swarm.wait_for{ session = s.id, text = "ok-2", screen = false, timeout = 0.5 }
print("timeout", none, why)
-- A prompt without a newline matches as it's written.
swarm.send{ session = s.id, text = "printf 'Pass''word: '; sleep 2", enter = true }
m = swarm.wait_for{ session = s.id, text = "Password:", screen = false, timeout = 10 }
print("prompt", m and m.partial)
local ok, err = pcall(swarm.wait_for, { session = s.id, pattern = "(" })
print("bad", ok, tostring(err):match("pattern") ~= nil)
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "new\t2\nscreen\ttrue\ntimeout\tnil\ttimeout\nprompt\ttrue\nbad\tfalse\ttrue\n");
}

#[test]
fn watching_output_is_not_someone_attaching() {
    let env = Env::new();
    let script = env.script(
        "quiet.lua",
        r#"
local s = swarm.new{ name = "q", command = { "/bin/sh" }, open = false }
swarm.on("attached", function(_, ev) print("attached", ev.client) end)
swarm.on_output("never matches 123", function() end)
swarm.after(1, function() swarm.stop(0) end)
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "", "{r:?}");
}

#[test]
fn agents_start_in_a_worktree_report_their_state_and_reply() {
    let env = Env::new();
    let repo = env.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git").args(args).current_dir(&repo).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t").output().unwrap();
        assert!(ok.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    let transcript = env.dir.path().join("t.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"All tests pass.\"},{\"type\":\"tool_use\"}]}}\n",
    )
    .unwrap();
    let swarmctl = env!("CARGO_BIN_EXE_swarmctl");
    // A stand-in agent: reports to Swarm as Claude Code's hooks do.
    let fake = env.dir.path().join("fake-agent");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\necho \"agent got: $1\"\necho '{{\"hook_event_name\":\"Notification\",\"message\":\"Claude needs your permission to use Bash\"}}' | {swarmctl} agent-hook claude\nsleep 0.5\necho '{{\"hook_event_name\":\"Stop\",\"session_id\":\"c1\",\"transcript_path\":\"{}\"}}' | {swarmctl} agent-hook claude\nsleep 30\n",
            transcript.display()
        ),
    )
    .unwrap();
    std::os::unix::fs::PermissionsExt::set_mode(&mut std::fs::metadata(&fake).unwrap().permissions(), 0o755);
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let script = env.script(
        "agent.lua",
        &format!(
            r#"
local s = swarm.agent.start{{ agent = "{fake}", cwd = "{repo}", worktree = "fix-tests", prompt = "fix the tests" }}
print("name", s.name, s.meta["agent.branch"], s.meta["agent.worktree"] == "{repo}-fix-tests")
local m = swarm.wait_for{{ session = s.id, text = "agent got: fix the tests", timeout = 15 }}
print("prompt", m ~= nil)
local ev = swarm.agent.wait{{ session = s.id, state = "waiting", timeout = 15 }}
print("waiting", ev and ev.agent, ev and ev.kind)
ev = swarm.agent.wait{{ session = s.id, state = "done", timeout = 15 }}
print("done", ev and ev.state)
print("state", swarm.agent.state(s.id).state)
print("reply", (swarm.agent.last_reply(s.id)))
print("listed", #swarm.agent.list())
"#,
            fake = fake.display(),
            repo = repo.display()
        ),
    );
    let r = env.run(&["do", &script]);
    assert_eq!(
        r.ok().out(),
        "name\tfix-tests\tswarm/fix-tests\ttrue\nprompt\ttrue\nwaiting\tclaude\tpermission\ndone\tdone\nstate\tdone\nreply\tAll tests pass.\nlisted\t1\n"
    );
    assert!(env.dir.path().join("repo-fix-tests/.git").exists(), "the worktree is there");
}

/// A one-file HTTP server that records each request (method, path, headers, body) as a JSON line.
/// A child process killed when dropped, so a failing test doesn't leave it running.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn http_server(dir: &Path) -> (Killed, u16, PathBuf) {
    let log = dir.join("requests.jsonl");
    let port_file = dir.join("port");
    let code = format!(
        r#"
import http.server, json, sys
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def handle_one(self):
        n = int(self.headers.get('Content-Length') or 0)
        body = self.rfile.read(n).decode()
        with open({log:?}, 'a') as f:
            f.write(json.dumps({{'method': self.command, 'path': self.path, 'headers': dict(self.headers), 'body': body}}) + '\n')
        out = json.dumps({{'got': self.path}}).encode()
        self.send_response(404 if self.path == '/missing' else 200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(out)))
        self.end_headers()
        self.wfile.write(out)
    do_GET = do_POST = do_PUT = handle_one
s = http.server.HTTPServer(('127.0.0.1', 0), H)
open({port:?}, 'w').write(str(s.server_port))
s.serve_forever()
"#,
        log = log.display().to_string(),
        port = port_file.display().to_string()
    );
    let child = Killed(Command::new("python3").arg("-c").arg(code).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let start = Instant::now();
    loop {
        if let Ok(p) = std::fs::read_to_string(&port_file) {
            if let Ok(p) = p.trim().parse() {
                return (child, p, log);
            }
        }
        assert!(start.elapsed() < Duration::from_secs(10), "the test server didn't start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn http_and_notifications() {
    let env = Env::new();
    let (server, port, log) = http_server(env.dir.path());
    env.init_lua(&format!(
        r#"
swarm.set("notify.via", {{ "ntfy", "webhook" }})
swarm.set("notify.ntfy.server", "http://127.0.0.1:{port}")
swarm.set("notify.ntfy.topic", "builds")
swarm.set("notify.webhook.url", "http://127.0.0.1:{port}/hook")
"#
    ));
    let script = env.script(
        "net.lua",
        &format!(
            r#"
local r = swarm.http("http://127.0.0.1:{port}/hello")
print("get", r.status, r.ok, r.json.got)
r = swarm.http{{ url = "http://127.0.0.1:{port}/data", json = {{ n = 1 }} }}
print("post", r.status)
r = swarm.http{{ url = "http://127.0.0.1:{port}/missing" }}
print("missing", r.status, r.ok)
print("bad", swarm.http{{ url = "file:///etc/passwd" }})
print("notify", swarm.notify{{ title = "Build", body = "tests failed", priority = "high" }})
print("unknown", swarm.notify{{ body = "x", via = "pigeon" }})
"#
        ),
    );
    let r = env.run(&["do", &script]);
    drop(server);
    let out = r.ok().out();
    assert!(out.starts_with("get\t200\ttrue\t/hello\npost\t200\nmissing\t404\tfalse\nbad\tnil\tswarm.http: \"file:///etc/passwd\": only http:// and https:// URLs\nnotify\ttrue\n"), "{out}");
    assert!(out.contains("unknown\tnil\tpigeon: no way to notify called \"pigeon\""), "{out}");
    let reqs: Vec<Value> = std::fs::read_to_string(log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let by_path = |p: &str| reqs.iter().find(|r| r["path"] == p).unwrap_or_else(|| panic!("no request to {p}: {reqs:?}")).clone();
    assert_eq!(by_path("/data")["body"], "{\"n\":1}");
    assert_eq!(by_path("/data")["headers"]["Content-Type"], "application/json");
    let ntfy = by_path("/builds");
    assert_eq!((ntfy["method"].as_str(), ntfy["body"].as_str(), ntfy["headers"]["Title"].as_str(), ntfy["headers"]["Priority"].as_str()), (Some("POST"), Some("tests failed"), Some("Build"), Some("high")));
    let hook: Value = serde_json::from_str(by_path("/hook")["body"].as_str().unwrap()).unwrap();
    assert_eq!((hook["title"].as_str(), hook["body"].as_str()), (Some("Build"), Some("tests failed")));
}

#[test]
fn broadcast_find_search_and_badges() {
    let env = Env::new();
    let script = env.script(
        "many.lua",
        r#"
local a = swarm.new{ name = "a", command = { "/bin/sh" }, group = "web", open = false }
local b = swarm.new{ name = "b", command = { "/bin/sh" }, group = "web", open = false }
local c = swarm.new{ name = "c", command = { "/bin/sh" }, open = false }
swarm.sleep(0.3)
local sent = swarm.broadcast{ group = "web", text = "echo hi-from-$((2*21))", enter = true }
print("sent", #sent)
swarm.wait_for{ session = a.id, text = "hi-from-42", timeout = 10 }
swarm.wait_for{ session = b.id, text = "hi-from-42", timeout = 10 }
local found = {}
for _, f in ipairs(swarm.find{ pattern = "^hi%-from%-42$" }) do found[#found + 1] = f.name end
table.sort(found)
print("find", table.concat(found, ","))
local hits = swarm.search("hi-from-42")
print("search", #hits)
print("only", #swarm.broadcast{ sessions = { "c" }, text = "true", enter = true })
swarm.badge{ session = a.id, text = "tests: 3 failed", color = "red" }
print("badge", swarm.session(a.id).meta.badge, swarm.session(a.id).meta["badge.color"])
swarm.badge{ session = a.id }
print("cleared", swarm.session(a.id).meta.badge)
"#,
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "sent\t2\nfind\ta,b\nsearch\t2\nonly\t1\nbadge\ttests: 3 failed\tred\ncleared\tnil\n");
}

#[test]
fn services_keep_scripts_running() {
    let env = Env::new();
    let beat = env.dir.path().join("beats");
    let tries = env.dir.path().join("tries");
    let script = env.script(
        "svc.lua",
        &format!(
            r#"
-- Fails the first time it runs, then beats.
local f = io.open("{tries}", "a"); f:write("x"); f:close()
local n = #io.open("{tries}"):read("a")
print("run " .. n)
if n == 1 then error("first start fails") end
swarm.every(0.1, function()
  local f = io.open("{beat}", "a"); f:write("."); f:close()
end)
"#,
            tries = tries.display(),
            beat = beat.display()
        ),
    );
    env.run(&["service", "start", "beater", &script]).ok();
    let start = Instant::now();
    while std::fs::read_to_string(&beat).map(|b| b.len()).unwrap_or(0) < 5 {
        assert!(start.elapsed() < Duration::from_secs(30), "the service never beat; logs:\n{}", env.run(&["service", "logs", "beater"]).out());
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read_to_string(&tries).unwrap(), "xx", "started again after failing");
    let ls = env.run(&["--json", "service", "ls"]).ok().json();
    assert_eq!(ls[0]["name"], "beater");
    assert_eq!(ls[0]["running"], true);
    let logs = env.run(&["service", "logs", "beater"]).ok().out();
    assert!(logs.contains("first start fails") && logs.contains("starting again in 1s") && logs.contains("run 2"), "{logs}");
    let again = env.run(&["service", "start", "beater", &script]);
    assert_eq!(again.code(), 1, "{again:?}");
    env.run(&["service", "stop", "beater"]).ok();
    let ls = env.run(&["--json", "service", "ls"]).ok().json();
    assert_eq!(ls[0]["running"], false);

    // Declared in init.lua: `service up` starts it once.
    env.init_lua(&format!("swarm.service{{ name = \"decl\", script = \"{}\", restart = \"never\" }}\n", env.dir.path().join("scripts/svc.lua").display()));
    assert!(env.run(&["service", "up"]).ok().out().contains("starting decl"));
    assert!(env.run(&["service", "up"]).ok().out().contains("every service is running"));
    let check = env.run(&["--json", "config", "check"]).ok().json();
    assert_eq!(check["services"]["decl"]["restart"], "never");
}

#[test]
fn project_files_load_only_when_trusted() {
    let env = Env::new();
    env.init_lua("swarm.action{ name = \"mine\", title = \"Mine\", run = function() return \"init\" end }\n");
    let proj = r#"
swarm.action{ name = "deploy", title = "Deploy", run = function() return "deployed" end }
swarm.bind("cmd+d", "pane.split")
swarm.set("keys.prefix", "ctrl-a")
"#;
    env.script(".swarm.lua", proj);
    let r = env.run(&["do", "deploy"]);
    assert_eq!(r.code(), 2, "{r:?}");
    let st = env.run(&["--json", "project", "status"]).ok().json();
    assert_eq!(st["trust"], "not trusted");

    env.run(&["project", "trust"]).ok();
    assert_eq!(env.run(&["do", "deploy"]).ok().out(), "\"deployed\"\n");
    assert_eq!(env.run(&["do", "mine"]).ok().out(), "\"init\"\n");
    let st = env.run(&["--json", "project", "status"]).ok().json();
    assert_eq!((st["trust"].as_str(), st["actions"].clone()), (Some("trusted"), serde_json::json!(["deploy"])));
    let st = env.run(&["project", "status"]).ok().out();
    assert!(st.contains("swarm.bind: a project's .swarm.lua defines actions"), "{st}");
    // init.lua's own check doesn't take the project's keys or settings.
    let check = env.run(&["--json", "config", "check"]).ok().json();
    assert_eq!(check["bindings"], serde_json::json!([]));

    // Changed (a pull, say): untrusted until looked at again.
    env.script(".swarm.lua", &format!("{proj}\nos.exit(1)\n"));
    assert_eq!(env.run(&["do", "deploy"]).code(), 2);
    assert_eq!(env.run(&["--json", "project", "status"]).ok().json()["trust"], "changed since you trusted it");
    env.run(&["project", "untrust"]).ok();
    assert_eq!(env.run(&["--json", "project", "list"]).ok().json(), serde_json::json!([]));
}

#[test]
fn file_watches_call_back_once_per_batch_of_changes() {
    let env = Env::new();
    let proj = env.dir.path().join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::create_dir_all(proj.join("target")).unwrap();
    let script = env.script(
        "files.lua",
        &format!(
            r#"
local calls = 0
swarm.watch_files({{ "src/**/*.rs", "Cargo.toml" }}, function(ctx, ev)
  calls = calls + 1
  table.sort(ev.files)
  print(calls, table.concat(ev.files, ","))
  if calls == 2 then swarm.stop(0) end
end, {{ cwd = "{proj}", debounce = 0.6 }})
local function write(p) local f = assert(io.open("{proj}/" .. p, "w")) f:write("x") f:close() end
swarm.after(0.3, function()
  write("src/a.rs") write("src/b.rs") write("notes.txt") write("target/c.rs")
end)
swarm.after(3, function() write("Cargo.toml") end)
local ok, err = pcall(swarm.watch_files, "nowhere/*.rs", function() end, {{ cwd = "{proj}" }})
print("missing", ok, err:match("doesn't exist") ~= nil)
"#,
            proj = proj.display()
        ),
    );
    let r = env.run(&["do", &script, "--for", "20s"]);
    assert_eq!(r.ok().out(), "missing\tfalse\ttrue\n1\tsrc/a.rs,src/b.rs\n2\tCargo.toml\n");
}

#[test]
fn cron_schedules_are_checked_and_report_their_next_run() {
    let env = Env::new();
    let r = env.run(&[
        "do",
        "-e",
        r#"
local next = swarm.cron_next("*/10 * * * *")
local id = swarm.cron("@hourly", function() end)
local ok, err = pcall(swarm.cron, "61 * * * *", function() end)
swarm.cancel(id)
return { next % 600 == 0 and next > os.time() and next - os.time() <= 600, swarm.active(id), ok, tostring(err) }
"#,
    ]);
    let v = r.ok().json();
    assert_eq!(v[0], true);
    assert_eq!(v[1], false);
    assert_eq!(v[2], false);
    assert!(v[3].as_str().unwrap().contains("minute: 61 is outside 0-59"), "{v}");
}

#[test]
fn guards_stop_confirm_or_warn_about_command_lines() {
    let env = Env::new();
    let here = env.dir.path().join("scripts");
    env.init_lua(&format!(
        r#"
swarm.guard{{ pattern = [[\brm\s+-rf\s+/(\s|$)]], action = "deny", message = "not the whole disk" }}
swarm.guard{{ pattern = [[git push .*(--force|-f\b)]] }}
swarm.guard{{ text = "kubectl", when = function(cmd, ctx) if cmd:find("prod") then return "kubectl on prod in " .. ctx.cwd end end }}
swarm.guard{{ text = "make", action = "warn", message = "make here", dir = "{here}" }}
swarm.guard{{ text = "deploy", dir = "/somewhere/else" }}
swarm.guard{{ pattern = "(", action = "deny" }}
swarm.guard{{ text = "x", action = "maybe" }}
"#,
        here = here.display()
    ));
    let check = |line: &str| env.run(&["guard", "check", "--", line]);
    let r = check("ls -la");
    assert_eq!((r.code(), r.err()), (0, String::new()));
    let r = check("sudo rm -rf / ");
    assert_eq!((r.code(), r.err().trim()), (3, "swarm: not the whole disk"));
    let r = check("git push -f origin main");
    assert_eq!(r.code(), 2);
    assert!(r.err().contains("git push -f"), "{}", r.err());
    assert_eq!(check("kubectl get pods").code(), 0);
    let r = check("kubectl --context prod delete ns x");
    assert_eq!((r.code(), r.err().trim().to_string()), (2, format!("swarm: kubectl on prod in {}", here.display())));
    let r = check("make all");
    assert_eq!((r.code(), r.err().trim()), (0, "swarm: make here"));
    assert_eq!(check("deploy now").code(), 0);
    // The folder reached through a symlink is the same folder.
    let link = env.dir.path().join("link");
    std::os::unix::fs::symlink(&here, &link).unwrap();
    let r = env.run(&["guard", "check", "--cwd", &link.display().to_string(), "--", "make all"]);
    assert_eq!((r.code(), r.err().trim()), (0, "swarm: make here"));
    // --json for other programs.
    let r = env.run(&["--json", "guard", "check", "--", "rm -rf /"]);
    assert_eq!(r.code(), 3);
    assert_eq!(serde_json::from_str::<Value>(&r.out()).unwrap(), serde_json::json!({ "verdict": "deny", "messages": ["not the whole disk"] }));
    // Mistakes are reported where they are, the rest still apply.
    let r = env.run(&["config", "check"]);
    let all = r.out() + &r.err();
    assert!(all.contains("guards: 5"), "{all}");
    assert!(all.contains("init.lua:7") && all.contains("swarm.guard: pattern \"(\""), "{all}");
    assert!(all.contains("action \"maybe\""), "{all}");
    let r = env.run(&["guard", "ls"]);
    assert_eq!(r.ok().out().lines().count(), 5);
    // Shell set-up for each shell, none for others.
    for sh in ["zsh", "bash", "fish"] {
        let r = env.run(&["guard", "init", sh]);
        assert!(r.ok().out().contains("guard check"), "{sh}");
    }
    assert_ne!(env.run(&["guard", "init", "tcsh"]).code(), 0);
    let r = Command::new("bash").arg("-n").arg("-c").arg(env.run(&["guard", "init", "bash"]).out()).output().unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}

#[test]
fn packages_load_only_at_the_commit_that_was_added() {
    let env = Env::new();
    let src = env.dir.path().join("swarm-greet");
    std::fs::create_dir_all(src.join("extra")).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git").args(args).current_dir(&src).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t").output().unwrap();
        assert!(ok.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    };
    std::fs::write(src.join("init.lua"), "local M = {}\nfunction M.hello(n) return 'hello ' .. n end\nreturn M\n").unwrap();
    std::fs::write(src.join("extra/more.lua"), "return { n = 42 }\n").unwrap();
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "first"]);
    let url = format!("file://{}", src.display());

    let r = env.run(&["pkg", "add", &url]);
    let out = r.ok().out();
    assert!(out.starts_with("added greet at "), "{out}");
    assert!(out.contains("  extra/more.lua\n  init.lua\n"), "{out}");
    assert!(env.run(&["pkg", "ls"]).ok().out().starts_with("greet\t"));

    let use_it = "local g = swarm.require('greet') return { g.hello('you'), swarm.require('greet/extra/more').n, swarm.require('greet') == g }";
    assert_eq!(env.run(&["do", "-e", use_it]).ok().json(), serde_json::json!(["hello you", 42, true]));
    let r = env.run(&["do", "-e", "return swarm.require('nope')"]);
    assert!(r.err().contains("no package \"nope\"; add it with swarmctl pkg add"), "{}", r.err());
    let r = env.run(&["do", "-e", "return swarm.require('greet/../x')"]);
    assert!(r.err().contains("bad module path"), "{}", r.err());

    // A new commit upstream isn't used until updated; a changed checkout isn't used at all.
    std::fs::write(src.join("init.lua"), "return { hello = function(n) return 'hi ' .. n end }\n").unwrap();
    git(&["commit", "-q", "-am", "second"]);
    assert_eq!(env.run(&["do", "-e", use_it]).ok().json()[0], "hello you");
    let r = env.run(&["pkg", "update", "greet"]);
    assert!(r.ok().out().contains("greet: "), "{}", r.out());
    assert_eq!(env.run(&["do", "-e", "return swarm.require('greet').hello('you')"]).ok().json(), "hi you");
    let checkout = env.dir.path().join("state/packages/greet");
    // Edited without a commit: not what was added either.
    let added = std::fs::read(checkout.join("init.lua")).unwrap();
    std::fs::write(checkout.join("init.lua"), "return 'edited'").unwrap();
    let r = env.run(&["do", "-e", "return swarm.require('greet')"]);
    assert!(r.err().contains("init.lua was changed since you added it"), "{}", r.err());
    std::fs::write(checkout.join("init.lua"), added).unwrap();
    std::fs::write(checkout.join("new.lua"), "return 'new'").unwrap();
    let r = env.run(&["do", "-e", "return swarm.require('greet/new')"]);
    assert!(r.err().contains("new.lua was changed since you added it"), "{}", r.err());
    std::fs::remove_file(checkout.join("new.lua")).unwrap();
    let moved = Command::new("git").args(["checkout", "-q", "HEAD~0", "--detach"]).current_dir(&checkout).status().unwrap();
    assert!(moved.success());
    std::fs::write(checkout.join("init.lua"), "return 'tampered'").unwrap();
    let ok = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-am", "local"]).current_dir(&checkout).status().unwrap();
    assert!(ok.success());
    let r = env.run(&["do", "-e", "return swarm.require('greet')"]);
    assert!(r.err().contains("not the commit you added"), "{}", r.err());

    assert!(env.run(&["pkg", "rm", "greet"]).ok().out().contains("removed greet"));
    assert!(!checkout.exists());
    assert!(env.run(&["pkg", "add", "left-pad"]).err().contains("expected github:owner/repo"));
}

#[test]
fn segments_and_links_are_declared_and_set() {
    let env = Env::new();
    env.init_lua(
        r#"
swarm.action{ name = "show_issue", title = "Show issue", run = function(ctx, args) end }
swarm.segment{ name = "git", label = "", align = "left" }
swarm.segment{ name = "ci" }
swarm.segment{ name = "bad name" }
swarm.link{ pattern = [[#(\d+)]], url = "https://github.com/o/r/issues/$1" }
swarm.link{ pattern = [[([\w/.-]+\.rs):(\d+)]] }
swarm.link{ pattern = [[JIRA-\d+]], action = "show_issue" }
swarm.link{ pattern = [[x]], action = "nope" }
swarm.link{ pattern = [[y]], url = "javascript:alert(1)" }
"#,
    );
    let r = env.run(&["--json", "config", "check"]);
    let v: Value = serde_json::from_str(&r.out()).unwrap();
    assert_eq!(v["segments"].as_array().unwrap().len(), 2);
    assert_eq!(v["segments"][0]["align"], "left");
    assert_eq!(v["links"].as_array().unwrap().len(), 4);
    assert_eq!(v["links"][0], serde_json::json!({ "pattern": "#(\\d+)", "open": "url", "target": "https://github.com/o/r/issues/$1", "source": "init.lua:6" }));
    assert_eq!(v["links"][1]["open"], "file");
    assert_eq!(v["links"][2]["open"], "action");
    let diags = v["diagnostics"].to_string();
    assert!(diags.contains("bad name"), "{diags}");
    assert!(diags.contains("runs nope, which isn't an action"), "{diags}");
    assert!(diags.contains("url must start with https://"), "{diags}");

    let script = env.script(
        "seg.lua",
        r#"
local s = swarm.new{ name = "work" }
swarm.segment("git", "main", s.id)
swarm.segment{ session = s.id, name = "ci", text = "passing" }
local m1 = swarm.session(s.id).meta
swarm.segment{ session = s.id, name = "ci" }
local m2 = swarm.session(s.id).meta
print(m1["segment.git"], m1["segment.ci"], m2["segment.ci"])
local id = swarm.segment_every("branch", 60, function(x) return x.name == "work" and "feature/x" or nil end)
print(swarm.session(s.id).meta["segment.branch"])
swarm.cancel(id)
"#,
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "main\tpassing\tnil\nfeature/x\n");
}

#[test]
fn agent_pipelines_approve_wait_and_pass_replies_along() {
    let env = Env::new();
    let repo = env.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git").args(args).current_dir(&repo).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t").output().unwrap();
        assert!(ok.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    let swarmctl = env!("CARGO_BIN_EXE_swarmctl");
    // A stand-in agent: asks for permission, waits for Enter, answers "did: <prompt>".
    let fake = env.dir.path().join("fake-agent");
    std::fs::write(
        &fake,
        format!(
            r#"#!/bin/sh
t=$(mktemp)
printf '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"did: %s"}}]}}}}\n' "$1" > "$t"
echo '{{"hook_event_name":"Notification","message":"Claude needs your permission to use Bash"}}' | {swarmctl} agent-hook claude
read answer
echo '{{"hook_event_name":"Stop","session_id":"c1","transcript_path":"'"$t"'"}}' | {swarmctl} agent-hook claude
sleep 60
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let script = env.script(
        "pipe.lua",
        &format!(
            r#"
local steps = {{
  {{ name = "plan", prompt = "plan" }},
  {{ {{ name = "a", worktree = true, prompt = function(prev, j) return "work " .. j .. " of " .. prev.reply end }},
     {{ name = "b", prompt = function(prev, j) return "work " .. j end }} }},
  {{ name = "review", prompt = function(prev) return "review " .. #prev .. " " .. prev[2].reply end }},
}}
local done = {{}}
local r, err = swarm.agent.pipeline(steps, {{ agent = "{fake}", cwd = "{repo}", approve = {{ "permission to use Bash" }}, timeout = 30,
  on_done = function(x) table.insert(done, x.name) end }})
print(err, r.name, r.state, r.reply)
table.sort(done)
print(table.concat(done, ","))
local wt = swarm.session("a").meta["agent.worktree"]
print(wt:match("repo%-a%-%d+$") ~= nil)

-- Nobody approves: the time limit stops it.
local t = swarm.agent.run{{ agent = "{fake}", cwd = "{repo}", name = "slow", prompt = "x", timeout = 2, notify = false }}
print(t.state, t.ok)
"#,
            fake = fake.display(),
            repo = repo.display()
        ),
    );
    let r = env.run(&["do", &script]);
    assert_eq!(r.ok().out(), "nil\treview\tdone\tdid: review 2 did: work 2\na,b,plan,review\ntrue\ntimeout\tfalse\n");
}

#[test]
fn the_mcp_server_lists_and_runs_tools() {
    let env = Env::new();
    env.init_lua("swarm.action{ name = 'greet', title = 'Greet', args = { who = 'string' }, run = function(ctx, a) return 'hello ' .. a.who end }\n");
    let mut child = env.swarmctl(&["mcp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = |id: u64, method: &str, params: Value| -> Value {
        use std::io::Write;
        let msg = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let line = lines.next().unwrap().unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], id, "{v}");
        v
    };
    let init = ask(1, "initialize", serde_json::json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }));
    assert_eq!(init["result"]["serverInfo"]["name"], "swarm");
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let tools = ask(2, "tools/list", serde_json::json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for want in ["list_sessions", "read_screen", "send_text", "run_command", "wait_for_output", "run_action", "list_agents"] {
        assert!(names.contains(&want), "{names:?}");
    }
    let text = |v: &Value| -> String { v["result"]["content"][0]["text"].as_str().unwrap().to_string() };

    let r = ask(3, "tools/call", serde_json::json!({ "name": "run_command", "arguments": { "command": "echo out-$((6*7)); exit 3", "name": "calc", "timeout": 20 } }));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let v: Value = serde_json::from_str(&text(&r)).unwrap();
    assert_eq!((v["finished"].clone(), v["exit_code"].clone()), (Value::Bool(true), serde_json::json!(3)), "{v}");
    assert!(v["output"].as_str().unwrap().contains("out-42"), "{v}");

    let r = ask(4, "tools/call", serde_json::json!({ "name": "start_session", "arguments": { "name": "sh1" } }));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let r = ask(5, "tools/call", serde_json::json!({ "name": "send_text", "arguments": { "session": "sh1", "text": "echo mcp-$((1+1))" } }));
    assert_eq!(text(&r), "sent");
    let r = ask(6, "tools/call", serde_json::json!({ "name": "wait_for_output", "arguments": { "session": "sh1", "pattern": "^mcp-(\\d)", "timeout": 15 } }));
    let v: Value = serde_json::from_str(&text(&r)).unwrap();
    assert_eq!(v["matched"], true, "{v}");
    assert_eq!(v["groups"][0], "2", "{v}");
    let r = ask(7, "tools/call", serde_json::json!({ "name": "read_screen", "arguments": { "session": "sh1" } }));
    assert!(text(&r).contains("mcp-2"), "{r}");
    let r = ask(8, "tools/call", serde_json::json!({ "name": "list_sessions", "arguments": {} }));
    let v: Value = serde_json::from_str(&text(&r)).unwrap();
    let names: Vec<&str> = v.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"sh1") && names.contains(&"calc"), "{names:?}");

    let r = ask(9, "tools/call", serde_json::json!({ "name": "run_action", "arguments": { "name": "greet", "args": { "who": "agent" } } }));
    assert_eq!(text(&r), "hello agent", "{r}");
    let r = ask(10, "tools/call", serde_json::json!({ "name": "run_action", "arguments": { "name": "greet", "args": { "who": 1 } } }));
    assert_eq!(r["result"]["isError"], true, "{r}");
    let r = ask(11, "tools/call", serde_json::json!({ "name": "list_actions", "arguments": {} }));
    assert!(text(&r).contains("\"greet\""), "{r}");
    let r = ask(12, "tools/call", serde_json::json!({ "name": "read_screen", "arguments": { "session": "nope" } }));
    assert_eq!(r["result"]["isError"], true, "{r}");
    let r = ask(13, "nope/nope", serde_json::json!({}));
    assert_eq!(r["error"]["code"], -32601);
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

/// Sends one HTTP request and returns the status and body.
fn request(port: u16, head: &str, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(s, "{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out.split(' ').nth(1).unwrap().parse().unwrap();
    (status, out.split_once("\r\n\r\n").unwrap().1.trim_end().to_string())
}

#[test]
fn webhooks_reach_lua_with_a_token_only() {
    let env = Env::new();
    let script = env.script(
        "serve.lua",
        r#"
assert(not pcall(swarm.serve, { port = 0 }, function() end), "no token")
local n = 0
local srv = swarm.serve({ port = 0, path = "/ci", token = "t0ken" }, function(req)
  n = n + 1
  if req.json and req.json.stop then swarm.after(0.6, function() print("calls", n) swarm.stop(0) end) end
  if req.query.boom then error("inner detail") end
  swarm.sleep(0.05)
  return { status = 202, json = { method = req.method, branch = req.json and req.json.branch, event = req.event } }
end)
io.stderr:write("port " .. srv.port .. "\n")
"#,
    );
    let mut child = env.spawn(&["do", &script, "--all", "--for", "30s"], &[]);
    let err = wait_for_stderr(&mut child, "listening");
    let port: u16 = err.iter().find_map(|l| l.strip_prefix("port ")).unwrap().trim().parse().unwrap();
    let auth = "Authorization: Bearer t0ken";
    assert_eq!(request(port, "POST /ci HTTP/1.1", "{}").0, 401);
    assert_eq!(request(port, "POST /ci HTTP/1.1\r\nAuthorization: Bearer wrong", "{}").0, 401);
    assert_eq!(request(port, &format!("GET /else HTTP/1.1\r\n{auth}"), "").0, 404);
    let (status, body) = request(port, &format!("POST /ci HTTP/1.1\r\n{auth}\r\nX-GitHub-Event: push"), r#"{"branch":"main"}"#);
    assert_eq!((status, serde_json::from_str::<Value>(&body).unwrap()), (202, serde_json::json!({ "method": "POST", "branch": "main", "event": "push" })));
    let (status, body) = request(port, &format!("GET /ci?boom=1 HTTP/1.1\r\n{auth}"), "");
    assert_eq!((status, body.as_str()), (500, "the script failed"));
    assert_eq!(request(port, &format!("POST /ci HTTP/1.1\r\n{auth}"), r#"{"stop":true}"#).0, 202);
    let r = finish(child);
    assert_eq!(r.ok().out(), "calls\t3\n");
}

#[test]
fn tests_are_counted_and_the_failed_ones_run_again() {
    let env = Env::new();
    // A stand-in for cargo: says which tests it was asked for.
    let cargo = env.dir.path().join("scripts/cargo");
    std::fs::write(
        &cargo,
        "#!/bin/sh\necho \"args: $*\"\necho 'test a::one ... ok'\necho 'test a::two ... FAILED'\necho \"thread 'a::two' (1) panicked at src/a.rs:7:5:\"\necho 'it broke'\necho 'test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured'\nexit 101\n",
    )
    .unwrap();
    std::fs::set_permissions(&cargo, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let r = env.run(&["test", "--failed"]);
    assert_eq!(r.code(), 2, "{r:?}");
    let r = env.run(&["test", "./cargo", "test"]);
    assert_eq!(r.code(), 101, "{r:?}");
    assert!(r.out().contains("args: test\n") && r.err().contains("1 failed, 1 passed\n  src/a.rs:7: a::two — it broke\n"), "{r:?}");
    let r = env.run(&["test", "--failed"]);
    assert!(r.out().contains("args: test -- --exact a::two\n"), "{r:?}");
    let script = env.script(
        "tests.lua",
        r#"
local s = swarm.new{ name = "t", cwd = swarm.args[1], command = { "/bin/sh" }, open = false }
local r = swarm.tests.run("./cargo test", { session = s.id })
print(r.ok, r.failed, r.failures[1].name, r.failures[1].line, swarm.tests.rerun(r))
print(swarm.session(s.id).meta.badge, swarm.session(s.id).meta["badge.color"])
print(select(2, swarm.tests.run("echo hi", { session = s.id })), swarm.session(s.id).meta.badge)
"#,
    );
    let r = env.run(&["do", &script, &env.dir.path().join("scripts").display().to_string()]);
    assert_eq!(r.ok().out(), "false\t1\ta::two\t7\t./cargo test -- --exact a::two\n1 failed\tred\nno test results in the output\tnil\n");
}

#[test]
fn secrets_load_for_their_folder_only() {
    let env = Env::new();
    let bin = env.dir.path().join("bin");
    let project = env.dir.path().join("project/src");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(bin.join("op"), "#!/bin/sh\n[ \"$3\" = op://v/db/pw ] && printf \"s3'cret\" || { echo 'no such item' >&2; exit 1; }\n").unwrap();
    std::fs::set_permissions(bin.join("op"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let dir = env.dir.path().join("project").display().to_string();
    env.init_lua(&format!("swarm.secrets{{ dir = {dir:?}, env = {{ DB_PW = \"op://v/db/pw\" }} }}\nswarm.secrets{{ dir = \"/x\", env = {{ [\"A B\"] = \"op://a\" }} }}\nswarm.secrets{{ dir = \"/x\", env = {{ A = \"plain text\" }} }}\n"));
    let r = env.run(&["config", "check"]);
    assert!(r.out().contains("isn't a variable name") && r.out().contains("expected keychain:NAME or op://"), "{r:?}");
    let code = |cwd: &str, loaded: &str| env.run_env(&["secrets", "env", "zsh", "--cwd", cwd, "--loaded", loaded], &[("PATH", &path)]);
    let r = code(&project.display().to_string(), "");
    let out = r.ok().out();
    assert!(out.starts_with("export DB_PW='s3'\\''cret'\n_swarm_secrets="), "{out}");
    assert!(!r.err().contains("cret"), "values are never shown: {}", r.err());
    let stamp = out.trim_end().rsplit_once("_swarm_secrets=").unwrap().1.to_string();
    assert_eq!(code(&dir, &stamp).ok().out(), "", "loaded already");
    assert_eq!(code("/usr", &stamp).ok().out(), "unset DB_PW\n_swarm_secrets=''\n");
    let script = env.script("s.lua", "local e = swarm.secrets_env(swarm.args[1]) print(e.DB_PW, next(swarm.secrets_env('/usr')))\nprint(swarm.secret('op://nope'))\n");
    let r = env.run_env(&["do", &script, &dir], &[("PATH", &path)]);
    assert_eq!(r.ok().out(), "s3'cret\tnil\nnil\top://nope: no such item\n");

    // A project's file speaks for its own folder only.
    std::fs::write(env.dir.path().join("project/.swarm.lua"), "swarm.secrets{ dir = \"..\", env = { X = \"op://v/db/pw\" } }\n").unwrap();
    let mut cmd = env.swarmctl(&["project", "trust"]);
    Run(cmd.current_dir(&dir).output().unwrap()).ok();
    let mut cmd = env.swarmctl(&["secrets", "ls"]);
    let r = Run(cmd.current_dir(&dir).output().unwrap());
    assert!(r.err().contains("is outside this project") && r.ok().out() == "DB_PW\top://v/db/pw\n", "{r:?}");
}

#[test]
fn a_repl_keeps_state_and_runs_timers() {
    use std::io::Write;
    let env = Env::new();
    let mut child = env.swarmctl(&["repl"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let lines = "x = 20\nx * 2 + 2\nfor i = 1, 2 do\n  print('line', i)\nend\nerror('oops')\nn = 0 swarm.every(0.02, function() n = n + 1 end) swarm.sleep(0.3)\nn > 3, { 'a' }\nswarm.stop(4)\n";
    child.stdin.take().unwrap().write_all(lines.as_bytes()).unwrap();
    let r = finish(child);
    assert_eq!(r.code(), 4, "{r:?}");
    assert_eq!(r.out(), "42\nline\t1\nline\t2\ntrue\t[\n  \"a\"\n]\n");
    assert!(r.err().contains("repl:1: oops"), "{r:?}");
}

#[test]
fn workspaces_save_what_the_app_shows_and_start_it_again() {
    let env = Env::new();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let setup = env.script(
        "setup.lua",
        r#"
local a = swarm.new{ name = "server", cwd = "/usr", command = { "/bin/sh" }, open = false }
local b = swarm.new{ name = "idle", cwd = "/", command = { "/bin/sh" }, open = false }
swarm.send{ session = a.id, text = "sleep 987", enter = true }
for _ = 1, 100 do if swarm.session(a.id).foreground then break end swarm.sleep(0.1) end
print(a.id, b.id)
"#,
    );
    let out = env.run(&["do", &setup]).ok().out();
    let ids: Vec<&str> = out.split_whitespace().collect();
    // Plays the app: answers with one tab of two panes.
    let answer = serde_json::json!({ "windows": 1, "front": true, "tabs": [{ "active": true, "panes": [
        { "host": null, "session": ids[0], "name": "server", "split": "right" },
        { "host": null, "session": ids[1], "name": "idle", "split": "down" },
    ] }] });
    let playing = rt.spawn(async move {
        loop {
            let m = msgs.recv().await.unwrap();
            if m.name != "tabs.report" {
                continue;
            }
            let mut a = answer.clone();
            a["reply"] = serde_json::from_str::<Value>(&m.args).unwrap()["reply"].clone();
            let msg = swarm_proto::AppMsg { kind: swarm_proto::AppMsgKind::Event, name: "tabs".into(), session: None, app: Some("a".into()), args: a.to_string() };
            app.send_app(msg).await.unwrap();
        }
    });
    let r = env.run(&["workspace", "save", "api"]);
    assert_eq!(r.ok().out(), "saved api: 2 sessions in 1 tab\n");
    let file = env.dir.path().join("state/workspaces/api.json");
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions()) & 0o777, 0o600);
    let w: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(w["tabs"][0]["run"], "sleep 987", "{w}");
    assert_eq!((&w["tabs"][0]["panes"][0]["split"], &w["tabs"][0]["panes"][0]["run"]), (&Value::from("down"), &Value::Null), "{w}");
    assert!(env.run(&["workspace", "ls"]).ok().out().starts_with("api\t2 sessions\t1 tabs\t"));
    assert!(!env.run(&["workspace", "save", "../x"]).err().is_empty());

    assert_eq!(env.run(&["workspace", "restore", "api"]).ok().out(), "started 2 sessions\n");
    let check = r#"
local l = {}
for _, s in ipairs(swarm.sessions()) do
  if s.meta.layout == "api" then l[#l + 1] = s.name .. " " .. s.meta["layout.pane"] .. " " .. s.meta["layout.split"] .. " " .. tostring(s.meta.restart) end
end
table.sort(l)
return l"#;
    assert_eq!(env.run(&["do", "-e", check]).ok().json(), serde_json::json!(["idle 1 down nil", "server 0 right sleep 987"]));
    env.run(&["workspace", "rm", "api"]).ok();
    assert!(env.run(&["workspace", "restore", "api"]).err().contains("no workspace api"));
    playing.abort();
}

#[test]
fn panels_reach_the_app_and_clicks_come_back() {
    let env = Env::new();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let script = env.script(
        "panel.lua",
        r#"
swarm.panel{ name = "jobs", title = "Jobs", items = { "plain", { id = "b", text = "build", color = "red", buttons = { "Retry" } } },
  on_click = function(ev) print("click", ev.item, ev.button) swarm.stop(0) end }
"#,
    );
    let child = env.spawn(&["do", &script, "--all", "--for", "30s"], &[]);
    let mut next = || rt.block_on(async { tokio::time::timeout(Duration::from_secs(10), msgs.recv()).await.unwrap().unwrap() });
    let m = next();
    let a: Value = serde_json::from_str(&m.args).unwrap();
    assert_eq!((m.name.as_str(), &a["title"], &a["items"][0]["text"]), ("panel.set", &Value::from("Jobs"), &Value::from("plain")));
    assert_eq!(a["items"][1]["buttons"], serde_json::json!([{ "id": "Retry", "label": "Retry" }]));
    assert_eq!(m.session, None);
    let say = |name: &str, args: Value| {
        let msg = swarm_proto::AppMsg { kind: swarm_proto::AppMsgKind::Event, name: name.into(), session: None, app: Some("a".into()), args: args.to_string() };
        rt.block_on(app.send_app(msg)).unwrap();
    };
    // An app that starts later gets it again.
    say("started", serde_json::json!({}));
    assert_eq!(next().name, "panel.set");
    say("panel", serde_json::json!({ "panel": "jobs", "item": "b", "button": "Retry" }));
    assert_eq!(finish(child).ok().out(), "click\tb\tRetry\n");
    let last: Value = serde_json::from_str(&next().args).unwrap();
    assert_eq!((&last["name"], last.get("title")), (&Value::from("jobs"), None), "removed with its script");
}

#[test]
fn ports_have_names_and_can_be_freed() {
    let env = Env::new();
    let (server, port, _) = http_server(env.dir.path());
    env.init_lua(&format!("swarm.port{{ port = {port}, name = \"web\", path = \"/app\" }}\nswarm.port{{ port = 99999 }}\nswarm.port{{ port = 80, path = \"app\" }}\n"));
    let r = env.run(&["config", "check"]);
    assert!(r.out().contains("from 1 to 65535") && r.out().contains("must start with /"), "{r:?}");
    let r = env.run(&["ports", "--free", &port.to_string()]);
    assert!(r.ok().out().starts_with("stopped "), "{r:?}");
    assert_eq!(env.run(&["ports", "--free", &port.to_string()]).code(), 1);
    assert_eq!(env.run(&["do", "-e", "return { pcall(swarm.open, 'file:///etc/passwd') }"]).ok().json()[0], false);
    drop(server);
}

#[test]
fn a_port_is_freed_without_lsof_or_the_error_says_why() {
    let env = Env::new();
    let (server, port, _) = http_server(env.dir.path());
    let empty = env.dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let r = env.run_env(&["ports", "--free", &port.to_string()], &[("PATH", empty.to_str().unwrap())]);
    if cfg!(target_os = "linux") {
        assert!(r.ok().out().starts_with("stopped "), "{r:?}");
    } else {
        assert!(r.code() != 0 && r.err().contains("running lsof") && !r.err().contains("nothing of yours"), "{r:?}");
    }
    drop(server);
}

#[test]
fn questions_go_to_the_program_that_is_set() {
    let env = Env::new();
    env.init_lua("swarm.set(\"ask.command\", { \"cat\" })\nswarm.set(\"notify.quiet\", \"25:00-1\")\nswarm.set(\"notify.long_command\", 30)\n");
    let r = env.run(&["config", "check"]);
    assert!(r.out().contains("swarm.set: notify.quiet takes a time span such as \"22:00-08:00\"") && r.out().contains("settings: 2"), "{r:?}");
    let script = env.script(
        "ask.lua",
        r#"
local s = swarm.new{ name = "a", command = { "/bin/sh", "-c", "echo broken pipe; sleep 30" }, open = false }
swarm.wait_for{ session = s.id, text = "broken pipe", timeout = 10 }
print(swarm.ask{ prompt = "why?", session = s.id, lines = 5 })
print(pcall(swarm.ask, ""))
"#,
    );
    let out = env.run(&["do", &script]).ok().out();
    assert!(out.starts_with("<terminal>\nbroken pipe\n</terminal>\n\nwhy?\nfalse\t"), "{out}");
}

#[test]
fn the_agent_board_approves_what_it_shows() {
    let env = Env::new();
    let swarmctl = env!("CARGO_BIN_EXE_swarmctl");
    let fake = env.dir.path().join("agent");
    std::fs::write(
        &fake,
        format!("#!/bin/sh\necho '{{\"hook_event_name\":\"Notification\",\"message\":\"Claude needs your permission to use Bash\"}}' | {swarmctl} agent-hook claude\nread x\necho went-ahead\nsleep 30\n"),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let script = env.script(
        "board.lua",
        &format!(
            r#"
swarm.agent.board()
-- Started by another script, as an agent in another tab is.
swarm.exec.start({{ "{swarmctl}", "do", "-e", [[swarm.agent.start{{ agent = "{fake}", cwd = "/usr", name = "fix", prompt = "x" }}]] }})
for _ = 1, 100 do
  local s = swarm.session("fix")
  if s and swarm.capture(s.id).text:find("went%-ahead") then print(true) swarm.stop(0) end
  swarm.sleep(0.2)
end
"#,
            fake = fake.display()
        ),
    );
    let here = env.run(&["do", "-e", "return swarm.new{ name = 'here', command = { '/bin/sh' }, open = false }.id"]).ok().json();
    let child = env.spawn(&["do", &script, "-s", here.as_str().unwrap()], &[]);
    // Clicks Approve once the board offers it.
    rt.block_on(async {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(20), msgs.recv()).await.unwrap().unwrap();
            let a: Value = serde_json::from_str(&m.args).unwrap();
            let item = &a["items"][0];
            if m.name != "panel.set" || item["buttons"][0]["id"] != "approve" {
                continue;
            }
            assert_eq!(item["detail"], "needs you: Claude needs your permission to use Bash");
            let args = serde_json::json!({ "panel": "agents", "item": item["id"], "button": "approve" }).to_string();
            app.send_app(swarm_proto::AppMsg { kind: swarm_proto::AppMsgKind::Event, name: "panel".into(), session: None, app: None, args }).await.unwrap();
            break;
        }
    });
    assert_eq!(finish(child).ok().out(), "true\n");
}

/// A git repository with one commit in `<dir>/<name>`.
fn git_repo(env: &Env, name: &str) -> std::path::PathBuf {
    let repo = env.dir.path().join(name);
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join(".gitignore"), ".env\nready\ntorn\n").unwrap();
    std::fs::write(repo.join(".env"), "KEY=1\n").unwrap();
    for args in [&["init", "-q", "-b", "main"][..], &["add", "."], &["commit", "-q", "-m", "first"]] {
        let ok = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).current_dir(&repo).output().unwrap();
        assert!(ok.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    }
    repo
}

/// An agent nobody has heard of, reporting its own name with OSC 7501.
fn unknown_agent(env: &Env, app: &str) -> String {
    let path = env.dir.path().join(app);
    let body = format!(
        "#!/bin/sh\nsay() {{ printf '\\033]7501;%s:app={app}\\033\\\\' \"$1\" > /dev/tty; }}\necho \"port=$PORT env=$(cat .env 2>/dev/null) ready=$(cat ready 2>/dev/null)\"\nsay state=blocked:kind=permission\nread x\necho \"answer=[$x]\"\nsay state=done\nsleep 60\n"
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path.display().to_string()
}

#[test]
fn any_agent_that_reports_itself_is_followed() {
    let env = Env::new();
    let fake = unknown_agent(&env, "newagent");
    // Started with swarm.agent.start, it's known by what was started; nobody said how to
    // approve its prompts, so a rule that would approve asks the script instead.
    let script = env.script(
        "started.lua",
        &format!(
            r#"
local asked
local r = swarm.agent.run{{ agent = "{fake}", cwd = "/usr", name = "n", approve = true, timeout = 15,
  on_waiting = function(ev, s) asked = ev.agent == "{fake}" swarm.send_key{{ session = s.id, keys = {{ "y", "enter" }} }} end }}
print(r.state, asked, r.session.meta.quiet)
"#
        ),
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "done\ttrue\t1\n");

    // Defined, any session it runs in counts, and its keys approve.
    env.init_lua(&format!("swarm.agent.define{{ name = 'newagent', command = '{fake}', approve = {{ 'o', 'k', 'enter' }} }}\n"));
    let script = env.script(
        "defined.lua",
        &format!(
            r#"
local s = swarm.new{{ name = "plain", command = {{ "{fake}" }}, open = false }}
local ev = swarm.agent.wait{{ session = s.id, state = "waiting", timeout = 10 }}
-- The first one is still open.
print(ev and ev.agent, #swarm.agent.list())
local r = swarm.agent.run{{ agent = "newagent", cwd = "/usr", approve = true, timeout = 15, quiet = false }}
print(r.state, r.session.meta.quiet, swarm.wait_for{{ session = r.session.id, text = "answer=[ok]", timeout = 5 }} ~= nil)
"#
        ),
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "newagent\t2\ndone\tnil\ttrue\n");

    env.init_lua("swarm.agent.define{ command = 'x' }\n");
    assert!(env.run(&["config", "check"]).out().contains("error init.lua:1: swarm.agent.define: name is required"));
}

#[test]
fn worktrees_are_prepared_and_taken_away() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let fake = unknown_agent(&env, "newagent");
    env.init_lua(&format!(
        "swarm.agent.worktrees{{ dir = '{}', copy = {{ '.env', 'missing' }}, port = true, setup = 'echo yes > ready', teardown = 'echo $PORT > $SWARM_REPO/torn' }}\n",
        repo.display()
    ));
    let script = env.script(
        "wt.lua",
        &format!(
            r#"
local function start(o) o.agent = "{fake}" o.cwd = "{repo}" return swarm.agent.start(o) end
local s = start{{ worktree = "one" }}
local m = swarm.wait_for{{ session = s.id, pattern = [[port=(\d+) env=KEY=1 ready=yes]], timeout = 15 }}
print("prepared", m ~= nil and m.groups[1] == s.meta["agent.port"])
local wt = s.meta["agent.worktree"]

-- Work that isn't committed is never thrown away, nor the session ended.
swarm.exec("echo new > work.txt", {{ cwd = wt }})
local r, why = swarm.agent.finish(s)
print("dirty", r, why:find("work.txt", 1, true) ~= nil, swarm.session(s.id) ~= nil)

-- Committed work stays on its branch.
swarm.exec("git add . && git -c user.name=t -c user.email=t@t commit -qm work", {{ cwd = wt }})
r, why = swarm.agent.finish(s)
print("finished", why, r.branch, r.branch_deleted, swarm.session(s.id), swarm.exec({{ "test", "-e", wt }}).ok)
print("torn down", swarm.exec({{ "cat", "{repo}/torn" }}).stdout == s.meta["agent.port"] .. "\n")

-- A branch with nothing new goes too; the result of a run works as well.
local two = start{{ worktree = "two", setup = false, port = false, copy = false, teardown = false }}
swarm.wait_for{{ session = two.id, text = "port= env= ready=", timeout = 15 }}
print("bare", swarm.agent.finish{{ session = two }}.branch_deleted)

-- A setup that fails is the agent's error, and the agent never starts.
local bad = start{{ worktree = "bad", setup = "echo no luck; exit 3" }}
local ev = swarm.agent.wait{{ session = bad.id, state = {{ "error", "waiting", "done" }}, timeout = 15 }}
print("failed", ev and ev.state, ev and ev.msg)
-- A name that's taken says so, whether by a branch or a folder.
swarm.exec({{ "git", "branch", "swarm/taken" }}, {{ cwd = "{repo}" }})
local ok, taken = pcall(start, {{ worktree = "taken" }})
print("taken", ok, tostring(taken):find("the branch swarm/taken exists already", 1, true) ~= nil)
swarm.exec("mkdir {repo}-there && touch {repo}-there/x")
ok, taken = pcall(start, {{ worktree = "there" }})
print("there", ok, tostring(taken):find("repo-there' already exists", 1, true) ~= nil)
print("outside", pcall(start, {{ worktree = "three", copy = "../x" }}))
"#,
            repo = repo.display()
        ),
    );
    let r = env.run(&["do", &script]);
    let out = r.ok().out();
    let want = "prepared\ttrue\ndirty\tnil\ttrue\ttrue\nfinished\tnil\tswarm/one\tfalse\tnil\tfalse\ntorn down\ttrue\nbare\ttrue\nfailed\terror\tsetup failed (exit 3): echo no luck; exit 3\ntaken\tfalse\ttrue\nthere\tfalse\ttrue\noutside\tfalse\t";
    assert!(out.starts_with(want), "{out}\n--- want\n{want}");
    assert!(out.contains("a path inside the repository"), "{out}");
    assert!(repo.join(".env").exists() && env.dir.path().join("repo-bad").exists());
}

/// Every function has its types, and the types name nothing that isn't there.
#[test]
fn the_types_for_editors_match_the_api() {
    let env = Env::new();
    let r = env.run(&["config", "types"]);
    let dir = env.dir.path().join("config/swarm");
    assert_eq!(r.ok().out(), format!("wrote {0}/types/swarm.lua\nwrote {0}/.luarc.json\n", dir.display()));
    let script = env.script(
        "api.lua",
        &format!(
            r#"
local function functions(t, prefix, out)
  for k, v in pairs(t) do
    if type(k) == "string" then
      if type(v) == "function" then out[prefix .. k] = true
      elseif type(v) == "table" and k ~= "args" then functions(v, prefix .. k .. ".", out) end
    end
  end
  return out
end
local real = functions(swarm, "", {{}})
-- The types are Lua too: run on their own, they build the same table.
local sandbox = {{}}
assert(loadfile("{}/types/swarm.lua", "t", sandbox))()
local typed = functions(sandbox.swarm, "", {{}})
local out = {{}}
for name in pairs(real) do if not typed[name] then out[#out + 1] = "no types for swarm." .. name end end
for name in pairs(typed) do if not real[name] then out[#out + 1] = "types for swarm." .. name .. ", which isn't there" end end
table.sort(out)
print(table.concat(out, "\n"))
"#,
            dir.display()
        ),
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "\n");

    // Again: the types are brought up to date, and your own settings left alone.
    std::fs::write(dir.join(".luarc.json"), "{}").unwrap();
    assert!(env.run(&["config", "types"]).ok().out().contains("is yours"));
    assert_eq!(std::fs::read_to_string(dir.join(".luarc.json")).unwrap(), "{}");
}

#[test]
fn the_board_command_shows_the_panel_until_its_parent_ends() {
    let env = Env::new();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    // A parent that goes away without stopping it, as an app that crashes does.
    let mut parent = Command::new("/bin/sh");
    parent.args(["-c", &format!("'{}' board --with-parent & sleep 3", env!("CARGO_BIN_EXE_swarmctl"))]);
    Env::vars(&mut parent, env.dir.path());
    let mut parent = parent.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut next = || rt.block_on(async { tokio::time::timeout(Duration::from_secs(10), msgs.recv()).await.unwrap().unwrap() });
    let shown = next();
    let args: Value = serde_json::from_str(&shown.args).unwrap();
    assert_eq!((shown.name.as_str(), &args["name"], &args["items"][0]["text"]), ("panel.set", &Value::from("agents"), &Value::from("No agents running")));
    parent.wait().unwrap();
    // It takes its panel away as it ends.
    let gone: Value = serde_json::from_str(&next().args).unwrap();
    assert_eq!((&gone["name"], gone.get("title").is_none_or(Value::is_null)), (&Value::from("agents"), true), "{gone}");
}

/// Reports `state` as Codex would, then waits.
fn finished_agent(env: &Env, state: &str) -> String {
    let path = env.dir.path().join(format!("agent-{state}"));
    std::fs::write(&path, format!("#!/bin/sh\nprintf '\\033]7501;state={state}:app=codex\\033\\\\' > /dev/tty\nsleep 60\n")).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path.display().to_string()
}

#[test]
fn an_agents_work_is_merged_or_discarded() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let (done, busy) = (finished_agent(&env, "done"), finished_agent(&env, "working"));
    let script = env.script(
        "merge.lua",
        &format!(
            r#"
local repo = "{repo}"
local function start(name, agent)
  local s = swarm.agent.start{{ agent = agent or "{done}", cwd = repo, worktree = name }}
  assert(swarm.agent.wait{{ session = s.id, state = {{ "done", "working" }}, timeout = 15 }})
  return s, s.meta["agent.worktree"]
end
local function commit(dir, file, text)
  local r = swarm.exec(string.format("printf '%s\n' > %s && git add . && git -c user.name=t -c user.email=t@t commit -qm %s", text, file, file), {{ cwd = dir }})
  assert(r.ok, r.stderr)
end
local function main() return swarm.exec({{ "git", "log", "--format=%s" }}, {{ cwd = repo }}).stdout:gsub("\n", " ") end

local s, wt = start("one")
print("none", swarm.agent.changes(s).summary, select(2, swarm.agent.merge(s)))
swarm.exec("echo x > loose", {{ cwd = wt }})
print("loose", swarm.agent.changes(s).summary, (select(2, swarm.agent.merge(s)):gsub(" in .*", "")))
commit(wt, "a.txt", "one")
local c = swarm.agent.changes(s)
print("changes", c.commits, c.files, c.added, c.removed, #c.uncommitted, c.base)

-- Not into a branch that isn't the one it came from.
swarm.exec("git switch -qc other", {{ cwd = repo }})
print("other", select(2, swarm.agent.merge(s)):find("is on other, not main", 1, true) ~= nil)
swarm.exec("git switch -q main", {{ cwd = repo }})
local r = assert(swarm.agent.merge(s))
print("merged", r.merged, r.into, r.branch_deleted, r.left, swarm.session(s.id), swarm.exec({{ "test", "-e", wt }}).ok, main())

-- A conflict leaves the repository and the agent as they were.
local two, wt2 = start("two")
commit(wt2, "a.txt", "theirs")
commit(repo, "a.txt", "ours")
print("conflict", select(2, swarm.agent.merge(two)), swarm.session(two.id) ~= nil)
print("clean", swarm.exec({{ "git", "status", "--porcelain" }}, {{ cwd = repo }}).stdout == "", swarm.exec({{ "cat", "a.txt" }}, {{ cwd = repo }}).stdout)
swarm.exec("echo loose > b.txt", {{ cwd = wt2 }})
r = assert(swarm.agent.discard(two))
print("discarded", r.branch_deleted, swarm.exec({{ "test", "-e", wt2 }}).ok, swarm.session(two.id))

local three, wt3 = start("three", "{busy}")
commit(wt3, "c.txt", "c")
print("busy", (select(2, swarm.agent.merge(three))))
"#,
            repo = repo.display()
        ),
    );
    assert_eq!(
        env.run(&["do", &script]).ok().out(),
        "none\tno changes\tnothing to merge\nloose\t1 file not committed\t1 file not committed\nchanges\t1\t2\t2\t0\t0\tmain\nother\ttrue\n\
         merged\t1\tmain\ttrue\tnil\tnil\tfalse\ta.txt first \t2\nconflict\tconflicts in a.txt; nothing was merged\ttrue\nclean\ttrue\tours\n\n\
         discarded\ttrue\tfalse\tnil\nbusy\tthree is still working\n"
    );
}

#[test]
fn the_board_reviews_merges_and_asks_first() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let done = finished_agent(&env, "done");
    let start = env.script(
        "start.lua",
        &format!(
            r#"
local s = swarm.agent.start{{ agent = "{done}", cwd = "{}", worktree = "fix" }}
swarm.exec("echo hi > new.txt && git add . && git -c user.name=t -c user.email=t@t commit -qm new", {{ cwd = s.meta["agent.worktree"] }})
assert(swarm.agent.wait{{ session = s.id, state = "done", timeout = 15 }})
"#,
            repo.display()
        ),
    );
    env.run(&["do", &start]).ok();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let mut board = env.spawn(&["board"], &[]);
    // The next thing the board asks of the app that `fits`.
    let mut next = |fits: &dyn Fn(&str, &Value) -> bool| {
        rt.block_on(async {
            loop {
                let m = tokio::time::timeout(Duration::from_secs(15), msgs.recv()).await.unwrap().unwrap();
                let args: Value = serde_json::from_str(&m.args).unwrap();
                if fits(&m.name, &args) {
                    return args;
                }
            }
        })
    };
    let buttons = |a: &Value| a["items"][0]["buttons"].as_array().map(|b| b.iter().map(|b| b["id"].as_str().unwrap().to_string()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
    let shown = next(&|name, a| name == "panel.set" && buttons(a) == "review merge discard");
    assert_eq!(shown["items"][0]["detail"], "done · 1 commit, 1 file +1 −0");
    let item = shown["items"][0]["id"].clone();
    let click = |button: &str| {
        let args = serde_json::json!({ "panel": "agents", "item": item, "button": button }).to_string();
        let msg = swarm_proto::AppMsg { kind: swarm_proto::AppMsgKind::Event, name: "panel".into(), session: None, app: None, args };
        rt.block_on(app.send_app(msg)).unwrap();
    };
    click("review");
    let review = next(&|name, _| name == "review.open");
    assert_eq!((&review["base"], review["path"].as_str().unwrap().ends_with("repo-fix")), (&Value::from("main"), true));

    // Both ask first, and can be called off.
    click("discard");
    let asked = next(&|name, a| name == "panel.set" && buttons(a) == "discard! cancel");
    assert!(asked["items"][0]["detail"].as_str().unwrap().contains("for good"), "{asked}");
    click("cancel");
    next(&|name, a| name == "panel.set" && buttons(a) == "review merge discard");
    assert!(!repo.join("new.txt").exists());
    click("merge");
    let asked = next(&|name, a| name == "panel.set" && buttons(a) == "merge! cancel");
    assert!(asked["items"][0]["detail"].as_str().unwrap().starts_with("Merge 1 commit into main"), "{asked}");
    click("merge!");
    next(&|name, a| name == "panel.set" && a["items"][0]["detail"] == "merged into main");
    assert!(repo.join("new.txt").exists());
    let _ = board.kill();
    let _ = board.wait();
}

#[test]
fn an_agent_starts_from_the_command_line() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let done = finished_agent(&env, "done");
    let run = |args: &[&str]| {
        let mut cmd = env.swarmctl(args);
        cmd.current_dir(&repo);
        Run(cmd.output().unwrap())
    };
    let dir = env.dir.path().display().to_string();
    // Named after its task, and a second one on the same task gets a name of its own.
    let r = run(&["agent", "-a", &done, "Please", "fix the login test, and make it fast!"]);
    assert_eq!(r.ok().out(), format!("fix-login-test-make works in {dir}/repo-fix-login-test-make on swarm/fix-login-test-make\n"));
    let r = run(&["--json", "agent", "-a", &done, "fix the login test, make it fast"]);
    assert_eq!(r.ok().json()["branch"], "swarm/fix-login-test-make-2");
    let r = run(&["agent", "-a", &done, "-n", "mine", "--here", "x"]);
    assert_eq!(r.ok().out(), "started mine\n");
    // A name that's taken is refused when it was asked for.
    let r = run(&["agent", "-a", &done, "-n", "fix-login-test-make", "x"]);
    assert!(r.err().starts_with("swarmctl: the branch swarm/fix-login-test-make exists already"), "{r:?}");
    let r = run(&["agent", "-a", &done, "--cwd", "/usr", "x"]);
    assert!(r.err().contains("/usr isn't in a git repository"), "{r:?}");
}

#[test]
fn a_board_can_stay_out_of_sight_until_there_is_an_agent() {
    let env = Env::new();
    let done = finished_agent(&env, "done");
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let mut board = env.spawn(&["board", "--hide-empty"], &[]);
    let mut next = |secs: f32| rt.block_on(async { tokio::time::timeout(Duration::from_secs_f32(secs), msgs.recv()).await.ok().map(|m| serde_json::from_str::<Value>(&m.unwrap().args).unwrap()) });
    assert_eq!(next(2.0), None, "nothing to show");
    env.run(&["do", "-e", &format!("swarm.agent.start{{ agent = '{done}', cwd = '/usr', name = 'a', open = false }}")]).ok();
    assert_eq!(next(10.0).unwrap()["items"][0]["text"], "a");
    env.run(&["do", "-e", "swarm.remove('a')"]).ok();
    let gone = loop {
        let a = next(10.0).unwrap();
        if a.get("title").is_none_or(Value::is_null) {
            break a;
        }
    };
    assert_eq!(gone["name"], "agents");
    let _ = board.kill();
    let _ = board.wait();
}

#[test]
fn an_action_in_a_file_that_isnt_trusted_says_so() {
    let env = Env::new();
    let file = env.dir.path().join("scripts/.swarm.lua");
    std::fs::write(&file, "swarm.action{ name = 'hi', title = 'Hi', run = function() return 'hi' end }\n").unwrap();
    let want = |why: &str| format!("no action named \"hi\": {} is {why}; read it, then run swarmctl project trust", file.display());
    assert!(env.run(&["do", "hi"]).err().contains(&want("not trusted")), "{:?}", env.run(&["do", "hi"]));
    env.run(&["project", "trust"]).ok();
    assert_eq!(env.run(&["do", "hi"]).ok().json(), "hi");
    std::fs::write(&file, "swarm.action{ name = 'hi', title = 'Hi', run = function() return 'ho' end }\n").unwrap();
    assert!(env.run(&["do", "hi"]).err().contains(&want("changed since you trusted it")));
}

/// A daemon from long ago: it greets, answers what it knows, and is silent about the rest.
#[test]
fn a_daemon_that_is_too_old_is_an_error_not_a_wait() {
    use swarm_proto::{ServerMsg, frame::{read_frame, write_frame}};
    let dir = tempfile::Builder::new().prefix("swo").tempdir_in("/tmp").unwrap();
    std::fs::create_dir_all(dir.path().join("run")).unwrap();
    std::fs::set_permissions(dir.path().join("run"), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let rt = runtime();
    let sock = dir.path().join("run/swarmd.sock");
    let listener = { let _guard = rt.enter(); tokio::net::UnixListener::bind(&sock).unwrap() };
    rt.spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let (mut rd, mut wr) = s.into_split();
                let _ = read_frame::<_, swarm_proto::ClientMsg>(&mut rd).await;
                let hello = ServerMsg::Welcome { proto: swarm_proto::PROTOCOL_VERSION, daemon_version: "0.1.0".into(), hostname: "old".into(), os: "linux-x86_64".into() };
                let _ = write_frame(&mut wr, &hello).await;
                while let Ok(Some(_)) = read_frame::<_, swarm_proto::ClientMsg>(&mut rd).await {}
            });
        }
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarmctl"));
    cmd.args(["events"]).stdin(Stdio::null());
    Env::vars(&mut cmd, dir.path());
    let began = std::time::Instant::now();
    let r = Run(cmd.output().unwrap());
    assert!(r.err().contains("swarmd 0.1.0 on old doesn't answer"), "{r:?}");
    assert!(began.elapsed() < Duration::from_secs(20), "{:?}", began.elapsed());
}

/// Reports how to bring itself back as the specification's wrapper does, then waits for a line.
const REPORTING_PROGRAM: &str = r#"#!/bin/sh
args=$(for a in "$0" "$@"; do printf '%s' "$a" | base64 | tr -d '\n'; echo; done | paste -sd, -)
tell() {
  body=$(printf 'pid=%s:time=%s:argv=%s' "$$" "$(date +%s)" "$args")
  mac=$(printf '%s:%s' "$body" "$OSC7577_TOKEN" | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-64)
  printf '\033]7577;%s:mac=%s\033\\' "$body" "$mac" > /dev/tty
}
tell
echo "up in $(pwd -P) with $# arguments:"; for a in "$@"; do echo "<$a>"; done
while read line; do case $line in again) args="$args,bW9yZQ"; tell; echo told;; quit) exit;; esac; done
"#;

#[test]
fn a_program_comes_back_after_a_reboot_as_it_said() {
    let mut env = Env::new();
    let root = env.dir.path().to_path_buf();
    let keeper = root.join("keeper");
    std::fs::write(&keeper, REPORTING_PROGRAM).unwrap();
    std::fs::set_permissions(&keeper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(root.join("work")).unwrap();
    env.run(&["daemon", "restore", "on"]).ok();
    let lua = |env: &Env, code: &str| serde_json::from_str::<Value>(&env.run(&["do", "--all", "-e", code]).ok().out()).unwrap_or(Value::Null);
    lua(&env, &format!("swarm.new{{ name = 'p', cwd = '{}/work', command = {{ '/bin/sh' }}, open = false }}", root.display()));
    let start = format!("swarm.send{{ session = 'p', text = [['{}' 'two words' '$(touch pwned)' '; touch pwned']], enter = true }}", keeper.display());
    lua(&env, &format!("{start} assert(swarm.wait_for{{ session = 'p', text = '; touch pwned>', timeout = 10 }})"));
    let resume = |env: &Env| -> Vec<String> {
        let found = "for _ = 1, 50 do local r = swarm.session('p').meta.resume if r then return swarm.json.decode(r) end swarm.sleep(.1) end return {}";
        lua(env, found)["argv"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect()).unwrap_or_default()
    };
    let argv = [keeper.to_str().unwrap(), "two words", "$(touch pwned)", "; touch pwned"];
    assert_eq!(resume(&env), argv);
    assert!(env.run(&["on-reboot", "-s", "p"]).ok().out().contains("'$(touch pwned)'"));
    // What is only shown in the session has no say in it.
    lua(&env, "swarm.new{ name = 'q', command = { '/bin/sh' }, open = false } swarm.send{ session = 'q', text = [[printf '\\033]7577;pid=%s:time=%s:argv=dG9wCg:mac=%064d\\033\\\\' $$ $(date +%s) 0]], enter = true } swarm.sleep(1) assert(not swarm.session('q').meta.resume)");

    // Its token still counts after the shim was replaced in place.
    assert!(env.run(&["daemon", "upgrade-shims", "--force"]).ok().out().contains('p'));
    lua(&env, "swarm.send{ session = 'p', text = 'again', enter = true } assert(swarm.wait_for{ session = 'p', text = 'told', timeout = 10 }) swarm.sleep(.5)");
    assert_eq!(resume(&env).last().map(String::as_str), Some("more"));
    std::thread::sleep(Duration::from_secs(3)); // The snapshot is written a moment later.

    // "Reboot".
    let _ = env.daemon.kill();
    let _ = env.daemon.wait();
    let _ = Command::new("pkill").args(["-9", "-f", &format!("runtime-dir {}", root.join("run").display())]).status();
    std::thread::sleep(Duration::from_millis(500));
    let mut daemon = Command::new(sibling("swarmd"));
    daemon.arg("run").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    Env::vars(&mut daemon, &root);
    env.daemon = daemon.spawn().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let screen = lua(&env, "assert(swarm.wait_for{ session = 'p', text = '<more>', timeout = 15 }) return swarm.capture('p').text");
    let screen = screen.as_str().unwrap();
    let real = std::fs::canonicalize(root.join("work")).unwrap();
    let want = format!("up in {} with 4 arguments:\n<two words>\n<$(touch pwned)>\n<; touch pwned>\n<more>", real.display());
    assert!(screen.contains(&want), "{screen}");
    assert!(screen.contains("resuming: ") && !root.join("work/pwned").exists(), "{screen}");
    assert_eq!(resume(&env).len(), 5, "it says how again");
    assert_eq!(lua(&env, "return swarm.session('p').meta['resume.run'] == nil"), true);

    // Quitting it leaves nothing to bring back.
    let gone = "swarm.send{ session = 'p', text = 'quit', enter = true } for _ = 1, 80 do if not swarm.session('p').meta.resume then return true end swarm.sleep(.1) end";
    assert_eq!(lua(&env, gone), true);
}

/// Lua that starts `agent` in a worktree `name`, and commits files in one.
fn agent_helpers(repo: &Path, agent: &str) -> String {
    format!(
        r#"
local repo = "{repo}"
local function start(name, o)
  o = o or {{}}
  o.agent, o.cwd, o.worktree = o.agent or "{agent}", repo, name
  local s = swarm.agent.start(o)
  assert(swarm.agent.wait{{ session = s.id, state = {{ "done", "working" }}, timeout = 15 }})
  return s, s.meta["agent.worktree"]
end
local function commit(dir, file, text)
  local r = swarm.exec(string.format("printf '%s\n' > %s && git add . && git -c user.name=t -c user.email=t@t commit -qm 'add %s'", text, file, file), {{ cwd = dir }})
  assert(r.ok, r.stderr)
end
"#,
        repo = repo.display()
    )
}

#[test]
fn an_agents_work_is_checked_before_it_is_merged() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let script = env.script(
        "check.lua",
        &(agent_helpers(&repo, &finished_agent(&env, "done"))
            + r#"
local s, wt = start("one", { check = "echo port $PORT; grep good a.txt || { echo 'no good'; exit 3; }", port = 4567 })
commit(wt, "a.txt", "bad")
print("unchecked", select(2, swarm.agent.merge(s)), swarm.agent.checked(s))
local c = assert(swarm.agent.check(s))
print("failed", c.ok, c.summary, swarm.agent.checked(s).output)
print("refused", select(2, swarm.agent.merge(s)))
swarm.exec("echo good > a.txt", { cwd = wt })
print("stale", swarm.agent.checked(s).current)
print("again", swarm.agent.check(s).summary)
-- The same files, committed: still what was checked. Its index wasn't touched.
print("index", (swarm.exec("git status --porcelain", { cwd = wt }).stdout:gsub("\n", "")))
commit(wt, "a.txt", "good")
print("current", swarm.agent.checked(s).current)
print("merged", assert(swarm.agent.merge(s)).into)

local two, wt2 = start("two", { check = "false" })
commit(wt2, "b.txt", "x")
print("anyway", assert(swarm.agent.merge(two, { unchecked = true })).into)
print("none", select(2, swarm.agent.check((start("three")))):match("^[^:]*"))
"#),
    );
    assert_eq!(
        env.run(&["do", &script]).ok().out(),
        "unchecked\tits check hasn't run (swarm.agent.check, or unchecked = true)\tnil\nfailed\tfalse\tfailed (exit 3)\tport 4567\nno good\n\
         refused\tits check failed (exit 3)\nstale\tfalse\nagain\tpassed\nindex\t M a.txt\ncurrent\ttrue\nmerged\tmain\nanyway\tmain\nnone\tno check is set\n"
    );
}

#[test]
fn a_pull_request_is_opened_and_updated() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let root = env.dir.path();
    let git = |args: &[&str], dir: &Path| assert!(Command::new("git").args(args).current_dir(dir).output().unwrap().status.success(), "{args:?}");
    git(&["init", "-q", "--bare", "remote.git"], root);
    git(&["remote", "add", "origin", root.join("remote.git").to_str().unwrap()], &repo);
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("gh"), format!("#!/bin/sh\nfor a in \"$@\"; do printf '<%s>' \"$a\"; done >> {}/gh.log\necho 'Creating pull request'\necho https://example.com/o/r/pull/7\n", root.display())).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let script = env.script(
        "pr.lua",
        &(agent_helpers(&repo, &finished_agent(&env, "done"))
            + r#"
local s, wt = start("fix", { prompt = "Fix it; $(touch pwned)\nand 'more' \\n of `it`" })
local args = swarm.exec({ "ps", "-o", "args=", "-p", tostring(swarm.exec({ "pgrep", "-f", "agent-done.Fix it" }).stdout:match("%d+")) }).stdout
print(args:find("Fix it; $(touch pwned)", 1, true) ~= nil, args:find("and 'more' \\n of `it`", 1, true) ~= nil)
print("none", select(2, swarm.agent.pr(s)))
commit(wt, "a.txt", "1") commit(wt, "b.txt", "2")
local pr = assert(swarm.agent.pr(s))
print(pr.url, pr.base, pr.updated, swarm.session(s.id).meta["agent.pr"])
commit(wt, "c.txt", "3")
pr = assert(swarm.agent.pr(s))
print(pr.url, pr.updated, (swarm.exec("git log --format=%s swarm/fix | head -1", { cwd = repo .. "/../remote.git" }).stdout:gsub("\n", "")))
"#),
    );
    let mut cmd = env.swarmctl(&["do", &script]);
    cmd.env("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()));
    assert_eq!(
        Run(cmd.output().unwrap()).ok().out(),
        "true\ttrue\nnone\tnothing to open a pull request for\nhttps://example.com/o/r/pull/7\tmain\tfalse\thttps://example.com/o/r/pull/7\nhttps://example.com/o/r/pull/7\ttrue\tadd c.txt\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("gh.log")).unwrap(),
        "<pr><create><--head><swarm/fix><--base><main><--title><Fix it; $(touch pwned)><--body><- add a.txt\n- add b.txt>"
    );
}

#[test]
fn several_agents_on_one_task_and_the_best_is_kept() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let (a, b) = (finished_agent(&env, "done"), finished_agent(&env, "working"));
    let script = env.script(
        "race.lua",
        &(agent_helpers(&repo, &a)
            + &format!(
                r#"
local all = swarm.agent.race{{ agents = {{ "{a}", "{b}", "{a}" }}, cwd = repo, name = "x", prompt = "do it" }}
local names = {{}}
for i, s in ipairs(all) do names[i] = s.name assert(swarm.agent.wait{{ session = s.id, state = {{ "done", "working" }}, timeout = 15 }}) end
print(table.concat(names, " "), #swarm.agent.rivals(all[1]))
commit(all[1].meta["agent.worktree"], "same.txt", "a")
commit(all[2].meta["agent.worktree"], "same.txt", "b")
local other, wt = start("other")
commit(wt, "same.txt", "o")
-- Only agents on another task are in each other's way.
for id, l in pairs(swarm.agent.overlaps()) do if id == other.id then table.sort(l, function(x, y) return x.name < y.name end) print(#l, l[1].name, l[1].files[1]) end end
print(#swarm.agent.overlaps()[all[1].id])
local done = assert(swarm.agent.keep(all[1]))
table.sort(done.discarded)
print(done.into, table.concat(done.discarded, " "), #swarm.sessions(), swarm.exec({{ "cat", "same.txt" }}, {{ cwd = repo }}).stdout)
"#
            )),
    );
    assert_eq!(env.run(&["do", &script]).ok().out(), "x-agent-done x-agent-working x-agent-done-2\t2\n2\tx-agent-done\tsame.txt\n1\nmain\tx-agent-done-2 x-agent-working\t1\ta\n\n");
}

#[test]
fn queued_tasks_start_as_agents_finish() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let (busy, done) = (finished_agent(&env, "working"), finished_agent(&env, "done"));
    std::fs::write(env.dir.path().join("config/swarm/init.lua"), "swarm.set('agents.limit', 2)\n").or_else(|_| {
        std::fs::create_dir_all(env.dir.path().join("config/swarm"))?;
        std::fs::write(env.dir.path().join("config/swarm/init.lua"), "swarm.set('agents.limit', 2)\n")
    }).unwrap();
    let run = |args: &[&str]| {
        let mut cmd = env.swarmctl(args);
        cmd.current_dir(&repo);
        Run(cmd.output().unwrap())
    };
    assert!(run(&["agent", "--queue", "-a", &busy, "first thing"]).ok().out().starts_with("queued as task 1 "));
    let tasks = env.dir.path().join("tasks.txt").display().to_string();
    std::fs::write(&tasks, "# a comment\nsecond thing\n\n  third thing  \n").unwrap();
    assert_eq!(run(&["queue", "add", &tasks, "-a", &busy]).ok().out(), "queued 2 tasks\n");
    assert_eq!(run(&["--json", "queue"]).ok().json().as_array().unwrap().iter().map(|t| t["prompt"].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["first thing", "second thing", "third thing"]);
    // Paused, none starts, and adding one says why.
    run(&["queue", "pause"]).ok();
    assert!(run(&["queue"]).ok().out().starts_with("the queue is paused"));
    assert!(run(&["queue", "run"]).err().contains("the queue is paused"));
    assert_eq!(env.run(&["do", "-e", "print(swarm.agent.run_queue(), #swarm.agent.queued(), swarm.agent.queue_paused())"]).ok().out(), "0\t3\ttrue\n");
    run(&["queue", "resume"]).ok();
    assert!(!run(&["queue"]).ok().out().contains("paused"));
    // Two start; the third waits for one of them.
    let script = env.script(
        "queue.lua",
        r#"
print(swarm.agent.run_queue(), #swarm.agent.queued())
for _ = 1, 100 do local n = 0 for _, a in ipairs(swarm.agent.list()) do if a.state == "working" then n = n + 1 end end if n == 2 then break end swarm.sleep(0.1) end
print(swarm.agent.run_queue(), #swarm.agent.queued())
swarm.agent.discard("first-thing")
print(swarm.agent.run_queue(), #swarm.agent.queued(), swarm.session("third-thing") ~= nil)
"#,
    );
    assert_eq!(env.run(&["do", "--all", &script]).ok().out(), "2\t1\n0\t1\n1\t0\ttrue\n");
    // One that can't start says why and stays; its number isn't used again.
    assert!(run(&["agent", "--queue", "-a", &done, "-n", "third-thing", "again"]).ok().out().contains("task 4"));
    assert!(run(&["queue", "start", "4"]).err().contains("exists already"));
    assert!(run(&["queue"]).ok().out().contains("(not started: the branch swarm/third-thing exists already"));
    run(&["queue", "rm", "4"]).ok();
    assert!(run(&["queue", "rm", "4"]).err().contains("no task 4"));
    // Started by the user, paused or not.
    run(&["queue", "pause"]).ok();
    assert!(run(&["agent", "--queue", "-a", &done, "more"]).ok().out().starts_with("queued as task 5 (the queue is paused"));
    run(&["queue", "start", "5"]).ok();
    assert!(run(&["queue"]).ok().out().starts_with("no tasks waiting"));
    assert!(run(&["queue"]).ok().out().contains("the queue is paused"));
}

#[test]
fn the_board_checks_replies_and_says_what_failed() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    // It reads what it's told, as an agent does, and is done again after each line.
    let agent = env.dir.path().join("reader");
    std::fs::write(&agent, "#!/bin/sh\nsay() { printf '\\033]7501;state=%s:app=codex\\033\\\\' $1 > /dev/tty; }\nsay done\nwhile read l; do echo \"got: $l\"; say done; done\n").unwrap();
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let script = env.script(
        "start.lua",
        &(agent_helpers(&repo, agent.to_str().unwrap()) + "local s, wt = start('fix', { check = 'echo boom; exit 1' }) commit(wt, 'a.txt', 'x')"),
    );
    env.run(&["do", &script]).ok();
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let mut board = env.spawn(&["board"], &[]);
    let mut shown = |ids: &str| {
        rt.block_on(async {
            loop {
                let m = tokio::time::timeout(Duration::from_secs(20), msgs.recv()).await.unwrap_or_else(|_| panic!("no panel with {ids}")).unwrap();
                let a: Value = serde_json::from_str(&m.args).unwrap();
                let buttons: Vec<&str> = a["items"][0]["buttons"].as_array().map(|b| b.iter().map(|b| b["id"].as_str().unwrap()).collect()).unwrap_or_default();
                if m.name == "panel.set" && buttons.join(" ") == ids {
                    return a["items"][0].clone();
                }
            }
        })
    };
    let item = shown("failures review merge discard reply");
    assert_eq!(item["detail"], "done · 1 commit, 1 file +1 −0 · check failed (exit 1)");
    assert_eq!(item["buttons"][4]["input"], "Message to fix");
    let click = |button: &str, text: Option<&str>| {
        let args = serde_json::json!({ "panel": "agents", "item": item["id"], "button": button, "input": text }).to_string();
        let msg = swarm_proto::AppMsg { kind: swarm_proto::AppMsgKind::Event, name: "panel".into(), session: None, app: None, args };
        rt.block_on(app.send_app(msg)).unwrap();
    };
    click("reply", Some("use $(touch pwned)\u{1b}[31m; tabs"));
    env.run(&["do", "--all", "-e", "assert(swarm.wait_for{ session = 'fix', text = 'got: use $(touch pwned)[31m; tabs', timeout = 10 })"]).ok();
    click("failures", None);
    env.run(&["do", "--all", "-e", "assert(swarm.wait_for{ session = 'fix', text = 'boom', timeout = 10 })"]).ok();
    click("merge", None);
    let asked = shown("merge! cancel");
    assert!(asked["detail"].as_str().unwrap().ends_with("Its check didn't pass."), "{asked}");
    click("merge!", None);
    let start = Instant::now();
    while !repo.join("a.txt").exists() {
        assert!(start.elapsed() < Duration::from_secs(10), "not merged");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = board.kill();
    let _ = board.wait();
}

#[test]
fn the_board_pauses_the_queue() {
    let env = Env::new();
    let repo = git_repo(&env, "repo");
    let busy = finished_agent(&env, "working");
    let rt = runtime();
    let app = env.client(&rt);
    let mut msgs = rt.block_on(app.subscribe_app(true, false)).unwrap();
    let mut board = env.spawn(&["board"], &[]);
    // The button of the row "queue", once it's the one called `id`, and how many tasks are below it.
    let mut shown = |id: &str, tasks: usize| {
        rt.block_on(async {
            loop {
                let m = tokio::time::timeout(Duration::from_secs(20), msgs.recv()).await.unwrap_or_else(|_| panic!("no {id} with {tasks} tasks")).unwrap();
                let a: Value = serde_json::from_str(&m.args).unwrap();
                let items = a["items"].as_array().cloned().unwrap_or_default();
                let waiting = items.iter().filter(|i| i["id"].as_str().is_some_and(|i| i.starts_with("queued-"))).count();
                match items.iter().find(|i| i["id"] == "queue" && i["buttons"][0]["id"] == id) {
                    Some(q) if waiting == tasks => return q["detail"].as_str().unwrap().to_string(),
                    _ => {}
                }
            }
        })
    };
    let click = |item: &str, button: &str| {
        let args = serde_json::json!({ "panel": "agents", "item": item, "button": button }).to_string();
        let msg = swarm_proto::AppMsg { kind: swarm_proto::AppMsgKind::Event, name: "panel".into(), session: None, app: None, args };
        rt.block_on(app.send_app(msg)).unwrap();
    };
    let add = |task: &str| {
        let mut cmd = env.swarmctl(&["agent", "--queue", "-a", &busy, task]);
        Run(cmd.current_dir(&repo).output().unwrap()).ok();
    };
    let started = |name: &str| env.run(&["do", "--all", "-e", &format!("print(swarm.session('{name}') ~= nil)")]).ok().out() == "true\n";
    // Before there's anything in it.
    assert_eq!(shown("pause", 0), "no tasks waiting");
    click("queue", "pause");
    assert_eq!(shown("resume", 0), "paused · no tasks waiting");
    add("first thing");
    add("second thing");
    assert_eq!(shown("resume", 2), "paused · 2 tasks waiting");
    // Longer than the board takes to look for tasks to start.
    std::thread::sleep(Duration::from_secs(4));
    assert!(!started("first-thing"));
    click("queued-2", "start");
    assert_eq!(shown("resume", 1), "paused · 1 task waiting");
    assert!(started("second-thing") && !started("first-thing"));
    click("queue", "resume");
    shown("pause", 0);
    assert!(started("first-thing"));
    let _ = board.kill();
    let _ = board.wait();
}
