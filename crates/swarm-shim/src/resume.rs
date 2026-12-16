//! Program resume: the command that brings the program in a session back after a reboot, as the
//! program itself reports it with the Program Resume Protocol (OSC 7577).
//!
//! A report carries a hash made with a token that only programs started in the session know, so
//! text that is merely shown there (a file, a log, what a remote host prints) can't plant a
//! command. The report names the process it's for. Its record goes when that process ends, and
//! the record of a program wins over those of programs it started.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use swarm_proto::ResumeRecord;

/// The variable that gives programs the token.
pub const TOKEN_ENV: &str = "OSC7577_TOKEN";

/// How far a report's time may be from the clock, in seconds.
const WINDOW: u64 = 60;
/// How long a record outlives its program, so that one still counts whose program a shutdown
/// ended just before the session.
const KEPT_MS: u64 = 3_000;
const MAX_RECORDS: usize = 16;
const KEYS: [&str; 7] = ["pid", "time", "mac", "argv", "cwd", "clear", "need"];

/// What the system says about a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub parent: u32,
    pub uid: u32,
    /// When it started, in whatever unit the system counts: the same pid with another start is
    /// another process.
    pub started: u64,
}

/// The processes, as a report is checked against them.
pub trait Processes {
    fn get(&self, pid: u32) -> Option<Process>;
    fn cwd(&self, pid: u32) -> Option<String>;
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Record {
    pid: u32,
    started: u64,
    time: u64,
    command: ResumeRecord,
    /// When its process was found gone.
    gone_ms: Option<u64>,
}

/// The token and the records of one session. Goes along in an in-place update: the programs in
/// the session keep the token they were given.
#[derive(Serialize, Deserialize, Clone)]
pub struct Resume {
    token: String,
    records: Vec<Record>,
    /// The time of the last report accepted per process: an earlier one can't replace it.
    last: BTreeMap<u32, u64>,
}

impl Resume {
    /// `None` as root, which must not run commands that programs with fewer rights chose, or
    /// without a good source of randomness.
    pub fn new() -> Option<Resume> {
        if unsafe { libc::geteuid() } == 0 {
            return None;
        }
        let mut bytes = [0u8; 24];
        std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").ok()?, &mut bytes).ok()?;
        Some(Resume::with_token(swarm_proto::hex::encode(&bytes)))
    }

    fn with_token(token: String) -> Resume {
        Resume { token, records: Vec::new(), last: BTreeMap::new() }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Takes a report's body. `shell`: the session's first process, which the one it's for must
    /// be or descend from. Returns whether the records changed.
    pub fn report(&mut self, body: &[u8], now_ms: u64, shell: u32, processes: &impl Processes) -> bool {
        // What can't be verified has no effect at all.
        let Some(body) = std::str::from_utf8(body).ok().and_then(|b| self.verified(b)) else { return false };
        let value = |key: &str| body.split(':').find_map(|p| p.strip_prefix(key)?.strip_prefix('='));
        let number = |s: &str| (!s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u64>().ok()).flatten();
        let Some(time) = value("time").and_then(number).filter(|t| t.abs_diff(now_ms / 1000) <= WINDOW) else { return false };
        let Some(pid) = value("pid").and_then(number).and_then(|p| u32::try_from(p).ok()) else { return false };
        if self.last.get(&pid).is_some_and(|last| time < *last) {
            return false;
        }
        // From here on it's the program's word that its command changed: whatever is wrong with
        // the report, the old record doesn't hold any more.
        let before = self.records.clone();
        self.records.retain(|r| r.pid != pid);
        let uid = unsafe { libc::getuid() };
        match processes.get(pid).filter(|p| p.uid == uid && descends(pid, shell, processes)) {
            Some(process) => {
                self.last.retain(|p, _| processes.get(*p).is_some());
                self.last.insert(pid, time);
                if let Some(Some(mut command)) = parse(body) {
                    command.cwd = command.cwd.or_else(|| processes.cwd(pid));
                    if command.encode().is_some() {
                        self.records.push(Record { pid, started: process.started, time, command, gone_ms: None });
                        let extra = self.records.len().saturating_sub(MAX_RECORDS);
                        self.records.drain(..extra);
                    }
                }
            }
            None => tracing::debug!(pid, "a resume report for a process that isn't in this session"),
        }
        self.records != before
    }

    /// The body without its mac, if the mac is right.
    fn verified<'a>(&self, body: &'a str) -> Option<&'a str> {
        let (signed, mac) = body.rsplit_once(":mac=")?;
        let want = Sha256::new().chain_update(signed).chain_update(":").chain_update(&self.token).finalize();
        (mac == swarm_proto::hex::encode(&want)).then_some(signed)
    }

