//! Tells iPads that a session waits (opt-in, docs/IPAD.md §9): the app on one can't be reached
//! while iOS has it suspended, except through Apple's push service.
//!
//! An iPad registers itself over its own connection (`swarmd push add`), with a ticket from a
//! relay that can pass messages on to it. The daemon then posts to that relay: which session, by
//! the ids only that iPad knows names for, and whether it waits, is done or failed. Never names,
//! folders, messages or output.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use swarm_proto::{now_ms, paths, ProgramStatus, SessionId, StatusState};
use tokio::io::AsyncWriteExt;

use crate::registry::Registry;

/// More iPads than one person has.
const MAX_DEVICES: usize = 16;
/// The counts of a Live Activity are sent at most this often.
const COUNTS_EVERY: Duration = Duration::from_secs(5);
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// An iPad to tell.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// The iPad's name for itself; adding it again replaces it.
    pub id: String,
    /// The relay's address.
    pub relay: String,
    /// What the relay needs to reach the iPad. Only the relay can read it.
    pub ticket: String,
    /// What the iPad calls this host.
    pub host: String,
    /// When a program waits for the user. Without this there's only the Live Activity.
    #[serde(default = "yes")]
    pub waits: bool,
    /// Also when a program is done or has failed.
    #[serde(default)]
    pub done: bool,
    /// How long something has to wait before it's worth a notification: the user may be right there.
    #[serde(default = "default_wait")]
    pub wait_s: u64,
    /// The ticket of a Live Activity that shows this host's counts.
    #[serde(default)]
    pub activity: Option<String>,
}

fn yes() -> bool {
    true
}

fn default_wait() -> u64 {
    10
}

impl Device {
    fn check(&self) -> Result<()> {
        let plain = |s: &str, max: usize| !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
        if !plain(&self.id, 64) || !plain(&self.host, 64) {
            bail!("the ids may have letters, digits, - and _ only");
        }
        if !plain(&self.ticket, 2048) || self.activity.as_deref().is_some_and(|t| !plain(t, 2048)) {
            bail!("that isn't a relay's ticket");
        }
        // Not encrypted only to this machine itself, for tests.
        let safe = self.relay.starts_with("https://") || self.relay.starts_with("http://127.0.0.1:");
        if !safe || self.relay.len() > 256 || !self.relay.bytes().all(|b| b.is_ascii_graphic()) || self.relay.contains(['@', '?', '#', '[', '{']) {
            bail!("the relay needs an https:// address");
        }
        if self.wait_s > 3600 {
            bail!("wait_s is at most 3600");
        }
        Ok(())
    }
}

fn path() -> PathBuf {
    paths::state_dir().join("push.json")
}

fn devices() -> Vec<Device> {
    let read = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice::<Vec<Device>>(&b).ok()).unwrap_or_default();
    read.into_iter().filter(|d| d.check().is_ok()).collect()
}

/// Changes the list with the file locked: the daemon and commands both do.
fn change(with: impl FnOnce(&mut Vec<Device>)) -> Result<()> {
    paths::ensure_private_dir(&paths::state_dir())?;
    let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(path().with_extension("lock"))?;
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) } != 0 {
        bail!("{}", std::io::Error::last_os_error());
    }
    let mut all = devices();
    with(&mut all);
    paths::write_private(&path(), &serde_json::to_vec_pretty(&all)?).with_context(|| format!("write {}", path().display()))
}

/// `swarmd push add`: the device as JSON on standard input, where other users' `ps` doesn't show it.
pub fn add() -> Result<()> {
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(std::io::stdin(), 16 * 1024), &mut text)?;
    let new: Device = serde_json::from_str(&text).context("expected a device as JSON")?;
    new.check()?;
    let mut full = false;
    change(|all| {
        all.retain(|d| d.id != new.id);
        full = all.len() >= MAX_DEVICES;
        if !full {
            all.push(new);
        }
    })?;
    if full {
        bail!("{MAX_DEVICES} devices are registered already: remove one with swarmd push rm");
    }
    Ok(())
}

pub fn remove(id: &str) -> Result<()> {
    change(|all| all.retain(|d| d.id != id))
}

pub fn list() {
    for d in devices() {
        println!("{}  {}{}", d.id, d.relay, if d.done { "  also when done" } else { "" });
    }
}

/// Sends a notification now, to see whether it arrives.
pub async fn test(id: &str) -> Result<()> {
    let device = devices().into_iter().find(|d| d.id == id).context("no such device (see swarmd push ls)")?;
    match post(&device, &alert(&device, "test", "test")).await {
        Sent::Yes => Ok(()),
        Sent::Gone => {
            remove(id)?;
            bail!("the device doesn't take notifications any more; it was removed")
        }
        Sent::No(why) => bail!(why),
    }
}

