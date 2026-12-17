//! An SSH server for tests: on this machine only, with one made-up user and a home folder of its
//! own, where keys and `swarmd` are missing until something puts them there.

#![allow(dead_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, Msg, Response, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;

pub const USER: &str = "tester";

#[derive(Clone, Copy, PartialEq)]
pub enum Takes {
    Password,
    /// The password as the answer to a question, then this many more questions.
    Question { more: usize },
    KeysOnly,
}

#[derive(Clone)]
pub struct Host {
    pub home: PathBuf,
    pub password: String,
    pub takes: Takes,
}

impl Host {
    /// Serves on a free port of 127.0.0.1 (or on `port`) until the runtime ends. Returns the port.
    pub async fn serve(self, port: u16) -> u16 {
        let mut methods = MethodSet::empty();
        methods.push(MethodKind::PublicKey);
        match self.takes {
            Takes::Password => methods.push(MethodKind::Password),
            Takes::Question { .. } => methods.push(MethodKind::KeyboardInteractive),
            Takes::KeysOnly => {}
        }
        let config = server::Config {
            methods,
            auth_rejection_time: std::time::Duration::from_millis(50),
            keys: vec![PrivateKey::from(Ed25519Keypair::from_seed(&random()))],
            ..Default::default()
        };
        let socket = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let mut listener = Listener(self);
        tokio::spawn(async move { listener.run_on_socket(Arc::new(config), &socket).await });
        port
    }
}

pub fn random() -> [u8; 32] {
    use std::io::Read;
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut bytes).unwrap();
    bytes
}

struct Listener(Host);

impl server::Server for Listener {
    type Handler = Login;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Login {
        Login { host: self.0.clone(), answers: 0, stdin: HashMap::new() }
    }
}

struct Login {
    host: Host,
    answers: usize,
    stdin: HashMap<ChannelId, ChildStdin>,
}

impl server::Handler for Login {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, russh::Error> {
        let keys = std::fs::read_to_string(self.host.home.join(".ssh/authorized_keys")).unwrap_or_default();
        let known = keys
            .lines()
            .filter_map(|l| russh::keys::PublicKey::from_openssh(l).ok())
            .any(|k| k.key_data() == key.public_key.key_data());
        Ok(if user == USER && known { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, russh::Error> {
        let right = self.host.takes == Takes::Password && user == USER && password == self.host.password;
        Ok(if right { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, russh::Error> {
        let Takes::Question { more } = self.host.takes else { return Ok(Auth::reject()) };
        if let Some(mut answers) = response {
            if user != USER || answers.next().as_deref() != Some(self.host.password.as_bytes()) {
                return Ok(Auth::reject());
            }
            self.answers += 1;
            if self.answers > more {
                return Ok(Auth::Accept);
            }
        }
        let question = if self.answers == 0 { "Password: " } else { "Code: " };
        Ok(Auth::Partial {
            name: Cow::Borrowed(""),
            instructions: Cow::Borrowed(""),
            prompts: Cow::Owned(vec![(Cow::Borrowed(question), false)]),
        })
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), russh::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(&mut self, id: ChannelId, data: &[u8], session: &mut Session) -> Result<(), russh::Error> {
        let home = &self.host.home;
        // Nothing of the real user's: not their home, PATH or daemon, nor this Mac's installed swarmd.
        let mut command = String::from_utf8_lossy(data).into_owned();
        for dir in ["/Applications/", "/opt/homebrew/", "/usr/local/"] {
            command = command.replace(&format!(" {dir}"), &format!(" {}{dir}", home.display()));
        }
        let mut child = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .env("SWARM_CONFIG", home.join("init.lua"))
            // Commits need an author, and the user's own git settings have no say here.
            .envs(["AUTHOR", "COMMITTER"].into_iter().flat_map(|w| [(format!("GIT_{w}_NAME"), "t"), (format!("GIT_{w}_EMAIL"), "t@t")]))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("SWARM_RUNTIME_DIR", home.join("run"))
            .env("SWARM_STATE_DIR", home.join("state"))
            .current_dir(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        self.stdin.insert(id, child.stdin.take().unwrap());
        session.channel_success(id)?;
        let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let handle = session.handle();
        tokio::spawn(async move {
            let output = async {
                let mut buf = vec![0; 32 * 1024];
                while let Ok(n @ 1..) = out.read(&mut buf).await {
                    let _ = handle.data(id, buf[..n].to_vec()).await;
                }
            };
            let errors = async {
                let mut buf = vec![0; 4096];
                while let Ok(n @ 1..) = err.read(&mut buf).await {
                    let _ = handle.extended_data(id, 1, buf[..n].to_vec()).await;
                }
            };
            tokio::join!(output, errors);
            let code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(255);
            let _ = handle.exit_status_request(id, code as u32).await;
            let _ = handle.eof(id).await;
            let _ = handle.close(id).await;
        });
        Ok(())
    }

    async fn data(&mut self, id: ChannelId, data: &[u8], _: &mut Session) -> Result<(), russh::Error> {
        if let Some(stdin) = self.stdin.get_mut(&id) {
            let _ = stdin.write_all(data).await;
        }
        Ok(())
    }

    async fn channel_eof(&mut self, id: ChannelId, _: &mut Session) -> Result<(), russh::Error> {
        self.stdin.remove(&id);
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), russh::Error> {
        assert_eq!(host, "localhost");
        let Ok(mut to) = tokio::net::TcpStream::connect(("127.0.0.1", port as u16)).await else { return Ok(()) };
        reply.accept().await;
        tokio::spawn(async move { tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut to).await });
        Ok(())
    }

    async fn channel_close(&mut self, id: ChannelId, _: &mut Session) -> Result<(), russh::Error> {
        self.stdin.remove(&id);
        Ok(())
    }
}