    /// Drops records whose process is gone. Returns whether the records changed.
    pub fn tidy(&mut self, now_ms: u64, processes: &impl Processes) -> bool {
        let before = self.records.len();
        for r in &mut self.records {
            let alive = processes.get(r.pid).is_some_and(|p| p.started == r.started);
            r.gone_ms = if alive { None } else { r.gone_ms.or(Some(now_ms)) };
        }
        self.records.retain(|r| r.gone_ms.is_none_or(|at| now_ms.saturating_sub(at) < KEPT_MS));
        self.records.len() != before
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The command to bring back: that of a program that no other reporting program started, the
    /// latest if there are several.
    pub fn chosen(&self, processes: &impl Processes) -> Option<&ResumeRecord> {
        let top = |r: &&Record| !self.records.iter().any(|other| other.pid != r.pid && descends(r.pid, other.pid, processes));
        self.records.iter().filter(top).max_by_key(|r| r.time).map(|r| &r.command)
    }
}

/// Whether `pid` is `ancestor` or was started by it, however far down.
fn descends(pid: u32, ancestor: u32, processes: &impl Processes) -> bool {
    let mut at = pid;
    for _ in 0..64 {
        if at == ancestor {
            return true;
        }
        match processes.get(at) {
            Some(p) if p.parent > 1 => at = p.parent,
            _ => return false,
        }
    }
    false
}

/// The command in a verified report: `Some(None)` is `clear`, `None` a report to reject.
fn parse(body: &str) -> Option<Option<ResumeRecord>> {
    let mut pairs: BTreeMap<&str, &str> = BTreeMap::new();
    for pair in body.split(':') {
        let (key, value) = pair.split_once('=')?;
        let key_ok = !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase());
        let value_ok = value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b));
        if !key_ok || !value_ok || pairs.insert(key, value).is_some() {
            return None;
        }
    }
    if pairs.get("need").is_some_and(|need| need.split(',').any(|k| !KEYS.contains(&k))) {
        return None;
    }
    match (pairs.get("argv"), pairs.get("clear")) {
        (None, Some(&"1")) => Some(None),
        (Some(argv), None) => {
            let argv = argv.split(',').map(text).collect::<Option<Vec<_>>>()?;
            let cwd = match pairs.get("cwd") {
                Some(cwd) => Some(text(cwd)?),
                None => None,
            };
            let command = ResumeRecord { argv, needs_cwd: cwd.is_some(), cwd };
            command.is_valid().then_some(Some(command))
        }
        _ => None,
    }
}

/// Standard base64 of UTF-8 text; padding may be left out, but not be wrong.
fn text(encoded: &str) -> Option<String> {
    let data = encoded.trim_end_matches('=');
    let padding = encoded.len() - data.len();
    if padding > 0 && (encoded.len() % 4 != 0 || padding > 2) {
        return None;
    }
    String::from_utf8(crate::status::base64_decode(data)?).ok()
}

/// The processes of this machine.
pub struct System;

