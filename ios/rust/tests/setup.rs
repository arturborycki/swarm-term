//! Getting the key onto a host with a password, against a server of the test's own.

mod common;

use std::sync::{Arc, Mutex};

use common::{Host, Takes, USER};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use swarm_mobile::*;

struct Key(SigningKey);

impl KeySigner for Key {
    fn sign(&self, data: Vec<u8>) -> Result<Vec<u8>, SignError> {
        let sig: Signature = self.0.sign(&data);
        Ok(sig.to_bytes().to_vec())
    }
}

#[derive(Default)]
struct Events(Mutex<bool>);

impl ConnectionListener for Events {
    fn on_change(&self) {}
    fn on_closed(&self) {
        *self.0.lock().unwrap() = true;
    }
}

struct Setup {
    home: std::path::PathBuf,
    password: String,
    key: SigningKey,
    target: Target,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Setup {
    async fn new(takes: Takes) -> Setup {
        let id: String = common::random()[..8].iter().map(|b| format!("{b:02x}")).collect();
        let home = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("home-{id}"));
        std::fs::create_dir_all(&home).unwrap();
        let password = format!("it's \"{id}\" $HOME");
        let port = Host { home: home.clone(), password: password.clone(), takes }.serve(0).await;
        let key = SigningKey::from_slice(&common::random()).unwrap();
        let target = Target { host: "127.0.0.1".into(), port, user: USER.into(), trusted_host_key: None };
        Setup { home, password, key, target }
    }

    fn x963(&self) -> Vec<u8> {
        self.key.verifying_key().to_sec1_point(false).as_bytes().to_vec()
    }

    async fn connect(&self) -> ConnectError {
        let signer = Arc::new(Key(self.key.clone()));
        connect(self.target.clone(), self.x963(), signer, Arc::new(Events::default())).await.err().expect("no swarmd there")
    }

    async fn trust(&mut self) {
        let ConnectError::UnknownHostKey { host_key, .. } = self.connect().await else { panic!("trusted already") };
        self.target.trusted_host_key = Some(host_key);
    }

    async fn add_key(&self, password: &str) -> Result<(), ConnectError> {
        add_key(self.target.clone(), password.into(), self.x963(), "Tester's iPad".into()).await
    }

    fn keys(&self) -> String {
        std::fs::read_to_string(self.home.join(".ssh/authorized_keys")).unwrap_or_default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_puts_the_key_on_the_host() {
    for takes in [Takes::Password, Takes::Question { more: 0 }] {
        let mut t = Setup::new(takes).await;
        t.trust().await;
        assert!(matches!(t.connect().await, ConnectError::NotAuthorized { password: true }));
        assert!(matches!(t.add_key("nope").await, Err(ConnectError::WrongPassword)));
        assert_eq!(t.keys(), "");

        // The file's last line has no end.
        std::fs::create_dir_all(t.home.join(".ssh")).unwrap();
        std::fs::write(t.home.join(".ssh/authorized_keys"), "# someone else's").unwrap();
        for _ in 0..2 {
            t.add_key(&t.password).await.unwrap();
        }
        let line = authorized_key(t.x963(), "Tester's iPad".into()).unwrap();
        assert_eq!(t.keys(), format!("# someone else's\n{line}\n"), "added once, and nothing else changed");

        // The key is enough now, and what's missing next is swarmd.
        let next = t.connect().await;
        assert!(matches!(next, ConnectError::DaemonMissing), "{next}");

        // One that's only inside the Mac app is found.
        let bin = t.home.join("Applications/Swarm.app/Contents/MacOS");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("swarmd"), "#!/bin/sh\necho \"ran $*\" >&2; exit 1\n").unwrap();
        std::fs::set_permissions(bin.join("swarmd"), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let next = t.connect().await;
        assert!(matches!(&next, ConnectError::NoDaemon { reason } if reason == "ran bridge"), "{next}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_goes_only_to_a_trusted_host() {
    let mut t = Setup::new(Takes::Password).await;
    assert!(matches!(t.add_key(&t.password).await, Err(ConnectError::UnknownHostKey { .. })));
    t.target.trusted_host_key = Some(authorized_key(t.x963(), String::new()).unwrap());
    assert!(matches!(t.add_key(&t.password).await, Err(ConnectError::HostKeyChanged { .. })));
    assert_eq!(t.keys(), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_that_want_something_else_are_told_apart() {
    let mut t = Setup::new(Takes::KeysOnly).await;
    t.trust().await;
    assert!(matches!(t.connect().await, ConnectError::NotAuthorized { password: false }));
    assert!(matches!(t.add_key(&t.password).await, Err(ConnectError::NotAuthorized { password: false })));

    let mut t = Setup::new(Takes::Question { more: 1 }).await;
    t.trust().await;
    let refused = t.add_key(&t.password).await.unwrap_err();
    assert!(refused.to_string().contains("more than a password"), "{refused}");
    assert_eq!(t.keys(), "");
}
