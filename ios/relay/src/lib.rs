//! Passes notifications from `swarmd` to the Swarm app on an iPad. Apple takes them only from the
//! app's maker, so there has to be one of these, with the maker's key.
//!
//! It keeps nothing: the app trades its push token for a *ticket*, which is the token encrypted
//! with a key only the relay has. The app gives the ticket to its hosts, and they send it along
//! with each message. A message says which session, by ids that mean something only to that iPad,
//! and whether it waits, is done or failed. There are no names, folders or output in it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD as B64};
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use p256::ecdsa::signature::Signer;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const DAY: u64 = 24 * 60 * 60;
/// Tickets end, so that a forgotten host stops by itself. The app gets new ones long before.
const ALERTS_LAST: u64 = 90 * DAY;
/// iOS ends a Live Activity after eight hours, and takes it off the screen after twelve.
const ACTIVITY_LASTS: u64 = DAY / 2;
/// Messages per ticket and hour: alerts, and counts for a Live Activity (one every five seconds).
const ALERTS_PER_HOUR: u32 = 60;
const COUNTS_PER_HOUR: u32 = 720;
/// Apple wants a new one at least every hour, and not more than one every twenty minutes.
const TOKEN_LASTS: Duration = Duration::from_secs(40 * 60);

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Alerts,
    Activity,
}

/// What's in a ticket.
#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
struct Ticket {
    token: String,
    purpose: Purpose,
    sandbox: bool,
    until: u64,
}

/// What Apple knows the app's maker by.
pub struct Maker {
    pub key: p256::ecdsa::SigningKey,
    pub key_id: String,
    pub team: String,
    /// The app's bundle ID.
    pub app: String,
}

pub struct Relay {
    cipher: XChaCha20Poly1305,
    maker: Maker,
    http: reqwest::Client,
    /// Apple's servers: for released apps, and for those run from Xcode.
    apple: [String; 2],
    bearer: Mutex<Option<(Instant, String)>>,
    sent: Mutex<HashMap<[u8; 32], (Instant, u32)>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn plain(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Relay {
    /// `secret` encrypts the tickets: with another one, every iPad has to register again.
    pub fn new(secret: &[u8; 32], maker: Maker) -> Result<Relay> {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).https_only(true).user_agent("swarm-relay").build()?;
        Ok(Relay::with(secret, maker, http, ["https://api.push.apple.com".into(), "https://api.sandbox.push.apple.com".into()]))
    }

    /// With other servers in Apple's place, for tests.
    pub fn with(secret: &[u8; 32], maker: Maker, http: reqwest::Client, apple: [String; 2]) -> Relay {
        Relay { cipher: XChaCha20Poly1305::new(secret.into()), maker, http, apple, bearer: Mutex::default(), sent: Mutex::default() }
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/healthz", get(|| async { "ok" }))
            .route("/v1/ticket", post(ticket))
            .route("/v1/push", post(push))
            .layer(DefaultBodyLimit::max(8 * 1024))
            .with_state(Arc::new(self))
    }

    fn seal(&self, ticket: &Ticket) -> Result<String> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = self.cipher.encrypt(&nonce, &serde_json::to_vec(ticket)?[..]).ok().context("encrypt")?;
        Ok(B64.encode([&nonce[..], &sealed].concat()))
    }

    /// `None`: not one of this relay's, or too old.
    fn open(&self, sealed: &str) -> Option<Ticket> {
        let bytes = B64.decode(sealed).ok().filter(|b| b.len() > 24)?;
        let text = self.cipher.decrypt(XNonce::from_slice(&bytes[..24]), &bytes[24..]).ok()?;
        serde_json::from_slice::<Ticket>(&text).ok().filter(|t| t.until > now())
    }

    /// Whether another message may go to this token within the hour.
    fn may_send(&self, ticket: &Ticket) -> bool {
        let most = if ticket.purpose == Purpose::Alerts { ALERTS_PER_HOUR } else { COUNTS_PER_HOUR };
        let mut sent = self.sent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let hour = Duration::from_secs(3600);
        if sent.len() > 50_000 {
            sent.retain(|_, (start, _)| start.elapsed() < hour);
        }
        let (start, count) = sent.entry(Sha256::digest(&ticket.token).into()).or_insert_with(|| (Instant::now(), 0));
        if start.elapsed() >= hour {
            (*start, *count) = (Instant::now(), 0);
        }
        *count += 1;
        *count <= most
    }