#[cfg(target_os = "macos")]
impl Processes for System {
    fn get(&self, pid: u32) -> Option<Process> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
        (n == size).then(|| Process {
            parent: info.pbi_ppid,
            uid: info.pbi_uid,
            started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        })
    }

    fn cwd(&self, pid: u32) -> Option<String> {
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let n = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDVNODEPATHINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
        if n != size {
            return None;
        }
        let path = unsafe { std::ffi::CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr() as *const libc::c_char) };
        path.to_str().ok().filter(|p| p.starts_with('/')).map(str::to_string)
    }
}

#[cfg(not(target_os = "macos"))]
impl Processes for System {
    fn get(&self, pid: u32) -> Option<Process> {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name, in parentheses, can hold anything: the fields start after the last one.
        let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        // State Z: it has ended, and only waits to be noticed.
        (fields.first() != Some(&"Z")).then_some(())?;
        Some(Process { parent: fields.get(1)?.parse().ok()?, uid, started: fields.get(19)?.parse().ok()? })
    }

    fn cwd(&self, pid: u32) -> Option<String> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?.to_str().filter(|p| p.starts_with('/')).map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The token and time of the specification's examples.
    const TOKEN: &str = "dummy-token-replace-me";
    const NOW: u64 = 1_795_543_200_000;

    struct Fake(BTreeMap<u32, Process>);

    impl Processes for Fake {
        fn get(&self, pid: u32) -> Option<Process> {
            self.0.get(&pid).copied()
        }
        fn cwd(&self, _: u32) -> Option<String> {
            Some("/where/it/is".into())
        }
    }

    /// Shell 100, with the examples' programs in it and one that 74877 started; 500 is elsewhere.
    fn processes() -> Fake {
        let uid = unsafe { libc::getuid() };
        let p = |parent| Process { parent, uid, started: 7 };
        Fake([(100, p(50)), (74877, p(100)), (90412, p(100)), (74900, p(74877)), (500, p(1))].into())
    }

    fn resume() -> Resume {
        Resume::with_token(TOKEN.into())
    }

    fn signed(body: &str) -> String {
        let mac = Sha256::new().chain_update(body).chain_update(":").chain_update(TOKEN).finalize();
        format!("{body}:mac={}", swarm_proto::hex::encode(&mac))
    }

    fn argv(r: &Resume) -> Vec<String> {
        r.chosen(&processes()).map(|c| c.argv.clone()).unwrap_or_default()
    }

    const NVIM: &str = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";

    #[test]
    fn the_specifications_examples() {
        let mut r = resume();
        assert!(r.report(NVIM.as_bytes(), NOW, 100, &processes()));
        assert_eq!(argv(&r), ["nvim", "-S", "/home/user/.local/state/nvim/sessions/8f2c1d.vim"]);
        assert_eq!(r.chosen(&processes()).unwrap().cwd.as_deref(), Some("/where/it/is"));
        let clear = "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
        assert!(r.report(clear.as_bytes(), NOW, 100, &processes()));
        assert!(r.is_empty());

        let lazygit = "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1";
        assert!(r.report(lazygit.as_bytes(), NOW, 100, &processes()));
        let c = r.chosen(&processes()).unwrap();
        assert_eq!((c.cwd.as_deref(), c.needs_cwd), (Some("/home/user/src/project"), true));
        let wrap = "pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65";
        assert!(resume().report(wrap.as_bytes(), NOW, 100, &processes()));
    }

    #[test]
    fn what_cant_be_verified_changes_nothing() {
        let mut r = resume();
        r.report(NVIM.as_bytes(), NOW, 100, &processes());
        let before = r.records.clone();
        let clear = "pid=74877:time=1795543200:clear=1";
        for body in [
            clear.to_string(),
            format!("{clear}:mac={}", "0".repeat(64)),
            signed(clear).to_uppercase(),
            format!("{}:x=1", signed(clear)),
            // Replayed later, from the future, or before the last one.
            signed("pid=74877:time=1795543139:clear=1"),
            signed("pid=74877:time=1795543261:clear=1"),
            signed("pid=74877:time=1795543199:clear=1"),
            signed("pid=74877:time=99999999999999999999999:clear=1"),
            signed("pid=74877:clear=1"),
            "?".into(),
        ] {
            assert!(!r.report(body.as_bytes(), NOW, 100, &processes()), "{body}");
            assert_eq!(r.records, before, "{body}");
        }
        // Another session's token is no good here.
        let mut other = Resume::with_token("another-token-of-some-length".into());
        assert!(!other.report(NVIM.as_bytes(), NOW, 100, &processes()) && other.is_empty());
    }

