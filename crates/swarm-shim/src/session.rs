//! The PTY, its child process and everything attached clients share.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use swarm_proto::{
    now_ms, AttachMode, ClientDesc, CreateOpts, MetaUpdate, ProgramStatus, SessionInfo, SessionState, ShimMsg, Size,
    SpillConfig,
};

use crate::status::{StatusBook, StatusSignal};
use tokio::sync::{mpsc, watch};

use crate::buffer::Ring;
use crate::scan::Scanner;
use crate::resume::{Resume, System};
use crate::spill::Spill;

/// Output chunks a client may have queued before it is considered lagged.
const CLIENT_QUEUE: usize = 1024;
/// Activity-only info changes are published at most this often.
pub const ACTIVITY_NOTIFY_INTERVAL: Duration = Duration::from_secs(1);
const NO_LAG: u64 = u64::MAX;
/// Most input held for a program that isn't reading it.
pub(crate) const MAX_PENDING_INPUT: usize = 16 * 1024 * 1024;

/// `OSC 7501 ; ?` is answered at most this often. A program asks once, when
/// it starts.
const QUERY_REPLY_EVERY_MS: u64 = 1000;

pub struct Session {
    pub(crate) inner: Mutex<Inner>,
    /// The PTY's master side. Kept as a plain descriptor so an in-place
    /// update can hand it to the next shim program.
    pub(crate) master: OwnedFd,
    input_tx: std::sync::mpsc::Sender<Vec<u8>>,
    /// Bytes of input queued for the writer thread and not yet written.
    pub(crate) pending_input: Arc<AtomicUsize>,
    info_tx: watch::Sender<SessionInfo>,
    /// What the programs report about themselves. Not handed over in an
    /// in-place update: the new program starts with none.
    status: Mutex<StatusBook>,
    status_tx: watch::Sender<ProgramStatus>,
    /// When `OSC 7501 ; ?` was last answered (ms): a program sending it in a
    /// loop would otherwise have the shim type replies into the shell.
    query_answered_ms: std::sync::atomic::AtomicU64,
    pid: u32,
    reader_done: (Mutex<bool>, Condvar),
    pub(crate) reader_ctl: ReaderCtl,
    /// How many times this session's shim program was replaced in place.
    pub(crate) generation: u32,
    /// Held while the child is reaped, and through an in-place update: the
    /// child is either reaped before the switch (which is then called off) or
    /// left for the next program, whose `waitpid` gets its real exit status.
    pub(crate) reap_lock: Mutex<()>,
    /// The child has been reaped: its pid may belong to another process now.
    pub(crate) reaped: std::sync::atomic::AtomicBool,
}

/// Lets an in-place update stop the output reader at a safe point: between
/// reads, so no output is read and then lost.
#[derive(Default)]
pub(crate) struct ReaderCtl {
    state: Mutex<ReaderState>,
    cv: Condvar,
}

#[derive(Default)]
struct ReaderState {
    paused: bool,
    parked: bool,
    finished: bool,
}

impl ReaderCtl {
    /// Called by the reader between reads; waits while paused.
    fn park_if_paused(&self) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !st.paused {
            return;
        }
        st.parked = true;
        self.cv.notify_all();
        while st.paused {
            st = self.cv.wait(st).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        st.parked = false;
    }

    fn finish(&self) {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).finished = true;
        self.cv.notify_all();
    }

    /// Asks the reader to stop and waits until it has. False if it didn't
    /// within `timeout` or has already finished (the PTY closed).
    pub(crate) fn pause(&self, timeout: Duration) -> bool {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.paused = true;
        let (st, _) = self.cv.wait_timeout_while(st, timeout, |st| !st.parked && !st.finished).unwrap_or_else(std::sync::PoisonError::into_inner);
        st.parked && !st.finished
    }

    pub(crate) fn resume(&self) {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).paused = false;
        self.cv.notify_all();
    }
}

/// Warp hooks that describe the whole shell session, kept outside the ring so
/// a replay can still start with them after the ring has dropped them.
const STICKY_HOOKS: [&str; 2] = ["InitShell", "Bootstrapped"];

/// The `'static` name of a sticky hook, for state handed over by name.
pub(crate) fn sticky_hook_name(name: &str) -> Option<&'static str> {
    STICKY_HOOKS.iter().copied().find(|n| *n == name)
}

/// Warp hooks whose time is the start or end of a command; a replay marks
/// them with it so the client's blocks keep their real times.
const TIMED_HOOKS: [&str; 3] = ["Precmd", "Preexec", "CommandFinished"];

/// The hooks that open a Warp block (`Precmd`, then `Preexec` with the
/// command), so a replay that starts inside that block's output can reopen it.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct BlockHeader {
    precmd_at: u64,
    preexec_at: u64,
    /// When the command started (ms since the epoch).
    preexec_ms: u64,
    bytes: Vec<u8>,
}