    /// The signed statement that this is the app's maker.
    fn bearer(&self) -> Result<String> {
        let mut bearer = self.bearer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, token)) = bearer.as_ref().filter(|(made, _)| made.elapsed() < TOKEN_LASTS) {
            return Ok(token.clone());
        }
        let part = |v: Value| B64.encode(v.to_string());
        let claims = format!("{}.{}", part(json!({"alg": "ES256", "kid": self.maker.key_id})), part(json!({"iss": self.maker.team, "iat": now()})));
        let signature: p256::ecdsa::Signature = self.maker.key.sign(claims.as_bytes());
        let token = format!("{claims}.{}", B64.encode(signature.to_bytes()));
        *bearer = Some((Instant::now(), token.clone()));
        Ok(token)
    }

    async fn send(&self, ticket: &Ticket, message: Message) -> Result<StatusCode> {
        let (kind, topic, collapse, priority, lasts, body) = match message {
            Message::Alert { host, session, kind } => {
                let body = match kind {
                    Kind::Done => "An agent is done.",
                    Kind::Failed => "An agent has failed.",
                    Kind::Test => "Notifications work.",
                    _ => "An agent is waiting for you.",
                };
                // The app puts the names in, on the iPad (`mutable-content`).
                let aps = json!({"alert": {"title": "Swarm", "body": body}, "sound": "default", "mutable-content": 1, "thread-id": host});
                // A newer message about a session takes the place of the one before.
                ("alert", self.maker.app.clone(), Some(session.clone()), "10", 3600, json!({"aps": aps, "host": host, "session": session, "kind": kind}))
            }
            Message::Counts { waiting, working, done } => {
                let aps = json!({"timestamp": now(), "event": "update", "stale-date": now() + 3600,
                    "content-state": {"waiting": waiting, "working": working, "done": done}});
                let priority = if waiting > 0 { "10" } else { "5" };
                ("liveactivity", format!("{}.push-type.liveactivity", self.maker.app), None, priority, 3600, json!({"aps": aps}))
            }
        };
        let mut request = self
            .http
            .post(format!("{}/3/device/{}", self.apple[usize::from(ticket.sandbox)], ticket.token))
            .bearer_auth(self.bearer()?)
            .header("apns-push-type", kind)
            .header("apns-topic", topic)
            .header("apns-priority", priority)
            .header("apns-expiration", now() + lasts)
            .body(body.to_string());
        if let Some(id) = collapse {
            request = request.header("apns-collapse-id", id);
        }
        let answer = request.send().await.context("Apple's server can't be reached")?;
        let status = answer.status();
        if status.is_success() {
            return Ok(StatusCode::NO_CONTENT);
        }
        let said: Value = serde_json::from_slice(&answer.bytes().await.unwrap_or_default()).unwrap_or_default();
        let reason = said["reason"].as_str().unwrap_or_default();
        Ok(match (status.as_u16(), reason) {
            // The app was removed, or it's another app's token.
            (410, _) | (400, "BadDeviceToken" | "DeviceTokenNotForTopic") => StatusCode::GONE,
            (429, _) => StatusCode::TOO_MANY_REQUESTS,
            _ => {
                if reason == "ExpiredProviderToken" {
                    *self.bearer.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                }
                eprintln!("swarm-relay: Apple answered {status} {reason}");
                StatusCode::BAD_GATEWAY
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    /// The push token, in hex.
    token: String,
    purpose: Purpose,
    /// The app was installed by Xcode, which uses Apple's other server.
    #[serde(default)]
    sandbox: bool,
}

async fn ticket(State(relay): State<Arc<Relay>>, Json(r): Json<Register>) -> Result<Json<Value>, StatusCode> {
    if !(32..=512).contains(&r.token.len()) || !r.token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let lasts = if r.purpose == Purpose::Alerts { ALERTS_LAST } else { ACTIVITY_LASTS };
    let ticket = Ticket { token: r.token, purpose: r.purpose, sandbox: r.sandbox, until: now() + lasts };
    let sealed = relay.seal(&ticket).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(json!({"ticket": sealed, "until": ticket.until})))
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Permission,
    Question,
    Auth,
    Waiting,
    Done,
    Failed,
    Test,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    Alert { host: String, session: String, kind: Kind },
    Counts { waiting: u32, working: u32, done: u32 },
}

#[derive(Deserialize)]
struct Push {
    ticket: String,
    #[serde(flatten)]
    message: Message,
}

/// 204: passed on. 410: the ticket won't work again. 429: too many. 502: Apple's fault, or ours.
async fn push(State(relay): State<Arc<Relay>>, Json(p): Json<Push>) -> StatusCode {
    let Some(ticket) = relay.open(&p.ticket) else { return StatusCode::GONE };
    let fits = match &p.message {
        Message::Alert { host, session, .. } => ticket.purpose == Purpose::Alerts && plain(host, 64) && plain(session, 64),
        Message::Counts { .. } => ticket.purpose == Purpose::Activity,
    };
    if !fits {
        return StatusCode::BAD_REQUEST;
    }
    if !relay.may_send(&ticket) {
        return StatusCode::TOO_MANY_REQUESTS;
    }
    relay.send(&ticket, p.message).await.unwrap_or_else(|e| {
        // Without the address, which has the token in it.
        eprintln!("swarm-relay: {e}");
        StatusCode::BAD_GATEWAY
    })
}

/// The key that encrypts tickets, made on first use.
pub fn secret(path: &std::path::Path) -> Result<[u8; 32]> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    match std::fs::read(path) {
        Ok(bytes) => {
            if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
                bail!("{} can be read by others: chmod 600 it", path.display());
            }
            bytes.try_into().ok().with_context(|| format!("{} isn't 32 bytes", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key: [u8; 32] = XChaCha20Poly1305::generate_key(&mut OsRng).into();
            std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(path)?.write_all(&key)?;
            Ok(key)
        }
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}
