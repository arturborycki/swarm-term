//! `swarm-relay`: see lib.rs, and README.md for how to run one.

use anyhow::{Context, Result};
use p256::pkcs8::DecodePrivateKey;
use swarm_relay::{secret, Maker, Relay};

fn setting(name: &str) -> Result<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty()).with_context(|| format!("{name} isn't set (see README.md)"))
}

#[tokio::main]
async fn main() -> Result<()> {
    let key = setting("APNS_KEY_FILE")?;
    let pem = std::fs::read_to_string(&key).with_context(|| format!("read {key}"))?;
    let maker = Maker {
        key: p256::ecdsa::SigningKey::from_pkcs8_pem(&pem).with_context(|| format!("{key} isn't an APNs key (.p8)"))?,
        key_id: setting("APNS_KEY_ID")?,
        team: setting("APNS_TEAM_ID")?,
        app: std::env::var("APNS_APP").unwrap_or_else(|_| "dev.swarm.mobile".into()),
    };
    let secret = secret(setting("SWARM_RELAY_SECRET_FILE")?.as_ref())?;
    let listen = std::env::var("SWARM_RELAY_LISTEN").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let listener = tokio::net::TcpListener::bind(&listen).await.with_context(|| format!("listen on {listen}"))?;
    println!("swarm-relay: listening on {listen}");
    let stop = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signals");
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
    };
    axum::serve(listener, Relay::new(&secret, maker)?.router()).with_graceful_shutdown(stop).await?;
    Ok(())
}
