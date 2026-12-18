//! What the iPad app links: a connection to a host's `swarmd` over SSH, its sessions, and
//! attachments to them. Swift calls it through UniFFI.
//!
//! Connections don't reconnect by themselves. iOS suspends the app and its sockets, so the app
//! decides when to connect again, and attaches from the last output it showed to get only what it
//! missed.

mod agents;
mod diff;
mod extras;
mod host;
mod push;
mod ssh;

use std::sync::Arc;
use std::time::Duration;

use swarm_client::swarm_proto::{AttachMode, CreateOpts, ProgramStatus, SessionInfo, SessionState, Size, StatusState};
use swarm_client::{Attachment, Client, EolMarkFilter, StreamEvent};
use tokio::sync::mpsc;

pub use agents::{Agent, Changes, Diff, Look, Merged, NewAgent, Repository};
pub use diff::{DiffFile, DiffLine, FileChange, LineKind};
pub use extras::{ActionInput, ExportKind, HostAction, LayoutPane, StartedLayout};
pub use push::PushDevice;
pub use host::{Found, Forward, HostChange, HostInfo, PortInfo};

uniffi::setup_scaffolding!();

/// Where to connect. The host key is the one the user trusted earlier, as an OpenSSH public key
/// line; without it, connecting fails with [`ConnectError::UnknownHostKey`].
#[derive(uniffi::Record, Clone, Debug)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub trusted_host_key: Option<String>,
}

#[derive(uniffi::Error, thiserror::Error, Debug)]
pub enum ConnectError {
    #[error("can't reach the host: {reason}")]
    Unreachable { reason: String },
    /// Show the fingerprint; to trust the host, connect again with `host_key`.
    #[error("the host's key isn't known: {fingerprint}")]
    UnknownHostKey { host_key: String, fingerprint: String },
    #[error("the host's key has changed: {fingerprint}")]
    HostKeyChanged { fingerprint: String },
    /// `password`: the host takes passwords too, so [`add_key`] can put the key there.
    #[error("the host doesn't accept this iPad's key")]
    NotAuthorized { password: bool },
    #[error("wrong password")]
    WrongPassword,
    /// [`add_key`] or [`install_daemon`] couldn't do its work on the host.
    #[error("{reason}")]
    SetupFailed { reason: String },
    /// [`install_daemon`] can put it there.
    #[error("swarmd isn't installed on the host")]
    DaemonMissing,
    #[error("swarmd didn't start on the host: {reason}")]
    NoDaemon { reason: String },
    #[error("key: {reason}")]
    BadKey { reason: String },
}

#[derive(uniffi::Error, thiserror::Error, Debug)]
pub enum SwarmError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl From<anyhow::Error> for SwarmError {
    fn from(e: anyhow::Error) -> Self {
        SwarmError::Failed { reason: format!("{e:#}") }
    }
}

#[derive(uniffi::Error, thiserror::Error, Debug)]
pub enum SignError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for SignError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        SignError::Failed { reason: e.reason }
    }
}

/// The device's P-256 key. `sign` hashes `data` with SHA-256 and returns `r ‖ s`, 64 bytes.
#[uniffi::export(with_foreign)]
pub trait KeySigner: Send + Sync {
    fn sign(&self, data: Vec<u8>) -> Result<Vec<u8>, SignError>;
}

/// Told when the connection's sessions change. Called from a background thread.
#[uniffi::export(with_foreign)]
pub trait ConnectionListener: Send + Sync {
    /// A session or its status changed: list them again.
    fn on_change(&self);
    fn on_closed(&self);
}

/// What an attachment shows. Called in order from the attachment's own thread, which waits for
/// each call, so a slow terminal slows the stream instead of filling memory.
#[uniffi::export(with_foreign)]
pub trait TerminalListener: Send + Sync {
    /// Start from an empty terminal: a replay from the beginning follows.
    fn on_reset(&self);
    /// `replay`: history. Nothing the terminal answers to it may be sent to the session.
    /// `end`: where `data` ends in the session's output. Attaching again with it as
    /// `resume_from` continues right after `data`.
    fn on_output(&self, data: Vec<u8>, end: u64, replay: bool);
    fn on_exited(&self, code: Option<i32>, signal: Option<i32>);
    /// The attachment ended, and not by [`Terminal::detach`].
    fn on_closed(&self, reason: String);
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Error,
    Blocked,
}

