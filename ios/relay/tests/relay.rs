//! The relay against a server in Apple's place.

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode, Uri};
use axum::Router;
use p256::ecdsa::{signature::Verifier, Signature, SigningKey, VerifyingKey};
use serde_json::{json, Value};
use swarm_relay::{Maker, Relay};

type Seen = Arc<Mutex<Vec<(String, HeaderMap, Value)>>>;

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    address
}

/// Apple speaks HTTP/2 only, so the client does here too. Tokens that start with `dead` are gone.
async fn start() -> (String, Seen, SigningKey) {
    let seen = Seen::default();
    let record = seen.clone();
    let apple = serve(Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: String| async move {
        record.lock().unwrap().push((uri.to_string(), headers, serde_json::from_str(&body).unwrap()));
        match uri.path() {
            p if p.contains("/dead") => (StatusCode::GONE, r#"{"reason":"Unregistered"}"#),
            p if p.contains("/bad") => (StatusCode::FORBIDDEN, r#"{"reason":"InvalidProviderToken"}"#),
            _ => (StatusCode::OK, ""),
        }
    }))
    .await;
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let maker = Maker { key: key.clone(), key_id: "KEYID".into(), team: "TEAM".into(), app: "dev.example".into() };
    let http = reqwest::Client::builder().http2_prior_knowledge().build().unwrap();
    let relay = Relay::with(&[1; 32], maker, http, [apple.clone(), format!("{apple}/sandbox")]);
    (serve(relay.router()).await, seen, key)
}

async fn ask(url: &str, body: Value) -> (u16, Value) {
    let answer = reqwest::Client::new().post(url).header("content-type", "application/json").body(body.to_string()).send().await.unwrap();
    (answer.status().as_u16(), serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap_or_default())
}

async fn ticket(relay: &str, token: &str, purpose: &str) -> String {
    let (code, said) = ask(&format!("{relay}/v1/ticket"), json!({"token": token, "purpose": purpose, "sandbox": purpose == "activity"})).await;
    assert_eq!(code, 200);
    said["ticket"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn messages_reach_apple_as_it_wants_them() {
    let (relay, seen, key) = start().await;
    let token = "ab".repeat(32);
    let alerts = ticket(&relay, &token, "alerts").await;
    assert!(!alerts.contains(&token), "the ticket doesn't give the token away");
    let push = format!("{relay}/v1/push");
    assert_eq!(ask(&push, json!({"ticket": alerts, "host": "H-1", "session": "01ABC", "kind": "permission"})).await.0, 204);
    let counts = ticket(&relay, &token, "activity").await;
    assert_eq!(ask(&push, json!({"ticket": counts, "waiting": 1, "working": 2, "done": 0})).await.0, 204);

    let seen = seen.lock().unwrap();
    let (uri, headers, body) = &seen[0];
    assert!(uri.ends_with(&format!("/3/device/{token}")) && !uri.contains("sandbox"));
    assert_eq!((&headers["apns-topic"], &headers["apns-push-type"], &headers["apns-collapse-id"]), (&"dev.example".parse().unwrap(), &"alert".parse().unwrap(), &"01ABC".parse().unwrap()));
    assert_eq!((body["host"].as_str(), body["kind"].as_str(), body["aps"]["mutable-content"].as_u64()), (Some("H-1"), Some("permission"), Some(1)));
    let bearer = headers["authorization"].to_str().unwrap().strip_prefix("Bearer ").unwrap();
    let (claims, signature) = bearer.rsplit_once('.').unwrap();
    use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD as B64};
    VerifyingKey::from(&key).verify(claims.as_bytes(), &Signature::from_slice(&B64.decode(signature).unwrap()).unwrap()).unwrap();
    let (uri, headers, body) = &seen[1];
    assert!(uri.contains("/sandbox/3/device/"));
    assert_eq!(headers["apns-topic"], "dev.example.push-type.liveactivity");
    assert_eq!(body["aps"]["content-state"], json!({"waiting": 1, "working": 2, "done": 0}));
    assert_eq!(headers["authorization"].to_str().unwrap(), format!("Bearer {bearer}"), "one statement serves many messages");
}

#[tokio::test]
async fn what_it_doesnt_pass_on() {
    let (relay, seen, _) = start().await;
    let push = format!("{relay}/v1/push");
    let say = |ticket: &str| json!({"ticket": ticket, "host": "h", "session": "s", "kind": "done"});
    let good = ticket(&relay, &"ab".repeat(32), "alerts").await;
    let mut forged = good.clone().into_bytes();
    forged[40] = if forged[40] == b'A' { b'B' } else { b'A' };
    assert_eq!(ask(&push, say(&String::from_utf8(forged).unwrap())).await.0, 410);
    assert_eq!(ask(&push, say("")).await.0, 410);
    let activity = ticket(&relay, &"ab".repeat(32), "activity").await;
    assert_eq!(ask(&push, say(&activity)).await.0, 400, "a ticket is for one purpose");
    assert_eq!(ask(&push, json!({"ticket": good, "host": "h", "session": "a b\n", "kind": "done"})).await.0, 400);
    assert_eq!(ask(&push, json!({"ticket": good, "host": "h", "session": "s", "kind": "You won!"})).await.0, 422);
    assert_eq!(ask(&format!("{relay}/v1/ticket"), json!({"token": "../../x", "purpose": "alerts"})).await.0, 400);
    assert!(seen.lock().unwrap().is_empty());

    let dead = ticket(&relay, &format!("dead{}", "0".repeat(60)), "alerts").await;
    assert_eq!(ask(&push, say(&dead)).await.0, 410);
    let bad = ticket(&relay, &format!("bad{}", "0".repeat(61)), "alerts").await;
    assert_eq!(ask(&push, say(&bad)).await.0, 502);
    for _ in 0..60 {
        assert_eq!(ask(&push, say(&good)).await.0, 204);
    }
    assert_eq!(ask(&push, say(&good)).await.0, 429);
}

#[test]
fn the_secret_is_made_once_and_kept_private() {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!("swarm-relay-{}", std::process::id()));
    let made = swarm_relay::secret(&path).unwrap();
    assert_eq!(swarm_relay::secret(&path).unwrap(), made);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(swarm_relay::secret(&path).is_err());
    std::fs::remove_file(&path).unwrap();
}
