//! `swarmctl resume-program`: brings back the program of a session that was recreated after a
//! reboot, the way the program itself said to (the Program Resume Protocol, OSC 7577).
//!
//! The daemon types this command into the new session's shell. The program's own command is in
//! the session's metadata and is run from there as a list of arguments: no shell ever reads it.
//! Running under the shell, it's an ordinary job there, with what the startup files set up.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::process::CommandExt;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use swarm_proto::{META_RESUME_RUN, MetaUpdate, ResumeRecord};

/// Where the shim looks for the token's hash in reports.
const TOKEN_ENV: &str = "OSC7577_TOKEN";

/// Runs the program in place of this one. Returns only if it doesn't.
pub fn resume() -> Result<()> {
    let Some(record) = take_record()? else { bail!("no program to bring back here") };
    let program = record.argv[0].rsplit('/').next().unwrap_or(&record.argv[0]).to_string();
    let home = std::env::var("HOME").unwrap_or_default();
    let trust = crate::resume::Trust::from_settings(&crate::agents::resume_settings());
    if !trust.allows(&program, record.cwd.as_deref(), &home) {
        bail!("not resuming {}: your resume settings in init.lua don't allow it", record.shown());
    }
    match &record.cwd {
        Some(cwd) if std::path::Path::new(cwd).is_dir() => std::env::set_current_dir(cwd).with_context(|| format!("open {cwd}"))?,
        Some(cwd) if record.needs_cwd => bail!("not resuming {}: {} is gone", record.shown(), swarm_proto::clean_text(cwd)),
        _ => {}
    }
    eprintln!("\x1b[2mresuming: {}\x1b[0m", record.shown());
    // Until the program speaks for itself, what brought it back now does so next time.
    if let Ok(token) = std::env::var(TOKEN_ENV) {
        if let Ok(mut tty) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
            let _ = tty.write_all(report(&record, std::process::id(), crate::now_ms() / 1000, &token).as_bytes());
        }
    }
    let error = std::process::Command::new(&record.argv[0]).args(&record.argv[1..]).exec();
    Err(error).with_context(|| format!("start {}", swarm_proto::clean_text(&program)))
}

/// This session's command to bring back, which is run at most once: one that fails or takes the
/// session down with it isn't tried again.
fn take_record() -> Result<Option<ResumeRecord>> {
    let session = std::env::var("SWARM_SESSION_ID").context("run this in a Swarm session")?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let client = swarm_client::Client::connect_local("swarmctl resume-program").await?;
        let list = client.list().await?;
        let found = list.iter().find(|s| s.id == session).and_then(|s| s.ui.get(META_RESUME_RUN)).cloned();
        if found.is_some() {
            let ui = BTreeMap::from([(META_RESUME_RUN.to_string(), String::new())]);
            client.set_meta(&session, MetaUpdate { name: None, ui }).await?;
        }
        Ok(found.and_then(|r| ResumeRecord::decode(&r)))
    })
}

/// The OSC 7577 report that `record` resumes process `pid`.
fn report(record: &ResumeRecord, pid: u32, time: u64, token: &str) -> String {
    let argv: Vec<String> = record.argv.iter().map(|a| crate::agents::base64(a.as_bytes())).collect();
    let mut body = format!("pid={pid}:time={time}:argv={}", argv.join(","));
    if let (true, Some(cwd)) = (record.needs_cwd, &record.cwd) {
        body.push_str(&format!(":cwd={}", crate::agents::base64(cwd.as_bytes())));
    }
    let mac = Sha256::new().chain_update(&body).chain_update(":").chain_update(token).finalize();
    format!("\x1b]7577;{body}:mac={}\x1b\\", swarm_proto::hex::encode(&mac))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_as_in_the_specification() {
        let record = |argv: &[&str], cwd: Option<&str>| ResumeRecord {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            cwd: cwd.map(str::to_string),
            needs_cwd: cwd.is_some(),
        };
        let time = 1795543200;
        assert_eq!(
            report(&record(&["lazygit"], Some("/home/user/src/project")), 74877, time, "dummy-token-replace-me"),
            "\x1b]7577;pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1\x1b\\"
        );
        let wrapped = report(&record(&["resume-wrap", "ssh", "devbox"], None), 90412, time, "dummy-token-replace-me");
        assert!(wrapped.contains("mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65"), "{wrapped:?}");
    }

    #[test]
    fn commands_are_shown_without_tricks() {
        let r = ResumeRecord { argv: vec!["vi".into(), "a b".into(), "it's".into(), "x\u{202e}y".into()], cwd: None, needs_cwd: false };
        let shown = r.shown();
        assert!(shown.starts_with("vi 'a b' 'it'\\''s' "), "{shown}");
        assert!(!shown.contains('\u{202e}'), "{shown:?}");
    }
}