impl From<StatusState> for ProgramState {
    fn from(state: StatusState) -> Self {
        match state {
            StatusState::Idle => ProgramState::Idle,
            StatusState::Working => ProgramState::Working,
            StatusState::Done => ProgramState::Done,
            StatusState::Error => ProgramState::Error,
            StatusState::Blocked => ProgramState::Blocked,
        }
    }
}

/// What the program in a session says about itself (a coding agent, usually).
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub app: Option<String>,
    pub state: ProgramState,
    /// `permission`, `question` or `auth`, when blocked.
    pub waits_for: Option<String>,
    pub progress: Option<u8>,
    pub message: Option<String>,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub cwd: Option<String>,
    pub foreground: Option<String>,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub created_ms: u64,
    pub last_output_ms: u64,
    /// Other clients attached now, by name.
    pub clients: Vec<String>,
    pub program: Option<Program>,
    pub agent: Option<Agent>,
    /// Sessions with the same group are shown together, here and in the Mac app.
    pub group: Option<String>,
    /// Short texts scripts on the host put on the session.
    pub badge: Option<String>,
    pub segments: Vec<String>,
}

/// Text scripts set, on one line and not too long.
fn label(text: &str, max: usize) -> Option<String> {
    let clean: String = text.trim().chars().filter(|c| !c.is_control()).collect();
    let mut short: String = clean.chars().take(max).collect();
    if clean.chars().count() > max {
        short.push('…');
    }
    (!short.is_empty()).then_some(short)
}

/// The name given to a session, else its folder's, else its program's: as the Mac app has it.
fn display_name(info: &SessionInfo) -> String {
    let folder = info.cwd.as_deref().and_then(|c| c.trim_end_matches('/').rsplit('/').next()).filter(|f| !f.is_empty() && *f != "~");
    match (info.name.as_deref().filter(|n| !n.is_empty()), folder) {
        (Some(name), _) => name.into(),
        (None, Some(folder)) => folder.into(),
        (None, None) => info.display_name().into(),
    }
}

impl Session {
    fn new(info: SessionInfo, status: Option<&ProgramStatus>) -> Session {
        Session {
            agent: agents::agent(&info, status),
            name: display_name(&info),
            group: info.ui.get("group").and_then(|g| label(g, 60)),
            badge: info.ui.get("badge").and_then(|b| label(b, 24)),
            segments: info.ui.iter().filter(|(k, _)| k.strip_prefix("segment.").is_some_and(|n| !n.contains('.'))).filter_map(|(_, v)| label(v, 40)).collect(),
            running: info.is_running(),
            exit_code: match info.state {
                SessionState::Exited { code, .. } => code,
                SessionState::Running => None,
            },
            id: info.id,
            cwd: info.cwd,
            foreground: info.foreground,
            created_ms: info.created_ms,
            last_output_ms: info.last_output_ms,
            clients: info.clients.into_iter().map(|c| c.name).collect(),
            program: status.and_then(program),
        }
    }
}

/// Whether `info` is an interactive shell that was exited, rather than a program that ended,
/// was killed or still runs. The Mac app's rule.
fn is_exited_shell(info: &SessionInfo) -> bool {
    matches!(info.state, SessionState::Exited { code: Some(_), .. }) && runs_a_shell(&info.command)
}

