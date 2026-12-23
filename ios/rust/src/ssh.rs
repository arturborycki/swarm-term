//! The SSH side: one connection, one `swarmd bridge` on it.
//!
//! iOS can't run the system `ssh`, so this replaces `Client::connect_ssh`. The private key never
//! comes here: the app signs what it's given (with the Secure Enclave), and this puts the result
//! in SSH's format. Sessions are only ever opened with the key. A password is used for one thing,
//! when the user types it: putting the key on a host that doesn't have it yet.
//!
//! The same connection also runs scripts of the app's own on the host and reaches its ports. What
//! comes from the user or the host goes to a script as arguments, never into its text.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::public::{EcdsaPublicKey, KeyData};
use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, MethodKind, MethodSet};
use swarm_client::Client;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::TcpListener;

use crate::{ConnectError, KeySigner, Target};

/// How long reaching the host and logging in may each take.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// Most of the remote command's error output that is kept.
const MAX_STDERR: usize = 4096;
/// How long installing `swarmd` may take, its download included.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The release to install on hosts that have no `swarmd`, with the SHA-256 of its archives
/// (as in `site/src/site.ts`).
const RELEASES: &str = "https://github.com/arturborycki/swarm-term/releases/download/v0.2.1";
pub const VERSION: &str = "0.2.1";
const SHA256_X86_64: &str = "bec9432f7d5426e6a2b6ae6f8311f519e23da719035cc56ac0b8d11e8b23695e";
const SHA256_AARCH64: &str = "bd43f3917ca90dcf427bdc028f50f60c71b6ce35ff6f03b3db3b57132ebdb4aa";
const INSTALL_ARGS: [&str; 4] = [RELEASES, VERSION, SHA256_X86_64, SHA256_AARCH64];

/// The device key as an OpenSSH public key. `x963` is the uncompressed P-256 point
/// (`0x04 ‖ x ‖ y`), as CryptoKit exports it.
pub fn public_key(x963: &[u8], comment: &str) -> Result<PublicKey, ConnectError> {
    let point = EcdsaPublicKey::from_sec1_bytes(x963)
        .map_err(|e| ConnectError::BadKey { reason: e.to_string() })?;
    if !matches!(point, EcdsaPublicKey::NistP256(_)) {
        return Err(ConnectError::BadKey { reason: "not a P-256 key".into() });
    }
    Ok(PublicKey::new(KeyData::Ecdsa(point), comment))
}

/// An SSH string: a big-endian length, then the bytes.
fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// A positive SSH mpint: no leading zeros, except one when the top bit is set.
fn put_mpint(out: &mut Vec<u8>, bytes: &[u8]) {
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    let mut n = bytes[start..].to_vec();
    if n.first().is_some_and(|b| b & 0x80 != 0) {
        n.insert(0, 0);
    }
    put_string(out, &n);
}

/// `r ‖ s` (64 bytes, what CryptoKit's `rawRepresentation` is) as an SSH signature.
pub(crate) fn ssh_signature(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() != 64 {
        return None;
    }
    let mut rs = Vec::with_capacity(74);
    put_mpint(&mut rs, &raw[..32]);
    put_mpint(&mut rs, &raw[32..]);
    let mut sig = Vec::with_capacity(104);
    put_string(&mut sig, b"ecdsa-sha2-nistp256");
    put_string(&mut sig, &rs);
    Some(sig)
}

struct DeviceSigner(Arc<dyn KeySigner>);

#[derive(Debug)]
enum SignFailure {
    Link,
    Key(String),
}

impl From<russh::SendError> for SignFailure {
    fn from(_: russh::SendError) -> Self {
        SignFailure::Link
    }
}

impl russh::Signer for DeviceSigner {
    type Error = SignFailure;

    async fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        _hash: Option<HashAlg>,
        to_sign: Vec<u8>,
    ) -> Result<Vec<u8>, SignFailure> {
        let signer = self.0.clone();
        // May wait for Face ID, so not on an async thread.
        let (mut data, raw) = tokio::task::spawn_blocking(move || {
            let raw = signer.sign(to_sign.clone());
            (to_sign, raw)
        })
        .await
        .map_err(|e| SignFailure::Key(e.to_string()))?;
        let raw = raw.map_err(|e| SignFailure::Key(e.to_string()))?;
        let sig = ssh_signature(&raw).ok_or_else(|| SignFailure::Key("the signature isn't 64 bytes".into()))?;
        put_string(&mut data, &sig);
        Ok(data)
    }
}

