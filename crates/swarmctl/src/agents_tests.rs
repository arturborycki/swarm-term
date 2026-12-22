use std::path::Path;

use serde_json::json;

use super::*;

fn temp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swarmctl-agents-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn paths(home: &Path) -> Paths {
    Paths { claude_dir: home.join(".claude"), codex_dir: home.join(".codex"), opencode_dir: home.join(".config/opencode"), pi_dir: home.join(".pi/agent") }
}

const EXE: &str = "/Applications/Swarm.app/Contents/MacOS/swarmctl";

#[test]
fn claude_events_become_reports() {
    let report = |event: serde_json::Value| claude_report(&event);
    assert_eq!(report(json!({"hook_event_name": "UserPromptSubmit"})).unwrap().state, "working");
    assert_eq!(report(json!({"hook_event_name": "PostToolUse"})).unwrap().state, "working");
    let blocked = report(json!({"hook_event_name": "Notification", "message": "Claude needs your permission to use Bash"})).unwrap();
    assert_eq!((blocked.state, blocked.kind), ("blocked", Some("permission")));
    assert_eq!(blocked.msg.as_deref(), Some("Claude needs your permission to use Bash"));
    assert_eq!(report(json!({"hook_event_name": "Notification", "message": "Claude is waiting for your input"})), None);
    assert_eq!(report(json!({"hook_event_name": "Stop"})).unwrap().state, "done");
    assert_eq!(report(json!({"hook_event_name": "SessionEnd"})).unwrap().state, "clear");
    assert_eq!(report(json!({"hook_event_name": "PreCompact"})), None);
    assert_eq!(report(json!({})), None);
}

#[test]
fn codex_turn_complete_is_done_with_its_first_line() {
    let event = json!({"type": "agent-turn-complete", "last-assistant-message": "\nAll tests pass.\nDetails…"});
    let report = codex_report(&event).unwrap();
    assert_eq!((report.state, report.app, report.msg.as_deref()), ("done", "codex", Some("All tests pass.")));
    assert_eq!(codex_report(&json!({"type": "other"})), None);
}

#[test]
fn sequence_encodes_the_message() {
    let report = Report { state: "blocked", kind: Some("permission"), app: "claude-code", msg: Some("Run ls?\n".into()) };
    assert_eq!(report.sequence(), "\x1b]7501;state=blocked:kind=permission:app=claude-code:msg=UnVuIGxzPw==\x1b\\");
    let done = Report { state: "done", kind: None, app: "codex", msg: None };
    assert_eq!(done.sequence(), "\x1b]7501;state=done:app=codex\x1b\\");
    assert_eq!(base64(b"ab"), "YWI=");
    assert_eq!(base64(b"abc"), "YWJj");
}