/// UI metadata key choosing how clients of different sizes share the PTY:
/// `smallest` fits all writable clients; anything else (default) gives the
/// size to whichever client typed last.
pub const META_SIZE_POLICY: &str = "size_policy";

fn smallest_policy(inner: &Inner) -> bool {
    inner.info.ui.get(META_SIZE_POLICY).map(String::as_str) == Some("smallest")
}

/// A replayed block keeps at most this many of its last lines (Warp's
/// default rows per block), plus its first `REPLAY_BLOCK_HEAD` bytes.
const REPLAY_BLOCK_LINES: usize = 50_000;
const REPLAY_BLOCK_HEAD: usize = 64 * 1024;

/// How many recent block headers are kept.
const BLOCK_HEADERS: usize = 64;

pub(crate) struct Inner {
    pub(crate) ring: Ring,
    /// Latest `InitShell` / `Bootstrapped` hook: (offset, complete bytes).
    pub(crate) sticky: Vec<(&'static str, u64, Vec<u8>)>,
    /// Latest `Precmd` hook (offset, bytes), until its `Preexec` arrives.
    pub(crate) pending_precmd: Option<(u64, Vec<u8>)>,
    /// Recent commands' block headers, oldest first.
    pub(crate) headers: std::collections::VecDeque<BlockHeader>,
    /// The terminal screen as the output left it, for full-screen apps.
    pub(crate) screen: crate::screen::Screen,
    pub(crate) scanner: Scanner,
    /// Program output's `OSC 1337 ; SwarmTime=`, made harmless.
    forged: swarm_proto::ForgedTimeFilter,
    pub(crate) info: SessionInfo,
    clients: HashMap<u64, Slot>,
    pub(crate) next_client: u64,
    /// Where output leaving `ring` goes, if spill-to-disk is on.
    pub(crate) spill: Option<Arc<Spill>>,
    /// How to bring the program in the session back; `None` if programs weren't given a token.
    pub(crate) resume: Option<Resume>,
    last_notify: Instant,
    /// An activity change was held back by the notify interval; the periodic
    /// `refresh` publishes it, so the last output's numbers aren't lost.
    unpublished: bool,
}

impl Inner {
    pub(crate) fn new(ring: Ring, screen: crate::screen::Screen, info: SessionInfo) -> Inner {
        Inner {
            ring,
            sticky: Vec::new(),
            pending_precmd: None,
            headers: Default::default(),
            screen,
            scanner: Scanner::default(),
            forged: Default::default(),
            info,
            clients: HashMap::new(),
            next_client: 1,
            spill: None,
            resume: None,
            last_notify: Instant::now(),
            unpublished: false,
        }
    }
}

struct Slot {
    tx: mpsc::Sender<ShimMsg>,
    lag: Arc<AtomicU64>,
    desc: ClientDesc,
    size: Option<Size>,
}

/// What a newly attached client receives.
pub struct Attachment {
    pub client_id: u64,
    pub rx: mpsc::Receiver<ShimMsg>,
    /// Set to the first dropped offset if the client fell behind.
    pub lag: Arc<AtomicU64>,
    pub info: SessionInfo,
    pub replay_from: u64,
    pub live_from: u64,
    /// The replay as (offset, bytes) pieces; long blocks lose their middle.
    pub replay: Vec<(u64, Vec<u8>)>,
    /// Session-describing hooks the replay no longer contains, to send first.
    pub prelude: Vec<(u64, Vec<u8>)>,
    /// For a full-screen app: its current screen, drawn after the replay (the
    /// replay alone may not reproduce it, e.g. if the switch to the alternate
    /// screen was trimmed from the buffer).
    pub screen: Option<Vec<u8>>,
    pub exited: Option<(Option<i32>, Option<i32>)>,
    /// The session is in a full-screen app: nudge its size so it repaints.
    pub wants_repaint: bool,
    /// `History` attach: spilled output before this offset, to send first.
    pub spill: Option<(Arc<Spill>, u64)>,
}

impl Attachment {
    pub fn lagged_at(&self) -> Option<u64> {
        let v = self.lag.load(Ordering::Acquire);
        (v != NO_LAG).then_some(v)
    }
}

impl Session {
    pub fn spawn(id: &str, opts: &CreateOpts, scrollback: usize, spill: Option<&SpillConfig>) -> Result<Arc<Session>> {
        let size = opts.size;
        let pair = native_pty_system()
            .openpty(PtySize { rows: size.rows.max(1), cols: size.cols.max(1), pixel_width: 0, pixel_height: 0 })
            .context("openpty")?;

        let mut cmd = if opts.command.is_empty() {
            CommandBuilder::new_default_prog()
        } else {
            let mut c = CommandBuilder::new(&opts.command[0]);
            c.args(&opts.command[1..]);
            c
        };
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        // A folder that doesn't exist here (e.g. sent from another machine)
        // falls back to home instead of failing the session.
        // `~` is this machine's home, for folders written on another one (a layout).
        let expanded = opts.cwd.as_deref().map(|d| match d.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
            _ => d.to_string(),
        });
        let cwd = expanded.filter(|d| std::path::Path::new(d).is_dir()).unwrap_or(home);
        cmd.cwd(&cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("SWARM_SESSION_ID", id);
        // Atuin's shell setup would otherwise swap this shell for its own pty
        // proxy running a new one, which loses what Swarm typed into it to set
        // it up. Its history and search work as before.
        cmd.env("ATUIN_PTY_PROXY_FAILED", "1");
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        // This session's own, never one from around the daemon.
        let resume = Resume::new();
        match &resume {
            Some(r) => cmd.env(crate::resume::TOKEN_ENV, r.token()),
            None => cmd.env_remove(crate::resume::TOKEN_ENV),
        }
        let command = if opts.command.is_empty() { vec![cmd.get_shell()] } else { opts.command.clone() };

        let child = pair.slave.spawn_command(cmd).context("spawn command")?;
        // Only the child may hold the slave, so we see EOF when it's gone.
        drop(pair.slave);
        let pid = child.process_id().context("child has no pid")?;

        let master = dup_fd(pair.master.as_raw_fd().context("the PTY has no descriptor")?)?;
        // The child is reaped with waitpid; its handle isn't needed.
        drop(child);
        drop(pair.master);

        let now = now_ms();
        let mut ui = std::collections::BTreeMap::new();
        apply_ui(&mut ui, opts.ui.clone());
        let info = SessionInfo {
            id: id.to_string(),
            name: opts.name.clone().map(|n| cap_text(n, MAX_NAME)),
            title: String::new(),
            cwd: Some(cwd),
            command,
            pid,
            foreground: None,
            state: SessionState::Running,
            created_ms: now,
            last_output_ms: now,
            last_input_ms: now,
            size,
            clients: Vec::new(),
            ui,
            buffer_start: 0,
            buffer_end: 0,
            alt_screen: false,
        };
        let mut inner = Inner::new(Ring::new(scrollback), crate::screen::Screen::new(info.size.rows, info.size.cols), info);
        inner.resume = resume;
        if let Some(cfg) = spill {
            match Spill::create(cfg, id) {
                Ok(s) => inner.spill = Some(s),
                Err(e) => tracing::warn!(id, "spill-to-disk is off for this session: {e:#}"),
            }
        }
        Session::start(master, pid, inner, 0)
    }