#[derive(Serialize)]
struct Alert<'a> {
    ticket: &'a str,
    host: &'a str,
    session: &'a str,
    kind: &'a str,
}

#[derive(Serialize)]
struct CountsMessage<'a> {
    ticket: &'a str,
    #[serde(flatten)]
    counts: Counts,
}

fn alert(device: &Device, session: &str, kind: &str) -> Vec<u8> {
    serde_json::to_vec(&Alert { ticket: &device.ticket, host: &device.host, session, kind }).unwrap_or_default()
}

/// How many programs wait, work and are done.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    waiting: u32,
    working: u32,
    done: u32,
}

/// What a program wants the user to know, and since when.
type News = (StatusState, u64);

/// Decides what's worth telling, apart from clocks and the network.
#[derive(Default)]
struct Watch {
    /// When the daemon started: what's older was told by the one before it.
    since_ms: u64,
    now: HashMap<SessionId, News>,
}

impl Watch {
    /// The session's status changed. Returns what to tell if it stays like this.
    fn changed(&mut self, id: &str, status: &ProgramStatus) -> Option<News> {
        let Some((state, at)) = status.headline().map(|r| (r.state, r.updated_ms)) else {
            self.now.remove(id);
            return None;
        };
        // Another progress or message of the same wait is no news.
        if self.now.get(id).is_some_and(|n| n.0 == state && (state == StatusState::Blocked || n.1 == at)) {
            return None;
        }
        self.now.insert(id.to_string(), (state, at));
        let told = matches!(state, StatusState::Blocked | StatusState::Done | StatusState::Error);
        (told && at >= self.since_ms).then_some((state, at))
    }

    /// Whether `news` still holds: not answered or seen meanwhile.
    fn holds(&self, id: &str, news: News) -> bool {
        self.now.get(id) == Some(&news)
    }

    fn counts(&self) -> Counts {
        let count = |s: &[StatusState]| self.now.values().filter(|n| s.contains(&n.0)).count() as u32;
        Counts { waiting: count(&[StatusState::Blocked]), working: count(&[StatusState::Working]), done: count(&[StatusState::Done, StatusState::Error]) }
    }
}

fn lock(watch: &Mutex<Watch>) -> MutexGuard<'_, Watch> {
    watch.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Follows the sessions for as long as the daemon runs.
pub async fn run(registry: Arc<Registry>) {
    use tokio::sync::broadcast::error::RecvError;
    let mut changes = registry.subscribe_status();
    let mut sessions = registry.subscribe();
    let watch = Arc::new(Mutex::new(Watch { since_ms: now_ms(), ..Default::default() }));
    for (id, status) in registry.statuses() {
        lock(&watch).changed(&id, &status);
    }
    let mut counted = Counts::default();
    let mut tick = tokio::time::interval(COUNTS_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let changed = tokio::select! {
            c = changes.recv() => match c {
                Ok(c) => vec![c],
                Err(RecvError::Lagged(_)) => registry.statuses(),
                Err(RecvError::Closed) => return,
            },
            e = sessions.recv() => match e {
                // A session that's gone waits for nobody.
                Ok(swarm_proto::SessionEvent::Removed { id }) => vec![(id, ProgramStatus::default())],
                Err(RecvError::Closed) => return,
                _ => continue,
            },
            _ = tick.tick() => {
                let counts = lock(&watch).counts();
                if counts != counted {
                    counted = counts;
                    tokio::spawn(send_counts(counts));
                }
                continue;
            }
        };
        for (id, status) in changed {
            let Some(news) = lock(&watch).changed(&id, &status) else { continue };
            let kind = match news.0 {
                StatusState::Blocked => status.headline().and_then(|r| r.kind).map_or("waiting", |k| k.as_str()),
                StatusState::Error => "failed",
                _ => "done",
            };
            for device in devices().into_iter().filter(|d| d.waits && (d.done || news.0 == StatusState::Blocked)) {
                let (watch, id) = (watch.clone(), id.clone());
                tokio::spawn(async move {
                    let holds = || lock(&watch).holds(&id, news);
                    tokio::time::sleep(Duration::from_secs(device.wait_s)).await;
                    if holds() {
                        tell(&device, &alert(&device, &id, kind), holds).await;
                    }
                });
            }
        }
    }
}