#[test]
fn claude_install_keeps_settings_and_order_and_is_idempotent() {
    let home = temp_home("claude");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let original = "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"say done\"\n          }\n        ]\n      }\n    ]\n  },\n  \"env\": {}\n}\n";
    let file = home.join(".claude/settings.json");
    std::fs::write(&file, original).unwrap();
    let p = paths(&home);

    install(&p, Path::new(EXE)).unwrap();
    install(&p, Path::new(EXE)).unwrap();
    let settings: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let keys: Vec<&String> = settings.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["model", "hooks", "env"]);
    let stop = settings["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop.len(), 2, "the user's hook stays and ours is added once");
    assert_eq!(stop[0]["hooks"][0]["command"], "say done");
    assert_eq!(stop[1]["hooks"][0]["command"], format!("{EXE} agent-hook claude"));
    assert_eq!(settings["hooks"]["PostToolUse"][0]["matcher"], "*");
    assert!(std::fs::read_to_string(home.join(".claude/settings.json.swarm-backup")).unwrap().contains("swarmctl"));
    assert_eq!(status(&p).unwrap()[0].1, "reports to Swarm");

    uninstall(&p).unwrap();
    let back: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(back, serde_json::from_str::<Value>(original).unwrap());
    assert_eq!(status(&p).unwrap()[0].1, "doesn't report to Swarm yet");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn claude_hooks_are_removed_with_empty_hooks_object() {
    let home = temp_home("claude-empty");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let p = paths(&home);
    install(&p, Path::new(EXE)).unwrap();
    uninstall(&p).unwrap();
    let back: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(back, json!({}));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn codex_notify_is_added_once_and_never_replaces_another() {
    let home = temp_home("codex");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let file = home.join(".codex/config.toml");
    std::fs::write(&file, "model = \"o3\"\n\n[tui]\nnotifications = true\n").unwrap();
    let p = paths(&home);
    install(&p, Path::new(EXE)).unwrap();
    install(&p, Path::new(EXE)).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        format!("notify = [\"{EXE}\", \"agent-hook\", \"codex\"]\nmodel = \"o3\"\n\n[tui]\nnotifications = true\n")
    );
    uninstall(&p).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "model = \"o3\"\n\n[tui]\nnotifications = true\n");

    std::fs::write(&file, "notify = [\"terminal-notifier\"]\n").unwrap();
    let outcome = install(&p, Path::new(EXE)).unwrap();
    assert!(outcome[1].1.contains("not changed"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "notify = [\"terminal-notifier\"]\n");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn agents_not_installed_are_skipped() {
    let home = temp_home("none");
    let outcome = install(&paths(&home), Path::new(EXE)).unwrap();
    let skipped = |agent| (agent, "not installed, skipped".to_string());
    assert_eq!(outcome, [skipped("Claude Code"), skipped("Codex"), skipped("OpenCode"), skipped("Pi")]);
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn shell_join_quotes_paths_with_spaces() {
    assert_eq!(shell_join(&["/a b/swarmctl".into(), "agent-hook".into()]), "'/a b/swarmctl' agent-hook");
}

#[test]
fn install_keeps_the_mode_and_the_symlink() {
    use std::os::unix::fs::PermissionsExt;
    let home = temp_home("mode");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join("dotfiles")).unwrap();
    let real = home.join("dotfiles/settings.json");
    std::fs::write(&real, "{}\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = home.join(".claude/settings.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    install(&paths(&home), Path::new(EXE)).unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
    assert!(std::fs::read_to_string(&real).unwrap().contains("agent-hook"), "the file it points to is updated");
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn events_say_which_conversation_to_resume() {
    let e = serde_json::json!({"hook_event_name": "UserPromptSubmit", "session_id": "abc", "cwd": "/w"});
    assert_eq!(resume_info("claude", &e), Some(("abc".into(), Some("/w".into()), false)));
    let e = serde_json::json!({"hook_event_name": "SessionEnd", "session_id": "abc"});
    assert_eq!(resume_info("claude", &e).map(|r| r.2), Some(true));
    let e = serde_json::json!({"type": "agent-turn-complete", "thread-id": "t1"});
    assert_eq!(resume_info("codex", &e).map(|r| r.0), Some("t1".into()));
    assert_eq!(resume_info("codex", &serde_json::json!({"type": "agent-turn-complete"})), None);
}

#[test]
fn kernel_argument_lists_keep_each_argument_whole() {
    // argc, the executable's path, padding, then the arguments, then the environment.
    let mut buf = 3i32.to_ne_bytes().to_vec();
    buf.extend_from_slice(b"/usr/local/bin/claude\0\0\0\0");
    buf.extend_from_slice(b"claude\0--append-system-prompt\0be brief\0HOME=/h\0");
    assert_eq!(parse_procargs2(&buf).unwrap(), ["claude", "--append-system-prompt", "be brief"]);
    let mut empty = 2i32.to_ne_bytes().to_vec();
    empty.extend_from_slice(b"/bin/x\0x\0\0");
    assert_eq!(parse_procargs2(&empty).unwrap(), ["x", ""], "an empty argument stays");
    assert_eq!(parse_procargs2(&[1, 0]), None);
    assert_eq!(parse_procargs2(&0i32.to_ne_bytes()), None);
}

#[test]
fn opencode_events_become_reports() {
    let report = |event: serde_json::Value| opencode_report(&event).map(|r| (r.state, r.kind, r.msg));
    assert_eq!(report(json!({"event": "working"})), Some(("working", None, None)));
    let waiting = json!({"event": "waiting", "kind": "permission", "message": "bash: npm test"});
    assert_eq!(report(waiting), Some(("blocked", Some("permission"), Some("bash: npm test".into()))));
    assert_eq!(report(json!({"event": "waiting", "kind": "question"})), Some(("blocked", Some("question"), None)));
    assert_eq!(report(json!({"event": "done", "reply": "\nFixed.\nDetails"})), Some(("done", None, Some("Fixed.".into()))));
    assert_eq!(report(json!({"event": "exit"})), Some(("clear", None, None)));
    assert_eq!(report(json!({"event": "other"})), None);
}

#[test]
fn an_agent_that_reports_itself_is_left_to_it() {
    let record = |id: &str, app: &str, state, msg: Option<&str>| swarm_proto::StatusRecord {
        id: id.into(),
        state,
        kind: None,
        progress: None,
        app: Some(app.into()),
        title: None,
        msg: msg.map(str::to_string),
        updated_ms: 1,
    };
    let itself = |app: &str, records| reports_itself(app, &ProgramStatus { records, ..Default::default() });
    use StatusState::*;
    assert!(itself("codex", vec![record("", "codex", Working, None)]));
    assert!(itself("codex", vec![record("", "codex", Done, None)]));
    assert!(!itself("codex", vec![record("", "codex", Done, Some("All tests pass."))]), "this hook's own report");
    assert!(!itself("codex", vec![record("", "make", Working, None)]));
    assert!(!itself("codex", vec![]));
    assert!(!itself("opencode", vec![record("", "opencode", Working, None)]), "the plugin's own report");
    assert!(itself("opencode", vec![record("", "opencode", Idle, None)]));
    assert!(itself("opencode", vec![record("", "opencode", Working, None), record("ses_1", "opencode", Working, None)]));
}

#[test]
fn codex_events_from_its_server_and_its_helpers_are_told_apart() {
    let argv = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
    assert!(is_codex_server(&argv("/h/.codex/packages/app-server-daemon/releases/0.179.0/bin/codex app-server --listen unix:// --managed-daemon")));
    assert!(!is_codex_server(&argv("codex --model o3")));
    assert!(!is_codex_server(&argv("swarmctl agent-hook codex app-server")));

    assert!(is_helper_rollout(r#"{"type":"session_meta","payload":{"id":"x","source":{"subagent":{"thread_spawn":{}}}}}"#));
    assert!(!is_helper_rollout(r#"{"type":"session_meta","payload":{"id":"x","source":"cli"}}"#));
    assert!(!is_helper_rollout("not JSON"));
}

#[test]
fn a_session_says_which_codex_conversation_it_has() {
    let info = |argv: &[&str]| {
        let record = swarm_proto::ResumeRecord { argv: argv.iter().map(|a| a.to_string()).collect(), cwd: None, needs_cwd: false };
        SessionInfo { ui: [(swarm_proto::META_RESUME.to_string(), record.encode().unwrap())].into(), ..session_info() }
    };
    assert_eq!(codex_conversation(&info(&["/opt/homebrew/bin/codex", "resume", "t1", "--no-daemon"])).as_deref(), Some("t1"));
    assert_eq!(codex_conversation(&info(&["pi", "--session", "t1"])), None);
    assert_eq!(codex_conversation(&session_info()), None);
}

#[test]
fn add_ons_are_added_kept_up_to_date_and_removed() {
    let home = temp_home("addons");
    let p = paths(&home);
    for dir in [&p.opencode_dir, &p.pi_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let files = [p.opencode_dir.join("plugins/swarm.js"), p.pi_dir.join("extensions/swarm.ts")];
    assert_eq!(status(&p).unwrap()[2].1, "doesn't report to Swarm yet");
    install(&p, Path::new("/old/swarmctl")).unwrap();
    install(&p, Path::new("/a \"b\"/swarmctl")).unwrap();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        assert!(text.contains(r#"const SWARMCTL = "/a \"b\"/swarmctl""#), "{text}");
        assert!(!text.contains("@SWARMCTL@") && !text.contains("/old/"));
    }
    assert!(status(&p).unwrap()[2..].iter().all(|(_, s)| s == "reports to Swarm"));
    uninstall(&p).unwrap();
    assert!(files.iter().all(|f| !f.exists()));

    // A file of the user's own that has the name stays as it is.
    std::fs::write(&files[0], "export const Mine = 1").unwrap();
    assert!(install(&p, Path::new(EXE)).unwrap()[2].1.contains("not changed"));
    assert_eq!(uninstall(&p).unwrap()[2].1, "nothing to remove");
    assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), "export const Mine = 1");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn opencode_is_prepared_only_when_it_has_the_plugin_and_not_the_packages() {
    let home = temp_home("prepare");
    let p = paths(&home);
    assert!(!prepare_opencode(&p), "OpenCode isn't there");
    std::fs::create_dir_all(p.opencode_dir.join("plugins")).unwrap();
    std::fs::write(p.opencode_dir.join("plugins/swarm.js"), "export const Mine = 1").unwrap();
    assert!(!prepare_opencode(&p), "the plugin isn't Swarm's");

    std::fs::create_dir_all(p.opencode_dir.join("node_modules/@opencode-ai/plugin")).unwrap();
    assert!(!has_plugin_packages(&p.opencode_dir), "an install that didn't finish");
    std::fs::write(p.opencode_dir.join("package-lock.json"), "{}").unwrap();
    assert!(has_plugin_packages(&p.opencode_dir));
    std::fs::remove_file(p.opencode_dir.join("plugins/swarm.js")).unwrap();
    install(&p, Path::new(EXE)).unwrap();
    assert!(!prepare_opencode(&p), "everything is there");
    let _ = std::fs::remove_dir_all(&home);
}

fn session_info() -> SessionInfo {
    SessionInfo {
        id: "s1".into(),
        name: None,
        title: String::new(),
        cwd: None,
        command: vec!["/bin/zsh".into()],
        pid: 1,
        foreground: None,
        state: swarm_proto::SessionState::Running,
        created_ms: 0,
        last_output_ms: 0,
        last_input_ms: 0,
        size: serde_json::from_value(json!({"cols": 80, "rows": 24, "xpixel": 0, "ypixel": 0})).unwrap(),
        clients: vec![],
        ui: Default::default(),
        buffer_start: 0,
        buffer_end: 0,
        alt_screen: false,
    }
}