    /// Takes over a session from the previous shim program (an in-place
    /// update): the same PTY and child, with the state it handed over.
    pub(crate) fn adopt(master: OwnedFd, pid: u32, inner: Inner, generation: u32) -> Result<Arc<Session>> {
        Session::start(master, pid, inner, generation)
    }

    /// Starts the reader, writer and child-wait threads around `master`.
    fn start(master: OwnedFd, pid: u32, inner: Inner, generation: u32) -> Result<Arc<Session>> {
        let mut reader = File::from(dup_fd(master.as_raw_fd())?);
        let mut writer = File::from(dup_fd(master.as_raw_fd())?);
        let (info_tx, _) = watch::channel(inner.info.clone());
        let (input_tx, input_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let pending_input = Arc::new(AtomicUsize::new(0));

        let session = Arc::new(Session {
            inner: Mutex::new(inner),
            master,
            input_tx,
            pending_input: pending_input.clone(),
            info_tx,
            status: Mutex::new(StatusBook::default()),
            status_tx: watch::channel(ProgramStatus::default()).0,
            query_answered_ms: std::sync::atomic::AtomicU64::new(0),
            pid,
            reader_done: (Mutex::new(false), Condvar::new()),
            reader_ctl: ReaderCtl::default(),
            generation,
            reap_lock: Mutex::new(()),
            reaped: std::sync::atomic::AtomicBool::new(false),
        });

        std::thread::Builder::new().name("pty-writer".into()).spawn(move || {
            for data in input_rx {
                let ok = writer.write_all(&data).and_then(|_| writer.flush()).is_ok();
                pending_input.fetch_sub(data.len(), Ordering::AcqRel);
                if !ok {
                    break;
                }
            }
        })?;

        let s = session.clone();
        std::thread::Builder::new().name("pty-reader".into()).spawn(move || {
            let fd = reader.as_raw_fd();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                s.reader_ctl.park_if_paused();
                match wait_readable(fd, Duration::from_millis(100)) {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        // A bug in handling output must not stop the session's
                        // output: the shell would block once the PTY filled.
                        let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.on_output(&buf[..n])));
                        if handled.is_err() {
                            tracing::error!("handling output failed; carrying on");
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(_) => break,
                }
            }
            s.reader_ctl.finish();
            let (lock, cv) = &s.reader_done;
            *lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            cv.notify_all();
        })?;

