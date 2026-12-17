//! The SSH side: one connection, one `swarmd bridge` on it.
//!
//! iOS can't run the system `ssh`, so this replaces `Client::connect_ssh`. The private key never
//! comes here: the app signs what it's given (with the Secure Enclave), and this puts the result
//! in SSH's format. Only public key authentication is offered.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::public::{EcdsaPublicKey, KeyData};
use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use swarm_client::Client;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use crate::{ConnectError, KeySigner, Target};

/// How long reaching the host and logging in may each take.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// Most of the remote command's error output that is kept.
const MAX_STDERR: usize = 4096;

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
    ssh: Handle<HostCheck>,
}

impl Link {
    pub async fn open(target: &Target, x963: &[u8], signer: Arc<dyn KeySigner>) -> Result<Link, ConnectError> {
        let key = public_key(x963, "")?;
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
        let mut ssh = match tokio::time::timeout(STEP_TIMEOUT, connecting).await {
            Ok(Ok(ssh)) => ssh,
            Err(_) => return Err(ConnectError::Unreachable { reason: "the host didn't answer".into() }),
            Ok(Err(e)) => {
                let seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                return Err(match seen {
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
                });
            }
        };

        let mut signer = DeviceSigner(signer);
        // Outside the timeout's reach when the key asks for Face ID: the server has its own limit.
        match ssh.authenticate_publickey_with(target.user.clone(), key, None, &mut signer).await {
            Ok(r) if r.success() => {}
            Ok(_) => return Err(ConnectError::NotAuthorized),
            Err(SignFailure::Key(reason)) => return Err(ConnectError::BadKey { reason }),
            Err(SignFailure::Link) => return Err(ConnectError::Unreachable { reason: "the connection was lost".into() }),
        }

        let client = tokio::time::timeout(STEP_TIMEOUT, bridge(&ssh))
            .await
            .unwrap_or_else(|_| Err(ConnectError::NoDaemon { reason: "swarmd didn't answer".into() }))?;
        Ok(Link { client, ssh })
    }

    /// Ends the connection; attachments report it as closed.
    pub async fn close(&self) {
        self.client.close();
        let _ = self.ssh.disconnect(Disconnect::ByApplication, "", "").await;
    }
}

/// Runs `swarmd bridge` on the host and speaks the protocol over its stdin and stdout.
async fn bridge(ssh: &Handle<HostCheck>) -> Result<Client, ConnectError> {
    let lost = |e: russh::Error| ConnectError::Unreachable { reason: e.to_string() };
    let channel = ssh.channel_open_session().await.map_err(lost)?;
    channel.exec(true, swarm_client::remote_swarmd_command("bridge")).await.map_err(lost)?;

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
            let _ = tokio::time::timeout(Duration::from_secs(1), pump).await;
            let said = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let said = String::from_utf8_lossy(&said).trim().to_string();
            Err(ConnectError::NoDaemon { reason: if said.is_empty() { e.to_string() } else { said } })
        }
    }
}

/// Carries bytes between the SSH channel and the protocol until either side ends.
async fn pump(channel: russh::Channel<client::Msg>, theirs: DuplexStream, stderr: Arc<Mutex<Vec<u8>>>) {
    let (mut from_host, to_host) = channel.split();
    let (mut from_client, mut to_client) = tokio::io::split(theirs);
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
                ChannelMsg::Close => break,
                _ => {}
            }
        }
    };
    tokio::select! { _ = up => {}, _ = down => {} }
    let _ = to_client.shutdown().await;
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