/// Accepts the one host key the user trusted, and remembers what the host showed instead.
struct HostCheck {
    trusted: Option<PublicKey>,
    seen: Arc<Mutex<Option<PublicKey>>>,
}

impl client::Handler for HostCheck {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, russh::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        *self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(key.clone());
        Ok(self.trusted.as_ref().is_some_and(|t| t.key_data() == key.key_data()))
    }
}

/// The host key kinds to accept: the trusted key's own, so a host that has several keys shows
/// the one that was trusted.
fn host_key_algorithms(trusted: Option<&PublicKey>) -> Vec<Algorithm> {
    let rsa = [
        Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
        Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
    ];
    match trusted.map(PublicKey::algorithm) {
        Some(Algorithm::Rsa { .. }) => rsa.to_vec(),
        Some(other) => vec![other],
        None => [Algorithm::Ed25519]
            .into_iter()
            .chain([EcdsaCurve::NistP256, EcdsaCurve::NistP384, EcdsaCurve::NistP521].map(|curve| Algorithm::Ecdsa { curve }))
            .chain(rsa)
            .collect(),
    }
}

/// A logged-in SSH connection whose `swarmd bridge` answered.
pub struct Link {
    pub client: Client,
    ssh: Arc<Handle<HostCheck>>,
}

/// Connects and checks the host's key. Nobody is logged in yet.
async fn reach(target: &Target) -> Result<Handle<HostCheck>, ConnectError> {
    let trusted = match &target.trusted_host_key {
        Some(line) => Some(
            PublicKey::from_openssh(line).map_err(|e| ConnectError::BadKey { reason: format!("trusted host key: {e}") })?,
        ),
        None => None,
    };
    let config = client::Config {
        preferred: russh::Preferred {
            key: Cow::Owned(host_key_algorithms(trusted.as_ref())),
            ..russh::Preferred::DEFAULT
        },
        // A dead link is noticed within about 15 seconds.
        keepalive_interval: Some(Duration::from_secs(5)),
        keepalive_max: 2,
        nodelay: true,
        ..Default::default()
    };
    let seen = Arc::new(Mutex::new(None));
    let check = HostCheck { trusted: trusted.clone(), seen: seen.clone() };
    let connecting = client::connect(Arc::new(config), (target.host.as_str(), target.port), check);
    match tokio::time::timeout(STEP_TIMEOUT, connecting).await {
        Ok(Ok(ssh)) => Ok(ssh),
        Err(_) => Err(ConnectError::Unreachable { reason: "the host didn't answer".into() }),
        Ok(Err(e)) => {
            let seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            Err(match seen {
                Some(key) if trusted.as_ref().is_none_or(|t| t.key_data() != key.key_data()) => {
                    let host_key = key.to_openssh().unwrap_or_default();
                    let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
                    match trusted {
                        None => ConnectError::UnknownHostKey { host_key, fingerprint },
                        Some(_) => ConnectError::HostKeyChanged { fingerprint },
                    }
                }
                // Restricted to the trusted key's kind, so a host without one has new keys.
                None if trusted.is_some() && matches!(e, russh::Error::NoCommonAlgo { .. }) => {
                    ConnectError::HostKeyChanged { fingerprint: "a different kind of key".into() }
                }
                _ => ConnectError::Unreachable { reason: e.to_string() },
            })
        }
    }
}

fn takes_passwords(methods: &MethodSet) -> bool {
    methods.contains(&MethodKind::Password) || methods.contains(&MethodKind::KeyboardInteractive)
}

/// Logs in with the device key.
async fn login(target: &Target, x963: &[u8], signer: Arc<dyn KeySigner>) -> Result<Handle<HostCheck>, ConnectError> {
    let key = public_key(x963, "")?;
    let mut ssh = reach(target).await?;
    let mut signer = DeviceSigner(signer);
    // Outside the timeout's reach when the key asks for Face ID: the server has its own limit.
    match ssh.authenticate_publickey_with(target.user.clone(), key, None, &mut signer).await {
        Ok(AuthResult::Success) => Ok(ssh),
        Ok(AuthResult::Failure { remaining_methods, .. }) => {
            Err(ConnectError::NotAuthorized { password: takes_passwords(&remaining_methods) })
        }
        Err(SignFailure::Key(reason)) => Err(ConnectError::BadKey { reason }),
        Err(SignFailure::Link) => Err(ConnectError::Unreachable { reason: "the connection was lost".into() }),
    }
}

fn lost(e: russh::Error) -> ConnectError {
    ConnectError::Unreachable { reason: e.to_string() }
}

