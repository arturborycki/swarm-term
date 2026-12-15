//! What a script hears: session events from the daemon, events the app
//! reports, port changes, and output from commands started with
//! `swarm.exec.start`. One channel carries them all, read by the listening
//! loop (`swarmctl do`) and by `swarm.wait`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use swarm_client::Client;
use swarm_proto::{AppMsg, AppMsgKind, ListeningPort};
use tokio::sync::mpsc;

use crate::watch::{self, Event, Watcher};

/// One thing for the script's Lua to handle.
pub enum Item {
    Event(Event),
    /// A piece of a started command's output, for its callback.
    Output { exec: u64, stderr: bool, data: Vec<u8> },
    /// The connection to the daemon was lost: no more events will come.
    Lost(String),
}

/// Events skipped by `swarm.wait` are kept for the handlers, up to this many.
pub const MAX_PENDING: usize = 10_000;

pub type Tx = mpsc::UnboundedSender<Item>;
pub type Rx = mpsc::UnboundedReceiver<Item>;

/// Starts following `client`'s daemon: its session events, what apps report,
/// and (once `ports` is set) its sessions' listening ports. The receivers it
/// returns resolve (or close) once the session and app subscriptions are in
/// place, so a caller can wait before saying it is listening.
pub fn start(client: Client, host: Option<String>, tx: Tx, ports: Arc<AtomicBool>) -> Vec<tokio::sync::oneshot::Receiver<()>> {
    let (sessions_ready, sessions_rx) = tokio::sync::oneshot::channel();
    let (app_ready, app_rx) = tokio::sync::oneshot::channel::<()>();
    let c = client.clone();
    let t = tx.clone();
    tokio::spawn(async move {
        let watcher = Watcher::start(&c).await;
        let _ = sessions_ready.send(());
        let mut watcher = match watcher {
            Ok(w) => w,
            Err(e) => {
                let _ = t.send(Item::Lost(format!("{e:#}")));
                return;
            }
        };
        loop {
            match watcher.next(&c).await {
                Ok(evs) => {
                    for ev in evs {
                        if t.send(Item::Event(ev)).is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    let _ = t.send(Item::Lost(format!("{e:#}")));
                    return;
                }
            }
        }
    });
    // What apps report. A daemon from before app messages refuses: no app events then.
    let c = client.clone();
    let t = tx.clone();
    tokio::spawn(async move {
        let rx = c.subscribe_app(false, true).await;
        let _ = app_ready.send(());
        let Ok(mut rx) = rx else { return };
        loop {
            match rx.recv().await {
                Ok(msg) if msg.kind == AppMsgKind::Event => {
                    if t.send(Item::Event(app_event(&msg, host.as_deref()))).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
    tokio::spawn(async move {
        let mut last: HashMap<String, Vec<(u16, String)>> = HashMap::new();
        let mut first = true;
        loop {
            if ports.load(Ordering::Relaxed) {
                if let Ok(all) = client.ports().await {
                    let now: HashMap<String, Vec<ListeningPort>> = all.into_iter().collect();
                    for (id, list) in &now {
                        let key: Vec<(u16, String)> = list.iter().map(|p| (p.port, p.program.clone())).collect();
                        if last.get(id) != Some(&key) {
                            if !first || !list.is_empty() {
                                let text = list.iter().map(|p| p.port.to_string()).collect::<Vec<_>>().join(" ");
                                let ev = Event { kind: "ports", id: id.clone(), name: String::new(), text, fields: serde_json::json!({ "ports": list }) };
                                if tx.send(Item::Event(ev)).is_err() {
                                    return;
                                }
                            }
                            last.insert(id.clone(), key);
                        }
                    }
                    for id in last.keys().filter(|id| !now.contains_key(*id)).cloned().collect::<Vec<_>>() {
                        last.remove(&id);
                        let ev = Event { kind: "ports", id, name: String::new(), text: String::new(), fields: serde_json::json!({ "ports": [] }) };
                        if tx.send(Item::Event(ev)).is_err() {
                            return;
                        }
                    }
                    first = false;
                }
            }
            if tx.is_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    vec![sessions_rx, app_rx]
}

/// An event an app reported, as a script hears it.
pub fn app_event(msg: &AppMsg, host: Option<&str>) -> Event {
    let mut fields: serde_json::Value = serde_json::from_str(&msg.args).unwrap_or_else(|_| serde_json::json!({}));
    if !fields.is_object() {
        fields = serde_json::json!({ "value": fields });
    }
    let kind = watch::canonical(&msg.name).filter(|k| APP_KINDS.contains(k)).unwrap_or("app");
    if let Some(o) = fields.as_object_mut() {
        o.insert("name".into(), msg.name.clone().into());
        o.insert("app".into(), msg.app.clone().into());
        if host.is_some() {
            o.insert("host".into(), host.into());
        }
    }
    let text = fields.get("title").and_then(|t| t.as_str()).unwrap_or(&msg.name).to_string();
    Event { kind, id: msg.session.clone().unwrap_or_default(), name: String::new(), text, fields }
}

/// Events that come from the app rather than the daemon.
pub const APP_KINDS: &[&str] = &["focus", "keymap", "app"];

/// Events kept for later: a bounded queue.
#[derive(Default)]
pub struct Pending(VecDeque<Event>);

impl Pending {
    pub fn push(&mut self, ev: Event) {
        if self.0.len() >= MAX_PENDING {
            self.0.pop_front();
        }
        self.0.push_back(ev);
    }

    pub fn pop(&mut self) -> Option<Event> {
        self.0.pop_front()
    }
}