/// Whether a session's command is an interactive shell rather than a program run in one: the
/// login shell (no command), a shell given no `-c`, or the `<shell> -c "exec … <shell> …"` the
/// Mac app starts terminals with.
fn runs_a_shell(command: &[String]) -> bool {
    const SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "dash", "ksh", "mksh", "tcsh", "csh", "nu", "pwsh", "elvish", "xonsh"];
    let is_shell = |word: &str| {
        let word = word.trim_matches(|c| c == '\'' || c == '"');
        let name = word.rsplit('/').next().unwrap_or(word).trim_start_matches('-');
        SHELLS.contains(&name)
    };
    let Some(program) = command.first() else { return true };
    if !is_shell(program) {
        return false;
    }
    if command.iter().any(|a| a == "-NoExit") {
        return true;
    }
    let Some(at) = command.iter().position(|a| a == "-c") else { return true };
    let Some(script) = command.get(at + 1).and_then(|s| s.strip_prefix("exec ")) else { return false };
    let mut words = script.split_whitespace();
    while let Some(word) = words.next() {
        match word {
            "-a" => {
                words.next();
            }
            _ => return is_shell(word),
        }
    }
    false
}

/// The record to show for a session: one that waits for the user before any other, then the
/// program's own, then the newest.
fn program(status: &ProgramStatus) -> Option<Program> {
    let r = status
        .records
        .iter()
        .max_by_key(|r| (r.state == StatusState::Blocked, r.id.is_empty(), r.updated_ms))?;
    Some(Program {
        app: r.app.clone(),
        state: r.state.into(),
        waits_for: r.kind.map(|k| k.as_str().to_string()),
        progress: r.progress,
        message: r.msg.clone(),
    })
}

#[derive(uniffi::Record, Clone, Debug)]
pub struct Daemon {
    pub version: String,
    pub hostname: String,
    pub os: String,
}

/// The line to add to a host's `~/.ssh/authorized_keys` for the device key `x963` (the
/// uncompressed P-256 point).
#[uniffi::export]
pub fn authorized_key(x963: Vec<u8>, comment: String) -> Result<String, ConnectError> {
    // One line, whatever the device is called.
    let comment: String = comment.chars().filter(|c| !c.is_control()).collect();
    ssh::public_key(&x963, &comment)?
        .to_openssh()
        .map_err(|e| ConnectError::BadKey { reason: e.to_string() })
}

/// Adds the device key `x963` to the user's `authorized_keys` on `target`, logging in with
/// `password` this once. The host's key has to be trusted already. `comment` ends the key's line.
#[uniffi::export(async_runtime = "tokio")]
pub async fn add_key(target: Target, password: String, x963: Vec<u8>, comment: String) -> Result<(), ConnectError> {
    ssh::add_key(&target, &password, &authorized_key(x963, comment)?).await
}

/// Installs `swarmd` for the user on a Linux `target` that has none: the host downloads the
/// release, which must have the hash known here. Ask the user first.
#[uniffi::export(async_runtime = "tokio")]
pub async fn install_daemon(target: Target, x963: Vec<u8>, signer: Arc<dyn KeySigner>) -> Result<(), ConnectError> {
    ssh::install_daemon(&target, &x963, signer).await
}

/// Connects to `target` and its `swarmd`, starting the daemon if it isn't running.
#[uniffi::export(async_runtime = "tokio")]
pub async fn connect(
    target: Target,
    x963: Vec<u8>,
    signer: Arc<dyn KeySigner>,
    listener: Arc<dyn ConnectionListener>,
) -> Result<Arc<Connection>, ConnectError> {
    let link = ssh::Link::open(&target, &x963, signer).await?;
    let client = link.client.clone();
    let refused = |e: anyhow::Error| ConnectError::NoDaemon { reason: format!("{e:#}") };
    let mut events = client.subscribe().await.map_err(refused)?;
    let mut statuses = client.subscribe_status().await.map_err(refused)?;
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            // Falling behind is fine: the app lists everything again anyway.
            let more = tokio::select! {
                e = events.recv() => !matches!(e, Err(RecvError::Closed)),
                s = statuses.recv() => !matches!(s, Err(RecvError::Closed)),
                _ = client.closed() => false,
                _ = lost(&client) => false,
            };
            if !more {
                break;
            }
            listener.on_change();
        }
        listener.on_closed();
    });
    Ok(Arc::new(Connection { link, rt: tokio::runtime::Handle::current() }))
}