/// Logs in with a password, as the `password` method or as the answer to the server's question
/// (`keyboard-interactive`, all that some servers offer).
async fn login_with_password(ssh: &mut Handle<HostCheck>, user: &str, password: &str) -> Result<(), ConnectError> {
    let AuthResult::Failure { remaining_methods: offered, .. } = ssh.authenticate_none(user).await.map_err(lost)? else {
        return Ok(());
    };
    if offered.contains(&MethodKind::Password) {
        return match ssh.authenticate_password(user, password).await.map_err(lost)? {
            AuthResult::Success => Ok(()),
            AuthResult::Failure { partial_success: true, .. } => Err(ConnectError::SetupFailed { reason: MORE_THAN_PASSWORD.into() }),
            AuthResult::Failure { .. } => Err(ConnectError::WrongPassword),
        };
    }
    if !offered.contains(&MethodKind::KeyboardInteractive) {
        return Err(ConnectError::NotAuthorized { password: false });
    }
    let mut answered = false;
    let mut step = ssh.authenticate_keyboard_interactive_start(user, None).await.map_err(lost)?;
    loop {
        let prompts = match step {
            KeyboardInteractiveAuthResponse::Success => return Ok(()),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Err(ConnectError::WrongPassword),
            KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => prompts,
        };
        // The password answers one hidden question. Anything else asks for something we don't have.
        let answers = match prompts.as_slice() {
            [] => vec![],
            [one] if !one.echo && !answered => {
                answered = true;
                vec![password.to_string()]
            }
            [one] if !one.echo && one.prompt.to_lowercase().contains("password") => return Err(ConnectError::WrongPassword),
            _ => return Err(ConnectError::SetupFailed { reason: MORE_THAN_PASSWORD.into() }),
        };
        step = ssh.authenticate_keyboard_interactive_respond(answers).await.map_err(lost)?;
    }
}

const MORE_THAN_PASSWORD: &str = "the host asks for more than a password";

/// `'…'` for a POSIX shell.
pub fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Runs `swarmd` with the script's arguments: the copy installed for the user, the one on `PATH`,
/// and on a Mac also Homebrew's and the one in the app, which ssh's short `PATH` doesn't have.
pub const FIND_SWARMD: &str = r#"for p in "$HOME/.local/share/swarm/bin/swarmd" "$(command -v swarmd)" \
    /opt/homebrew/bin/swarmd /usr/local/bin/swarmd \
    /Applications/Swarm.app/Contents/MacOS/swarmd "$HOME/Applications/Swarm.app/Contents/MacOS/swarmd"
do [ -x "$p" ] && exec "$p" "$@"; done
echo "swarmd isn't installed" >&2; exit 127"#;

/// A command that runs `script` with `sh`, whatever the user's own shell is.
fn sh_command(script: &str, args: &[&str]) -> String {
    let mut command = format!("exec /bin/sh -c {} swarm", quoted(script));
    for arg in args {
        command += " ";
        command += &quoted(arg);
    }
    command
}

/// What a script on the host left.
pub struct Output {
    pub status: Option<u32>,
    pub out: Vec<u8>,
    err: Vec<u8>,
    /// There was more output than asked for.
    pub cut: bool,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).into_owned()
    }

    /// Why it failed: its own words, if it had any.
    fn why(&self) -> String {
        let said = String::from_utf8_lossy(&self.err).trim().to_string();
        match self.status {
            _ if !said.is_empty() => said,
            Some(code) => format!("the host's command failed ({code})"),
            None => "the connection was lost".into(),
        }
    }
}

async fn run(ssh: &Handle<HostCheck>, script: &str, args: &[&str], stdin: Option<Vec<u8>>, limit: usize) -> Result<Output, russh::Error> {
    let channel = ssh.channel_open_session().await?;
    channel.exec(true, sh_command(script, args)).await?;
    let (mut from_host, to_host) = channel.split();
    let mut ran = Output { status: None, out: Vec::new(), err: Vec::new(), cut: false };
    let feed = async {
        if let Some(data) = stdin {
            to_host.data(&data[..]).await?;
        }
        to_host.eof().await
    };
    let read = async {
        while let Some(msg) = from_host.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    let room = limit.saturating_sub(ran.out.len()).min(data.len());
                    ran.out.extend_from_slice(&data[..room]);
                    if room < data.len() {
                        ran.cut = true;
                        break;
                    }
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    let room = MAX_STDERR.saturating_sub(ran.err.len()).min(data.len());
                    ran.err.extend_from_slice(&data[..room]);
                }
                ChannelMsg::ExitStatus { exit_status } => ran.status = Some(exit_status),
                _ => {}
            }
        }
    };
    // A script that ends without reading its input says why itself.
    {
        tokio::pin!(read);
        tokio::select! {
            _ = &mut read => {}
            _ = feed => read.await,
        }
    }
    let _ = to_host.close().await;
    Ok(ran)
}

