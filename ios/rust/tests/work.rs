//! Agents, their work, files, ports and the host page, against this repository's own `swarmd`
//! behind the test server. Needs `cargo build` in the repository's root first, and git.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Host, Takes, USER};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use swarm_mobile::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Key(SigningKey);

impl KeySigner for Key {
    fn sign(&self, data: Vec<u8>) -> Result<Vec<u8>, SignError> {
        let sig: Signature = self.0.sign(&data);
        Ok(sig.to_bytes().to_vec())
    }
}

struct Quiet;

impl ConnectionListener for Quiet {
    fn on_change(&self) {}
    fn on_closed(&self) {}
}

struct Running {
    home: PathBuf,
    conn: Arc<Connection>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // The daemon and its sessions: only those of this test's own folder.
        let ctl = built("swarmctl");
        let run = |args: &[&str]| {
            let mut c = Command::new(&ctl);
            c.args(args).env("SWARM_RUNTIME_DIR", self.home.join("run")).env("SWARM_STATE_DIR", self.home.join("state"));
            c.env("SWARM_CONFIG", self.home.join("init.lua")).output().unwrap()
        };
        let list: serde_json::Value = serde_json::from_slice(&run(&["--json", "ls"]).stdout).unwrap_or_default();
        for s in list.as_array().into_iter().flatten() {
            run(&["rm", s["id"].as_str().unwrap()]);
        }
        run(&["daemon", "stop"]);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn built(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug").join(name);
    path.canonicalize().unwrap_or_else(|_| panic!("{name} isn't built: run cargo build in the repository's root"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

impl Running {
    /// `lua`: the host has a `swarmctl` with Lua, as Macs do.
    async fn new(lua: bool) -> Running {
        let id: String = common::random()[..4].iter().map(|b| format!("{b:02x}")).collect();
        // Short: the daemon's sockets are under it, and their paths have a limit.
        let home = Path::new("/tmp").join(format!("swm-{id}"));
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let home = home.canonicalize().unwrap();
        let bin = home.join(".local/share/swarm/bin");
        std::fs::create_dir_all(&bin).unwrap();
        for b in ["swarmd", "swarm-shim"].into_iter().chain(lua.then_some("swarmctl")) {
            std::os::unix::fs::symlink(built(b), bin.join(b)).unwrap();
        }
        let key = SigningKey::from_slice(&common::random()).unwrap();
        let x963 = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
        std::fs::write(home.join(".ssh/authorized_keys"), authorized_key(x963.clone(), String::new()).unwrap()).unwrap();
        let port = Host { home: home.clone(), password: String::new(), takes: Takes::KeysOnly }.serve(0).await;
        let mut target = Target { host: "127.0.0.1".into(), port, user: USER.into(), trusted_host_key: None };
        let key = Arc::new(Key(key));
        let Err(ConnectError::UnknownHostKey { host_key, .. }) = connect(target.clone(), x963.clone(), key.clone(), Arc::new(Quiet)).await else {
            panic!("trusted already")
        };
        target.trusted_host_key = Some(host_key);
        let conn = connect(target, x963, key, Arc::new(Quiet)).await.unwrap();
        Running { home, conn }
    }

    fn repo(&self, name: &str) -> PathBuf {
        let dir = self.home.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "first"]);
        dir
    }

    async fn start(&self, repo: &Path, task: &str) -> Session {
        let new = NewAgent { folder: repo.display().to_string(), agent: "no-such-agent".into(), task: task.into(), name: None, worktree: true };
        let id = self.conn.start_agent(new).await.unwrap();
        self.session(&id).await
    }

    async fn session(&self, id: &str) -> Session {
        self.conn.sessions().await.unwrap().into_iter().find(|s| s.id == id).expect("the session")
    }

    async fn until(&self, id: &str, what: &str, test: impl Fn(&Session, &Look) -> bool) -> Look {
        let start = Instant::now();
        loop {
            let (s, look) = (self.session(id).await, self.conn.look(id.into()).await.unwrap());
            if test(&s, &look) {
                return look;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no {what}: {s:?} {look:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn why<T: std::fmt::Debug>(r: Result<T, SwarmError>) -> String {
    r.expect_err("it should be refused").to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agents_work_from_start_to_merge() {
    for lua in [false, true] {
        let t = Running::new(lua).await;
        let repo = t.repo("my repo");
        if lua {
            // The user's own settings count where the host knows them.
            std::fs::write(t.home.join("init.lua"), "swarm.agent.worktrees{ copy = { '.env' } }\n").unwrap();
            std::fs::write(repo.join(".git/info/exclude"), ".env\n").unwrap();
            std::fs::write(repo.join(".env"), "x").unwrap();
        }
        let s = t.start(&repo, "Fix the lexer's\nsecond line").await;
        let a = s.agent.clone().expect("an agent");
        assert_eq!((a.name.as_str(), a.branch.as_deref(), a.base.as_deref()), ("no-such-agent", Some("swarm/fix-lexer-s-second"), Some("main")));
        assert_eq!((s.name.as_str(), s.group.as_deref()), ("fix-lexer-s-second", Some("agents")));
        assert_eq!(a.task.as_deref(), Some("Fix the lexer's␊second line"));
        let tree = PathBuf::from(a.worktree.unwrap());
        assert_eq!(tree, t.home.join("my repo-fix-lexer-s-second"));
        assert_eq!(tree.join(".env").exists(), lua);
        t.until(&s.id, "the typed command", |_, l| l.rows.iter().any(|r| r.contains("no-such-agent"))).await;

        let none = t.conn.changes(s.id.clone()).await.unwrap();
        assert!(none.can_finish && none.files == 0 && none.commits == 0, "{none:?}");
        assert_eq!(why(t.conn.merge(s.id.clone(), none.head.clone()).await), "nothing to merge");

        std::fs::write(tree.join("a.txt"), "one\n2\n").unwrap();
        std::fs::write(tree.join("new file.txt"), "n\n").unwrap();
        let c = t.conn.changes(s.id.clone()).await.unwrap();
        assert_eq!((c.files, c.uncommitted, c.added, c.removed, c.commits), (2, 2, 1, 1, 0));
        assert_eq!((c.base.as_deref(), c.branch.as_str()), (Some("main"), "swarm/fix-lexer-s-second"));
        let d = t.conn.diff(s.id.clone()).await.unwrap();
        let names: Vec<_> = d.files.iter().map(|f| (f.path.as_str(), f.change, f.added, f.removed)).collect();
        assert_eq!(names, [("a.txt", FileChange::Modified, 1, 1), ("new file.txt", FileChange::Added, 1, 0)]);
        let refused = why(t.conn.merge(s.id.clone(), c.head).await);
        assert!(refused.contains("2 file(s) not committed"), "{refused}");

        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "work"]);
        let seen = t.conn.changes(s.id.clone()).await.unwrap();
        // The agent goes on after the user looked.
        std::fs::write(tree.join("late.txt"), "late").unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "late"]);
        assert!(why(t.conn.merge(s.id.clone(), seen.head).await).contains("new commits"));
        let seen = t.conn.changes(s.id.clone()).await.unwrap();
        assert_eq!((seen.commits, seen.files), (2, 3));

        // The repository is on another branch.
        git(&repo, &["checkout", "-qb", "other"]);
        assert!(why(t.conn.merge(s.id.clone(), seen.head.clone()).await).contains("is on other, not main"));
        git(&repo, &["checkout", "-q", "main"]);

        // A conflict changes nothing.
        std::fs::write(repo.join("a.txt"), "one\nzwei\n").unwrap();
        git(&repo, &["commit", "-qam", "theirs"]);
        let before = git(&repo, &["rev-parse", "HEAD"]);
        assert_eq!(why(t.conn.merge(s.id.clone(), seen.head.clone()).await), "conflicts in a.txt; nothing was merged");
        assert_eq!((git(&repo, &["rev-parse", "HEAD"]), git(&repo, &["status", "--porcelain"])), (before, String::new()));
        assert!(tree.exists() && t.session(&s.id).await.running);
        git(&repo, &["reset", "-q", "--hard", "HEAD~1"]);

        let done = t.conn.merge(s.id.clone(), seen.head).await.unwrap();
        assert_eq!(done, Merged { commits: 2, into: "main".into(), left: None });
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "one\n2\n");
        assert!(!tree.exists() && git(&repo, &["branch", "--list", "swarm/*"]).is_empty());
        assert!(t.conn.sessions().await.unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn opencode_and_pi_take_a_task_and_opencode_an_approval() {
    let t = Running::new(false).await;
    let repo = t.repo("shop");
    let bin = t.home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // Stand-ins that report as the real ones do.
    for name in ["opencode", "pi"] {
        let script = format!(
            "#!/bin/sh\nsay() {{ printf '\\033]7501;%s:app={name}\\033\\\\' \"$1\" >/dev/tty; }}\n\
             echo \"args=[$*]\"\nsay state=blocked:kind=permission\nread x\necho \"answer=[$x]\"\nsay state=done\nsleep 60\n"
        );
        std::fs::write(bin.join(name), script).unwrap();
        std::fs::set_permissions(bin.join(name), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    std::fs::write(t.home.join(".profile"), format!("export PATH='{}':$PATH\n", bin.display())).unwrap();
    let installed = t.conn.installed_agents().await.unwrap();
    assert!(["opencode", "pi"].iter().all(|a| installed.iter().any(|i| i == a)), "{installed:?}");

    for (name, args) in [("opencode", "args=[--prompt=fix it]"), ("pi", "args=[fix it]")] {
        let new = NewAgent { folder: repo.display().to_string(), agent: name.into(), task: "fix it".into(), name: None, worktree: false };
        let id = t.conn.start_agent(new).await.unwrap();
        let seen = t.until(&id, "the question", |s, _| s.agent.as_ref().is_some_and(|a| a.state == ProgramState::Blocked)).await;
        assert!(seen.rows.iter().any(|r| r == args), "{seen:?}");
        let agent = t.session(&id).await.agent.unwrap();
        assert_eq!((agent.name.as_str(), agent.can_approve), (name, name == "opencode"));
        if name == "opencode" {
            t.conn.approve(id.clone(), seen).await.unwrap();
            let after = t.until(&id, "the end", |s, _| s.agent.as_ref().is_some_and(|a| a.state == ProgramState::Done)).await;
            assert!(after.rows.iter().any(|r| r == "answer=[]"), "{after:?}");
        } else {
            assert!(why(t.conn.approve(id.clone(), seen).await).contains("isn't waiting"));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn discarding_takes_everything_of_the_agents_and_nothing_else() {
    let t = Running::new(false).await;
    let repo = t.repo("r");
    let (one, two) = (t.start(&repo, "same task").await, t.start(&repo, "same task").await);
    assert_eq!((one.name.as_str(), two.name.as_str()), ("same-task", "same-task-2"));
    let tree = PathBuf::from(two.agent.unwrap().worktree.unwrap());
    std::fs::write(tree.join("x"), "x").unwrap();
    t.conn.discard(two.id).await.unwrap();
    assert!(!tree.exists());
    assert_eq!(git(&repo, &["branch", "--format=%(refname:short)"]), "main\nswarm/same-task");
    assert_eq!(t.conn.sessions().await.unwrap().len(), 1);

    // A session that isn't an agent's has changes to see, and nothing to throw away.
    std::fs::write(repo.join("a.txt"), "three\n").unwrap();
    let shell = t.conn.create_shell(80, 24, Some(repo.display().to_string()), None).await.unwrap();
    let c = t.conn.changes(shell.id.clone()).await.unwrap();
    assert_eq!((c.can_finish, c.base, c.files, c.added, c.removed), (false, None, 1, 1, 2));
    assert!(why(t.conn.discard(shell.id.clone()).await).contains("no worktree"));
    assert!(repo.join("a.txt").exists());

    let mut repos = t.conn.repositories().await.unwrap();
    repos.sort_by(|a, b| a.path.cmp(&b.path));
    // Once, though a worktree of it and a session in it are open.
    assert_eq!(repos, [Repository { path: repo.display().to_string(), branch: "main".into() }]);

    let bad = NewAgent { folder: "/tmp".into(), agent: "x; touch /tmp/no".into(), task: "t".into(), name: None, worktree: true };
    assert!(why(t.conn.start_agent(bad).await).contains("only letters"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_is_approved_only_as_it_was_seen() {
    let t = Running::new(false).await;
    let s = t.conn.create_shell(80, 24, None, None).await.unwrap();
    let ask = r"printf '\033]7501;state=blocked:kind=permission:app=claude-code:msg=cnVu\033\\'; echo ask-$((1+1)); read x; echo got-$x";
    t.conn.reply(s.id.clone(), ask.into()).await.unwrap();
    let waits = |s: &Session, l: &Look| s.agent.as_ref().is_some_and(|a| a.can_approve) && l.rows.iter().any(|r| r == "ask-2");
    let seen = t.until(&s.id, "the prompt", waits).await;
    assert_eq!(t.session(&s.id).await.agent.unwrap().name, "claude");

    // Something else is on the screen by now.
    let mut old = seen.clone();
    old.rows.push("another question".into());
    assert!(why(t.conn.approve(s.id.clone(), old).await).contains("the prompt changed"));
    t.conn.approve(s.id.clone(), seen).await.unwrap();
    t.until(&s.id, "the answer", |_, l| l.rows.iter().any(|r| r == "got-")).await;

    t.conn.rename(s.id.clone(), Some(" api ".into())).await.unwrap();
    t.conn.set_group(s.id.clone(), Some("work".into())).await.unwrap();
    let now = t.session(&s.id).await;
    assert_eq!((now.name.as_str(), now.group.as_deref()), ("api", Some("work")));
    let found = t.conn.search("ASK-2".to_lowercase()).await.unwrap();
    assert_eq!(found.first().map(|f| (f.session.clone(), f.line.as_str())), Some((s.id.clone(), "ask-2")));
    t.conn.remove(s.id.clone()).await.unwrap();
    assert!(why(t.conn.look(s.id).await).contains("session"));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_ports_and_the_host_page() {
    let t = Running::new(true).await;
    let picture: Vec<u8> = (0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let path = t.conn.upload(picture.clone(), "PNG/../x".into()).await.unwrap();
    assert!(path.starts_with(&t.home.join(".cache/swarm/paste/").display().to_string()) && path.ends_with(".pngx"), "{path}");
    assert!(std::fs::read(&path).unwrap() == picture);

    // A server on the host, reached through the connection, more than once at a time.
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut b = [0; 4];
                c.read_exact(&mut b).await.unwrap();
                c.write_all(&[b"got ", &b[..]].concat()).await.unwrap();
            });
        }
    });
    let forward = t.conn.forward(port).await.unwrap();
    assert_ne!(forward.local_port(), port, "the number is taken here, so another is used");
    let local = forward.local_port();
    let ask = |what: &'static [u8]| async move {
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", local)).await?;
        c.write_all(what).await?;
        let mut said = String::new();
        c.read_to_string(&mut said).await.map(|_| said)
    };
    let (a, b) = tokio::join!(ask(b"ping"), ask(b"pong"));
    assert_eq!((a.unwrap(), b.unwrap()), ("got ping".into(), "got pong".into()));

    let info = t.conn.host_info().await.unwrap();
    assert!(info.system.starts_with("Darwin") || info.system.starts_with("Linux"), "{info:?}");
    assert_eq!((info.restore, info.update), (Some(false), None));
    t.conn.change_host(HostChange::Restore { on: true }).await.unwrap();
    assert_eq!(t.conn.host_info().await.unwrap().restore, Some(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn layouts_start_in_their_places_and_output_can_be_kept() {
    let host = Running::new(true).await;
    assert!(host.conn.layouts().await.unwrap().is_empty());
    let dir = host.home.join(".config/swarm/layouts");
    std::fs::create_dir_all(&dir).unwrap();
    let layout = "[[tab]]\nname = \"one\"\nrun = \"echo it-is-$((40 + 2))\"\n[[tab.pane]]\nname = \"two\"\nsplit = \"down\"\n[[tab]]\nname = \"three\"\n";
    std::fs::write(dir.join("my web.toml"), layout).unwrap();
    std::fs::write(dir.join("broken.toml"), "[[tab]]\nnmae = 1").unwrap();
    assert_eq!(host.conn.layouts().await.unwrap(), ["broken", "my web"]);

    let started = host.conn.start_layout("my web".into()).await.unwrap();
    assert_eq!(started.panes.iter().map(|p| (p.tab, p.down)).collect::<Vec<_>>(), [(0, false), (0, true), (1, false)]);
    assert_eq!(started.elsewhere, 0);
    let one = host.session(&started.panes[0].session).await;
    assert_eq!((one.name.as_str(), one.group.as_deref()), ("one", Some("my web")));
    // A second run is another set of sessions.
    let again = host.conn.start_layout("my web".into()).await.unwrap();
    assert!(again.panes.len() == 3 && again.panes.iter().all(|p| !started.panes.contains(p)));
    assert!(host.conn.start_layout("broken".into()).await.unwrap_err().to_string().contains("nmae"));

    host.until(&one.id, "output", |_, look| look.rows.iter().any(|r| r.contains("it-is-42"))).await;
    let page = String::from_utf8(host.conn.export_output(one.id.clone(), ExportKind::Page).await.unwrap()).unwrap();
    assert!(page.starts_with("<!doctype html>") && page.contains("it-is-42"));
    let text = String::from_utf8(host.conn.export_output(one.id, ExportKind::Text).await.unwrap()).unwrap();
    assert!(text.contains("it-is-42") && !text.contains('\u{1b}'));
}

#[tokio::test(flavor = "multi_thread")]
async fn lua_actions_run_in_a_session_of_their_own() {
    let host = Running::new(true).await;
    let lua = r#"
swarm.action{ name = "greet", title = "Greet", args = { who = "string", n = "integer?" }, run = function(ctx, args)
    local more = swarm.ui.input{ title = "More?" }
    print(string.format("%s-%s-%s-%s", args.who, tostring(args.n), ctx.session_id, more))
end }"#;
    std::fs::write(host.home.join("init.lua"), lua).unwrap();
    let actions = host.conn.actions(None).await.unwrap();
    let greet = actions.iter().find(|a| a.name == "greet").expect("the action").clone();
    assert_eq!(greet.inputs.iter().map(|i| (i.name.as_str(), i.optional)).collect::<Vec<_>>(), [("n", true), ("who", false)]);

    let on = host.conn.create_shell(80, 24, None, None).await.unwrap().id;
    let typed = |who: &str, n: &str| [("who".to_string(), who.to_string()), ("n".into(), n.into())].into();
    assert!(host.conn.run_action(greet.clone(), None, typed("x", "y"), String::new(), 80, 24).await.is_err());
    let ran = host.conn.run_action(greet, Some(on.clone()), typed("it's $HOME", "3"), String::new(), 200, 24).await.unwrap();
    // It asks in its own session, like in any terminal.
    host.until(&ran, "question", |_, look| look.rows.iter().any(|r| r.contains("More?"))).await;
    host.conn.press(ran.clone(), b"yes\r".to_vec()).await.unwrap();
    let wanted = format!("it's $HOME-3-{on}-yes");
    host.until(&ran, "answer", |s, look| !s.running && s.exit_code == Some(0) && look.rows.iter().any(|r| r.contains(&wanted))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_tells_the_device_through_the_relay() {
    let host = Running::new(false).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = format!("http://{}", listener.local_addr().unwrap());
    let device = PushDevice { id: "ipad-1".into(), relay, ticket: "t".into(), host: "H".into(), waits: true, done: true, activity: None };
    host.conn.push_add(device.clone()).await.unwrap();
    let posted = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut said = Vec::new();
        while !said.ends_with(b"}") {
            let mut buf = [0; 4096];
            let n = s.read(&mut buf).await.unwrap();
            assert!(n > 0);
            said.extend_from_slice(&buf[..n]);
        }
        s.write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n").await.unwrap();
        String::from_utf8(said).unwrap()
    });
    host.conn.push_test("ipad-1".into()).await.unwrap();
    let posted = posted.await.unwrap();
    assert!(posted.starts_with("POST /v1/push ") && posted.contains(r#""host":"H""#), "{posted}");
    host.conn.push_remove("ipad-1".into()).await.unwrap();
    assert!(host.conn.push_test("ipad-1".into()).await.is_err());
    assert!(host.conn.push_add(PushDevice { relay: "http://example.com".into(), ..device }).await.is_err());
}