        let s = session.clone();
        std::thread::Builder::new().name("child-wait".into()).spawn(move || {
            // Wait for the exit without reaping, then reap under the lock.
            wait_exited(s.pid);
            let reap = s.reap_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (code, signal) = wait_for(s.pid);
            s.reaped.store(true, Ordering::Release);
            drop(reap);
            s.on_exit(code, signal);
        })?;

        Ok(session)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn on_output(&self, data: &[u8]) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Only the shim times replayed output: a program's own `SwarmTime`
        // is renamed before it's kept or shown.
        let filtered = inner.forged.push(data);
        let data = &filtered[..];
        if data.is_empty() {
            return;
        }
        let offset = inner.ring.end();
        match inner.spill.clone() {
            Some(spill) => {
                if let Some((at, dropped)) = inner.ring.push_taking(data) {
                    spill.append(at, &dropped);
                }
            }
            None => inner.ring.push(data),
        }
        inner.screen.process(data);
        let ev = inner.scanner.feed(offset, data);
        for b in ev.boundaries {
            inner.ring.add_boundary(b);
        }
        let mut prompt = false;
        for hook in ev.hooks {
            prompt |= hook.name == "Precmd";
            if TIMED_HOOKS.contains(&hook.name.as_str()) {
                inner.ring.add_time(hook.start, now_ms());
            }
            if hook.name == "Precmd" {
                // Warp starts a new block here.
                inner.ring.add_boundary(hook.start);
            }
            if hook.name == "Precmd" || hook.name == "Preexec" {
                if let Some(mut bytes) = inner.ring.slice(hook.start, hook.end.min(inner.ring.end())) {
                    if bytes.last() == Some(&0x1b) {
                        bytes.push(b'\\');
                    }
                    if hook.name == "Precmd" {
                        inner.pending_precmd = Some((hook.start, bytes));
                    } else if let Some((precmd_at, mut header)) = inner.pending_precmd.take() {
                        header.extend_from_slice(&bytes);
                        let preexec_ms = now_ms();
                        inner.headers.push_back(BlockHeader { precmd_at, preexec_at: hook.start, preexec_ms, bytes: header });
                        if inner.headers.len() > BLOCK_HEADERS {
                            inner.headers.pop_front();
                        }
                    }
                }
            }
            if let Some(name) = STICKY_HOOKS.iter().find(|n| **n == hook.name) {
                // `end` stops at the terminator's ESC; the `\` may not be here yet.
                if let Some(mut bytes) = inner.ring.slice(hook.start, hook.end.min(inner.ring.end())) {
                    if bytes.last() == Some(&0x1b) {
                        bytes.push(b'\\');
                    }
                    if *name == "InitShell" {
                        // A new shell epoch (e.g. `exec zsh`): its old snapshot is stale.
                        inner.sticky.clear();
                    }
                    inner.sticky.retain(|(n, _, _)| n != name);
                    inner.sticky.push((name, hook.start, bytes));
                }
            }
        }
        let mut significant = false;
        if let Some(t) = ev.title {
            significant |= inner.info.title != t;
            inner.info.title = t;
        }
        if let Some(c) = ev.cwd {
            significant |= inner.info.cwd.as_deref() != Some(c.as_str());
            inner.info.cwd = Some(c);
        }
        if let Some(a) = ev.alt_screen {
            significant |= inner.info.alt_screen != a;
            inner.info.alt_screen = a;
        }
        inner.info.last_output_ms = now_ms();
        if !ev.resume.is_empty() {
            if let Some(r) = &mut inner.resume {
                for body in &ev.resume {
                    r.report(body, now_ms(), self.pid, &System);
                }
            }
            significant |= publish_resume(&mut inner);
        }
        if !ev.status.is_empty() || prompt {
            self.apply_status(ev.status, prompt);
        }

        let mut dropped = Vec::new();
        for (id, slot) in &inner.clients {
            let msg = ShimMsg::Output { offset, data: data.to_vec(), replay: false };
            if slot.tx.try_send(msg).is_err() {
                // Queue full or client gone: it resumes from this offset.
                slot.lag.store(offset, Ordering::Release);
                dropped.push(*id);
            }
        }
        for id in &dropped {
            inner.clients.remove(id);
        }
        significant |= !dropped.is_empty();
        self.notify(&mut inner, significant);
    }

    fn on_exit(&self, code: Option<i32>, signal: Option<i32>) {
        // Let the reader drain what the child wrote last, so `Exited` follows
        // the final output.
        let (lock, cv) = &self.reader_done;
        let done = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = cv.wait_timeout_while(done, Duration::from_millis(500), |d| !*d);

        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.info.state = SessionState::Exited { code, signal, at_ms: now_ms() };
        {
            let mut book = self.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if book.on_exit(now_ms()) {
                self.status_tx.send_replace(book.snapshot());
            }
        }
        for slot in inner.clients.values() {
            let _ = slot.tx.try_send(ShimMsg::Exited { code, signal });
        }
        self.notify(&mut inner, true);
    }

