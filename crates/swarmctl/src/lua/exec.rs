//! `swarm.exec`, `swarm.exec.start` and `swarm.exec.session`: running commands
//! from Lua without a shell reading them, and without blocking handlers and
//! timers while they run.

use std::cell::Cell;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mlua::{Function, Lua, Table, UserData, UserDataMethods, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

use super::events::Item;

/// How long a command has after SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// What a command was asked to do, from its Lua options.
pub struct Spec {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, Option<String>)>,
    pub clear_env: bool,
    pub stdin: Stdin,
    pub timeout: Option<Duration>,
    pub stdout: Stream,
    pub stderr: Stream,
    pub detach: bool,
}

pub enum Stdin {
    Null,
    Text(Vec<u8>),
    /// Kept open for `h:write`.
    Open,
}

pub enum Stream {
    Capture,
    Discard,
    /// A Lua function called with each piece as it arrives.
    Callback(Function),
}

/// `argv`: a list of strings, or a string run by `sh -c`.
pub fn argv(v: &Value, what: &str) -> Result<Vec<String>, String> {
    let argv = match v {
        Value::String(s) => vec!["/bin/sh".into(), "-c".into(), s.to_string_lossy()],
        Value::Table(t) => t
            .sequence_values::<String>()
            .collect::<mlua::Result<Vec<_>>>()
            .map_err(|_| format!("{what}: the command is a list of strings, like {{ \"git\", \"status\" }}"))?,
        other => return Err(format!("{what}: expected a command (a list of strings), got {}", other.type_name())),
    };
    if argv.is_empty() || argv[0].is_empty() {
        return Err(format!("{what}: the command is empty"));
    }
    Ok(argv)
}

/// Reads the options table. `start` allows what only `swarm.exec.start` takes.
pub fn spec(argv: Vec<String>, opts: Option<&Table>, start: bool, what: &str) -> Result<(Spec, Vec<String>), String> {
    let mut spec = Spec {
        argv,
        cwd: None,
        env: Vec::new(),
        clear_env: false,
        stdin: Stdin::Null,
        timeout: None,
        stdout: Stream::Capture,
        stderr: Stream::Capture,
        detach: false,
    };
    let mut warnings = Vec::new();
    let Some(t) = opts else { return Ok((spec, warnings)) };
    for pair in t.clone().pairs::<String, Value>() {
        let (k, v) = pair.map_err(|e| format!("{what}: options: {e}"))?;
        let bad = |want: &str| format!("{what}: {k} must be {want}, got {}", v.type_name());
        match (k.as_str(), &v) {
            ("cwd", Value::String(s)) => spec.cwd = Some(expand_home(&s.to_string_lossy())),
            ("cwd", _) => return Err(bad("a folder")),
            ("env", Value::Table(e)) => {
                for pair in e.clone().pairs::<String, Value>() {
                    let (name, val) = pair.map_err(|_| format!("{what}: env maps names to strings (or false to remove one)"))?;
                    let val = match val {
                        Value::String(s) => Some(s.to_string_lossy()),
                        Value::Boolean(false) => None,
                        Value::Integer(n) => Some(n.to_string()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => return Err(format!("{what}: env {name} must be a string, or false to remove it")),
                    };
                    spec.env.push((name, val));
                }
            }
            ("env", _) => return Err(bad("a table")),
            ("clear_env", Value::Boolean(b)) => spec.clear_env = *b,
            ("clear_env", _) => return Err(bad("true or false")),
            ("stdin", Value::String(s)) => spec.stdin = Stdin::Text(s.as_bytes().to_vec()),
            ("stdin", Value::Boolean(true)) if start => spec.stdin = Stdin::Open,
            ("stdin", Value::Boolean(false)) => {}
            ("stdin", _) => return Err(bad(if start { "a string or true" } else { "a string" })),
            ("timeout", Value::Integer(_) | Value::Number(_)) => {
                let secs = match v {
                    Value::Integer(n) => n as f64,
                    Value::Number(n) => n,
                    _ => 0.0,
                };
                if !(secs.is_finite() && secs > 0.0) {
                    return Err(format!("{what}: timeout must be a number of seconds above zero"));
                }
                spec.timeout = Some(Duration::from_secs_f64(secs.min(366.0 * 86400.0)));
            }
            ("timeout", _) => return Err(bad("a number of seconds")),
            ("stdout" | "stderr", Value::Boolean(false)) => *stream(&mut spec, &k) = Stream::Discard,
            ("stdout" | "stderr", Value::Boolean(true)) => {}
            ("stdout" | "stderr", Value::Function(f)) if start => *stream(&mut spec, &k) = Stream::Callback(f.clone()),
            ("stdout" | "stderr", _) => return Err(bad(if start { "false or a function" } else { "false" })),
            ("detach", Value::Boolean(b)) if start => spec.detach = *b,
            ("detach", _) if start => return Err(bad("true or false")),
            ("text", _) => {}
            _ => warnings.push(format!("{what}: unknown option {k:?}")),
        }
    }
    Ok((spec, warnings))
}

fn stream<'a>(spec: &'a mut Spec, k: &str) -> &'a mut Stream {
    if k == "stdout" {
        &mut spec.stdout
    } else {
        &mut spec.stderr
    }
}

