//! Sessions' details, and the host around them: files put there, ports, search, and the host page.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use swarm_client::swarm_proto::{MetaUpdate, SearchOpts};

use crate::{diff, ssh, Connection, SwarmError};

/// Largest file to send. Agents take no bigger pictures anyway.
const MAX_UPLOAD: usize = 32 * 1024 * 1024;
const HOST: &str = concat!(include_str!("find-ctl.sh"), include_str!("host.sh"));

/// A port a program in a session listens on.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct PortInfo {
    pub session: String,
    pub port: u16,
    pub program: String,
}

/// A line of a session's output that matches a search.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub session: String,
    pub line: String,
    /// The match in `line`, in characters.
    pub start: u32,
    pub length: u32,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HostInfo {
    pub system: String,
    pub uptime: String,
    /// Whether `swarmd` starts at login, and whether sessions return after a reboot. `None`: the
    /// host doesn't say.
    pub at_login: Option<bool>,
    pub restore: Option<bool>,
    /// What each coding agent does about reporting to Swarm.
    pub agents: Vec<String>,
    /// The version of `swarmd` this app can update the host to.
    pub update: Option<String>,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostChange {
    AtLogin { on: bool },
    Restore { on: bool },
    /// Has coding agents report to Swarm.
    AgentHooks,
}

/// A port of the host's, reachable on this device until it's closed or dropped.
#[derive(uniffi::Object)]
pub struct Forward {
    port: u16,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[uniffi::export]
impl Forward {
    /// Where it is on this device's loopback address.
    pub fn local_port(&self) -> u16 {
        self.port
    }

    pub fn close(&self) {
        if let Some(task) = self.task.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            task.abort();
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.close();
    }
}

fn failed(reason: &str) -> SwarmError {
    SwarmError::Failed { reason: reason.into() }
}

/// `0.2.0+build` as numbers to compare.
fn numbers(version: &str) -> Vec<u32> {
    version.split(['+', '-']).next().unwrap_or_default().split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

#[uniffi::export(async_runtime = "tokio")]
impl Connection {
    /// `None` takes the name away.
    pub async fn rename(&self, id: String, name: Option<String>) -> Result<(), SwarmError> {
        let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        self.link.client.set_meta(&id, MetaUpdate { name: Some(name), ..Default::default() }).await?;
        Ok(())
    }

    /// `None` takes the session out of its group.
    pub async fn set_group(&self, id: String, group: Option<String>) -> Result<(), SwarmError> {
        let ui = [("group".to_string(), group.unwrap_or_default().trim().to_string())].into();
        self.link.client.set_meta(&id, MetaUpdate { ui, ..Default::default() }).await?;
        Ok(())
    }

    /// Ends the session's program if it still runs, and drops the session and its output.
    pub async fn remove(&self, id: String) -> Result<(), SwarmError> {
        Ok(self.link.client.remove(&id).await?)
    }

    /// The user has seen what the session reported as done or failed.
    pub async fn seen(&self, id: String) -> Result<(), SwarmError> {
        Ok(self.link.client.clear_status(&id).await?)
    }

    pub async fn ports(&self) -> Result<Vec<PortInfo>, SwarmError> {
        let ports = self.link.client.ports().await?;
        Ok(ports
            .into_iter()
            .flat_map(|(session, ports)| {
                ports.into_iter().map(move |p| PortInfo { session: session.clone(), port: p.port, program: diff::visible(&p.program) })
            })
            .collect())
    }

    /// Makes a port of the host's reachable on this device's loopback address.
    pub async fn forward(&self, port: u16) -> Result<Arc<Forward>, SwarmError> {
        let (port, task) = self.link.forward(port).await.map_err(|e| SwarmError::Failed { reason: e.to_string() })?;
        Ok(Arc::new(Forward { port, task: Mutex::new(Some(task)) }))
    }

    /// Finds text in every session's output, the newest lines first.
    pub async fn search(&self, text: String) -> Result<Vec<Found>, SwarmError> {
        let found = self.link.client.search(SearchOpts { text, case_sensitive: None, max_hits: 8 }).await?;
        Ok(found
            .found
            .into_iter()
            .flat_map(|s| {
                let id = s.id;
                s.hits.into_iter().map(move |h| Found { session: id.clone(), line: h.line, start: h.at.0, length: h.at.1 })
            })
            .collect())
    }

    /// Puts a file on the host and returns its path there. `ending` is the kind (`png`); the rest
    /// of the name is the host's choice.
    pub async fn upload(&self, data: Vec<u8>, ending: String) -> Result<String, SwarmError> {
        if data.len() > MAX_UPLOAD {
            return Err(failed("the file is larger than 32 MB"));
        }
        let ending: String = ending.chars().filter(char::is_ascii_alphanumeric).take(10).collect::<String>().to_lowercase();
        let ending = if ending.is_empty() { "bin".into() } else { ending };
        let size = data.len().to_string();
        let ran = self.link.run(include_str!("upload.sh"), &[&ending, &size], Some(data), 4096, Duration::from_secs(300)).await?;
        Ok(ran.text().trim_end().to_string())
    }

    pub async fn host_info(&self) -> Result<HostInfo, SwarmError> {
        let said = self.link.run(HOST, &["info"], None, 64 * 1024, Duration::from_secs(30)).await?.text();
        let value = |key: &str| said.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).map(str::trim);
        let agents: serde_json::Map<String, serde_json::Value> = value("agents").and_then(|a| serde_json::from_str(a).ok()).unwrap_or_default();
        let ours = value("ours").is_some() && numbers(&self.link.client.daemon().version) < numbers(ssh::VERSION);
        Ok(HostInfo {
            system: value("kernel").unwrap_or_default().into(),
            uptime: value("uptime").unwrap_or_default().into(),
            at_login: value("start").map(|s| s.starts_with("at-login")),
            restore: value("restore").map(|s| s.starts_with("on")),
            agents: agents.iter().filter_map(|(name, what)| Some(format!("{name}: {}", what.as_str()?))).collect(),
            update: ours.then(|| ssh::VERSION.into()),
        })
    }

    pub async fn change_host(&self, change: HostChange) -> Result<(), SwarmError> {
        let what = match change {
            HostChange::AtLogin { on: true } => "login-on",
            HostChange::AtLogin { on: false } => "login-off",
            HostChange::Restore { on: true } => "restore-on",
            HostChange::Restore { on: false } => "restore-off",
            HostChange::AgentHooks => "agents-on",
        };
        self.link.run(HOST, &[what], None, 4096, Duration::from_secs(60)).await?;
        Ok(())
    }

    /// Stops `swarmd`, which ends this connection; the next one starts it again. Sessions keep
    /// running.
    pub async fn restart_daemon(&self) -> Result<(), SwarmError> {
        Ok(self.link.client.shutdown_daemon().await?)
    }

    /// Updates the host's `swarmd` to the release this app knows, then restarts it.
    pub async fn update_daemon(&self) -> Result<(), SwarmError> {
        self.link.install().await?;
        self.restart_daemon().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert!(numbers("0.1.19+8d60") < numbers("0.2.0") && numbers("0.10.0") > numbers("0.2.0-rc"));
        assert_eq!(numbers("0.2.0+x"), numbers("0.2.0"));
    }
}