    pub fn attach(&self, desc: ClientDesc, mode: AttachMode, size: Option<Size>) -> Attachment {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let history = mode == AttachMode::History;
        let replay_from = match mode {
            AttachMode::Full => inner.ring.replay_start(),
            AttachMode::ResumeFrom(o) if inner.ring.contains(o) => o,
            AttachMode::ResumeFrom(_) => inner.ring.replay_start(),
            AttachMode::Live => inner.ring.end(),
            AttachMode::History => inner.ring.start(),
        };
        let full = matches!(mode, AttachMode::Full) || (matches!(mode, AttachMode::ResumeFrom(o) if !inner.ring.contains(o)));
        // The ring may have dropped the start of a command whose output it
        // still holds; replaying from the first boundary would skip that
        // output. Start at the first whole line instead, after the hooks that
        // reopen the command's block.
        let mut reopened_block = None;
        let mut replay_from = replay_from;
        if full && replay_from > inner.ring.start() {
            let start = inner.ring.start();
            let cut = inner.headers.iter().rposition(|h| h.preexec_at < start);
            let still_running_at_start =
                cut.is_some_and(|i| inner.headers.get(i + 1).is_none_or(|next| next.precmd_at >= start));
            if let Some(i) = cut.filter(|_| still_running_at_start) {
                let header = &inner.headers[i];
                replay_from = inner.ring.next_line_start(start, replay_from);
                let mut bytes = crate::buffer::output_time_mark(header.preexec_ms);
                bytes.extend_from_slice(&header.bytes);
                reopened_block = Some((header.preexec_at, bytes));
            }
        }
        let live_from = inner.ring.end();
        let replay = if history {
            // Everything, as it was written: no cut blocks, no time marks.
            inner.ring.slice(replay_from, live_from).map(|b| vec![(replay_from, b)]).unwrap_or_default()
        } else {
            let replay = inner.ring.replay_pieces(replay_from, REPLAY_BLOCK_HEAD, REPLAY_BLOCK_LINES);
            inner.ring.with_times(replay)
        };
        let spill = inner.spill.clone().filter(|_| history).map(|s| (s, replay_from));
        let replay_from = spill
            .as_ref()
            .and_then(|(s, until)| s.pieces(*until).first().map(|p| p.start()))
            .unwrap_or(replay_from);
        let prelude = if full {
            let mut prelude: Vec<(u64, Vec<u8>)> =
                inner.sticky.iter().filter(|(_, off, _)| *off < replay_from).map(|(_, off, b)| (*off, b.clone())).collect();
            prelude.extend(reopened_block);
            prelude
        } else {
            Vec::new()
        };

        let (tx, rx) = mpsc::channel(CLIENT_QUEUE);
        let lag = Arc::new(AtomicU64::new(NO_LAG));
        let client_id = inner.next_client;
        inner.next_client += 1;
        let readonly = desc.readonly;
        inner.clients.insert(client_id, Slot { tx, lag: lag.clone(), desc, size });
        if smallest_policy(&inner) {
            self.apply_smallest(&mut inner);
        } else if let (Some(size), false) = (size, readonly) {
            self.apply_size(&mut inner, size);
        }
        let exited = match inner.info.state {
            SessionState::Exited { code, signal, .. } => Some((code, signal)),
            SessionState::Running => None,
        };
        let wants_repaint = inner.info.alt_screen && exited.is_none() && !readonly && mode == AttachMode::Full;
        let screen = (full && exited.is_none() && inner.info.alt_screen && inner.screen.alternate()).then(|| {
            let mut bytes = b"\x1b[?1049h".to_vec();
            bytes.extend(inner.screen.formatted());
            bytes
        });
        self.notify(&mut inner, true);
        let info = self.snapshot(&inner);
        Attachment { client_id, rx, lag, info, replay_from, live_from, replay, prelude, screen, exited, wants_repaint, spill }
    }

    pub fn detach(&self, client_id: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.clients.remove(&client_id).is_some() {
            if smallest_policy(&inner) {
                self.apply_smallest(&mut inner);
            }
            self.notify(&mut inner, true);
        }
    }