pub(crate) fn expand_home(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => super::home().join(rest).display().to_string(),
        None if p == "~" => super::home().display().to_string(),
        None => p.to_string(),
    }
}

/// A command started by `swarm.exec` or `swarm.exec.start`.
pub struct Exec {
    pub id: u64,
    pub pid: Option<u32>,
    pub detach: bool,
    child: tokio::sync::Mutex<tokio::process::Child>,
    stdin: tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
    out: Arc<Mutex<Vec<u8>>>,
    err: Arc<Mutex<Vec<u8>>>,
    /// Streams still being read.
    open: Arc<AtomicUsize>,
    read_done: Arc<Notify>,
    /// Pieces of output on their way to a callback, and news of one's return.
    pub undelivered: Arc<AtomicUsize>,
    pub delivered: Notify,
    timed_out: Arc<AtomicBool>,
    status: Cell<Option<std::process::ExitStatus>>,
    pub stdout_cb: Option<Function>,
    pub stderr_cb: Option<Function>,
}

/// Starts `spec`. Output for callbacks goes to `tx` as [`Item::Output`].
pub fn spawn(spec: Spec, id: u64, tx: super::events::Tx) -> Result<Rc<Exec>, String> {
    let mut cmd = tokio::process::Command::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..]);
    if let Some(c) = &spec.cwd {
        cmd.current_dir(c);
    }
    if spec.clear_env {
        cmd.env_clear();
    }
    for (k, v) in &spec.env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    cmd.stdin(match spec.stdin {
        Stdin::Null => Stdio::null(),
        _ => Stdio::piped(),
    });
    let pipe = |s: &Stream| match s {
        Stream::Discard => Stdio::null(),
        _ => Stdio::piped(),
    };
    cmd.stdout(pipe(&spec.stdout)).stderr(pipe(&spec.stderr));
    if spec.detach {
        // Its own process group: Ctrl-C on swarmctl doesn't reach it.
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", spec.argv[0]))?;
    let pid = child.id();
    let open = Arc::new(AtomicUsize::new(0));
    let read_done = Arc::new(Notify::new());
    let undelivered = Arc::new(AtomicUsize::new(0));
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let mut stdout_cb = None;
    let mut stderr_cb = None;
    for (is_err, stream) in [(false, spec.stdout), (true, spec.stderr)] {
        let reader: Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>> = if is_err {
            child.stderr.take().map(|r| Box::new(r) as _)
        } else {
            child.stdout.take().map(|r| Box::new(r) as _)
        };
        let Some(mut reader) = reader else { continue };
        let to_lua = match stream {
            Stream::Callback(f) => {
                if is_err {
                    stderr_cb = Some(f);
                } else {
                    stdout_cb = Some(f);
                }
                true
            }
            _ => false,
        };
        let buf = if is_err { err.clone() } else { out.clone() };
        let open = open.clone();
        let done = read_done.clone();
        let tx = tx.clone();
        let undelivered = undelivered.clone();
        open.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            let mut chunk = vec![0u8; 16 * 1024];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if to_lua {
                            undelivered.fetch_add(1, Ordering::SeqCst);
                            let _ = tx.send(Item::Output { exec: id, stderr: is_err, data: chunk[..n].to_vec() });
                        } else {
                            buf.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..n]);
                        }
                    }
                }
            }
            if open.fetch_sub(1, Ordering::SeqCst) == 1 {
                done.notify_one();
            }
        });
    }
    let mut stdin = child.stdin.take();
    if let Stdin::Text(data) = spec.stdin {
        if let Some(mut w) = stdin.take() {
            tokio::spawn(async move {
                let _ = w.write_all(&data).await;
            });
        }
    }
    let timed_out = Arc::new(AtomicBool::new(false));
    if let (Some(t), Some(pid)) = (spec.timeout, pid) {
        let flag = timed_out.clone();
        tokio::spawn(async move {
            tokio::time::sleep(t).await;
            if alive(pid) {
                flag.store(true, Ordering::SeqCst);
                signal(pid, libc::SIGTERM);
                tokio::time::sleep(KILL_GRACE).await;
                if alive(pid) {
                    signal(pid, libc::SIGKILL);
                }
            }
        });
    }
    Ok(Rc::new(Exec {
        id,
        pid,
        detach: spec.detach,
        child: tokio::sync::Mutex::new(child),
        stdin: tokio::sync::Mutex::new(stdin),
        out,
        err,
        open,
        read_done,
        undelivered,
        delivered: Notify::new(),
        timed_out,
        status: Cell::new(None),
        stdout_cb,
        stderr_cb,
    }))
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn signal(pid: u32, sig: i32) {
    // SAFETY: sends a signal to a process this script started.
    unsafe {
        libc::kill(pid as i32, sig);
    }
}