/// Sends a notification, and once more if that fails and it still matters by then.
async fn tell(device: &Device, message: &[u8], holds: impl Fn() -> bool) {
    for last in [false, true] {
        match post(device, message).await {
            Sent::Yes => return,
            Sent::Gone => {
                tracing::info!(device = %device.id, "doesn't take notifications any more");
                let _ = change(|all| all.retain(|d| d.ticket != device.ticket));
                return;
            }
            Sent::No(why) => tracing::warn!(device = %device.id, "no notification: {why}"),
        }
        if last {
            return;
        }
        tokio::time::sleep(RETRY_AFTER).await;
        if !holds() {
            return;
        }
    }
}

async fn send_counts(counts: Counts) {
    for mut device in devices() {
        let Some(ticket) = device.activity.take() else { continue };
        let message = serde_json::to_vec(&CountsMessage { ticket: &ticket, counts }).unwrap_or_default();
        if matches!(post(&device, &message).await, Sent::Gone) {
            let _ = change(|all| all.iter_mut().filter(|d| d.activity.as_ref() == Some(&ticket)).for_each(|d| d.activity = None));
        }
    }
}

enum Sent {
    Yes,
    /// The ticket is no good any more.
    Gone,
    No(String),
}

/// Posts to the device's relay with the host's `curl`, so that the daemon needs no TLS of its own.
async fn post(device: &Device, message: &[u8]) -> Sent {
    let url = format!("{}/v1/push", device.relay.trim_end_matches('/'));
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-q", "-sS", "--max-time", "20", "--globoff", "-o", "/dev/null", "-w", "%{http_code}", "-H", "content-type: application/json", "--data-binary", "@-", "--", &url]);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let sent = async {
        let mut child = cmd.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // One that failed already says why itself.
            let _ = stdin.write_all(message).await;
        }
        child.wait_with_output().await
    };
    let out = match tokio::time::timeout(Duration::from_secs(25), sent).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Sent::No(format!("curl: {e}")),
        Err(_) => return Sent::No("the relay didn't answer".into()),
    };
    match String::from_utf8_lossy(&out.stdout).trim() {
        "200" | "204" => Sent::Yes,
        "410" => Sent::Gone,
        "" | "000" => Sent::No(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        code => Sent::No(format!("the relay answered {code}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swarm_proto::StatusRecord;

    fn status(state: StatusState, at: u64, msg: &str) -> ProgramStatus {
        let r = StatusRecord { id: String::new(), state, kind: None, progress: None, app: None, title: None, msg: Some(msg.into()), updated_ms: at };
        ProgramStatus { records: vec![r], ..Default::default() }
    }

    #[test]
    fn only_news_is_told_and_only_while_it_holds() {
        use StatusState::*;
        let mut w = Watch { since_ms: 100, ..Default::default() };
        assert_eq!(w.changed("old", &status(Blocked, 50, "")), None, "the daemon before this one told that");
        assert_eq!(w.changed("a", &status(Working, 110, "")), None);
        let news = w.changed("a", &status(Blocked, 120, "may I?")).expect("news");
        assert_eq!(w.changed("a", &status(Blocked, 130, "may I, please?")), None, "still the same wait");
        assert!(w.holds("a", news));
        assert_eq!(w.counts(), Counts { waiting: 2, working: 0, done: 0 });
        w.changed("a", &status(Working, 140, ""));
        assert!(!w.holds("a", news), "answered");
        let again = w.changed("a", &status(Blocked, 145, "")).expect("news");
        assert!(w.holds("a", again) && !w.holds("a", news), "another wait");
        let done = w.changed("a", &status(Done, 150, "")).expect("news");
        w.changed("a", &ProgramStatus::default());
        assert!(!w.holds("a", done), "seen");
        assert_eq!(w.counts(), Counts { waiting: 1, working: 0, done: 0 });
    }

    #[test]
    fn a_device_needs_a_safe_relay_and_plain_ids() {
        let good = Device { id: "i-1".into(), relay: "https://relay.example/x".into(), ticket: "abc_-9".into(), host: "h".into(), waits: true, done: false, wait_s: 10, activity: None };
        assert!(good.check().is_ok());
        for relay in ["http://relay.example", "https://u@x", "https://x y", "file:///etc/passwd", "http://127.0.0.1.example:1", "https://x/{a,b}", "-K/etc/x"] {
            let bad = Device { relay: relay.into(), ..good.clone() };
            assert!(bad.check().is_err(), "{relay}");
        }
        assert!(Device { ticket: "a b".into(), ..good.clone() }.check().is_err());
        assert!(Device { host: "../x".into(), ..good }.check().is_err());
    }
}