/// Resolves when the daemon stops answering, which is also when the link is gone.
async fn lost(client: &Client) {
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if !answers(client, Duration::from_secs(10)).await {
            client.close();
            return;
        }
    }
}

async fn answers(client: &Client, within: Duration) -> bool {
    matches!(tokio::time::timeout(within, client.ping()).await, Ok(Ok(())))
}

#[derive(uniffi::Object)]
pub struct Connection {
    link: ssh::Link,
    rt: tokio::runtime::Handle,
}

#[uniffi::export(async_runtime = "tokio")]
impl Connection {
    pub fn daemon(&self) -> Daemon {
        let d = self.link.client.daemon();
        Daemon { version: d.version.clone(), hostname: d.hostname.clone(), os: d.os.clone() }
    }

    /// Whether the host still answers, within three seconds. For coming back to the foreground.
    pub async fn is_alive(&self) -> bool {
        answers(&self.link.client, Duration::from_secs(3)).await
    }

    /// Every session, those waiting for the user first, then the newest. Not by
    /// activity: rows would change places under the user's finger.
    pub async fn sessions(&self) -> Result<Vec<Session>, SwarmError> {
        let (infos, statuses) = tokio::try_join!(self.link.client.list(), self.link.client.status())?;
        let mut sessions: Vec<Session> = infos
            .into_iter()
            // As in the Mac app: a shell that was exited is done with, though the daemon keeps it a while.
            .filter(|info| !is_exited_shell(info))
            .map(|info| {
                let status = statuses.iter().find(|(id, _)| *id == info.id).map(|(_, s)| s);
                Session::new(info, status)
            })
            .collect();
        let waits = |s: &Session| s.program.as_ref().is_some_and(|p| p.state == ProgramState::Blocked);
        // Ids sort by when the session was made.
        sessions.sort_by(|a, b| (waits(b), b.running, &b.id).cmp(&(waits(a), a.running, &a.id)));
        Ok(sessions)
    }

    /// Starts a login shell in a new session, in folder `cwd` and group `group` if given.
    pub async fn create_shell(&self, cols: u16, rows: u16, cwd: Option<String>, group: Option<String>) -> Result<Session, SwarmError> {
        let mut opts = CreateOpts { size: Size { cols, rows }, cwd, ..Default::default() };
        opts.ui.extend(group.map(|g| ("group".to_string(), g)));
        Ok(Session::new(self.link.client.create(opts).await?, None))
    }

    /// Attaches to session `id` and gives it this size. `resume_from` is the end of the
    /// last output an earlier attachment gave a terminal that still shows it. `watch`: only
    /// show it, without typing or resizing.
    pub async fn attach(
        &self,
        id: String,
        cols: u16,
        rows: u16,
        resume_from: Option<u64>,
        watch: bool,
        listener: Arc<dyn TerminalListener>,
    ) -> Result<Arc<Terminal>, SwarmError> {
        // Someone who only watches has no say in the size.
        let size = (!watch).then_some(Size { cols, rows });
        let mode = resume_from.map_or(AttachMode::Full, AttachMode::ResumeFrom);
        let att = self.link.client.attach(&id, mode, size, watch).await?;
        let (commands, inbox) = mpsc::unbounded_channel();
        let run = Run { client: self.link.client.clone(), id, size, shown: att.replay_from, listener };
        let reset = resume_from != Some(att.replay_from);
        // A thread of its own: the listener's calls may take a while (parsing a long replay).
        let rt = self.rt.clone();
        std::thread::Builder::new()
            .name("swarm-terminal".into())
            .spawn(move || rt.block_on(run.run(att, reset, inbox)))
            .map_err(|e| SwarmError::Failed { reason: e.to_string() })?;
        Ok(Arc::new(Terminal { commands }))
    }

    pub async fn close(&self) {
        self.link.close().await;
    }
}

enum Command {
    Input(Vec<u8>),
    Resize(Size),
    Detach,
}