    pub fn input(&self, client_id: u64, data: Vec<u8>) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(slot) = inner.clients.get(&client_id) else { return };
        if slot.desc.readonly || !inner.info.is_running() {
            return;
        }
        // Latest-active size policy: the client that types owns the size.
        if let Some(size) = slot.size.filter(|_| !smallest_policy(&inner)) {
            if self.apply_size(&mut inner, size) {
                self.notify(&mut inner, true);
            }
        }
        self.queue_input(inner, data);
    }

    /// Input from outside any attachment (`swarmctl send`): no size change.
    pub fn write(&self, data: Vec<u8>) -> Result<()> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !inner.info.is_running() {
            anyhow::bail!("the session has exited");
        }
        self.queue_input(inner, data);
        Ok(())
    }

    /// Applies status signals from output (and a prompt seen through Warp's
    /// hooks); answers `OSC 7501 ; ?`. Called with `inner` held.
    fn apply_status(&self, signals: Vec<StatusSignal>, prompt: bool) {
        let now = now_ms();
        let mut book = self.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;
        let mut query = false;
        for signal in signals {
            query |= signal == StatusSignal::Query;
            changed |= book.apply(signal, now);
        }
        if prompt {
            changed |= book.apply(StatusSignal::Prompt, now);
        }
        if changed {
            self.status_tx.send_replace(book.snapshot());
        }
        drop(book);
        let last = self.query_answered_ms.load(Ordering::Relaxed);
        if query && now.saturating_sub(last) >= QUERY_REPLY_EVERY_MS {
            self.query_answered_ms.store(now, Ordering::Relaxed);
            // Answered once, by the shim: the terminals showing the session
            // may not know the protocol.
            let reply = crate::status::QUERY_REPLY.to_vec();
            let len = reply.len();
            self.pending_input.fetch_add(len, Ordering::AcqRel);
            if self.input_tx.send(reply).is_err() {
                self.pending_input.fetch_sub(len, Ordering::AcqRel);
            }
        }
    }

    pub fn program_status(&self) -> ProgramStatus {
        self.status_tx.borrow().clone()
    }

    pub fn watch_status(&self) -> watch::Receiver<ProgramStatus> {
        self.status_tx.subscribe()
    }

    /// The user has seen the session.
    pub fn clear_status(&self) {
        let mut book = self.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if book.clear_seen(now_ms()) {
            self.status_tx.send_replace(book.snapshot());
        }
    }

    /// Lines of output with `opts.text`, from spilled output and the
    /// in-memory buffer: the most recent [`crate::find::MAX_SEARCHED`] bytes.
    /// Blocks while it reads and decrypts spilled output; gives up at
    /// `deadline` (whoever asked has stopped waiting by then).
    pub fn search(
        &self,
        opts: &swarm_proto::SearchOpts,
        deadline: std::time::Instant,
    ) -> Result<(Vec<swarm_proto::SearchHit>, u64), String> {
        let (spill, ring_start, end, ring) = {
            let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (start, end) = (inner.ring.start(), inner.ring.end());
            let from = end.saturating_sub(crate::find::MAX_SEARCHED).max(start);
            (inner.spill.clone(), start, end, inner.ring.slice(from, end).unwrap_or_default())
        };
        let from = end.saturating_sub(crate::find::MAX_SEARCHED);
        let mut finder = crate::find::Finder::new(opts, from);
        // Fed a piece at a time, looking at the clock in between.
        const STEP: usize = 1024 * 1024;
        let feed = |finder: &mut crate::find::Finder, at: u64, bytes: &[u8]| -> Result<(), String> {
            for (i, piece) in bytes.chunks(STEP).enumerate() {
                if std::time::Instant::now() >= deadline {
                    return Err("the search took too long".into());
                }
                finder.feed(at + (i * STEP) as u64, piece);
            }
            Ok(())
        };
        if let Some(spill) = spill.filter(|_| from < ring_start) {
            for piece in spill.pieces_between(from, ring_start) {
                let Some((start, bytes)) = spill.read(&piece, ring_start) else { continue };
                let skip = from.saturating_sub(start).min(bytes.len() as u64) as usize;
                feed(&mut finder, start + skip as u64, &bytes[skip..])?;
            }
        }
        feed(&mut finder, end - ring.len() as u64, &ring)?;
        Ok(finder.finish())
    }

    /// The screen as the terminal model has it now.
    pub fn capture(&self) -> swarm_proto::ScreenCapture {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.screen.capture()
    }

    fn queue_input(&self, mut inner: std::sync::MutexGuard<'_, Inner>, data: Vec<u8>) {
        inner.info.last_input_ms = now_ms();
        // A program that doesn't read its input (stopped, or busy) leaves it
        // queued here; past the cap, more is dropped rather than held. Counted
        // while `inner` is held, so an in-place update (which takes `inner`,
        // then waits for the count to reach zero) never misses it.
        let len = data.len();
        if self.pending_input.fetch_add(len, Ordering::AcqRel) + len > MAX_PENDING_INPUT {
            self.pending_input.fetch_sub(len, Ordering::AcqRel);
            drop(inner);
            tracing::warn!("dropped {len} bytes of input: the program hasn't read the last {} MiB", MAX_PENDING_INPUT >> 20);
            return;
        }
        if self.input_tx.send(data).is_err() {
            self.pending_input.fetch_sub(len, Ordering::AcqRel);
        }
        drop(inner);
    }

    pub fn client_resize(&self, client_id: u64, size: Size) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(slot) = inner.clients.get_mut(&client_id) else { return };
        slot.size = Some(size);
        let readonly = slot.desc.readonly;
        let changed = if smallest_policy(&inner) {
            self.apply_smallest(&mut inner)
        } else {
            !readonly && self.apply_size(&mut inner, size)
        };
        if changed {
            self.notify(&mut inner, true);
        }
    }

    /// Makes a full-screen app repaint by briefly changing the size.
    pub async fn nudge_repaint(&self) {
        let size = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).info.size;
        if size.rows < 2 {
            return;
        }
        self.raw_resize(Size { cols: size.cols, rows: size.rows - 1 });
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.raw_resize(size);
    }

    /// `smallest` policy: the PTY fits every writable client, so nobody sees
    /// wrapped or clipped output. Returns whether the size changed.
    fn apply_smallest(&self, inner: &mut Inner) -> bool {
        let sizes = inner.clients.values().filter(|c| !c.desc.readonly).filter_map(|c| c.size);
        let smallest = sizes.reduce(|a, b| Size { cols: a.cols.min(b.cols), rows: a.rows.min(b.rows) });
        match smallest {
            Some(size) => self.apply_size(inner, size),
            None => false,
        }
    }

    /// Returns whether the size changed.
    fn apply_size(&self, inner: &mut Inner, size: Size) -> bool {
        if size.cols == 0 || size.rows == 0 || inner.info.size == size {
            return false;
        }
        inner.info.size = size;
        inner.screen.set_size(size.rows, size.cols);
        self.raw_resize(size);
        true
    }

    fn raw_resize(&self, size: Size) {
        let ws = libc::winsize { ws_row: size.rows, ws_col: size.cols, ws_xpixel: 0, ws_ypixel: 0 };
        unsafe {
            libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws);
        }
    }

    pub fn kill(&self, signal: i32) -> Result<()> {
        // Once reaped, the pid may already be someone else's.
        if !self.is_running() || self.reaped.load(Ordering::Acquire) {
            return Ok(());
        }
        let rc = unsafe { libc::kill(self.pid as libc::pid_t, signal) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("kill");
        }
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner).info.is_running()
    }

    pub fn set_meta(&self, update: MetaUpdate) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(name) = update.name {
            inner.info.name = name.filter(|n| !n.is_empty()).map(|n| cap_text(n, MAX_NAME));
        }
        apply_ui(&mut inner.info.ui, update.ui);
        if smallest_policy(&inner) {
            self.apply_smallest(&mut inner);
        }
        self.notify(&mut inner, true);
    }

    /// Drops all but the last `keep` bytes of scrollback and frees the memory.
    pub fn trim(&self, keep: usize) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let trimmed = match inner.spill.clone() {
            Some(spill) => inner.ring.trim_taking(keep).map(|(at, dropped)| spill.append(at, &dropped)).is_some(),
            None => inner.ring.trim(keep),
        };
        if trimmed {
            self.notify(&mut inner, true);
        }
    }

    /// Starts (`Some`) or stops spilling to disk; stopping deletes the spill.
    pub fn set_spill(&self, cfg: Option<SpillConfig>) -> Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match cfg {
            None => {
                if let Some(spill) = inner.spill.take() {
                    spill.destroy();
                }
            }
            Some(cfg) if inner.spill.is_none() => {
                let id = inner.info.id.clone();
                inner.spill = Some(Spill::create(&cfg, &id)?);
            }
            Some(_) => {}
        }
        Ok(())
    }

    pub fn info(&self) -> SessionInfo {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.snapshot(&inner)
    }

    pub fn subscribe(&self) -> watch::Receiver<SessionInfo> {
        self.info_tx.subscribe()
    }

    /// Republishes info if the foreground process changed (it produces no
    /// output event) or an activity change is still unpublished.
    pub fn refresh(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let fg = self.foreground();
        let resume = inner.resume.as_mut().is_some_and(|r| !r.is_empty() && r.tidy(now_ms(), &System)) && publish_resume(&mut inner);
        if fg != inner.info.foreground || inner.unpublished || resume {
            inner.info.foreground = fg;
            self.notify(&mut inner, true);
        }
    }

    fn foreground(&self) -> Option<String> {
        let leader = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if leader <= 0 || leader as u32 == self.pid {
            return None;
        }
        process_name(leader)
    }

    fn snapshot(&self, inner: &Inner) -> SessionInfo {
        let mut info = inner.info.clone();
        info.buffer_start = inner.ring.start();
        info.buffer_end = inner.ring.end();
        info.clients = inner.clients.values().map(|s| s.desc.clone()).collect();
        info.clients.sort_by(|a, b| a.client_id.cmp(&b.client_id));
        info
    }

    fn notify(&self, inner: &mut Inner, significant: bool) {
        if !significant && inner.last_notify.elapsed() < ACTIVITY_NOTIFY_INTERVAL {
            inner.unpublished = true;
            return;
        }
        inner.last_notify = Instant::now();
        inner.unpublished = false;
        let snap = self.snapshot(inner);
        self.info_tx.send_replace(snap);
    }
}

