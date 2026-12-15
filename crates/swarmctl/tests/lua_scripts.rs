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
        let dir = tempfile::Builder::new().prefix("swl").tempdir_in("/tmp").unwrap();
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
        let mut child = self.swarmctl(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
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
local s = swarm.new{ name = "work", command = { "/bin/sh" }, open = false, meta = { project = "rex" } }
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
assert(meta.project == "rex" and meta.stage == "two" and meta.count == "3", "meta")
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
    // swarm.new raised a Lua error: that stops the file, and nothing from it is kept.
    assert!(has("isn't available while init.lua loads"), "{diags:#?}");
    assert_eq!(j["bindings"], serde_json::json!([]));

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

    let script = env.script("bind.lua", "swarm.bind(\"cmd+d\", \"pane.split\")\n");
    let r = env.run(&["do", &script]);
    assert_eq!(r.code(), 1, "{r:?}");
    assert!(r.err().contains("swarm.bind works only in init.lua"), "{r:?}");

    let script = env.script("send.lua", "swarm.send('hi')\n");
    let r = env.run(&["do", &script]);
    assert_eq!(r.code(), 1, "{r:?}");
    assert!(r.err().contains("swarm.send: no session"), "{r:?}");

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
