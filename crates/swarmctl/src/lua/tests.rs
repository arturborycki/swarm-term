use super::config::Level;
use super::*;

fn load(files: &[(&str, &str)]) -> (Runtime, Config) {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    let path = dir.path().join("init.lua");
    let rt = Runtime::new(None, None, None).unwrap();
    let rt_ = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let cfg = rt_.block_on(rt.load_config(&path));
    // Keep the files until loaded.
    drop(dir);
    (rt, cfg)
}

fn errors(c: &Config) -> Vec<String> {
    c.diagnostics.iter().filter(|d| d.level == Level::Error).map(|d| d.to_string()).collect()
}

#[test]
fn a_bad_call_is_skipped_and_the_rest_loads() {
    let (_, c) = load(&[(
        "init.lua",
        r#"swarm.bind("cmd+d", "pane.split", { direction = "right" })
swarm.bind({ "cmd+k" }, "pane.split")
swarm.bind("ctrl+b>c", "window.new")
"#,
    )]);
    assert_eq!(c.bindings.len(), 2);
    assert_eq!(errors(&c), vec!["error init.lua:2: swarm.bind: expected a string, got table"]);
    assert_eq!(c.bindings[0].args, serde_json::json!({ "direction": "right" }));
}

#[test]
fn a_syntax_error_fails_the_whole_load() {
    let (_, c) = load(&[("init.lua", "swarm.bind(\"cmd+d\", \"pane.zoom\")\nthis is not lua\n")]);
    assert!(c.bindings.is_empty());
    assert_eq!(errors(&c).len(), 1);
    assert!(errors(&c)[0].contains("init.lua:2"), "{:?}", errors(&c));
}

#[test]
fn require_loads_files_beside_it() {
    let (_, c) = load(&[
        ("init.lua", "require(\"keys\")\n"),
        ("keys.lua", "swarm.bind(\"cmd+d\", \"pane.split\")\nswarm.bind(\"cmd+\", \"pane.zoom\")\n"),
    ]);
    assert_eq!(c.bindings.len(), 1);
    assert!(errors(&c)[0].starts_with("error keys.lua:2:"), "{:?}", errors(&c));
}

#[test]
fn modes_actions_and_settings() {
    let (rt, c) = load(&[(
        "init.lua",
        r#"
swarm.mode("resize", { exclusive = true })
swarm.bind("cmd+r", "client.mode.enter", { name = "resize" })
swarm.bind("resize/left", "pane.resize", { direction = "left" })
swarm.action{
  name = "dev_layout",
  title = "Open Dev Layout",
  args = { file = "string", ratio = "number?" },
  run = function(ctx, args) return { file = args.file, origin = ctx.origin } end,
}
swarm.bind("shift+cmd+n", "dev_layout", { file = "a.log" })
swarm.bind("ctrl+x>ctrl+s", function(ctx, ev) return true end)
swarm.set("keys.prefix", "ctrl-b")
swarm.set("someday.maybe", 1)
"#,
    )]);
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert!(c.modes["resize"].exclusive);
    assert_eq!(c.bindings.len(), 4);
    assert_eq!(c.actions.values().filter(|a| !a.hidden).count(), 1);
    assert_eq!(c.bindings[3].action, "_key_1");
    assert_eq!(c.settings["keys.prefix"], serde_json::json!("ctrl-b"));
    assert_eq!(c.diagnostics.len(), 1, "the unknown setting is a warning");
    let r = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(rt.run_action("dev_layout", serde_json::json!({ "file": "x" }), "api"))
        .unwrap();
    assert_eq!(r, Some(serde_json::json!({ "file": "x", "origin": "api" })));
}

#[test]
fn session_calls_wait_for_an_action() {
    // Skipped with a warning at its line; the rest of the file still loads.
    let (_, c) = load(&[(
        "init.lua",
        "swarm.bind(\"cmd+t\", \"tab.new\")\nlocal s, why = swarm.sessions()\nassert(s == nil and why)\nswarm.bind(\"cmd+d\", \"pane.split\")\n",
    )]);
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert_eq!(c.bindings.len(), 2);
    let w: Vec<String> = c.diagnostics.iter().map(|d| d.to_string()).collect();
    assert_eq!(w, vec!["warning init.lua:2: swarm.sessions isn't available while init.lua loads; call it from an action, or run it in a script"]);
}

#[test]
fn bad_actions_are_reported() {
    let (_, c) = load(&[(
        "init.lua",
        r#"
swarm.action{ name = "pane.mine", title = "x", run = function() end }
swarm.action{ name = "ok", title = "x" }
swarm.action{ name = "ok2", title = "x", run = function() end, args = { a = "strng" } }
swarm.action{ name = "ok3", title = "x", run = function() end, colour = "red" }
swarm.bind("resize/left", function() end)
"#,
    )]);
    let e = errors(&c);
    assert_eq!(e.len(), 5, "{e:?}");
    assert!(c.actions.is_empty());
}

#[test]
fn a_missing_file_is_fine() {
    let (_, c) = load(&[]);
    assert!(!c.exists);
    assert!(c.diagnostics.is_empty());
}

#[test]
fn a_table_that_calls_back_into_swarm_while_read_is_fine() {
    // Reading `name` runs swarm.bind: the state mustn't be borrowed while the table is read.
    let (_, c) = load(&[(
        "init.lua",
        r#"
local def = setmetatable({ title = "T", run = function() end }, {
  __index = function(_, k)
    if k == "name" then swarm.bind("cmd+1", "pane.split") return "tricky" end
  end,
})
swarm.action(def)
swarm.mode("m", setmetatable({}, { __index = function() swarm.bind("cmd+2", "pane.split") return true end }))
swarm.unbind(setmetatable({}, { __index = function() swarm.bind("cmd+3", "pane.split") return "m" end }))
"#,
    )]);
    assert!(errors(&c).is_empty(), "{:?}", errors(&c));
    assert!(c.actions.contains_key("tricky"));
    assert_eq!(c.bindings.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(), ["cmd+1", "cmd+2", "cmd+3"]);
}