impl Exec {
    /// Waits for the command to exit and its output to be read.
    pub async fn wait(&self) -> std::process::ExitStatus {
        if let Some(s) = self.status.get() {
            return s;
        }
        let status = {
            let mut child = self.child.lock().await;
            child.wait().await.unwrap_or_else(|_| std::os::unix::process::ExitStatusExt::from_raw(-1))
        };
        while self.open.load(Ordering::SeqCst) > 0 {
            self.read_done.notified().await;
        }
        self.status.set(Some(status));
        status
    }

    pub fn running(&self) -> bool {
        if self.status.get().is_some() {
            return false;
        }
        match self.child.try_lock() {
            Ok(mut c) => matches!(c.try_wait(), Ok(None)),
            // Someone is waiting for it: it hasn't been seen to exit yet.
            Err(_) => true,
        }
    }

    pub fn kill(&self, sig: i32) -> bool {
        match self.pid {
            Some(pid) if self.status.get().is_none() => {
                signal(pid, sig);
                true
            }
            _ => false,
        }
    }

    /// At the end of the script: commands that weren't detached are stopped.
    pub fn stop_unless_detached(&self) {
        if !self.detach && self.running() {
            self.kill(libc::SIGTERM);
        }
    }

    /// The result table, as `swarm.exec` returns it.
    pub fn result(&self, lua: &Lua, status: std::process::ExitStatus) -> mlua::Result<Table> {
        use std::os::unix::process::ExitStatusExt;
        let t = lua.create_table()?;
        let code = status.code().unwrap_or(-1);
        let timed_out = self.timed_out.load(Ordering::SeqCst);
        t.set("code", code)?;
        t.set("signal", status.signal().map(signal_name))?;
        let take = |b: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&b.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
        t.set("stdout", take(&self.out))?;
        t.set("stderr", take(&self.err))?;
        t.set("timed_out", timed_out)?;
        t.set("ok", code == 0 && !timed_out)?;
        t.set("pid", self.pid)?;
        Ok(t)
    }
}

pub fn signal_name(sig: i32) -> String {
    match sig {
        libc::SIGHUP => "SIGHUP".into(),
        libc::SIGINT => "SIGINT".into(),
        libc::SIGQUIT => "SIGQUIT".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGTERM => "SIGTERM".into(),
        libc::SIGPIPE => "SIGPIPE".into(),
        libc::SIGUSR1 => "SIGUSR1".into(),
        libc::SIGUSR2 => "SIGUSR2".into(),
        libc::SIGSEGV => "SIGSEGV".into(),
        libc::SIGABRT => "SIGABRT".into(),
        n => format!("SIG{n}"),
    }
}