/// Runs a script while setting up a host, and waits for it to end well.
async fn run_script(ssh: &Handle<HostCheck>, script: &str, args: &[&str]) -> Result<(), ConnectError> {
    let ran = run(ssh, script, args, None, 4096).await.map_err(lost)?;
    if ran.status == Some(0) {
        return Ok(());
    }
    Err(ConnectError::SetupFailed { reason: ran.why() })
}

/// Puts the key line `line` on the host, logging in with `password` this once.
pub async fn add_key(target: &Target, password: &str, line: &str) -> Result<(), ConnectError> {
    // Without a trusted key, `reach` fails: a password never goes to a host that wasn't checked.
    let mut ssh = reach(target).await?;
    let work = async {
        login_with_password(&mut ssh, &target.user, password).await?;
        run_script(&ssh, include_str!("add-key.sh"), &[line]).await
    };
    let done = tokio::time::timeout(STEP_TIMEOUT * 2, work)
        .await
        .unwrap_or_else(|_| Err(ConnectError::Unreachable { reason: "the host didn't answer".into() }));
    let _ = ssh.disconnect(Disconnect::ByApplication, "", "").await;
    done
}

/// Has the host download `swarmd` and install it for the user.
pub async fn install_daemon(target: &Target, x963: &[u8], signer: Arc<dyn KeySigner>) -> Result<(), ConnectError> {
    let ssh = login(target, x963, signer).await?;
    let done = tokio::time::timeout(INSTALL_TIMEOUT, run_script(&ssh, include_str!("install.sh"), &INSTALL_ARGS))
        .await
        .unwrap_or_else(|_| Err(ConnectError::SetupFailed { reason: "the download took too long".into() }));
    let _ = ssh.disconnect(Disconnect::ByApplication, "", "").await;
    done
}

impl Link {
    pub async fn open(target: &Target, x963: &[u8], signer: Arc<dyn KeySigner>) -> Result<Link, ConnectError> {
        let ssh = login(target, x963, signer).await?;
        let client = tokio::time::timeout(STEP_TIMEOUT, bridge(&ssh))
            .await
            .unwrap_or_else(|_| Err(ConnectError::NoDaemon { reason: "swarmd didn't answer".into() }))?;
        Ok(Link { client, ssh: Arc::new(ssh) })
    }

    /// Runs `script` with `sh` on the host, `args` as its arguments and `stdin` as its input.
    /// Fails if it exits with anything but 0, with what it said. Past `limit` its output is cut.
    pub async fn run(&self, script: &str, args: &[&str], stdin: Option<Vec<u8>>, limit: usize, within: Duration) -> anyhow::Result<Output> {
        let work = run(&self.ssh, script, args, stdin, limit);
        let ran = tokio::time::timeout(within, work).await.map_err(|_| anyhow::anyhow!("the host took too long"))??;
        match ran.status {
            _ if ran.cut => Ok(ran),
            Some(0) => Ok(ran),
            _ => Err(anyhow::anyhow!(ran.why())),
        }
    }

    /// Installs or updates `swarmd` for the user, over this connection.
    pub async fn install(&self) -> anyhow::Result<()> {
        self.run(include_str!("install.sh"), &INSTALL_ARGS, None, 4096, INSTALL_TIMEOUT).await?;
        Ok(())
    }

    /// Listens on this device's loopback address and passes each connection on to `port` of the
    /// host's. Asks for the same number, since pages often name their own port.
    pub async fn forward(&self, port: u16) -> std::io::Result<(u16, tokio::task::JoinHandle<()>)> {
        let listener = match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(("127.0.0.1", 0)).await?,
        };
        let local = listener.local_addr()?.port();
        let ssh = self.ssh.clone();
        let task = tokio::spawn(async move {
            // Dropped with this task, and the connections with it.
            let mut open = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = open.join_next() => {}
                    conn = listener.accept() => {
                        let Ok((mut conn, _)) = conn else { break };
                        let ssh = ssh.clone();
                        open.spawn(async move {
                            let Ok(channel) = ssh.channel_open_direct_tcpip("localhost", port.into(), "127.0.0.1", 0).await else { return };
                            let _ = tokio::io::copy_bidirectional(&mut conn, &mut channel.into_stream()).await;
                        });
                    }
                }
            }
        });
        Ok((local, task))
    }

    /// Ends the connection; attachments report it as closed.
    pub async fn close(&self) {
        self.client.close();
        let _ = self.ssh.disconnect(Disconnect::ByApplication, "", "").await;
    }
}

