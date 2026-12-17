# swarm-relay

Passes notifications from `swarmd` to the Swarm app on an iPad. Apple takes them only with the key of the app's maker, so whoever signs the app runs one of these. Why it exists and what it can see: [docs/IPAD.md](../../docs/IPAD.md) §9.

It keeps no list of devices and no log of messages. Restarting it loses nothing but its counts for rate limits.

## Running one

1. **In Apple's developer account:** turn on Push Notifications and App Groups for the app's ID, and make an APNs key (Keys → +). Download the `.p8` file; Apple offers it once.
2. **On a server**, build it with `cargo build --release` in this folder, and run it with:

   | Variable | Meaning |
   |---|---|
   | `APNS_KEY_FILE` | the `.p8` file, readable by the relay's user only |
   | `APNS_KEY_ID`, `APNS_TEAM_ID` | the key's and the team's ten characters |
   | `APNS_APP` | the app's bundle ID (`dev.swarm.mobile`) |
   | `SWARM_RELAY_SECRET_FILE` | where to keep the key that encrypts tickets; made on first use. With another one, every iPad registers again when its app is opened |
   | `SWARM_RELAY_LISTEN` | `127.0.0.1:8787` by default |

3. **In front of it**, a web server that adds TLS, such as Caddy:

   ```
   relay.example.com {
       reverse_proxy 127.0.0.1:8787
   }
   ```

   Don't let it log request bodies. Limiting requests per address there is a good idea: anyone can ask for a ticket, though only a real push token makes a useful one.
4. **In the app:** set `SWARM_RELAY` to `https://relay.example.com` in the Xcode project's build settings.

A systemd unit:

```ini
[Service]
DynamicUser=yes
StateDirectory=swarm-relay
LoadCredential=apns.p8:/etc/swarm-relay/apns.p8
Environment=APNS_KEY_FILE=%d/apns.p8 APNS_KEY_ID=… APNS_TEAM_ID=… SWARM_RELAY_SECRET_FILE=%S/swarm-relay/secret
ExecStart=/usr/local/bin/swarm-relay
Restart=always

[Install]
WantedBy=multi-user.target
```

## Trying it without Apple

`cargo run --example simulator -- <Simulator's UDID> <bundle ID>` is a relay that hands messages to `xcrun simctl push`. Build the app with `SWARM_RELAY=http://127.0.0.1:8787`. The Simulator doesn't run the app's notification extension this way, so the names are missing, and it can't update Live Activities.

## What it answers

| Request | Answer |
|---|---|
| `POST /v1/ticket` `{token, purpose: "alerts" or "activity", sandbox}` | `{ticket, until}` |
| `POST /v1/push` `{ticket, host, session, kind}` or `{ticket, waiting, working, done}` | 204 passed on, 410 the ticket won't work again, 429 too many, 502 Apple refused or can't be reached |
| `GET /healthz` | `ok` |