/// Session info goes out whole in one frame (and in every list of
/// sessions), so what clients store in it is kept small.
const MAX_NAME: usize = 256;
const MAX_UI_KEY: usize = 128;
const MAX_UI_VALUE: usize = 4096;
const MAX_UI_KEYS: usize = 128;

/// `text` cut to at most `max` bytes, at a character boundary.
fn cap_text(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// Puts the command to bring back in the session's metadata. Returns whether it changed.
fn publish_resume(inner: &mut Inner) -> bool {
    let chosen = inner.resume.as_ref().and_then(|r| r.chosen(&System)).and_then(swarm_proto::ResumeRecord::encode);
    if chosen.as_ref() == inner.info.ui.get(swarm_proto::META_RESUME) {
        return false;
    }
    match chosen {
        Some(c) => inner.info.ui.insert(swarm_proto::META_RESUME.into(), c),
        None => inner.info.ui.remove(swarm_proto::META_RESUME),
    };
    true
}

/// Applies UI metadata changes: an empty value removes the key; oversized
/// keys and keys past the limit are ignored, long values cut.
fn apply_ui(ui: &mut std::collections::BTreeMap<String, String>, update: std::collections::BTreeMap<String, String>) {
    for (k, v) in update {
        if v.is_empty() {
            ui.remove(&k);
        } else if k.len() <= MAX_UI_KEY && (ui.contains_key(&k) || ui.len() < MAX_UI_KEYS) {
            ui.insert(k, cap_text(v, MAX_UI_VALUE));
        }
    }
}

/// A close-on-exec duplicate of `fd`.
pub(crate) fn dup_fd(fd: RawFd) -> Result<OwnedFd> {
    let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if dup < 0 {
        return Err(std::io::Error::last_os_error()).context("dup");
    }
    Ok(unsafe { OwnedFd::from_raw_fd(dup) })
}

/// Waits up to `timeout` for `fd` to be readable. `select`, not `poll`:
/// macOS's `poll` doesn't support terminal devices.
fn wait_readable(fd: RawFd, timeout: Duration) -> std::io::Result<bool> {
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        libc::FD_SET(fd, &mut set);
        let mut tv = libc::timeval {
            tv_sec: timeout.as_secs() as _,
            tv_usec: timeout.subsec_micros() as _,
        };
        let rc = libc::select(fd + 1, &mut set, std::ptr::null_mut(), std::ptr::null_mut(), &mut tv);
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(rc > 0)
    }
}