/// The handle `swarm.exec.start` returns.
pub struct Handle {
    pub exec: Rc<Exec>,
    pub state: super::Shared,
}

impl UserData for Handle {
    fn add_fields<F: mlua::UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("pid", |_, this| Ok(this.exec.pid));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_async_method("wait", |lua, this, secs: Option<f64>| async move {
            let exec = this.exec.clone();
            let st = this.state.clone();
            let deadline = match secs {
                Some(s) => Some(tokio::time::Instant::now() + super::seconds(s).map_err(|_| super::rt_err("h:wait: bad timeout"))?),
                None => None,
            };
            let callbacks = super::sched::awaits_callbacks(&st, &exec);
            let all = async {
                let status = exec.wait().await;
                loop {
                    let delivered = exec.delivered.notified();
                    if !callbacks || exec.undelivered.load(Ordering::SeqCst) == 0 {
                        break;
                    }
                    delivered.await;
                }
                status
            };
            let waited = super::idle_until(&st, all, deadline).await;
            let mut out = mlua::MultiValue::new();
            match waited {
                Some(status) => out.push_back(Value::Table(exec.result(&lua, status)?)),
                None => {
                    out.push_back(Value::Nil);
                    out.push_back(Value::String(lua.create_string("timeout")?));
                }
            }
            Ok(out)
        });
        methods.add_async_method("write", |lua, this, data: mlua::LuaString| async move {
            let mut stdin = this.exec.stdin.lock().await;
            let Some(w) = stdin.as_mut() else {
                return Ok((Value::Nil, Value::String(lua.create_string("standard input isn't open (start the command with stdin = true)")?)));
            };
            match w.write_all(&data.as_bytes()).await {
                Ok(()) => Ok((Value::Boolean(true), Value::Nil)),
                Err(e) => Ok((Value::Nil, Value::String(lua.create_string(e.to_string())?))),
            }
        });
        methods.add_async_method("close_stdin", |_, this, ()| async move {
            this.exec.stdin.lock().await.take();
            Ok(())
        });
        methods.add_method("kill", |_, this, sig: Option<Value>| {
            let sig = match sig {
                None | Some(Value::Nil) => libc::SIGTERM,
                Some(Value::Integer(n)) => n as i32,
                Some(Value::String(s)) => crate::parse_signal(&s.to_string_lossy()).map_err(|e| super::rt_err(format!("h:kill: {e}")))?,
                Some(other) => return Err(super::rt_err(format!("h:kill: expected a signal name or number, got {}", other.type_name()))),
            };
            Ok(this.exec.kill(sig))
        });
        methods.add_method("running", |_, this, ()| Ok(this.exec.running()));
    }
}

/// `swarm.exec.session`: the shell line that runs `argv` after printing `marker`.
pub fn session_script(argv: &[String], marker: &str) -> String {
    let quoted: Vec<String> = argv.iter().map(|a| shell_quote(a)).collect();
    format!("printf '%s\\n' {marker}; {}", quoted.join(" "))
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// What a command printed after `marker`, without the terminal's line ends.
pub fn after_marker(text: &str, marker: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let rest = match text.find(&format!("{marker}\n")) {
        Some(i) => &text[i + marker.len() + 1..],
        None => match text.rfind(marker) {
            Some(i) => text[i + marker.len()..].trim_start_matches('\n'),
            None => &text,
        },
    };
    rest.trim_end_matches(['\n', ' ']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("git"), "git");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(session_script(&["echo".into(), "hi there".into()], "M"), "printf '%s\\n' M; echo 'hi there'");
    }

    #[test]
    fn output_after_the_marker() {
        assert_eq!(after_marker("motd\r\nM\r\nmain\r\n", "M"), "main");
        assert_eq!(after_marker("printf M; git\r\nM\r\none\r\ntwo\r\n\r\n", "M"), "one\ntwo");
    }
}
