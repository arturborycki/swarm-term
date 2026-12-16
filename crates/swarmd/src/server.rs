//! Client connections: requests, event subscriptions and attachment relays.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use swarm_proto::{
    read_frame, write_frame, AppMsg, AppMsgKind, ClientDesc, ClientMsg, Request, Response, ServerMsg, SessionEvent, ShimInput, ShimMsg, StreamId,
    PROTOCOL_VERSION,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixListener;
use tokio::sync::{broadcast, mpsc, Notify};

use crate::registry::Registry;

const OUTBOUND_QUEUE: usize = 1024;
/// Requests one client may have running at once.
const MAX_REQUESTS_IN_FLIGHT: usize = 64;

pub struct Server {
    pub registry: Arc<Registry>,
    pub shutdown: Arc<Notify>,
    pub shares: Arc<crate::share::Shares>,
    pub app: AppBus,
}

/// Messages between scripts and apps ([`swarm_proto::AppMsg`]): actions go to
/// the apps, events to the scripts that listen.
pub struct AppBus {
    actions: broadcast::Sender<AppMsg>,
    events: broadcast::Sender<AppMsg>,
}

impl AppBus {
    pub fn new() -> AppBus {
        AppBus { actions: broadcast::channel(256).0, events: broadcast::channel(1024).0 }
    }

    fn send(&self, msg: AppMsg) -> anyhow::Result<u32> {
        if msg.args.len() > swarm_proto::MAX_APP_ARGS {
            anyhow::bail!("the arguments are too long ({} bytes; at most {})", msg.args.len(), swarm_proto::MAX_APP_ARGS);
        }
        let bus = match msg.kind {
            AppMsgKind::Action => &self.actions,
            AppMsgKind::Event => &self.events,
        };
        Ok(bus.send(msg).map(|n| n as u32).unwrap_or(0))
    }
}

impl Default for AppBus {
    fn default() -> Self {
        AppBus::new()
    }
}

impl Server {
    pub async fn serve(self: Arc<Self>, listener: UnixListener) {
        loop {
            let stream = match listener.accept().await {
                Ok((s, _)) => s,
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
            };
            match stream.peer_cred() {
                Ok(cred) if cred.uid() == swarm_proto::paths::uid() => {}
                other => {
                    tracing::warn!("rejecting connection from {other:?}");
                    continue;
                }
            }
            let this = self.clone();
            tokio::spawn(async move {
                let (rd, wr) = stream.into_split();
                this.handle(rd, wr).await;
            });
        }
    }

    pub async fn handle<R, W>(self: Arc<Self>, mut rd: R, mut wr: W)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        // A connection that never says hello mustn't hold a task forever.
        let hello = tokio::time::timeout(std::time::Duration::from_secs(30), read_frame::<_, ClientMsg>(&mut rd)).await;
        let (client_id, client_name) = match hello.unwrap_or(Ok(None)) {
            Ok(Some(ClientMsg::Hello { proto, client_name, client_id })) => {
                let welcome = ServerMsg::Welcome {
                    proto: PROTOCOL_VERSION,
                    daemon_version: swarm_proto::VERSION.to_string(),
                    hostname: hostname(),
                    os: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                };
                if write_frame(&mut wr, &welcome).await.is_err() || proto != PROTOCOL_VERSION {
                    return;
                }
                (client_id, client_name)
            }
            _ => return,
        };
        tracing::debug!(client_id, client_name, "client connected");

