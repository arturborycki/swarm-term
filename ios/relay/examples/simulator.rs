//! The relay with the iOS Simulator in Apple's place: what's sent arrives through
//! `xcrun simctl push`. For trying notifications without an APNs key.
//!
//! Usage: cargo run --example simulator -- <Simulator's UDID> <bundle ID> [port]

use std::io::Write;

use axum::http::{HeaderMap, StatusCode, Uri};
use axum::Router;
use swarm_relay::{Maker, Relay};

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let (device, app) = (args.next().expect("a Simulator"), args.next().expect("a bundle ID"));
    let port = args.next().map_or(8787, |p| p.parse().expect("a port"));
    let to = app.clone();
    let apple = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: String| async move {
        println!("{} {} {body}", headers["apns-push-type"].to_str().unwrap_or("?"), uri.path().len());
        if headers["apns-push-type"] != "alert" {
            // simctl has no way to update a Live Activity.
            return StatusCode::OK;
        }
        let mut push = std::process::Command::new("xcrun").args(["simctl", "push", &device, &to, "-"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        push.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        if push.wait().unwrap().success() { StatusCode::OK } else { StatusCode::INTERNAL_SERVER_ERROR }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let apple_at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, apple).await });
    let maker = Maker { key: p256::ecdsa::SigningKey::from_slice(&[7; 32]).unwrap(), key_id: "none".into(), team: "none".into(), app };
    let http = reqwest::Client::builder().http2_prior_knowledge().build().unwrap();
    let relay = Relay::with(&[1; 32], maker, http, [apple_at.clone(), apple_at]);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    println!("relay on http://127.0.0.1:{port}");
    axum::serve(listener, relay.router()).await.unwrap();
}