/// One attachment. The calls return at once and keep their order.
#[derive(uniffi::Object)]
pub struct Terminal {
    commands: mpsc::UnboundedSender<Command>,
}

#[uniffi::export]
impl Terminal {
    pub fn input(&self, data: Vec<u8>) {
        let _ = self.commands.send(Command::Input(data));
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.commands.send(Command::Resize(Size { cols, rows }));
    }

    /// Stops showing the session, which keeps running.
    pub fn detach(&self) {
        let _ = self.commands.send(Command::Detach);
    }
}

struct Run {
    client: Client,
    id: String,
    /// `None`: only watching.
    size: Option<Size>,
    /// The end of the output received so far.
    shown: u64,
    listener: Arc<dyn TerminalListener>,
}

impl Run {
    async fn run(mut self, mut att: Attachment, reset: bool, mut inbox: mpsc::UnboundedReceiver<Command>) {
        // zsh's partial-line mark leaves a stray `%` when replayed at another width.
        let mut marks = EolMarkFilter::default();
        if reset {
            self.listener.on_reset();
        }
        loop {
            tokio::select! {
                ev = att.recv() => match ev {
                    Some(StreamEvent::Output { offset, data, replay }) => {
                        // A mark cut off by the end of the replay is history too.
                        if !replay {
                            self.flush(&mut marks);
                        }
                        self.shown = offset + data.len() as u64;
                        let data = if replay { marks.push(&data) } else { data };
                        if !data.is_empty() {
                            self.listener.on_output(data, self.shown, replay);
                        }
                    }
                    Some(StreamEvent::Exited { code, signal }) => {
                        self.flush(&mut marks);
                        return self.listener.on_exited(code, signal);
                    }
                    Some(StreamEvent::Lagged { resume_at }) => {
                        self.flush(&mut marks);
                        let from = resume_at.min(self.shown);
                        match self.client.attach(&self.id, AttachMode::ResumeFrom(from), self.size, self.size.is_none()).await {
                            Ok(again) => {
                                if again.replay_from != from {
                                    self.listener.on_reset();
                                }
                                att = again;
                            }
                            Err(e) => return self.listener.on_closed(format!("{e:#}")),
                        }
                    }
                    Some(StreamEvent::Closed { reason }) => {
                        self.flush(&mut marks);
                        return self.listener.on_closed(reason);
                    }
                    None => {
                        self.flush(&mut marks);
                        return self.listener.on_closed("the connection was lost".into());
                    }
                },
                command = inbox.recv() => {
                    let sent = match command {
                        Some(Command::Input(_) | Command::Resize(_)) if self.size.is_none() => Ok(()),
                        Some(Command::Input(data)) => att.input(data).await,
                        Some(Command::Resize(size)) => {
                            self.size = Some(size);
                            att.resize(size).await
                        }
                        Some(Command::Detach) | None => {
                            self.flush(&mut marks);
                            let _ = att.detach().await;
                            return;
                        }
                    };
                    if sent.is_err() {
                        return self.listener.on_closed("the connection was lost".into());
                    }
                }
            }
        }
    }

    /// Shows what the mark filter still holds.
    fn flush(&self, marks: &mut EolMarkFilter) {
        let held = marks.finish();
        if !held.is_empty() {
            self.listener.on_output(held, self.shown, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::runs_a_shell;

    fn words(s: &[&str]) -> Vec<String> {
        s.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn shells_and_programs() {
        assert!(runs_a_shell(&[]), "the login shell");
        assert!(runs_a_shell(&words(&["-bash"])));
        assert!(runs_a_shell(&words(&["/bin/zsh", "-l"])));
        assert!(runs_a_shell(&words(&["/bin/zsh", "-c", "exec -a -zsh /bin/zsh"])), "the Mac app's terminals");
        assert!(!runs_a_shell(&words(&["/bin/sh", "-c", "make test"])), "a command run in a shell");
        assert!(!runs_a_shell(&words(&["claude"])));
    }
}