        let (out_tx, mut out_rx) = mpsc::channel::<ServerMsg>(OUTBOUND_QUEUE);
        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                let bytes = match swarm_proto::frame::encode(&msg) {
                    Ok(b) => b,
                    // Too big for one frame: answer the request with an error
                    // rather than dropping the whole connection.
                    Err(e) => {
                        tracing::warn!("couldn't send a message to a client: {e}");
                        let ServerMsg::Response { id, .. } = msg else { continue };
                        let reply = ServerMsg::Response { id, result: Err(format!("the answer is too large to send: {e}")) };
                        match swarm_proto::frame::encode(&reply) {
                            Ok(b) => b,
                            Err(_) => continue,
                        }
                    }
                };
                if tokio::io::AsyncWriteExt::write_all(&mut wr, &bytes).await.is_err()
                    || tokio::io::AsyncWriteExt::flush(&mut wr).await.is_err()
                {
                    break;
                }
            }
        });

        let mut streams: HashMap<StreamId, mpsc::Sender<ShimInput>> = HashMap::new();
        let mut next_stream: StreamId = 1;
        let mut tasks = Vec::new();
        let in_flight = Arc::new(tokio::sync::Semaphore::new(MAX_REQUESTS_IN_FLIGHT));
        let mut subscribed = false;
        let mut status_subscribed = false;
        let mut app_subscribed = (false, false);

        while let Ok(Some(body)) = swarm_proto::read_frame_body(&mut rd).await {
            let msg = match swarm_proto::frame::decode::<ClientMsg>(&body) {
                Ok(msg) => msg,
                // A newer client's request: answer it, keep the connection.
                Err(_) => match swarm_proto::undecodable_request_id(&body) {
                    Some(id) => {
                        let why = format!("swarmd {} doesn't know this request; update it", swarm_proto::VERSION);
                        let _ = out_tx.send(ServerMsg::Response { id, result: Err(why) }).await;
                        continue;
                    }
                    None => break,
                },
            };
            // A connection can live for weeks (the app lists sessions every
            // few seconds): drop handles of tasks that are done.
            tasks.retain(|t: &tokio::task::JoinHandle<()>| !t.is_finished());
            match msg {
                ClientMsg::Hello { .. } => {}
                ClientMsg::Input { stream, data } => {
                    // A stream whose relay has ended is dropped.
                    if let Some(tx) = streams.get(&stream) {
                        if tx.send(ShimInput::Input(data)).await.is_err() {
                            streams.remove(&stream);
                        }
                    }
                }
                ClientMsg::Resize { stream, size } => {
                    if let Some(tx) = streams.get(&stream) {
                        if tx.send(ShimInput::Resize(size)).await.is_err() {
                            streams.remove(&stream);
                        }
                    }
                }
                ClientMsg::Detach { stream } => {
                    if let Some(tx) = streams.remove(&stream) {
                        let _ = tx.send(ShimInput::Detach).await;
                    }
                }
                ClientMsg::Request { id, req: Request::Attach { id: sid, mode, size, readonly } } => {
                    let stream = next_stream;
                    next_stream += 1;
                    let (in_tx, in_rx) = mpsc::channel::<ShimInput>(256);
                    streams.insert(stream, in_tx);
                    let desc = ClientDesc { client_id: client_id.clone(), name: client_name.clone(), readonly };
                    let registry = self.registry.clone();
                    let out = out_tx.clone();
                    tasks.push(tokio::spawn(async move {
                        relay(registry, out, id, stream, sid, desc, mode, size, in_rx).await;
                    }));
                }
                ClientMsg::Request { id, req: Request::SubscribeStatus } => {
                    let _ = out_tx.send(ServerMsg::Response { id, result: Ok(Response::Ok) }).await;
                    if status_subscribed {
                        continue;
                    }
                    status_subscribed = true;
                    let mut changes = self.registry.subscribe_status();
                    let registry = self.registry.clone();
                    let out = out_tx.clone();
                    tasks.push(tokio::spawn(async move {
                        loop {
                            let sent = match changes.recv().await {
                                Ok((id, status)) => out.send(ServerMsg::Status { id, status }).await.is_ok(),
                                Err(broadcast::error::RecvError::Lagged(_)) => {
                                    // Changes were missed: send every session's current status.
                                    let mut ok = true;
                                    for (id, status) in registry.statuses() {
                                        ok &= out.send(ServerMsg::Status { id, status }).await.is_ok();
                                    }
                                    ok
                                }
                                Err(broadcast::error::RecvError::Closed) => false,
                            };
                            if !sent {
                                break;
                            }
                        }
                    }));
                }
                ClientMsg::Request { id, req: Request::SubscribeApp { actions, events } } => {
                    let _ = out_tx.send(ServerMsg::Response { id, result: Ok(Response::Ok) }).await;
                    for (want, have, bus) in [
                        (actions, &mut app_subscribed.0, &self.app.actions),
                        (events, &mut app_subscribed.1, &self.app.events),
                    ] {
                        if !want || *have {
                            continue;
                        }
                        *have = true;
                        let mut rx = bus.subscribe();
                        let out = out_tx.clone();
                        tasks.push(tokio::spawn(async move {
                            loop {
                                match rx.recv().await {
                                    Ok(msg) => {
                                        if out.send(ServerMsg::App(msg)).await.is_err() {
                                            break;
                                        }
                                    }
                                    Err(broadcast::error::RecvError::Lagged(n)) => {
                                        tracing::warn!("app subscriber lagged by {n}");
                                    }
                                    Err(broadcast::error::RecvError::Closed) => break,
                                }
                            }
                        }));
                    }
                }
                ClientMsg::Request { id, req: Request::Subscribe } if subscribed => {
                    // One subscription per connection is enough.
                    let _ = out_tx.send(ServerMsg::Response { id, result: Ok(Response::Ok) }).await;
                }
                ClientMsg::Request { id, req: Request::Subscribe } => {
                    subscribed = true;
                    let mut events = self.registry.subscribe();
                    let registry = self.registry.clone();
                    let out = out_tx.clone();
                    let _ = out.send(ServerMsg::Response { id, result: Ok(Response::Ok) }).await;
                    tasks.push(tokio::spawn(async move {
                        loop {
                            match events.recv().await {
                                Ok(ev) => {
                                    if out.send(ServerMsg::Event(ev)).await.is_err() {
                                        break;
                                    }
                                }
                                Err(broadcast::error::RecvError::Lagged(n)) => {
                                    // Events were missed: send every session's
                                    // current state, so the client catches up
                                    // (and re-lists, which also covers removals).
                                    tracing::warn!("event subscriber lagged by {n}; resending session states");
                                    for info in registry.list() {
                                        if out.send(ServerMsg::Event(SessionEvent::Updated(info))).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                Err(broadcast::error::RecvError::Closed) => break,
                            }
                        }
                    }));
                }
                ClientMsg::Request { id, req } => {
                    // At most this many requests at once per client; reading
                    // more waits. Finished ones aren't kept.
                    let Ok(slot) = in_flight.clone().acquire_owned().await else { break };
                    tasks.retain(|t| !t.is_finished());
                    let this = self.clone();
                    let out = out_tx.clone();
                    tasks.push(tokio::spawn(async move {
                        let _slot = slot;
                        let result = this.request(req).await.map_err(|e| format!("{e:#}"));
                        let _ = out.send(ServerMsg::Response { id, result }).await;
                    }));
                }
            }
        }

        // Client gone: detach everything it had attached.
        for (_, tx) in streams.drain() {
            let _ = tx.try_send(ShimInput::Detach);
        }
        for t in tasks {
            t.abort();
        }
        drop(out_tx);
        let _ = writer.await;
        tracing::debug!(client_id, "client disconnected");
    }

    async fn request(&self, req: Request) -> anyhow::Result<Response> {
        let r = &self.registry;
        Ok(match req {
            Request::Ping => Response::Pong,
            Request::List => Response::Sessions(r.list()),
            Request::Create(opts) => Response::Session(r.create(opts).await?),
            Request::Kill { id, signal } => {
                r.kill(&id, signal).await?;
                Response::Ok
            }
            Request::Remove { id } => {
                r.remove(&id).await?;
                Response::Ok
            }
            Request::SetMeta { id, update } => Response::Session(r.set_meta(&id, update).await?),
            Request::Shutdown => {
                self.shutdown.notify_one();
                Response::Ok
            }
            Request::UpgradeShims { force } => Response::ShimsUpgraded(r.upgrade_shims(force).await),
            Request::ApplySpill => {
                r.apply_spill().await;
                Response::Ok
            }
            Request::Write { id, data } => {
                r.write(&id, data).await?;
                Response::Ok
            }
            Request::Screen { id } => Response::Screen(r.screen(&id).await?),
            Request::Status => Response::Statuses(r.statuses()),
            Request::Ports => {
                // ps and lsof (or /proc) block: keep them off the runtime.
                let sessions = r.list();
                Response::Ports(tokio::task::spawn_blocking(move || crate::ports::session_ports(&sessions)).await?)
            }
            Request::Search(opts) => Response::Found(r.search(opts).await?),
            Request::ClearStatus { id } => {
                r.clear_status(&id).await?;
                Response::Ok
            }
            Request::Share { id, uid, minutes } => Response::Shared(self.shares.share(r, &id, uid, minutes)?),
            Request::Unshare { id } => {
                self.shares.unshare(id.as_deref());
                Response::Ok
            }
            Request::Shares => Response::Shares(self.shares.list()),
            Request::App(msg) => Response::Delivered(self.app.send(msg)?),
            Request::Attach { .. } | Request::Subscribe | Request::SubscribeStatus | Request::SubscribeApp { .. } => {
                unreachable!("handled by the connection loop")
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn relay(
    registry: Arc<Registry>,
    out: mpsc::Sender<ServerMsg>,
    request_id: u64,
    stream: StreamId,
    session_id: String,
    desc: ClientDesc,
    mode: swarm_proto::AttachMode,
    size: Option<swarm_proto::Size>,
    mut input: mpsc::Receiver<ShimInput>,
) {
    let att = match registry.attach(&session_id, desc.clone(), mode, size).await {
        Ok(a) => a,
        Err(e) => {
            let _ = out.send(ServerMsg::Response { id: request_id, result: Err(format!("{e:#}")) }).await;
            return;
        }
    };
    let response = Response::Attached { stream, info: att.info, replay_from: att.replay_from, live_from: att.live_from };
    if out.send(ServerMsg::Response { id: request_id, result: Ok(response) }).await.is_err() {
        return;
    }

    // Where the client's stream has got to, so it can carry on from there
    // if the shim connection ends because the shim was updated in place.
    let next = Arc::new(AtomicU64::new(att.replay_from));
    let exited = Arc::new(AtomicBool::new(false));
    let mut size = size;
    let mut conn = att.stream;
    // Input that arrived while the shim was being updated, for its new program.
    let mut held: Vec<ShimInput> = Vec::new();
    let reason = loop {
        let (shim_rd, mut shim_wr) = conn.into_split();
        let mut detached = false;
        for msg in held.drain(..) {
            detached |= matches!(msg, ShimInput::Detach);
            let _ = write_frame(&mut shim_wr, &msg).await;
        }
        if detached {
            break None;
        }
        // Output goes to the client in its own task. If this loop waited on a
        // slow client while the shim waited on this loop to take input, the
        // two would wait on each other for good.
        let mut output = tokio::spawn(forward_output(shim_rd, out.clone(), stream, next.clone(), exited.clone()));
        // `Some(reason)`: the shim connection ended; `None`: the client is
        // done (detached, gone, or told to resume itself after lagging).
        let ended: Option<String> = loop {
            tokio::select! {
                end = &mut output => break match end {
                    Ok(OutputEnd::Shim(reason)) => Some(reason),
                    Ok(OutputEnd::Client) => None,
                    Err(_) => Some("detached".to_string()),
                },
                msg = input.recv() => match msg {
                    Some(msg) => {
                        if let ShimInput::Resize(s) = &msg {
                            size = Some(*s);
                        }
                        let detach = matches!(msg, ShimInput::Detach);
                        // While the shim is being updated, input waits here,
                        // and goes to its new program if the update happened.
                        if registry.input_paused(&session_id) {
                            while registry.input_paused(&session_id) {
                                let _ = tokio::time::timeout(PAUSE_POLL, registry.wait_unpaused()).await;
                            }
                            if output.is_finished() {
                                held.push(msg);
                                continue;
                            }
                        }
                        // A failed write shows up as the connection ending.
                        let _ = write_frame(&mut shim_wr, &msg).await;
                        if detach {
                            output.abort();
                            break None;
                        }
                    }
                    None => {
                        output.abort();
                        break None;
                    }
                },
            }
        };
        let Some(reason) = ended else { break None };
        // A shim updated in place keeps its socket: carry on from `next` on
        // its new program, unnoticed by the client.
        if !exited.load(Ordering::Acquire) {
            let from = next.load(Ordering::Acquire);
            let resumed = registry.attach_within(
                &session_id,
                desc.clone(),
                swarm_proto::AttachMode::ResumeFrom(from),
                size,
                RESUME_TIMEOUT,
            );
            if let Ok(att) = resumed.await {
                tracing::debug!(session_id, from, "resumed the stream after the shim was updated");
                conn = att.stream;
                continue;
            }
        }
        break Some(reason);
    };
    if let Some(reason) = reason {
        let _ = out.send(ServerMsg::StreamClosed { stream, reason }).await;
    }
}

/// How long a stream waits for a shim updated in place to take it back.
const RESUME_TIMEOUT: Duration = Duration::from_secs(20);
/// How often paused input checks again (a missed wake-up costs this much).
const PAUSE_POLL: Duration = Duration::from_millis(200);

/// How forwarding a shim's output ended.
enum OutputEnd {
    /// The shim connection ended (an in-place update, or the session went).
    Shim(String),
    /// The client is gone, or was told to resume after lagging.
    Client,
}

/// Sends a shim connection's output to the client, noting where it got to.
async fn forward_output(
    mut shim_rd: tokio::net::unix::OwnedReadHalf,
    out: mpsc::Sender<ServerMsg>,
    stream: StreamId,
    next: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
) -> OutputEnd {
    loop {
        match read_frame::<_, ShimMsg>(&mut shim_rd).await {
            Ok(Some(ShimMsg::Output { offset, data, replay })) => {
                next.store(offset + data.len() as u64, Ordering::Release);
                // Waiting here when the client is slow lets the shim's queue
                // fill, which turns into `Lagged` instead of unbounded memory.
                if out.send(ServerMsg::Output { stream, offset, data, replay }).await.is_err() {
                    return OutputEnd::Client;
                }
            }
            Ok(Some(ShimMsg::Exited { code, signal })) => {
                exited.store(true, Ordering::Release);
                let _ = out.send(ServerMsg::Exited { stream, code, signal }).await;
            }
            Ok(Some(ShimMsg::Lagged { resume_at })) => {
                let _ = out.send(ServerMsg::Lagged { stream, resume_at }).await;
                return OutputEnd::Client;
            }
            Ok(Some(_)) => {}
            Ok(None) => return OutputEnd::Shim("detached".to_string()),
            Err(e) => return OutputEnd::Shim(format!("session connection lost: {e}")),
        }
    }
}

pub(crate) fn hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}
