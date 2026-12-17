//! Against a real host: `ios/scripts/test-host.sh start`, then
//!
//! ```text
//! SWARM_TEST_TARGET=user@address:2222 cargo test -- --ignored
//! ```
//!
//! The first run prints the key line to pass to `test-host.sh authorize`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use swarm_mobile::*;

struct Key(SigningKey);

impl KeySigner for Key {
    fn sign(&self, data: Vec<u8>) -> Result<Vec<u8>, SignError> {
        let sig: Signature = self.0.sign(&data);
        Ok(sig.to_bytes().to_vec())
    }
}

struct Quiet;
impl ConnectionListener for Quiet {
    fn on_change(&self) {}
    fn on_closed(&self) {}
}

#[derive(Default)]
struct Screen {
    text: Mutex<Vec<u8>>,
    end: Mutex<u64>,
    resets: Mutex<u32>,
    ended: Mutex<Option<String>>,
}

impl TerminalListener for Screen {
    fn on_reset(&self) {
        *self.resets.lock().unwrap() += 1;
    }
    fn on_output(&self, data: Vec<u8>, end: u64, _replay: bool) {
        *self.end.lock().unwrap() = end;
        self.text.lock().unwrap().extend(data);
    }
    fn on_exited(&self, code: Option<i32>, _signal: Option<i32>) {
        *self.ended.lock().unwrap() = Some(format!("exit {code:?}"));
    }
    fn on_closed(&self, reason: String) {
        *self.ended.lock().unwrap() = Some(reason);
    }
}

impl Screen {
    fn count(&self, what: &str) -> usize {
        String::from_utf8_lossy(&self.text.lock().unwrap()).matches(what).count()
    }

    async fn wait(&self, what: &str, test: impl Fn(&Screen) -> bool) {
        let start = Instant::now();
        while !test(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "no {what}; got {:?}", String::from_utf8_lossy(&self.text.lock().unwrap()));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn key() -> SigningKey {
    // Fixed, so the host has to be told only once. It opens nothing but the test sshd.
    SigningKey::from_slice(&[0x42; 32]).unwrap()
}

fn target() -> Target {
    let t = std::env::var("SWARM_TEST_TARGET").expect("SWARM_TEST_TARGET=user@address:port");
    let (user, rest) = t.split_once('@').unwrap();
    let (host, port) = rest.rsplit_once(':').unwrap();
    Target { host: host.into(), port: port.parse().unwrap(), user: user.into(), trusted_host_key: None }
}

async fn open(key: SigningKey, target: Target) -> Result<Arc<Connection>, ConnectError> {
    let x963 = key.verifying_key().to_sec1_point(false).as_bytes().to_vec();
    connect(target, x963, Arc::new(Key(key)), Arc::new(Quiet)).await
}

async fn trusted() -> Target {
    let mut t = target();
    match open(key(), t.clone()).await.err().expect("a host nobody trusted yet was accepted") {
        ConnectError::UnknownHostKey { host_key, fingerprint } => {
            assert!(fingerprint.starts_with("SHA256:"));
            t.trusted_host_key = Some(host_key);
        }
        e => panic!("{e}"),
    }
    t
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a host"]
async fn a_session_from_start_to_resume() {
    let x963 = key().verifying_key().to_sec1_point(false).as_bytes().to_vec();
    println!("{}", authorized_key(x963, "swarm-mobile tests".into()).unwrap());
    let target = trusted().await;
    let conn = open(key(), target.clone()).await.unwrap();
    println!("{:?}", conn.daemon());
    let made = conn.create_shell(80, 24).await.unwrap();

    let first = Arc::new(Screen::default());
    let term = conn.attach(made.id.clone(), 100, 30, None, first.clone()).await.unwrap();
    term.input(b"stty size; echo one-$((20+3))\n".to_vec());
    first.wait("output", |s| s.count("one-23") == 1 && s.count("30 100") == 1).await;
    term.resize(70, 20);
    term.input(b"stty size\n".to_vec());
    first.wait("the new size", |s| s.count("20 70") == 1).await;

    // The iPad goes to sleep; the session goes on.
    term.input(b"sleep 1; echo two-$((40+2))\n".to_vec());
    first.wait("the typed line", |s| s.count("two-$") >= 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    term.detach();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let offset = *first.end.lock().unwrap();
    conn.close().await;
    assert!(!conn.is_alive().await);
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let conn = open(key(), target).await.unwrap();
    assert!(conn.sessions().await.unwrap().iter().any(|s| s.id == made.id && s.running));
    let second = Arc::new(Screen::default());
    let term = conn.attach(made.id.clone(), 100, 30, Some(offset), second.clone()).await.unwrap();
    second.wait("what was missed", |s| s.count("two-42") == 1).await;
    assert_eq!(*second.resets.lock().unwrap(), 0);
    assert_eq!(second.count("one-23"), 0, "resuming sent what was already shown");

    term.input(b"exit 3\n".to_vec());
    second.wait("the exit", |s| s.ended.lock().unwrap().as_deref() == Some("exit Some(3)")).await;
    conn.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a host"]
async fn wrong_keys_are_refused() {
    let target = trusted().await;
    let stranger = SigningKey::from_slice(&[0x43; 32]).unwrap();
    assert!(matches!(open(stranger, target.clone()).await, Err(ConnectError::NotAuthorized)));

    let x963 = key().verifying_key().to_sec1_point(false).as_bytes().to_vec();
    // The same kind of key and another kind.
    let other_ed25519 = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBx5pLDmTXo3PqWQrKMJSmuE5rvLCUXHlBnYPyTHJ0pH";
    for other in [other_ed25519.to_string(), authorized_key(x963, String::new()).unwrap()] {
        let target = Target { trusted_host_key: Some(other), ..target.clone() };
        assert!(matches!(open(key(), target).await, Err(ConnectError::HostKeyChanged { .. })));
    }
}