/// Waits until child `pid` has exited, leaving it unreaped (a zombie), so its
/// pid can't be reused yet and its status is still there for `wait_for`.
fn wait_exited(pid: u32) {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}

fn wait_for(pid: u32) -> (Option<i32>, Option<i32>) {
    let mut status: libc::c_int = 0;
    loop {
        let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        if rc == pid as libc::pid_t {
            break;
        }
        if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return (None, None);
    }
    if libc::WIFEXITED(status) {
        (Some(libc::WEXITSTATUS(status)), None)
    } else if libc::WIFSIGNALED(status) {
        (None, Some(libc::WTERMSIG(status)))
    } else {
        (None, None)
    }
}

#[cfg(target_os = "macos")]
fn process_name(pid: libc::pid_t) -> Option<String> {
    let mut buf = [0u8; 256];
    let n = unsafe { libc::proc_name(pid, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
    if n <= 0 {
        return short_process_name(pid);
    }
    Some(String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// The first 15 bytes of a process's name. Unlike `proc_name`, this answers for
/// another user's process too (`top` and `sudo` run as root): without a name, a
/// session running one would look like an idle shell.
#[cfg(target_os = "macos")]
fn short_process_name(pid: libc::pid_t) -> Option<String> {
    /// `struct proc_bsdshortinfo` in <sys/proc_info.h>.
    #[repr(C)]
    struct ShortInfo {
        pid_ppid_pgid_status: [u32; 4],
        comm: [u8; 16],
        flags_ids_reserved: [u32; 8],
    }
    const PROC_PIDT_SHORTBSDINFO: libc::c_int = 13;
    let mut info: ShortInfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<ShortInfo>() as libc::c_int;
    let n = unsafe { libc::proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, 0, &mut info as *mut ShortInfo as *mut libc::c_void, size) };
    let len = info.comm.iter().position(|&b| b == 0).unwrap_or(info.comm.len());
    (n == size && len > 0).then(|| String::from_utf8_lossy(&info.comm[..len]).into_owned())
}

#[cfg(not(target_os = "macos"))]
fn process_name(pid: libc::pid_t) -> Option<String> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(s.trim_end().to_string())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    /// `proc_name` says nothing about a process of another user.
    #[test]
    fn names_a_process_of_another_user() {
        assert_eq!(super::process_name(1).as_deref(), Some("launchd"));
        assert_eq!(super::short_process_name(1).as_deref(), Some("launchd"));
        assert_eq!(super::process_name(i32::MAX), None);
    }
}