    #[test]
    fn a_report_that_is_wrong_takes_the_old_record_with_it() {
        let b = |s: &str| {
            let hex: Vec<u8> = s.bytes().collect();
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            hex.chunks(3)
                .flat_map(|c| {
                    let n = c.iter().fold(0u32, |a, b| (a << 8) | u32::from(*b)) << (8 * (3 - c.len()));
                    (0..=c.len()).map(move |i| A[(n >> (18 - 6 * i) & 63) as usize] as char)
                })
                .collect::<String>()
        };
        let head = "pid=74877:time=1795543200";
        for rest in [
            format!("argv={}", b("./relative")),
            format!("argv={}", b("-dash")),
            format!("argv={}", b("two\nlines")),
            "argv=".into(),
            "argv=bnZpbQ=".into(),
            "argv=****".into(),
            format!("argv={}:cwd={}", b("vi"), b("not/absolute")),
            format!("argv={}:clear=1", b("vi")),
            format!("argv={}:argv={}", b("vi"), b("vi")),
            format!("argv={}:need=argv,window", b("vi")),
            format!("argv={}:Bad=1", b("vi")),
            "clear=2".into(),
            String::from("cwd=Lw"),
        ] {
            let mut r = resume();
            r.report(NVIM.as_bytes(), NOW, 100, &processes());
            assert!(r.report(signed(&format!("{head}:{rest}")).as_bytes(), NOW, 100, &processes()), "{rest}");
            assert!(r.is_empty(), "{rest}");
        }
        // Keys from a later version don't matter unless it says they do.
        let mut r = resume();
        assert!(r.report(signed(&format!("{head}:later=1:need=argv:argv={},,{}", b("vi"), b("$(reboot); x"))).as_bytes(), NOW, 100, &processes()));
        assert_eq!(argv(&r), ["vi", "", "$(reboot); x"]);
    }

    #[test]
    fn only_processes_of_this_session_and_the_outermost_counts() {
        let report = |pid: u32, argv: &str| signed(&format!("pid={pid}:time=1795543200:argv={argv}"));
        let mut r = resume();
        for pid in [500, 4242] {
            assert!(!r.report(report(pid, "dmk").as_bytes(), NOW, 100, &processes()), "{pid}");
        }
        // An editor started by the agent doesn't come back instead of it, whoever reports last.
        r.report(report(74877, "YWdlbnQ").as_bytes(), NOW, 100, &processes());
        r.report(report(74900, "dmk").as_bytes(), NOW, 100, &processes());
        assert_eq!(argv(&r), ["agent"]);

        // It goes a moment after its process does, and not when the pid is another's by now.
        let mut p = processes();
        p.0.get_mut(&74877).unwrap().started = 8;
        p.0.remove(&74900);
        assert!(!r.tidy(NOW, &p));
        assert!(!r.tidy(NOW + KEPT_MS - 1, &p));
        assert!(r.tidy(NOW + KEPT_MS, &p) && r.is_empty());
    }

    #[test]
    fn the_system_knows_this_process() {
        let me = std::process::id();
        let p = System.get(me).unwrap();
        assert_eq!((p.parent, p.uid), (unsafe { libc::getppid() } as u32, unsafe { libc::getuid() }));
        assert_eq!(System.cwd(me).as_deref(), std::env::current_dir().unwrap().to_str());
        assert!(descends(me, p.parent, &System) && !descends(p.parent, me, &System));
        assert_eq!(System.get(u32::MAX - 1), None);
    }
}