/// Runs `swarmd bridge` on the host and speaks the protocol over its stdin and stdout.
async fn bridge(ssh: &Handle<HostCheck>) -> Result<Client, ConnectError> {
    let channel = ssh.channel_open_session().await.map_err(lost)?;
    channel.exec(true, sh_command(FIND_SWARMD, &["bridge"])).await.map_err(lost)?;

    let (ours, theirs) = tokio::io::duplex(256 * 1024);
    let (rd, wr) = tokio::io::split(ours);
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let pump = tokio::spawn(pump(channel, theirs, stderr.clone()));
    match Client::handshake(rd, wr, "Swarm for iPad").await {
        Ok(client) => {
            // The client only notices a lost link when it next waits for an answer.
            let lost = client.clone();
            tokio::spawn(async move {
                let _ = pump.await;
                lost.close();
            });
            Ok(client)
        }
        Err(e) => {
            // The command's own words come first, and may arrive just after its output ended.
            let status = tokio::time::timeout(Duration::from_secs(1), pump).await.ok().and_then(Result::ok).flatten();
            // What a shell exits with when there's no such command.
            if status == Some(127) {
                return Err(ConnectError::DaemonMissing);
            }
            let said = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let said = String::from_utf8_lossy(&said).trim().to_string();
            Err(ConnectError::NoDaemon { reason: if said.is_empty() { e.to_string() } else { said } })
        }
    }
}

/// Carries bytes between the SSH channel and the protocol until either side ends. Returns the
/// command's exit status, if it ended.
async fn pump(channel: russh::Channel<client::Msg>, theirs: DuplexStream, stderr: Arc<Mutex<Vec<u8>>>) -> Option<u32> {
    let (mut from_host, to_host) = channel.split();
    let (mut from_client, mut to_client) = tokio::io::split(theirs);
    let mut status = None;
    let up = async {
        let mut buf = vec![0u8; 32 * 1024];
        while let Ok(n @ 1..) = from_client.read(&mut buf).await {
            if to_host.data(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = to_host.close().await;
    };
    let down = async {
        while let Some(msg) = from_host.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    if to_client.write_all(&data).await.is_err() {
                        break;
                    }
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    let mut said = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let room = MAX_STDERR.saturating_sub(said.len()).min(data.len());
                    said.extend_from_slice(&data[..room]);
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
    };
    tokio::select! { _ = up => {}, _ = down => {} }
    let _ = to_client.shutdown().await;
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{signature::Signer, Signature, SigningKey};
    use russh::keys::ssh_encoding::{Decode, Decoder};

    #[test]
    fn signatures_are_in_ssh_format() {
        // Enough tries to meet r and s with a top bit set and with leading zeros.
        let key = SigningKey::from_slice(&[7; 32]).unwrap();
        for i in 0..600u32 {
            let sig: Signature = key.sign(&i.to_be_bytes());
            let blob = ssh_signature(&sig.to_bytes()).unwrap();
            let parsed = russh::keys::ssh_key::Signature::decode(&mut Decoder::new(&blob[..]).unwrap()).unwrap();
            let x963 = key.verifying_key().to_sec1_point(false);
            let public = public_key(x963.as_bytes(), "").unwrap();
            russh::keys::signature::Verifier::verify(&public, &i.to_be_bytes(), &parsed).unwrap();
        }
        assert!(ssh_signature(&[0; 63]).is_none());
    }

    #[test]
    fn a_public_key_is_one_line() {
        let key = SigningKey::from_slice(&[7; 32]).unwrap();
        let point = key.verifying_key().to_sec1_point(false);
        let line = crate::authorized_key(point.as_bytes().to_vec(), "my\niPad".into()).unwrap();
        assert!(line.starts_with("ecdsa-sha2-nistp256 ") && line.ends_with(" myiPad") && !line.contains('\n'), "{line}");
        assert!(crate::authorized_key(vec![], String::new()).is_err());
    }

    #[test]
    fn a_trusted_host_key_is_the_only_kind_asked_for() {
        let ed = PublicKey::from_openssh("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBx5pLDmTXo3PqWQrKMJSmuE5rvLCUXHlBnYPyTHJ0pH").unwrap();
        assert_eq!(host_key_algorithms(Some(&ed)), [Algorithm::Ed25519]);
        assert!(!host_key_algorithms(None).contains(&Algorithm::Rsa { hash: None }));
    }
}
