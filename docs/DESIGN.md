# swarm-term — Design

Status: draft v0.1 (2026-10-30)

## 1. Goal

A terminal app where **every tab is a long-lived session owned by a background daemon**, not by the UI.

- Closing the app (or a crash) does not kill anything. Sessions keep running like `nohup`/`tmux`.
- Reopening the app reattaches every running session of the local daemon as tabs.
- The app can also connect to a **remote daemon**; there the user picks which sessions to open from a dropdown instead of auto-attaching everything.
- The UI is based on Warp (blocks, input editor, GPU rendering), with "new window" replaced by "new tab = new session".

Supported daemon hosts (v1), local and remote: **Linux** (x86_64, aarch64) and **macOS** (arm64, x86_64). Platform-specific details are in §9a.

Non-goals (v1): session sharing between different users, Windows host support for the daemon, a tmux-style split/pane model inside the daemon (splits, if any, stay a UI concept).

## 2. Components

```
┌──────────────────────── macOS / Linux desktop ────────────────────────┐
│                                                                        │
│  swarm (GUI, Warp fork)                                                │
│   ├─ TabManager ── one tab ⇄ one SessionHandle                         │
│   ├─ TerminalManager trait (exists in Warp)                            │
│   │    ├─ daemon_tty  (new; unix socket / ssh stdio)                   │
│   │    └─ local_tty   (kept only for tests / fallback)                 │
│   └─ HostPicker + SessionPicker (remote dropdown)                      │
│            │                                   │                       │
│            │ unix socket                       │ ssh host swarmd bridge│
│            ▼                                   ▼                       │
│  swarmd (local supervisor)               ┌──────────── remote host ──┐ │
│   ├─ swarm-shim #1 ── PTY ── zsh         │ swarmd                    │ │
│   ├─ swarm-shim #2 ── PTY ── zsh         │  ├─ swarm-shim ── PTY ─ … │ │
│   └─ swarm-shim #3 ── PTY ── ssh/…       │  └─ swarm-shim ── PTY ─ … │ │
│                                           └──────────────────────────┘ │
│  swarmctl (CLI: list / attach / kill / rename, dtach-like raw attach)  │
└────────────────────────────────────────────────────────────────────────┘
```

| Binary | Role |
|---|---|
| `swarmd` | Per-user supervisor. Owns the session registry, accepts client connections, spawns/reaps shims. Never touches PTY bytes on the hot path beyond forwarding. |
| `swarm-shim` | One process per session (containerd-shim / abduco model). Holds the PTY master, the child shell, the scrollback ring buffer and the server-side terminal model. |
| `swarm` | The GUI (Warp fork). Pure client: it never owns a PTY in production mode. |
| `swarmctl` | CLI for scripting, debugging and headless use (`swarmctl attach <id>` works over plain ssh with no GUI). |

### Why a shim per session

If the PTY masters lived inside `swarmd`, a daemon crash or upgrade would kill every session (this is tmux's failure mode). With shims:

- `swarmd` can be restarted/upgraded; on startup it rediscovers shims through `$RUNTIME_DIR/swarm/shims/<session-id>.sock` and re-adopts them.
- A bug triggered by one session's output (parser panic) only takes down that session.
- Cost: one small extra process per session (~2–5 MB RSS). Acceptable.

## 3. Process lifecycle

### Daemon start mode (user setting, per host)

| Mode | Behaviour |
|---|---|
| **`with-app`** (default) | The daemon is started on demand: the first time the GUI (locally) or `swarmd bridge` (remotely) finds no running daemon. It then keeps running after the app quits. After a reboot/logout it is gone until the app is opened again. |
| **`at-login`** | A launchd agent (macOS) or systemd `--user` unit (Linux) starts the daemon at login and restarts it if it dies, so sessions can be created by `swarmctl` before the GUI ever opens. |

In both modes the daemon is never a child of the app, and quitting the app never stops it. The mode only decides **who starts it**. Neither mode keeps sessions alive across a reboot (the processes are gone); see §12 M4 for restoring a session's layout and cwd after a reboot.

The local mode is chosen on first run (§3a) and changeable in Settings → Daemon. Each remote host has its own mode, set in its host settings (§9).

### Daemon startup (mechanics)
1. Client (GUI, `swarmctl`, or `swarmd bridge`) tries `$RUNTIME_DIR/swarmd.sock`.
2. If absent: runs `swarmd start`, which spawns `swarmd run` with `setsid`, stdin/stdout → `/dev/null`, stderr → `swarmd.log`, and waits until the socket answers. This happens in both modes, as a fallback in `at-login` mode in case the service is not running.
3. `at-login` is installed/removed by `swarmd service install|uninstall|status` (`swarmctl daemon install-service` / `uninstall-service` call it; the GUI will too). It writes `~/Library/LaunchAgents/dev.swarm.swarmd.plist` (macOS) or `~/.config/systemd/user/dev.swarm.swarmd.service` (Linux), both running `swarmd run --if-not-running`. Both are user-level and need no admin rights. launchd restarts the daemon only after a crash (`KeepAlive.SuccessfulExit = false`), not after `swarmd stop`; systemd uses `Restart=on-failure` and `KillMode=process` so a daemon restart never kills shims. `SWARM_RUNTIME_DIR` / `SWARM_STATE_DIR` set at install time are written into the service. Once the app ships as a bundle, macOS registration moves to `SMAppService` (§9b); the CLI path stays for headless and remote Macs.
4. **Linux remote hosts:** sessions only survive the user's ssh logout if systemd does not kill the user's processes at logout. `loginctl enable-linger` keeps them alive. Whether a user may enable it for themselves is up to polkit: Ubuntu, for one, allows it only in a local session, so over ssh it answers "Access denied" and an administrator has to run `sudo loginctl enable-linger <user>`. If the host forbids it, the GUI shows "Sessions on this host will end when you log out" instead of failing silently. In `with-app` mode the daemon is started via `setsid` from the ssh session, which survives logout unless the host sets `KillUserProcesses=yes`; the same check and warning apply.
5. Single-instance guaranteed by an `flock` on `$RUNTIME_DIR/swarmd.lock`. `swarmd run --if-not-running` exits 0 when the lock is held.
6. `swarmd run` and every shim close all inherited file descriptors above stderr as their first action, so a long-lived process never keeps its starter's pipes or terminal open.

### 3a. First run

The first time the app opens, a short onboarding sheet (one screen, skippable):

1. **Local sessions:** "Start the session daemon: ( ) when Swarm opens (recommended) ( ) when I log in". The local daemon is started right away either way, and the first local tab opens.
2. **Remote sessions (optional):** "Connect to a server" — host list read from `~/.ssh/config`, plus a field for `user@host[:port]`. Picking a host runs the remote connect flow (§9): access check, `swarmd` install if needed, then the session picker. Can be skipped and done later from the toolbar.
3. Nothing else is asked; all choices are editable in Settings.

The app works fully without a local daemon session ever being used: a user can work only with remote sessions. The local daemon is still started (it is cheap), but no local tab has to stay open.

### Session creation
`swarmd` spawns `swarm-shim --id <ulid> --shell … --cwd … --env …`. The shim calls `forkpty`, execs the shell as a login shell, opens its control socket, and reports `Ready` back to `swarmd`. Shim is in its own session (`setsid`) so terminal signals from the app never reach it.

### Session end
Child exits → shim records exit status, keeps the buffer for `exited_retention` (default 10 min, or until a client acknowledges the exit), then exits. The tab shows "Process exited (code N) — [Restart] [Close]".

### Daemon upgrade
`swarmd` is restarted in place; shims are untouched. Shims are then updated in place too, without restarting their sessions (see "Shim updates in place" below).

**Built (2026-10-31).** Every build carries an ID, `swarm_proto::BUILD_ID`: a hash of the swarm crates' sources and `Cargo.lock`, made by `swarm-proto`'s build script with a hash that doesn't depend on the Rust version. A Mac build and a Linux build from the same sources get the same ID. `swarmd --version` and the daemon's `Welcome` report `0.1.0+<id>`. When the app connects to a daemon from another build, it updates it, once per app run per host:
- **This Mac:** the app stops the daemon and starts its own `swarmd`.
- **A remote host:** the app first copies its `swarmd`, `swarm-shim` and `swarmctl` over, the same way as a first install. It only does this if the copy there is one Swarm installed (in `~/.local/share/swarm/bin`) and the app's Linux build contains the current version string, so an outdated `scripts/build-linux.sh` output is never pushed.

Sessions keep running and tabs reconnect. Checked: with the app updated, both the local daemon and `orb`'s were updated within about a second at launch, local and remote tabs kept their history, and new commands worked.

### Shim updates in place (built 2026-11-02)

When `swarmd` starts, it asks each running session's shim which build it runs (`ShimRequest::Version`), and moves every shim from another build to its own `swarm-shim`, one at a time, without restarting the session. `swarmctl daemon upgrade-shims [--force]` does the same on demand and prints what happened to each session.

**How.** The shim replaces its own program with the new one (`exec`), rather than passing the PTY to a separate process over a socket (`SCM_RIGHTS`, the original idea). With `exec` the process stays the same, so the shell is still its child and its exit code still comes through `waitpid`, which a new process couldn't do. The steps:
- `swarmd` sends `ShimRequest::Upgrade { exe }`. The shim first runs `exe --accepts-handoff <version>`. It goes ahead only if the new program reads the handoff format it writes (`HANDOFF_VERSION`, now 3; programs read 1 to 3), and it doesn't for a session that has exited.
- The shim stops its output reader between reads, so output it hasn't read stays in the PTY for the new program, and none is read and then lost. It waits until typed input already accepted has been written. It then holds the session's lock, so nothing changes from there on.
- It writes its state to a file in the private runtime folder, then unlinks the file and keeps only the open descriptor. The state is the scrollback with its boundaries and command times, the saved `InitShell`/`Bootstrapped` hooks and block headers, and the screen as escape sequences. It clears close-on-exec on the PTY, the listening socket and that file, and `exec`s the new program with their numbers.
- The new program keeps those descriptors, reads the state and serves on the same, still-listening socket. Connections made during the switch wait in the socket's queue. It rebuilds the screen from the saved sequences, and the output scanner by feeding it the output since the last prompt again, discarding what that finds.
- If the `exec` fails, the old program resumes as if nothing happened. If the new program can't read the state, it keeps the session (same PTY and shell) with empty scrollback rather than losing it.
- `swarmd` treats a shim connection that ends while the shim's socket still answers as an update, not as the session going away. The watch reconnects without a `Removed` event. Attached streams reattach with `ResumeFrom` the last offset they delivered, at the client's latest size, so windows see a pause of a few milliseconds and no gap or repeat.
- The shim reports a `generation` that counts its in-place updates; `swarmd` waits for it to go up to confirm the switch.

Shims from before this change don't answer `Version`, so they're left alone (logged as predating in-place updates) and move to the new build when their session is restarted.

**Checked.**
- **End-to-end tests** (macOS and Linux in `orb`):
  - A command printing 300 numbered lines keeps going through an update, and the attached stream gets every line once, in order. The session keeps its process ID and is never reported removed.
  - After two updates in a row, the scrollback still replays and `exit 7` is reported as exit code 7.
  - A full-screen app's screen is still sent on a full attach after an update.
  - A daemon whose shim program refuses the handoff reports `Failed` and leaves the session working.
- **In the app:**
  - A session counting every half second moved to a new build when the relaunched app restarted `swarmd`. The new program had it 15 ms after the old one started handing over. The shim kept its process ID, and the session's replay shows ticks 1 to 292 with none missing or repeated.
  - Sessions from before this change were skipped and kept running.

**Protocol positions.** The wire format (postcard) writes an enum variant as its position, so a new request must go last: a daemon that put `SetSpill` before `Upgrade` was read by an older shim as `Upgrade` with an empty path, which that shim refused. `swarm-proto`'s `variants_keep_their_positions` test pins them now, and a shim refuses an upgrade to anything but an absolute path.

### Programs that come back after a reboot (built 2026-12-16)

With restore on, a session is recreated after a reboot as a fresh shell. What was running in it comes back too, chosen in this order: the command the user set (Run Again After Reboot), the one the program reported itself with the Program Resume Protocol (OSC 7577), then the one a coding agent's hook set.

**Reports.** The shim gives each session's programs a random token (`OSC7577_TOKEN`), and a report ends with a SHA-256 over its text and the token. Text that is merely shown, such as a file, a log or a remote host's output, can't carry a valid one. The shim also checks the time (within 60 s, never before the last one for that process), and that the process belongs to the same user and descends from the session's shell. A valid report replaces that process's record, or removes it if the rest of the report is wrong. A record goes 3 s after its process ends. If several programs reported, the one that started the others counts.

**Where it's kept.** In the session's metadata (`resume`), as a JSON argument list and folder, which the daemon's snapshot keeps. Another user watching a shared session doesn't get metadata. The token is in the shim and its programs only, and goes along in an in-place update (handoff format 3); it's in no snapshot or listing.

**Running it.** The arguments never become shell text. The daemon types one fixed line into the new session's shell, `swarmctl resume-program`. That takes the command from the metadata, removing it first so that a failure isn't repeated after the next reboot, checks `resume.trust` from init.lua, shows what it runs and `exec`s it. Running under the shell gives the program the user's environment and makes it an ordinary job. A shim running as root gives no token, so root's sessions never do this.

### Scrollback beyond 16 MB (built 2026-11-02)

Off by default. `swarmd spill on [--limit-mb N]` (or Settings → Daemon → "Keep scrollback beyond 16 MB on disk") keeps output that leaves a session's 16 MB in-memory buffer on disk, up to 256 MB per session by default. Then `swarmctl dump <session>` prints everything kept, oldest first (`--raw` for the bytes with their escape sequences; otherwise as plain text, each line as it ended up, so a redrawn prompt or progress bar shows once). The Warp tab itself doesn't show more than before, since Warp keeps its last 50,000 rows per block.

- **Where:** `$STATE_DIR/spill/<session id>/`, private (`0700`/`0600`), one file per 1 MiB of output, named by its start offset.
- **Encryption:** ChaCha20-Poly1305 with a random 256-bit key made by the session's shim when spilling starts. The key exists only in that shim's memory (and goes to its next program in an in-place update), never in a file or the Keychain. The chunk's start offset is the nonce (offsets never repeat in a session) and its associated data, so chunks can't be swapped around. Without the shim the files can't be read, so nothing outlives the session in a readable form.
- **Writing:** the bytes the ring drops (on overflow, or when the daemon trims idle sessions for memory) are appended to an in-memory chunk; full chunks are encrypted and written by a background thread, so terminal output never waits on the disk. Past the limit, the oldest files are deleted.
- **Reading:** `AttachMode::History` sends the spilled chunks (decrypted, oldest first, including those still in memory), then the whole in-memory buffer with no blocks cut, then live output.
- **Lifetime:** removing a session, or its exit retention ending, deletes its folder. `swarmd spill off` stops spilling in every running session and deletes what they spilled. `on` starts it in running sessions too. When `swarmd` starts, it applies the setting and deletes folders of sessions that are gone (a crashed shim can't clean up, and its files are unreadable anyway). Shims from before this change don't support it; the daemon logs that and leaves them alone.

**Checked.**
- **Unit tests:**
  - Spilled output reads back exactly, and the files contain none of it in the clear.
  - The oldest chunks are dropped past the limit.
  - A spill handed to a new shim program still reads and keeps writing.
  - A chunk can't be read with another key.
  - The ring returns exactly the bytes it drops.
- **End-to-end tests** (macOS and Linux):
  - 2.5 million numbered lines (about 21 MB) in a session come back complete and in order through `History`, before and after an in-place shim update.
  - No run of the output is in the files in the clear.
  - `spill off` deletes the files.
  - Removing a session deletes its spill.
- **In the app:**
  - The switch turned spilling on for the session already running on a new shim.
  - Another session printed 2.5 million lines (about 19 MB). Its buffer then started at byte 4,706,185, with the start in encrypted 1 MiB chunk files.
  - `swarmctl dump` printed all 2,500,000 lines in order in under a second.
  - Turning the switch off deleted the files.

## 4. Session model

```rust
struct SessionInfo {
    id: SessionId,              // ULID, stable across daemon restarts
    name: Option<String>,       // user-set; else derived from title/cwd
    title: String,              // last OSC 0/2
    cwd: Option<PathBuf>,       // from OSC 7 / shell integration
    shell: ShellKind,           // zsh | bash | fish | pwsh | other
    foreground_cmd: Option<String>, // tcgetpgrp → /proc or sysctl
    state: Running | Exited { code, at },
    created_at, last_output_at, last_input_at,
    size: (cols, rows),
    attached_clients: Vec<ClientInfo>,
    ui: UiHints,                // tab order, color, pinned, "auto_attach" flag
    integration: IntegrationState, // was Warp bootstrap injected? which version?
}
```

`UiHints` is opaque-ish metadata stored by the daemon so that tab order, colors and names survive app restarts and are the same from any client.

## 5. Wire protocol

As built in `crates/swarm-proto` (protocol version 1).

- Transport: a byte stream (unix socket locally; `ssh host swarmd bridge` stdio remotely). Framing: big-endian `u32` length, then a `postcard`-encoded message (max 16 MiB). The first frames are `Hello` / `Welcome`; a protocol mismatch closes the connection.
- One client connection multiplexes requests (with request ids), an event subscription and any number of attachments (`stream` id each), so a remote host needs only one ssh channel.

### Client ⇄ swarmd
```
ClientMsg::Hello { proto, client_name, client_id }      → ServerMsg::Welcome { proto, daemon_version, hostname, os }
Request::Ping                                           → Pong
Request::List                                           → Sessions(Vec<SessionInfo>)
Request::Create(CreateOpts)                             → Session(SessionInfo)      (empty command = login shell)
Request::Kill { id, signal }                            → Ok
Request::Remove { id }                                  → Ok   (SIGHUP, then SIGKILL after 3 s; returns once the session is gone)
Request::SetMeta { id, MetaUpdate { name, ui } }        → Session(SessionInfo)      (ui keys with "" values are removed)
Request::Attach { id, mode, size, readonly }            → Attached { stream, info, replay_from, live_from }
Request::Subscribe                                      → Ok, then ServerMsg::Event(Created | Updated | Removed)
Request::Shutdown                                       → Ok   (daemon exits; sessions keep running)
Request::Write { id, data }                             → Ok   (typed into the session with no attachment: `swarmctl send`)
Request::Screen { id }                                  → Screen(ScreenCapture)     (visible rows, wraps, cursor, from the shim's vt100 model: `swarmctl capture`)
Request::Status                                         → Statuses(Vec<(id, ProgramStatus)>)
Request::SubscribeStatus                                → Ok, then ServerMsg::Status { id, status } on every change
Request::ClearStatus { id }                             → Ok   (the user has seen it: done/error records and the notification go)
```
`ProgramStatus` is kept beside `SessionInfo`, not in it: `SessionInfo` is encoded by position in every message and in the in-place update handoff, so a new field would break older apps and daemons. Each shim parses OSC 7501 (the Program Status Protocol), OSC 9;4 progress, OSC 9/777/99 notifications, BEL and OSC 133;D in its scanner (`swarm-shim/src/status.rs`), answers `OSC 7501 ; ?` itself, and serves `ShimRequest::WatchStatus`; swarmd keeps the latest per session and pushes changes only to connections that asked. Status isn't handed over in an in-place shim update: the new program starts with none.
New variants go at the end of each enum: postcard encodes them by position, and a daemon or shim from an older build closes the connection on a request it can't decode (swarmctl reports that as an older daemon).
`AttachMode` is `Full` (replay from the oldest buffered boundary), `ResumeFrom(offset)` (falls back to `Full` if no longer buffered) or `Live`.

### Per attachment (relayed by swarmd)
```
→ ClientMsg::Input { stream, data }    keystrokes / paste, raw
→ ClientMsg::Resize { stream, size }   see §7
→ ClientMsg::Detach { stream }
← ServerMsg::Output { stream, offset, data, replay }   raw PTY bytes; replay = true for buffered history
← ServerMsg::Exited { stream, code, signal }
← ServerMsg::Lagged { stream, resume_at }              client fell behind; re-attach with ResumeFrom(resume_at)
← ServerMsg::StreamClosed { stream, reason }
```
Full-screen apps need no separate `Snapshot` message: on a full attach the shim sends the app's current screen, drawn from its vt100 model, as the last replay frame (§6, M4).

### swarmd ⇄ shim
Each request opens its own connection to `$RUNTIME_DIR/shims/<id>.sock`: `Info`, `Watch` (the shim pushes `Changed(SessionInfo)` on every significant change, and activity-only changes at most once a second), `Attach` (then `ShimInput` one way and output messages the other), `Kill`, `Remove`, `SetMeta`. The shim owns all session metadata, including name and UI hints, so `swarmd` keeps no state of its own: on start it scans `shims/` and re-adopts every shim that answers, deleting stale sockets. `swarmd` relays attachment frames between the client connection and the shim connection without interpreting the bytes.

## 6. Output, scrollback and reattach — the core problem

Warp's blocks, prompt detection and input editor depend on **escape sequences emitted by its shell integration** (prompt/command start/end markers, metadata in DCS/OSC). A tmux-style design that re-renders the screen would strip those, so Warp would degrade to a dumb grid. Therefore:

**The daemon is byte-transparent.** The client receives exactly the bytes the PTY produced, and Warp's own parser runs on the client as it does today.

Each shim keeps:
1. **Raw ring buffer** of PTY output (default 16 MB, configurable per session) addressed by a global `u64` byte offset.
2. **Boundary index**: offsets of safe replay start points, found by a lightweight `vte` scan (no full emulation). Built so far: offset 0, OSC 133;A prompt-start markers (pointing at the ESC that begins them) and the byte after every alt-screen exit. Warp's own block markers are added in M2. The same scan tracks the title (OSC 0/2), cwd (OSC 7) and alt-screen state.
3. **Server-side terminal model** (built in M4 with the `vt100` crate, MIT; the plan was upstream `alacritty_terminal`, and either way not Warp's AGPL-licensed copy, see §14). It is used for two things only: knowing whether we're in alt-screen, and producing a screen snapshot for full-screen apps.

Reattach algorithm (`Attach { mode: Full }`):
- **Normal (primary screen) case:** pick the oldest boundary still inside the ring buffer → send `Output` from there. Warp's parser replays the bytes and reconstructs the blocks exactly as if it had been attached the whole time. Older history beyond the ring is lost (shown as "earlier output truncated").
- **Alt-screen case (vim, htop, less):** replay the primary-screen history up to the alt-screen enter boundary, then send a `Snapshot` of the current alt screen (cells + attributes + cursor + modes), then live bytes. *Built so far:* the full replay (which still contains the alt-screen enter while it's buffered) plus a repaint nudge: on a `Full`, non-read-only attach to a session in alt-screen, the shim shrinks the PTY by one row for 50 ms and restores it, so the app redraws. Verified with vim and htop. The snapshot covers the case where the alt-screen enter has scrolled out of the buffer.
- **Network blip (`ResumeFrom(offset)`):** if `offset` is still in the ring, send only the delta — no visual reset at all. This makes remote reconnects seamless.

**Replay must not be answered.** Replayed output can contain terminal queries (device attributes, cursor position, colors). The attaching terminal answers them, and those answers must not reach the live program. `swarmctl` drops terminal-response sequences (CSI reports ending in `c`, `n`, `y`, `t`, `R`, private `u`; OSC and DCS replies) from its input for 250 ms after the last replayed chunk, and passes everything else, so typing right after attaching works. The GUI does the same at the model level by marking replay frames (§8a).

**Exit.** When the child exits, the shim waits up to 500 ms for the PTY reader to drain, so `Exited` always follows the final output, then keeps the buffer for 10 minutes (or until `Remove`) before it exits and removes its socket.

Backpressure: the shim's PTY reader never blocks on clients. Each client has a bounded queue; if it overflows the client gets `Lagged` and re-attaches with `ResumeFrom`. A slow/remote client can never stall the shell.

## 7. Multiple clients and window size

A session can be attached from several clients (laptop GUI + `swarmctl` over ssh + another machine).

- Size policy (configurable): **`latest-active` (default)** — the PTY takes the size of the client that most recently sent input or focused the tab; other clients render it letterboxed/clipped. Alternative `smallest` (tmux default).
- `readonly` attach for watching a session without being able to type or resize.
- Tabs show an "also attached on <client>" indicator.

## 8. Warp integration (the GUI)

### 8a. Findings from Warp's code (checked 2026-10-30, commit `b17a2ed`)

**License.** The UI framework crates `warpui` and `warpui_core` are MIT. Everything else, including the terminal model, blocks, input editor and the app, is **AGPL v3**. Warp's FAQ says forks are welcome as long as they stay open.

**Size.** About 1.8M lines of Rust and 690 MB of history, with many cloud and AI features (Drive, agents, auth, telemetry) wired through the app.

**How Warp runs shells today** (`crates/warp_terminal/src/local_tty/`):
- `PtySpawner` asks a helper subprocess, `TerminalServer` (`local_tty/server/`), to `forkpty` the shell. The helper sends the PTY master fd back over a unix socket with `SCM_RIGHTS`.
- The app's `EventLoop` (adapted from alacritty) reads that fd directly and feeds the terminal model.
- On quit, `PtySpawner::prepare_for_app_termination` drops the `TerminalServer`, which kills every shell. This is exactly the behaviour we replace.

**The seam already exists.** `app/src/terminal/terminal_manager.rs` defines a `TerminalManager` trait with two implementations:
- `local_tty::TerminalManager`, the normal local PTY (~1,500 lines);
- `remote_tty::TerminalManager`, an experimental "network-backed PTY" (~450 lines) that sends input to and reads output from a websocket (built for Warp's SSH proxy), sends resizes as control messages, and writes the zsh init script itself.

`remote_tty` is selected at **compile time** (`feature = "remote_tty"`, which excludes `local_tty`) in `app/src/pane_group/mod.rs`.

**How bootstrap works.** The shell emits an `InitShell` DCS hook. The app answers by writing the init script into the PTY (`enqueue_init_script` in `local_tty/terminal_manager.rs`). On replay, the old `InitShell` hook would be seen again and would **re-inject the script** into a live shell. Replayed bytes must therefore never trigger writes back to the PTY (see §13 risk 3).

**Shell hooks (checked 2026-10-30, upstream `89de3f5`).** Warp's lifecycle hooks are DCS sequences `ESC P $ d <hex-encoded JSON> ESC \` (OSC 9278 on Windows), defined in `crates/warp_terminal/src/model/ansi/dcs_hooks.rs`: `InitShell`, `Bootstrapped`, `Precmd`, `Preexec`, `CommandFinished`, `InputBuffer`, `Clear`, `InitSubshell`, `SSH`, `ExitShell` and a few more. Consequences for persistent sessions:
- **Session id.** The app generates a random `u64` session id per shell and substitutes it into the init script (`@@WARP_SESSION_ID@@`). Hooks that change state are rejected unless that id is registered with the model (`TerminalModel::register_session_id`). `daemon_tty` therefore stores the id in the session's UI metadata (`ui["warp.session_id"]`) when it creates the session, and registers it with a fresh model before replay.
- **`Bootstrapped` is a one-time snapshot** of the shell: histfile, PATH, home, aliases, abbreviations, function and builtin names, env var names, shell version and options, plugins, vi mode, OS/distro. It's emitted once, right after bootstrap, so in a long session it scrolls out of the 16 MB ring and a later replay would lose it. **The shim keeps the raw bytes of the latest `InitShell` and `Bootstrapped` hooks outside the ring** and, on a `Full` attach whose replay starts after them, sends them first as replay frames. (Replay frames never cause the init script to be written, §13 risk 3.)
- **Block boundaries.** `Precmd` marks where Warp starts a new block, so the shim's scanner treats a `Precmd` hook as a replay boundary, the way it already treats OSC 133;A. The hex JSON always starts with `{"hook": "Precmd"`, so the scanner can match that hex prefix without decoding the payload.
- **Backend selection.** `app/src/pane_group/mod.rs` chooses `RemoteTtyTerminalManager` or `LocalTtyTerminalManager` in a compile-time `cfg_if!`. `daemon_tty` goes in at that point as a runtime choice.

**Building the fork (checked 2026-10-30 on an M-series Mac, macOS 27, Xcode with Rust 1.92 from `rust-toolchain.toml`).** The fork lives in `app/` as its own git repo (`upstream` = warpdotdev/warp, cloned at `89de3f5` with `--filter=blob:none`), ignored by the swarm-term repo. It's pinned by commit and becomes a submodule, or a GitHub fork, once it carries changes.
- Prerequisites actually needed: full Xcode as the active developer dir, Xcode's Metal toolchain (`xcodebuild -downloadComponent MetalToolchain`, ~840 MB), `protoc`, `pkg-config`, LLVM, `jq`, and `cargo-bundle` 0.11.0. Warp's `script/bootstrap` also installs Docker, gcloud, PowerShell, Sentry tooling and runs `sudo xcode-select`; none of that is needed for local builds.
- `cd app/app && cargo build --bin warp-oss --features gui` (the OSS channel binary): **3 min 32 s clean**, **~20 s incremental** after touching either the app crate or `warp_terminal`. The target dir is 12 GB; the debug binary is 847 MB.
- `WARP_SKIP_COMMON_SKILLS_INSTALL=1 ./script/run --dont-open` bundles and ad-hoc signs `target/debug/bundle/osx/WarpOss.app` in 36 s. It skips the Warp-internal `warp-channel-config` on its own.
- **The unchanged build runs.** It starts its `terminal-server` helper and opens a "Welcome to Warp" onboarding screen. No shell starts until onboarding is finished. Onboarding offers "skip login", which creates no account (`AuthManager`, "The user chose to skip login entirely"). For swarm-term, skipping login becomes the default and Warp's cloud sign-in becomes opt-in (§8 item 7).

**Not reusable for us.** Warp's `remote_server` crate is a protocol for code, diff and repo features on SSH hosts. It doesn't hold PTYs.

### Swarm is its own app, built on Warp's engine (decided 2026-10-30)

We use Warp's engine (terminal model, blocks, input editor, renderer, shell integration) but the product is **Swarm**, not Warp: its own name and icon, and the look from the mockups (§9b). In the fork that means:
- no Warp welcome, onboarding or login screen (done: `app/src/swarm.rs`, `SKIP_WARP_ONBOARDING`); Warp's cloud sign-in, Drive and agent features are off or opt-in;
- Swarm's first-run sheet (§3a) instead of Warp's onboarding;
- the host-grouped tab bar and the sidebar layout, session-state marks, the session picker, the connect-to-host sheet, the menus and the menu bar extra exactly as mocked, replacing Warp's equivalents;
- Swarm's Settings window with the General / Sessions / Daemon / Hosts panes;
- bundle name, bundle id, icon and window titles say Swarm, never Warp.

Fork-specific code lives in `app/src/swarm*` and `crates/warp_terminal/src/local_tty/daemon.rs` where possible, so the diff against upstream stays small and easy to find.

### How sessions reach the daemon (built 2026-10-30)

Instead of a separate `daemon_tty` manager, the daemon plugs in one level lower, at `PtySpawner`. A separate manager would have to re-implement the ~1,500 lines of `local_tty` (shell detection, init script, recovery, banners). Building at the spawner means everything above it runs unchanged:
- `PtySpawner::spawn_pty` first asks `local_tty::daemon::DaemonSpawner`. That builds exactly the command upstream would spawn (`build_host_shell_command`), creates a `swarmd` session with that argv/env/cwd, attaches, and returns **one end of a socket pair as the "leader fd"**. A bridge task on a small tokio runtime moves bytes between the other end and the attachment. If the daemon can't be reached, Warp spawns the shell itself as before. `SWARM_DAEMON=0` turns the daemon off.
- `PtyHandle` gained `resize()`. `Pty::on_resize` uses it instead of `TIOCSWINSZ`, which fails on a socket.
- The daemon reports the child's exit; the bridge stores the status for `process_termination_status` and sends `SIGCHLD` to the app, which is how Warp notices exits.
- `PtyHandle::kill` only **detaches**, so closing a tab or quitting leaves the session running (§8, item 6).
- Session metadata written at creation: `created_by=warp`, `warp.session_id`, `warp.shell`, `auto_attach=true`.
- `scripts/bundle-app.sh` builds the app bundle with `swarmd`, `swarm-shim` and `swarmctl` in `Contents/MacOS`.

**Reopening sessions on launch (built 2026-10-30):**
- With daemon sessions on, Warp's own window/tab restore is skipped (it would start duplicate shells). At launch the app lists daemon sessions with `created_by=warp`, `auto_attach=true` that are still running, and opens a window with `NewWorkspaceSource::Reattach { tabs }`: one tab per session, ordered by `ui["tab_order"]`, then creation time.
- Each such tab is an ordinary new terminal tab whose `NewTerminalOptions.env_vars` carries `SWARM_REATTACH_SESSION_ID` and `SWARM_REATTACH_WARP_SESSION_ID`; those already travel to the spawner, so no signatures changed. `on_shell_determined` registers the saved Warp session id instead of a new one and skips the init script; `DaemonSpawner` attaches (`Full`) instead of creating and strips both keys so they never reach a shell; shell recovery gets the env without them.
- `PtyController::initialize_shell` returns early for re-attached session ids, so the replayed `InitShell` hook updates the model without re-running shell setup. The bridge drops terminal answers to replayed queries.
- The shim keeps the latest `InitShell` and `Bootstrapped` hooks outside the ring and sends them first on a `Full` replay that starts after them, and treats `Precmd` as a replay boundary (e2e test `replay_keeps_warp_session_hooks_and_starts_at_precmd`).
- Closing a tab detaches and sets `auto_attach=false` (the session waits in the picker). Quitting the app sets a flag first (`PtySpawner::prepare_for_app_termination`), so tabs detached during quit stay `auto_attach=true`.

Verified in the bundled app: launch → run a command → quit → the session keeps running with `auto_attach=true` → relaunch → the same session comes back as the tab with its earlier blocks rebuilt, no second session, no repeated shell setup, and new commands render as new blocks.

**Gaps found here, since fixed:** the prompt's folder after a reattach (now `~`), a stray `%` in the first replayed block (the bridge drops zsh's partial-line marks from replay), tab order (recorded in `tab_order`), and the Swarm UI (built, see below). Replayed blocks used to get the reattach time as their start and end, so they showed no duration. The shim now records when each `Precmd`, `Preexec` and `CommandFinished` hook was written and puts `OSC 1337 ; SwarmTime=<ms>` in front of it in a replay. Warp uses that time for the block's start and end, and the bridge resets it to "now" when replay ends. Checked: a `sleep 7` reattached 85 s later still shows 7.04 s and its real start and end times, and a command run after the reattach gets the current time. Other terminals ignore the sequence. Blocks replayed by a shim started before this change still show no duration, because that shim recorded no times.

### Swarm identity and UI build plan (2026-10-30)

**Done:** the fork has its own `swarm` binary (`app/src/bin/swarm.rs`, Warp's OSS channel underneath) bundled as **Swarm.app**: bundle id `dev.swarm.Swarm`, URL scheme `swarm`, log `~/Library/Logs/swarm.log`, its own data dirs, and the Swarm icon (drawn by `scripts/make-icon.swift`: the "Hive", a cluster of session cells around a prompt cell, and a matching one-cell template for the menu bar extra). The app menu and "Set Swarm as Default Terminal" use `swarm::APP_NAME`. `scripts/bundle-app.sh` builds Swarm.app with `swarmd`, `swarm-shim` and `swarmctl` inside. `warp-oss` stays untouched. The `swarm` scheme is declared in the bundle's `CFBundleURLTypes` (`osx_url_schemes` in `app/app/Cargo.toml`) and accepted by the URI handler (`swarm::is_app_url_scheme`) alongside the channel's `warposs`, which the macOS Services provider still builds internally; so `open swarm://launch/<name>.yaml` opens `~/.warp-oss/launch_configurations/<name>.yaml`.

**Next: replace Warp's interface with the mocked one, piece by piece.** Each row names the Warp view it replaces:

| # | Swarm piece (mockup) | Warp code it replaces or extends |
|---|---|---|
| 1 ✅ (Connect… comes with M3) | Title bar: sidebar toggle, window title, "Connect…", "N detached" | workspace header in `workspace/view.rs` (search box "Search sessions, agents, files…", AI/inbox/settings icons) |
| 2 | Sidebar layout: host groups with counts, state marks, folder/command, last activity, "attached elsewhere" dot, filter, `+`, footer buttons | vertical tabs panel, `workspace/vertical_tabs.rs` |
| 3 | Tabs layout: host-grouped tab bar with state marks | horizontal tab bar (`workspace/tab_group.rs` and header) |
| 4 | Session picker popover (host switcher, filter, multi-select, open/terminate) | new view, backed by `swarm-client` |
| 5 | Thin status bar (host · shell · cwd · size · who else is attached) | new element below the terminal pane |
| 6 | File / Session / View / Window menus and shortcuts (§9b) | `app/src/app_menus.rs` |
| 7 | Settings: General, Sessions, Daemon, Hosts; Warp's AI, billing, agents and Drive pages hidden | `app/src/settings_view/` |
| 8 | First-run sheet (§3a) | replaces Warp's onboarding in `root_view.rs` (currently skipped) |
| 9 | Menu bar extra | new `NSStatusItem` in `crates/warpui/src/platform/mac` |
| 10 | Warp's AI, Drive and cloud surfaces off by default; debug-build "Lines: … Size: …" block footer off in Swarm | feature flags / `swarm.rs` |

Order: 1 → 2 → 10 → 4 → 6 → 3 → 5 → 7 → 8 → 9.

**Title bar (done 2026-10-30):** with `swarm::SWARM_CHROME`, the vertical-tabs title bar shows only the sidebar toggle, the active tab's title centered, and "N detached" while sessions are running with no client attached. The count comes from the `SwarmSessions` model (`app/src/swarm/sessions.rs`), which follows the daemon through `daemon::watch_sessions` (subscribe, coalesced re-list, reconnect), so it updates live. Clicking it opens a menu of detached sessions. Picking one opens a tab re-attached to it and sets `auto_attach=true` again. Every running session can be opened: `ReattachTab::for_session` re-attaches Swarm's own sessions as before. An idle zsh, bash or fish started elsewhere (e.g. `swarmctl new`) gets Warp's normal setup script typed into it under a new Warp session id, which is then stored on the session (`warp.session_id`, `created_by=warp`), so it shows blocks from then on and re-attaches the normal way. Verified: `WARP_BOOTSTRAPPED=1` and the matching `WARP_SESSION_ID` inside the shell, and the tab shows its folder and git branch. Anything else (a running program) opens without setup and is marked "(no blocks)" in the menu. Its tab gets a Warp session id of its own, kept only in the app (`daemon::warp_session_id`), and the bridge sends the model the hooks of a shell that has started and is running a command (`daemon::running_program_hooks`) before the replay. Without them the model takes the output for a starting shell's and hides it behind "Starting zsh…". Layouts avoid this state: `swarmctl` types a pane's command only once the app has attached to it and set its shell up (`type_when_ready`). Launch uses the same rule: every running session with `auto_attach=true` reopens, whatever started it.

**Window close vs. tab close (2026-10-30).** Only an explicit tab close (`Workspace::close_tabs`) marks its sessions `auto_attach=false`, matched by the Warp session id of each closed terminal (`daemon::forget_sessions`). Closing a window or quitting just detaches. Opening a window (launch, Dock click, New Window) goes through `root_view:open_new`, which first re-attaches running sessions that are marked to reopen and attached nowhere; only if there are none does it start a fresh shell. Warp's undo-close hold (closed tabs/windows kept alive 60 s) is skipped with daemon sessions, since it kept closed terminals attached. Verified by driving the app with real clicks and keystrokes:
- type a command → close the window with the red button → click the Dock icon → the same session comes back with its output;
- Cmd+T, type, Cmd+W that tab → its session detaches with `auto_attach=false`; Cmd+Q quits with no dialog; relaunch → only the first session reopens, and the title bar shows "1 detached".

**Swarm, not Warp, in the UI (2026-10-30).** About 125 user-visible strings that mean "this app" now say Swarm: banners ("Did you know that Swarm can directly display Markdown files?" / "View in Swarm"), notifications, window titles, menus, settings and dialogs. Text about Warp's own services (Warp AI/Agent/Drive, plans, billing, teams, referrals, Warp's servers and plugins, privacy policy) keeps the Warp name and will be hidden with those features. Telemetry, logs and internal identifiers are unchanged to keep the upstream diff small.

**Naming sessions (2026-10-30).** Renaming a tab (tab menu, double-click, or the palette's "Rename the Current Tab") names its daemon session (`PaneGroup::set_title` → `daemon::name_sessions`), so the name shows in `swarmctl ls` and the detached menu, and a reopened or reattached tab is titled with it. Verified in the app: rename → `swarmctl ls` shows "nightly-backup" → quit → relaunch → the tab is titled "nightly-backup". **Live renames (2026-10-30).** `swarmctl rename` (or a rename from another window) retitles the open tab within a second or two: the workspace follows the sessions model and shows each session's daemon name as its tab title, without writing it back. Inside a tab group, a single-pane tab's row now shows that name too; Warp drops custom titles there to avoid overriding per-pane titles, which doesn't apply to one-pane session tabs. Verified: `swarmctl rename … live-renamed` updated the row in the "web" group, and names persist across relaunch.

**Session groups (2026-10-30).** Named groups of sessions (like "Demo" / "Work") are Warp's tab groups (`FeatureFlag::GroupedTabs`, on by default): "New group with tab", "Move to group", "New tab in group", rename, ungroup, collapse, pin and colors all come from Warp. Swarm makes a group part of its sessions:
- Every time the app saves its state, `swarm::sync_session_groups` stores each terminal's group on its daemon session as `group=<name>` (or `#<group id>` for an unnamed group). Only changes are sent, and leaving a group removes the key.
- Reopening or reattaching a tab (`Workspace::add_swarm_tab`) puts it back in the group of that name, creating the group if needed. A tab that had no group is taken back out of the group Warp would otherwise have it inherit from the active tab.
- Groups are per session, so they work the same for remote sessions, and `swarmctl info`/`meta` show and set them.
- Fixed while testing: after "New group with tab" the name editor lost focus to the new tab's pane, so typed text went to the shell. The rename now starts once the pane has focus.
Verified in the app: create "builds" with two tabs, quit → relaunch → "builds" comes back with the same two tabs, a loose tab stays loose, an unnamed group stays its own group, and "Ungroup tabs" removes `group` from the sessions.

Known issues (investigated 2026-10-30):
- **Folder chip showed `/Users/<me>` instead of `~` after reattach: fixed.** The prompt chips (`CurrentPrompt`) are computed from the replayed blocks before the session finishes bootstrapping. At that point Warp's sessions model doesn't have the session, so there's no home dir, user or host, and nothing recomputed them once it did. `CurrentPrompt` now recomputes when its session's `SessionBootstrapped` arrives. Verified: local and remote reattached tabs show `~`.
- **Stray zsh `%` at the end of replayed blocks: fixed.** Before each prompt zsh prints a standout `%`, one line of spaces and `\r \r`. At the original width that erases itself; replayed into a narrower screen the spaces wrap and leave the `%`. The bridge now drops these marks from replayed output only (`swarm_client::EolMarkFilter`). It handles marks split across chunks (tested at every split point), flushes at `live_from`, and leaves live output alone. Verified: reattached tabs show no `%` after their blocks. Recording the PTY size in the replay stream would still help full-screen programs replayed at another width.
- **Command history in a reattached tab:** history is loaded from the histfile on bootstrap. The empty History panel seen once was opened by a stray Up-arrow during relaunch and showed "No results" before loading finished; not reproduced.

**No "processes are running" warnings (2026-10-30).** Warp asks before quitting or closing a tab/window when commands are running, because for Warp that kills them. In Swarm they keep running in the daemon, so `quit_warning` no longer counts running commands when daemon sessions are on. It still warns about unsaved files and live shared sessions, which closing does lose. Title: "Quit Swarm?". Verified: with a counter loop open in a tab, quitting takes ~1 s with no dialog. Across 15 s with the app closed the loop produced 128 more lines, and the reattach replayed `n=0..554` with no gaps. "Connect…" isn't shown until remote hosts work (M3), rather than as a dead button. The title bar and sidebar are the first thing users see, and the picker is what makes detached sessions reachable.

### Warp's own services out of the app (2026-10-30)

- AI is already off: Warp disables it for logged-out users, and Swarm skips sign-in. Warp Drive commands don't appear either.
- **Settings** lists only Swarm's own pages: Appearance, Features, Keyboard shortcuts, Warpify, Privacy, Editor and Code Review, About (`swarm::shows_settings_section`). Account/sign-up/plans, Agents, Billing, Cloud platform, Teams, Referrals, Shared blocks and Warp Drive are gone, and any request for a hidden page (Cmd+, defaults to Account in Warp) opens Appearance.
- The palette no longer offers Warp's Oz cloud-agent CLI install; "Warp completions" is "Swarm completions".
- The debug-build "Lines: … Size: …" block footer is off in Swarm.
- "Share session" (live sharing through Warp's servers) is gone from the tab, pane and terminal menus (`swarm::DISABLED_WARP_FEATURES`, plus a direct check, because the flag was still being turned on after startup).

Next for Settings: the Sessions page from the mockup (§9b).

### Settings: Daemon and Hosts (built 2026-10-30)

Two Swarm pages lead the Settings sidebar (`settings_view/swarm_pages.rs`):
- **Daemon** shows this Mac's `swarmd`: version, hostname, OS/CPU, and live session counts from the `SwarmSessions` model. It has:
  - "Start the daemon at login", which runs `swarmd service install|uninstall` and reads `swarmd service status`;
  - "Restart daemon": `Shutdown`, then reconnect, which starts it again;
  - "Open logs" (the log dir in Finder) and "Refresh".
  Status is re-read whenever the page is opened.
- **Hosts** lists the remembered hosts (`$STATE_DIR/hosts`). Each host is checked over ssh when the page is opened (not at launch): reachable or ssh's error, swarmd installed, version, session counts. Each host has:
  - an at-login switch (`swarmd service …` over ssh);
  - "Install/Reinstall swarmd", offered only when the app has binaries for that host's OS/CPU. It copies to a staging dir and renames into place, so a running daemon's files can be replaced, then restarts the daemon;
  - "Remove", which stops reopening its sessions and closes the connection; the sessions keep running there.

Verified in the app:
- Restart daemon → new `swarmd` pid, all 4 sessions kept, every tab "reconnected … after 1 attempt(s)".
- On the VM, the at-login switch moved `orb` between at-login and with-app, and its session survived both. The Linux unit uses `KillMode=process`, and shims call `setsid`, so stopping the service never takes sessions with it.
- Remove dropped `orb` from the hosts file and left its session running.

Testing note: macOS permission prompts (UserNotificationCenter) float above other windows and take keyboard focus. While one was up, synthetic clicks under it and all keystrokes went to the prompt, which looked like dead buttons and missing focus in Swarm.

### Menus (built 2026-10-30)

Swarm's menu bar (`app_menus.rs`, under `SWARM_CHROME`):
- **App:** About Swarm, Settings (⌘,), Keyboard Shortcuts, Appearance, Services, Hide Swarm, Set Swarm as Default Terminal, Quit Swarm. Warp's account, referral, resource center, changelog and privacy items are gone, and warpui's standard items no longer say "Warp".
- **File:** New Window, New Session (⌘T), New Session on ▸ (This Mac, then each remembered host), New File, Launch Configurations, Connect to Host…, Detached Sessions…, Open Repository, Close Tab (⌘W; the session keeps running), Close Window. "New Agent Tab" and "Reopen closed session" are gone.
- **View:** Show or Hide Sessions Sidebar, then Warp's palettes, panels and zoom.
- **Session** (Warp's Tab menu): Rename Session…, splits, moving and switching tabs, closing.
- **Window** and **Help**. Help links to the GitHub repo, design notes and issues. The AI and Drive menus are not shown.

Swarm items act on the active window through a `root_view:workspace_action` global action. Verified with real clicks:
- File → Connect to Host… opens the hosts list.
- File → New Session on ▸ orb opens a new session on the VM.
- View → Show or Hide Sessions Sidebar switches between sidebar and tabs.

As in Warp, menu shortcuts like ⌘, need a focused view in the window; they do nothing (the item is disabled) when nothing in the window has focus.

### Glass window (2026-10-30)

Swarm defaults to a translucent, blurred window: background opacity 88% and blur radius 24 (Warp's own settings, `window_settings.rs`). Users can change both in Settings → Appearance, and a stored value wins over the default.

### Session marks, picker, menu bar extra, first run (built 2026-10-30)

- **Sidebar marks.** Each terminal row shows a dot from the daemon's live session list (`SwarmSessions::mark_for`, by Warp session id): green while a command runs (the shim's foreground process), gray once the session exited, blue when another client is attached too. Idle shells get none. Verified: `sleep 30` shows green and clears when it ends; `swarmctl attach` from a terminal shows blue.
- **Launch focus fix.** At launch every reattached tab replayed at once, and each terminal focused itself when its bootstrap block appeared, so focus ended in a hidden tab (typing went to that session). Now only a terminal in the active tab takes focus that way, and regrouping reattached tabs no longer moves focus. Verified: typing right after launch lands in the visible tab.
- **Session picker.** The navigation palette (⇧⌘P, File → Open Session…) lists, next to Warp's open tabs, "Reattach <name>" for every detached session on this Mac and remembered hosts (with host, cwd and foreground command) and "New session on <host>". It filters as you type, and Return opens the entry (`search/command_palette/swarm_sessions.rs`). Verified: a `swarmctl new -d` session found by typing "palette", then reattached with Warp's setup applied.
- **Menu bar extra.** A status item (SF Symbol `terminal`; warpui gained `set_status_menu_builder`) lists the sessions on This Mac and under Remote Hosts with their state. Choosing one shows its tab in whichever window has it, or reattaches it. It also has New Session, Open Swarm, Settings… and Quit Swarm. Verified: choosing a session switched to its tab; with every window closed, Open Swarm reopened a window with all 5 sessions.
- **First run.** On the first launch for a state dir (`$STATE_DIR/first-run-done`), a sheet explains that closing or quitting doesn't stop sessions. It asks when the daemon starts: With Swarm (recommended), When I Log In (`swarmd service install`), or Connect to a Server… (the hosts list). warpui alerts gained an option to drop the "Don't ask again" checkbox; Swarm's own dialogs don't show it.
- **About** shows Swarm's icon, name and version.

- **Reconnecting mark.** While a tab's connection is down and the bridge retries, its sidebar row shows a yellow dot (`daemon::is_reconnecting`, pushed to the sessions model through `daemon::on_link_change`). Verified against the VM: with swarmd made unrunnable there, both remote tabs turned yellow; once it was restored they reconnected after 4 attempts and the dots cleared.
- **Host colors.** A remote session's tab takes its host's color (a fixed hash of the host name over cyan, magenta, yellow, green and blue; no red, which reads as an error), unless the tab already has a color. It can be changed from the tab menu.
- **Settings → Sessions.** Lists every session on this Mac and the followed hosts, live: name, folder, state (idle, running <cmd>, exited <code>), open/detached/open in N places, last activity, and how much scrollback is kept. Terminate sends SIGHUP after a confirmation, Remove drops an exited session, and "Remove Exited Sessions" clears them all. Verified: removed an exited session holding a full 16 MB buffer, terminated a session (its tab closed), then bulk-removed it.

**Output floods (checked 2026-10-30).** An earlier "frozen window" turned out to be the first-run sheet: a test script had moved the sheet instead of the main window, and the modal blocked input. Floods themselves don't block the UI:
- During `yes | head -c 300000000` in one tab, the main thread answered in 0.13 s (parsing used about two cores), and switching tabs worked mid-flood.
- Relaunching with a full 16 MB buffer to replay: the window responded after 1.4 s and parsing was done within about 2 s.

**Replay of a command whose start was trimmed: fixed.** When a command printed more than the 16 MB buffer, the ring dropped its start, including Warp's Precmd/Preexec hooks. Replay began at the next prompt boundary, so the reattached tab showed none of that output. The shim now keeps the last 64 commands' block headers (Precmd + Preexec bytes). On a full attach, if the buffer starts inside a command's output, replay starts at the first whole line in the buffer and the prelude sends that command's header, so Warp reopens the block. Tested by `replay_reopens_a_command_whose_start_was_trimmed` (e2e) and in the app: after `seq 1 3000000; echo tail-marker` and a relaunch, the tab shows the last 16 MB ending in `tail-marker`. A flood with no command hooks (e.g. before bootstrap) still replays from the next prompt, as before.

Note: `attach_size_resizes_the_pty` failed once while running in parallel with the 24 MB flood test, then passed 3 times alone and in a full run. It's timing-sensitive under load.

### Sidebar or tabs (built 2026-10-30)

The sidebar button (⌘B) switches between the two layouts from §9b. With the sidebar shown, sessions are listed in it (Warp's vertical tabs panel). With it hidden, sessions become tabs across the title bar (Warp's horizontal tab bar), and the button stays at the left of the title bar to bring the sidebar back. Implemented by having the toggle switch Warp's `use_vertical_tabs` setting, so every part of Warp's layout follows, and the choice is remembered. The Swarm title bar controls (Connect…, N detached) appear in both layouts. Verified in the app: sidebar → tabs → sidebar.

### Remote hosts in the app (built 2026-10-30)

- **Connections.** `local_tty::daemon::Daemons` holds one client per host on a shared runtime: `None` is the local daemon, `Some(alias)` is `ssh <alias> swarmd bridge`, reconnecting on demand. The spawner, the session watchers, renames and tab-close updates all go through it.
- **Remote tabs** reuse the reattach path: `ReattachTab { host, … }` adds `SWARM_REATTACH_HOST`. "New session on <host>" creates a login shell there (`daemon::create_session`), then opens it like an idle shell started elsewhere: Warp's setup script is typed in, and its Warp session id is stored on the session. Warp classifies the session as `WarpifiedRemote` by hostname, so completions and prompt chips run on the server (the in-band executor), not on the Mac. A remote tab reports pid 1, since the remote shell's pid means nothing locally.
- **UI.** "Connect…" in the title bar lists hosts from `~/.ssh/config` and its `Include`s (quoted paths with spaces handled). Picking one runs `check_host` (`ssh -o BatchMode=yes`), and then:
  - lists that host's sessions plus "New session on <host>";
  - or offers to install `swarmd` (copying the app's own binaries when the host has this Mac's OS/CPU);
  - or explains: ssh's own error, or that there's no bundled binary for that OS.
- **Dropped connections.** When a remote stream closes, the bridge reconnects with backoff (up to ~40 tries) and resumes with `ResumeFrom(last offset)`, unless the tab was closed or the session is gone.

Verified against the Linux VM (`orb`):
- Connect → `orb` → New session opened a bash tab on the VM with Warp's prompt (user chip `naotar@swarm-test`), and a command ran there (`remote-Linux-swarm-test-42`).
- Killing the app's ssh connection: "connection to daemon lost" → "reconnected … after 1 attempt(s)" about 6 s later.

**Reopening remote tabs at launch.** A successful Connect remembers the host alias in `$STATE_DIR/hosts`. The first window of a run then asks each remembered host, in the background, for running sessions marked to reopen that nothing is attached to (`daemon::reopenable_sessions`, 20 s timeout) and adds them as tabs, keeping focus on the current tab; unreachable hosts are skipped and logged. This is simpler than the earlier "Reconnect to <host>" prompt idea, and closing a remote tab still means "don't reopen". Verified with the VM: open a remote tab → quit → relaunch → the remote session comes back as a tab next to the local one.

**Local or remote is decided by the daemon, not the hostname (2026-10-30).** Warp guesses a remote session when the shell's hostname differs from the Mac's, which misfires when macOS changes its own hostname (e.g. `Mac.localdomain` vs `MacBook-Pro-5.local`): local tabs were treated as remote. With daemon sessions the spawner knows which daemon a session lives on and records it (`daemon::set_session_locality`), and `determine_session_type` asks that first. Remote tabs are titled by host alias until named.

**Linux binaries in the app (2026-10-30).** `scripts/build-linux.sh` builds static (musl) `swarmd`, `swarm-shim` and `swarmctl` for Linux aarch64 and x86_64, both linked with rust-lld, so they run on any distribution. On a Mac it builds in the OrbStack Linux machine, which sees this checkout at the same path. `scripts/bundle-app.sh` puts them in `Swarm.app/Contents/Resources/swarmd/<os>-<arch>/`. Installing on a host (Connect… or Settings → Hosts) asks the host for `uname -sm`, maps it to swarmd's `<os>-<arch>` name (`linux-aarch64`, `macos-aarch64`, …), and copies the matching set: the app's own binaries for this Mac's platform, else the bundled Linux ones. Verified: Hosts → Reinstall swarmd on `orb` replaced its 44 MB debug glibc binaries with the ~4 MB static ones and restarted the daemon there, and both remote sessions reconnected after one attempt. The x86_64 build also runs (under emulation in the VM).

**Remote bash titles (fixed 2026-10-30).** Remote bash tabs showed odd titles like "..nset _hostname _user _msg". bash-preexec passes the command from `history 1`, and Warp's in-band commands (completions etc.) are kept out of history, so when one ran, the title hook set the title to the previous history entry: the setup script's last line, or your last command. `warp_set_title_active_on_preexec` in `bash_body.sh` now skips commands whose `$BASH_COMMAND` is one of Warp's own (`warp_*`), as `warp_preexec` already does. Verified: a new `orb` session stays `swarm-test:~` after commands and background activity. Sessions set up before the fix keep the old function until re-warpified.

**Since done:** the reconnecting mark, host colors and readable remote bash titles (see the sections below).

**Hosts outside `~/.ssh/config` (2026-10-30).** Typing `user@host` or a dotted host name in the session picker (⇧⌘P) offers "Connect to …". Connect… also ends with "Other Host…", which opens the picker. Input with spaces, or anything that could act as an ssh option (leading `-`, `=`, …), isn't offered. The address goes through the normal connect flow: ssh check, install offer, then the host's sessions. A failed connection shows ssh's own error and isn't remembered. Verified with `nobody@example.invalid` ("Could not resolve hostname"). Ports need an `~/.ssh/config` entry; `user@host:port` isn't parsed.

**Done (2026-11-01):** the two `orb` sessions set up before the bash title fix had the old hook loaded (names like "..nset _hostname _user _msg"). Warp's in-band commands run in a background subshell, so they can't redefine a function in the shell; the corrected check was typed into each shell once instead, wrapping the old `warp_set_title_active_on_preexec`. Both show `swarm-test:~` again and keep it after commands.

**Unit tests.** The fork's `warp` library tests now build and pass for Swarm's own changes. Under test, daemon sessions are off and Warp's service hiding is off, so sharing stays covered. Upstream runs these with `cargo nextest`, one process per test. Under a single-process `cargo test`, 12 upstream tests (terminal view, notebooks, telemetry, …) fail from shared global state, and each passes on its own.

### What to change in the Warp fork
1. **Add `daemon_tty::TerminalManager`** as a third implementation of the `TerminalManager` trait, modeled on `remote_tty`. Instead of a websocket it uses `swarm-client` (our protocol over a unix socket or ssh stdio), and it maps `Message::Input` / `Resize` onto `Input` / `Resize` frames. Everything above it (grid, blocks, input editor, rendering) stays unchanged.
   - Select the manager **at runtime** in `pane_group` rather than with the `remote_tty` / `local_tty` cfg. In production every tab uses `daemon_tty`. `local_tty` stays only for tests and as an emergency fallback when no daemon can start.
   - With all shells living in shims, `TerminalServer` / `PtySpawner` is no longer used for normal tabs.
2. **Shell-integration bootstrap must be idempotent.** Bootstrap happens once, when the session is created. The shim records it in `SessionInfo.integration` (shell type, Warp session id, script version).
   - On reattach, `daemon_tty` marks replay frames, and the model's `InitShell` handling is suppressed for them, so the init script is never re-sent.
   - Warp's per-session state that bootstrap normally sets up (session id, env) comes from `SessionInfo` instead.
   - If the app was updated and the integration version changed, offer "re-bootstrap" rather than doing it silently.
3. **Warp's own tab restore must not duplicate blocks.** Warp saves app state (`app/src/persistence`, `session_management`) to restore windows and blocks after a restart. For `daemon_tty` tabs, the daemon's replay is the source of truth. Turn off restoring block contents for those tabs and keep only window and tab layout, or drop that too (to verify in M2).
4. **Window ⇒ tab.** `New Window` (Cmd+N) becomes "new tab with new session" in the existing window; keep at most one main window per host group (optional: allow dragging a tab out into a second window, still bound to the same session).
5. **Startup restore.** On launch: connect to local daemon → `ListSessions` → open a tab for every running local session with `auto_attach = true` (i.e. tabs that were open when the app quit; sessions the user detached stay in the picker), ordered by `UiHints.tab_order`. Sessions created outside the GUI (e.g. `swarmctl new`) start with `auto_attach = false`. If no tab would open, create a new session.
6. **Tab close semantics (decided): closing a tab detaches.** Cmd+W / the tab's × only detaches the tab: the session keeps running and the tab's `UiHints.auto_attach` is set to `false`. Ending a session is always an explicit action:
   - "Terminate session" (Cmd+Shift+W / tab context menu / picker), with a confirm if a foreground process other than the shell is running;
   - typing `exit` in the shell (the session ends normally);
   - closing the tab of a session that has already **exited** removes it for good (nothing left to keep).
   Quitting the app also detaches everything but leaves `auto_attach = true`, so those tabs come back on the next launch.
   Because detached sessions pile up, the tab bar shows a "N detached" button that opens the local session picker (§9), and the picker supports "Terminate" and bulk "Terminate all exited/idle > X days".
7. **Strip/disable** Warp's cloud-only features (login gating, telemetry, Drive sync, hosted agents) or make them opt-in. Do this with feature flags and settings rather than deleting code, to keep the diff against upstream small.

### Tab metadata shown
Host badge (local / host name + color), session name, cwd, running command, exited state, "attached elsewhere" dot.

## 9. Remote daemons

### Transport: SSH, not a listening port
`ssh <host> swarmd bridge` — the remote `swarmd bridge` subcommand connects to the remote user's local socket (starting the daemon if needed) and pipes the protocol over stdio. Benefits: no open port, reuses the user's ssh keys, agent, `~/.ssh/config`, jump hosts, ControlMaster. (A direct TLS/QUIC listener with token auth can come later for environments without ssh.)

The GUI uses a native ssh client (`russh`) or shells out to the system `ssh` binary. Recommend **system `ssh`** first: it honors the user's full config (ProxyJump, agent, hardware keys) for free.

### Access and provisioning
Access is whatever the user's ssh already allows: if `ssh <host>` works with their keys/agent, the app can use the host. No root/sudo is ever needed — everything is installed and run as that user.

Connect flow:
1. **Access check:** `ssh -o BatchMode=yes <host> true`. If it fails (no key, host key not trusted), the app shows ssh's error and how to fix it, rather than prompting for passwords.
2. **Platform + version check:** one round trip runs `uname -sm; ~/.local/share/swarm/bin/swarmd --version` to detect OS/arch and the installed version. If missing or incompatible, offer to upload the matching binary (§9a) to `~/.local/share/swarm/bin/` — always with explicit user confirmation.
3. **Start mode** for that host (asked once, stored in host settings): `with-app` (default — `swarmd bridge` starts the daemon on connect) or `at-login` (installs the user-level systemd/launchd unit on the host and checks linger, see §3 step 4).
4. Open the session picker.

Host settings are stored locally in `$CONFIG_DIR/swarm/hosts.toml`: ssh alias, display name, color, start mode, and which session tabs were open last time.

### Session picker UX (remote)
- Toolbar "Connect…" → host list (from `~/.ssh/config` + saved hosts).
- After connecting, a **dropdown/popover** lists that host's sessions: name, cwd, foreground command, last activity, state, "attached elsewhere". Multi-select, search, "Open selected", "Open all", "+ New session on <host>".
- Remote sessions are **not** auto-attached on app start; instead the app remembers which remote tabs were open and offers "Reconnect to <host> (3 tabs)".
- The same picker is used for the local daemon (via the "N detached" button) to re-open detached sessions, with terminate actions per row and in bulk.
- Connection loss: tab dims with "Reconnecting…", auto-retry with backoff, then `ResumeFrom(last_offset)`.

## 9a. Platform specifics (Linux and macOS hosts)

| Concern | Linux | macOS |
|---|---|---|
| Binaries shipped | static musl, x86_64 + aarch64 | universal (arm64 + x86_64), signed with Developer ID |
| Runtime dir (socket) | `$XDG_RUNTIME_DIR/swarm/`, fallback `/tmp/swarm-$UID/` | `confstr(_CS_DARWIN_USER_TEMP_DIR)/swarm/` |
| State / logs | `~/.local/state/swarm/` | `~/Library/Application Support/swarm/`, logs in `~/Library/Logs/swarm/` |
| Peer credential check | `SO_PEERCRED` | `getpeereid` / `LOCAL_PEERCRED` |
| Foreground command for tab label | `tcgetpgrp` + `/proc/<pid>/cmdline` | `tcgetpgrp` + `proc_pidpath` / `sysctl(KERN_PROCARGS2)` |
| cwd fallback (no OSC 7) | `/proc/<pid>/cwd` | `proc_pidinfo(PROC_PIDVNODEPATHINFO)` |
| `at-login` service | systemd `--user` unit, `KillMode=process` | Local Mac with the app installed: `SMAppService.agent` registering a LaunchAgent plist bundled in the app (§9b). Remote Mac without the app: plist in `~/Library/LaunchAgents`, `ProcessType=Interactive` |
| Survives ssh logout | needs linger unless `KillUserProcesses=no` (§3 step 4) | yes, `setsid` processes started over ssh survive logout |
| Remote prerequisite | sshd running | "Remote Login" enabled in System Settings → General → Sharing |

macOS notes:
- **Socket path must be the same for GUI and ssh logins.** `$TMPDIR` can differ or be missing in an ssh session, so `swarmd` always resolves the per-user dir with `confstr`, never from env. Keep the full socket path under macOS's 104-byte `sun_path` limit; fall back to `/tmp/swarm-$UID/` if it would exceed it.
- **`at-login` on a remote Mac:** a LaunchAgent in the GUI domain only loads when the user logs in at the screen. On a headless Mac (ssh only), the installer bootstraps it into the `user/<uid>` domain instead (`launchctl bootstrap user/$UID …`), and the GUI shows that it will start on the first ssh connection after reboot unless someone logs in. `with-app` is the recommended default for remote Macs.
- **Gatekeeper:** a binary copied over ssh/scp gets no quarantine flag, so it runs, but arm64 requires a valid signature; release builds are Developer ID signed (ad-hoc signing is enough for dev builds).
- **Sleep:** a sleeping remote Mac drops connections; the client's reconnect + `ResumeFrom` (§6) covers it. Optional setting for that host: run `caffeinate -s` while sessions are attached.
- **Full Disk Access / TCC:** shells started by `swarmd` inherit the daemon's privacy permissions, not the GUI's. Commands touching protected folders (Desktop, Documents, removable volumes) may prompt or fail; document granting access to `swarmd` if needed.

## 9b. The macOS app and its user interface

The Mac app is the primary product, so its quality bar is "feels like a first-class Mac app", not "a Linux terminal that runs on a Mac". This section sets the rules for that.

### What Warp gives us and what we add
Warp's UI framework (`warpui`, MIT) on macOS renders with **Metal** and already uses native **menus** (`NSMenu`), **alerts**, **notifications**, clipboard and an **accessibility** layer. Tabs, the terminal and the input editor are custom-drawn, which is fine for a terminal. What it doesn't have, and we add in `warpui`'s mac platform layer (MIT, so these can go upstream):

| Missing | Why we need it |
|---|---|
| Menu bar extra (`NSStatusItem`) | Sessions keep running when the app is closed. The menu bar icon shows that and opens sessions without opening the whole app. |
| Login item via `SMAppService` | `at-login` daemon mode is registered the way macOS expects, and it appears correctly in System Settings → Login Items. |
| Sparkle 2 updates | Warp's updater talks to Warp's servers; we need our own feed. |
| Vibrancy (`NSVisualEffectView`) for the sidebar/popovers (optional) | Matches the look of current macOS apps; behind a setting. |

### Principles
1. **Keyboard-first, mouse-complete.** Everything reachable from the keyboard; everything also discoverable through the menu bar (macOS users look there for features).
2. **Follow macOS conventions over Warp's** where they conflict: standard shortcuts, standard Settings window (Cmd+,), standard window restoration, light/dark following the system.
3. **Make the "sessions keep running" model visible.** This is the product's main difference from every other Mac terminal. Users must always be able to see what is running, where, and whether they are attached.
4. **Never lose work by surprise.** Nothing kills a process without an explicit, clearly-labeled action. Cmd+Q and closing a tab never prompt "processes are running", because nothing will be killed.
5. **Fast and calm.** No spinners for local operations; remote waits show progress inline in the tab, never as blocking modals.

### Main window
```
┌──────────────────────────────────────────────────────────────────────────┐
│ ● ● ●   [● api  ~/src/api] [● logs  tail -f] [◐ build ⟳] | ▣ devbox: [● db] [○ web]   +  ⌄ 3 detached │
├──────────────────────────────────────────────────────────────────────────┤
│                         Warp blocks + input editor                        │
│                                                                           │
├──────────────────────────────────────────────────────────────────────────┤
│ local · zsh · ~/src/api · 120×40                    also attached: mini-2 │
└──────────────────────────────────────────────────────────────────────────┘
```
- **Tabs are grouped by host.** Local tabs first, then one group per remote host with its name and color (the color also tints the tab's top edge). Groups can be collapsed.
- **`+`** creates a session on the host of the current tab. Holding Option, or the `⌄` next to it, picks a host.
- **"N detached"** opens the session picker for detached sessions (§8, item 6).
- **Thin status bar** (optional, on by default): host, shell, cwd, size, and who else is attached.
- Tabs can be dragged into their own window and back; every window shows the same kind of tab bar.
- **Two layouts for open sessions**, switched with the sidebar button in the title bar, View → Sessions as Sidebar (Ctrl+Cmd+S), or a setting for the default:
  - **Tabs** (default): the host-grouped tab bar above.
  - **Sidebar** (like Warp's vertical tabs): the tab bar is hidden and a left panel lists every open session, grouped by host with collapsible headers and counts. Each row shows the state mark, name, folder or running command, last activity, and the "attached elsewhere" dot. The panel has a filter field, a `+` for a new session, and "N detached" / "Connect…" buttons at the bottom. Clicking a row shows that session's terminal on the right. The panel can be resized and hidden; the choice is remembered per window.

### Session states (the visual language)
Each state uses a **shape and a color**, never color alone, so it works for color-blind users and in grayscale.

| State | Tab indicator | Meaning |
|---|---|---|
| Running, idle | `●` filled dot | Shell waiting at a prompt |
| Running a command | `◐` + spinner on long commands | Foreground process other than the shell |
| New output since last viewed | dot + bold title | Something happened in a background tab |
| Bell / needs attention | `!` badge | Bell or a command failed in the background |
| Exited | `○` hollow, dimmed title | Process ended; tab shows exit code with [Restart] [Close] |
| Reconnecting | dimmed tab + `⟳` | Remote connection lost, retrying |
| Attached elsewhere | small second dot | Another client is attached too |

### Session picker (local and remote)
A popover from "N detached", from the host group's menu, or with **Cmd+O**. It's the same component for local and remote sessions.
```
┌ Open sessions on devbox ──────────────── ⌕ filter ┐
│ ☐ ● db          ~/srv/db      psql       2m ago   │
│ ☐ ○ web         ~/srv/web     exited 0   1h ago   │
│ ☐ ● migrate     ~/srv         cargo run  now  ◉◉  │
│───────────────────────────────────────────────────│
│ + New session on devbox     Open all   [Open (2)] │
└───────────────────────────────────────────────────┘
```
- Type to filter; arrow keys and Space to select; Return opens; Cmd+Return opens all matches; Cmd+Delete terminates (with confirm).
- Rows show name, cwd, foreground command, last activity, state and other attached clients.
- Right-click on a row: Rename, Terminate, Copy attach command (`swarmctl attach …`).

### Connect to host
**Cmd+Shift+K** opens a sheet with hosts from `~/.ssh/config` and saved hosts, plus a field for `user@host`. The connect flow (§9) runs **inline in the sheet** as a short checklist: "SSH access ✓ → swarmd 0.4.1 ✓ → 5 sessions" with a clear message and fix if a step fails (for example, "Permission denied (publickey). Add your key with `ssh-add`, then retry"). The sheet then turns into the session picker.

### Menu bar (application menus)
| Menu | Items |
|---|---|
| **File** | New Session (Cmd+T), New Session on Host ▸, Open Session… (Cmd+O), Connect to Host… (Cmd+Shift+K), Detach Tab (Cmd+W), Terminate Session… (Cmd+Shift+W), Close Window |
| **Session** | Rename… , Tab Color ▸, Restart (when exited), Attach Read-Only, Copy Attach Command, Show Session Info (Cmd+I) |

Shortcuts as built (2026-10-31): ⌘O opens the session picker (Warp's Files palette moves to ⌥⌘O; its navigation palette, which also finds detached sessions, stays on ⇧⌘P). Connect to Host… is ⌃⌘H, because ⇧⌘K clears lines in the input editor and ⌃⌘K opens the keyboard shortcuts. Sessions sidebar is ⌃⌘S (⌘B too).
| **View** | Sessions as Sidebar (Ctrl+Cmd+S), Show Status Bar, Collapse Host Groups, Warp's existing view items |
| **Window** | Standard items, plus a list of tabs grouped by host; Move Tab to New Window |

Cmd+N follows the "window ⇒ tab" decision (§8, item 4): it creates a new session tab in the front window. Every Warp default shortcut is audited against this table and macOS conventions before M2 ships.

### Menu bar extra
An optional menu bar icon (on by default) shows:
- daemon status per host (local, and each connected remote);
- sessions per host, with their state dot; clicking one opens the app on that tab;
- "New Session", "Open Swarm", "Settings…".

It's the reminder that sessions are still running when the app's windows are closed. The app keeps running in the background while the menu bar extra is enabled (like Mail or Slack), and quits fully when it's disabled. Sessions keep running in both cases.

### Notifications and Dock
- Notifications (opt-in per type): long command finished in a background tab; session exited with non-zero code; remote host disconnected and couldn't reconnect.
- Dock badge: number of tabs needing attention (bell, failure). Dock menu: list of sessions with attention, "New Session".

### Settings window (Cmd+,)
Standard toolbar-style Settings window with panes:
- **General** — on launch (restore tabs), menu bar extra, notifications;
- **Sessions** — default shell, scrollback size, exited-session retention, size policy;
- **Daemon** — start mode (`with-app` / `at-login`), status, restart daemon, open logs;
- **Hosts** — saved hosts, color, start mode, remove; "Reinstall swarmd";
- **Appearance / Keys / Privacy** — Warp's existing panes, with cloud features off by default.

### First run
One sheet (§3a): daemon start mode, optional "Connect to a server", and a single line explaining the core idea: *"Closing a tab or quitting Swarm doesn't stop your sessions. Use Session → Terminate to end one."*

### Accessibility
- VoiceOver labels for every new control (tabs announce name, host and state; picker rows announce all columns). Verify with VoiceOver on every new view before merging.
- Full keyboard navigation of the picker, connect sheet and settings.
- Respect Reduce Motion (no spinners or animations; static `◐` instead), Increase Contrast, and system accent color.

### Visual work against the mockups (2026-10-31)

- **State marks** (States mockup): each daemon session's sidebar row icon and tab indicator is a shape and a color: ● idle, ◐ running a command, ! needs attention (ended with an error, or its connection was lost for good), ○ exited, ⟳ reconnecting; a small blue dot marks another client attached. On tabs an idle mark yields to Warp's own indicators. Idle and running marks wear their host's color: the system accent color for this Mac, the host's own color for a remote host.
- **Host groups:** remote sessions without a group of their own open in a group per host, in the host's color; their rows show the shell's title.
- **Status bar:** under the active session, "This Mac · zsh · ~ · 120×39" and "Only this window" or "Also attached: swarmctl". The app attaches as "Swarm on <this Mac>".
- **Reconnecting banner:** "Connection to orb lost. Reconnecting — output will resume where it stopped." with Retry Now. Checked against the VM: Retry Now reconnected within a second instead of at the next backoff step.
- **Sidebar header and footer:** "SESSIONS · N OPEN" over the filter field ("Filter sessions"), and "N detached" / Connect… at the bottom; their menus open upward from there.
- **Session picker:** ⌘O (File → Open Session…), "N detached" in the title bar or the sidebar footer open a popover under the title bar's right end: a switch per host (This Mac and each followed host, with counts), a filter by name, folder or command, and rows with the state mark, name ("also open" when another client is attached), folder, what's running and last activity. It lists running sessions that no window of this app has open. Rows are checked to open or terminate several (Terminate confirms); ↑↓ move, Space (empty filter) or ⇧↩ select, ↩ opens the checked rows or the highlighted one, ⌘↩ opens every match, Esc closes, double-click opens one. Right-clicking a row offers Rename… (in place; ↩ saves, Esc cancels), Copy Attach Command (`swarmctl attach [--host h] <id>`) and Terminate…. A session the app terminates isn't reported as needing attention. ⌘⌫ terminates the checked rows (or the highlighted one) when the filter is empty; with text in it, it clears the text. Exited sessions aren't listed; Settings → Sessions removes them. Warp's navigation palette is "Find Tab or Session…" (⇧⌘P) and its file search ⌥⌘O.
- **Connect sheet:** Connect… (title bar, sidebar footer), ⌃⌘H, the first-run sheet and "Connect to user@host" in the palette open a sheet: hosts from `~/.ssh/config` and remembered hosts (with `user@hostname` from `ssh -G`, which only reads the config; nothing connects until a host is picked) and a field for any `user@host`. The checklist runs ssh access → swarmd (Install swarmd when missing, for platforms the app carries) → lingering (systemd hosts) → sessions found. Failures show ssh's message and a fix for the common cases (`ssh-add`, accepting a host key, unknown name, refused or silent port) with Copy and Retry. Connected, the daemon's start mode can be switched, and Choose Sessions opens the picker on that host. Checked against the VM: connect, install after making swarmd unrunnable, choose and open a session; failures with an unknown host and a host key that isn't trusted. It replaces the hosts menu and its alerts.
- **New output:** a background tab whose session prints something gets a bold title, in the tab bar and the sidebar, until it's shown. Output in the first second after a tab is shown, hidden or resized (the shell redrawing) and in the first 5 seconds after attaching (Warp's shell setup) doesn't count.
- **Tab bar** (Tabs mockup, with the sidebar hidden): each host group starts with a label, a swatch of the host's color and its name in small capitals, as wide as the name; tabs on this Mac get a "THIS MAC" label too, and a divider separates them from the host group after them. The selected tab has a line in its host's color along its top. Groups are no longer tinted. A daemon session's tab has two lines: its name, and under it what it runs, how it ended, or its folder.
- **System accent color and Increase Contrast:** Swarm uses the accent color from System Settings → Appearance instead of the theme's, unless it's set to Multicolor (then the theme's accent stays). With Increase Contrast on (Accessibility → Display), translucent text is moved halfway to opaque and outlines and overlays are drawn twice as strong, across the whole app. Both are read again when either setting changes. `SWARM_INCREASE_CONTRAST=1` forces the contrast look for checking it. Checked: with `AppleAccentColor` set to purple in Swarm's own defaults, marks, swatches and the selected tab's line turned purple while `orb` stayed green; with high contrast, block separators went from gray 34 to 53 and the selected tab from 41 to 71.
- **Translucent sidebar** (Settings → Appearance → Window, on by default): the window's background is drawn at 70% of the window opacity, and the terminal's area gets a second layer that brings it back to the window opacity, so the sidebar shows more of the blurred desktop than the terminal does. It's drawn by Warp's renderer over the window's blur, not with `NSVisualEffectView`. Popovers stay opaque: they're drawn over the terminal inside the same surface, so behind-window translucency can't reach them. Checked: the sidebar went from gray 30 to 42 over the same background; the terminal stayed at 11.
- **Swarm theme and fonts:** a "Swarm" theme (charcoal `#1A1B1F`, text `#E8E9EC`, accent `#7FB0FF`) is the default, and the interface uses the macOS system font (SF Pro) instead of Roboto. Terminals use SF Mono while the font setting is left at its default (Hack). With the frosted window (88% opacity, blur), the charcoal reads lighter over a bright desktop.
- **Sidebar rows** (Main mockup, sidebar layout): a daemon session's row is its state mark, its name over a second line (what it runs, how it ended, or its folder), and when it was last active on the right; "attached elsewhere" is a small blue dot under that. A session without a name is called after its folder ("api" for `~/src/api`), or its shell in the home folder. The selected row is marked by a bar in its host's color; rows and groups aren't tinted. Group headers are one uppercase line: chevron, swatch, name, count. This Mac's ungrouped sessions sit under a "THIS MAC" header. Warp's caption over a one-pane tab and the lines between tabs are gone. Remote home folders (`/home/<user>`, `/Users/<user>`, `/root`) show as `~`.
- **One panel per session:** each pane is one session and is drawn as its own rounded, outlined panel, 8 px apart from the next (a split is a new session in a panel of its own). Commands inside a session run on continuously, with no box or line between them; a failed one is marked only by its red "exit N". (An earlier pass drew every command as its own card; that made each command look like a separate window and was dropped.)
- **Command palette:** New session, Open session… and Connect to host… are listed (⌘P); Rename the current tab reads "Rename the current session".
- **Input:** over the `❯` prompt, a context line in the quieted accent (folder · `git:branch`) replaces Warp's context chips.
- **Block header:** the folder on the left in small text, the duration on the right; a failed block shows "exit N · duration" in red (just "exit N" when the duration isn't known, as for blocks restored from an earlier run).
- **Tab strip:** with the sidebar hidden, the title row keeps the window title, Connect and the detached count, and the tabs get their own 48 px strip under it.
- **Split panes** show a header with the session's name and host ("build-watch · This Mac").
- **Window title:** the active session's name and folder ("api — ~/src/api"), or its tab's custom name.
- **Settings:** section tabs along the top (as in the Settings mockup), the search field and page in a centered 780 px column. It still opens as a tab, not a window of its own: Warp's "settings in a new window" opens a whole workspace with a new session, so a separate preferences window would need a new window type.
- **Dock menu:** what needs attention (sessions that ended with an error, connections that were lost), then New Session and New Window. It's built again each time the Dock shows it. Choosing a session opens its tab; one that ended while detached shows "Session ended (exit 3)" with Restart and Close. A program that was never set up with Warp's shell integration (for example `swarmctl new -- sh -c …`) has no Warp session id, so its tab shows Warp's own "Shell process exited prematurely" banner and no state mark instead.
- **Exited sessions:** a session that ends with an error (a non-zero exit code or a signal) keeps its tab, with "Session ended (exit 3)" under its last output and Restart / Close. Restart starts a new session in its place (same folder, name and group; same command unless it's a shell this app started, which gets the default shell) in a new tab, removes the ended one and closes its tab. A clean exit (`exit`, code 0) and sessions the app terminated close their tab as before. Note that `exit` right after a failed command exits with that command's code, so it keeps the tab too.

### Performance budgets (measured on an M1 MacBook Air)
| Action | Target |
|---|---|
| Launch to first interactive tab (daemon already running) | < 500 ms |
| Reattach a tab with a full 16 MB buffer | last screen visible < 150 ms, full history < 1 s |
| New local session | < 100 ms to prompt (excluding shell rc time) |
| Keystroke-to-screen latency | same as upstream Warp (no added hop cost beyond the local socket, < 1 ms) |

To meet the reattach budget, the client **renders the tail first**: the shim sends the bytes from the last boundary immediately, then backfills earlier blocks, which the client prepends to the block list.

**Measured (2026-10-31, release build, Apple Silicon):**

| Action | Target | Measured |
|---|---|---|
| Launch to window (daemon running, one session) | < 500 ms | 0.43 s, including `open` (TextEdit took 0.97 s by the same method) |
| Reattach a full 16 MB buffer | last screen < 150 ms, full < 1 s | about 0.1 s more than an ordinary launch |
| New session to prompt (`/bin/sh`, no rc) | < 100 ms | p50 14 ms, p90 15 ms |
| Keystroke round trip (client → swarmd → shim → pty → back) | < 1 ms added | p50 75 µs, p99 103 µs |

How the reattach budget is met: not by tail-first rendering (Warp's block list can't take prepended blocks), but by not replaying what Warp would throw away. Warp keeps at most `terminal.maximum_grid_size` rows per block (50,000 by default). The shim sends a long block's first 64 KB (prompt and command hooks) and its last 50,000 lines, skipping the middle at a line start, with pieces at their real offsets. Before this, a 3-million-line block took ~1 s to parse after the window appeared. The benchmarks are ignored tests in `crates/swarmd/tests/e2e.rs` (`bench_*`, run with `--ignored --nocapture`).

### Distribution
- Universal app (arm64 + x86_64), **macOS 13 Ventura or later** (needed for `SMAppService`). As built: `scripts/bundle-app.sh --universal` builds both CPUs and merges each binary with `lipo`; release bundles strip local symbols, which saves about a third of `swarm`'s size. `LSMinimumSystemVersion` is 13.0. Checked: every binary in the bundle holds both architectures and the signature verifies. The x86_64 half hasn't been run, because this Mac has no Rosetta.
- As built: `scripts/bundle-app.sh` signs with an "Apple Development" identity when the keychain has one (a stable identity keeps macOS permissions across rebuilds), else ad-hoc. `scripts/make-dmg.sh` signs and notarizes only with a "Developer ID Application" identity and a notarytool profile; its header lists the one-time setup. It signs swarm, swarmd and swarm-shim with `scripts/Swarm.entitlements` (Warp's hardened-runtime exceptions without Warp's app group; shells run under swarmd and swarm-shim, so they need them too), fails when Apple rejects the DMG (printing Apple's log), staples the ticket and checks the result with `spctl`.
- Hardened runtime, Developer ID signed and notarized; DMG and Homebrew cask.
- `swarmd`, `swarm-shim` and `swarmctl` ship inside the bundle (`Contents/MacOS/`). A Settings button installs a `swarmctl` symlink into `/usr/local/bin` or `~/.local/bin`.
- Updates with Sparkle 2 (EdDSA-signed feed on GitHub Releases). Updating the app never restarts running shims; `swarmd` is restarted and re-adopts them (§3).
- As built: Swarm installs its own updates instead of Sparkle. It reads `https://swarm-term.com/releases/latest.json` (GitHub's "latest release" shape; `SWARM_UPDATE_FEED` overrides it) about 10 s after launch and then daily, offering each newer version once per run, and on **Swarm → Check for Updates…**. If the feed gives the DMG's `sha256` and an Ed25519 `signature` over `swarm-update:<version>:<sha256>` (`scripts/sign-update.sh`; the private key stays on the release Mac in `~/.config/swarm-term/`, the public key is in `app/src/swarm/install.rs`), the dialog offers **Install and Restart**: download, check hash and signature, mount, `ditto` the app next to the installed one, check its bundle ID, version and code signature (and, once the running app is Developer ID-signed, that the update is signed by the same team), swap the bundles with `renamex_np(RENAME_SWAP)`, quit, and reopen the new version (with the same `SWARM_*` environment) once the old process is gone. The next launch removes the previous version. Sessions keep running throughout. The download isn't quarantined, so Gatekeeper doesn't stop the new version. Without a signature, or when the app can't replace itself (not writable, or translocated), the dialog offers **Download** instead. Checked end to end with a signed local 0.1.2 feed: 0.1.1 updated, relaunched as 0.1.2 on the same daemon and cleaned up; unit tests cover the signature check (wrong version, wrong file, bad encoding).

### Design process
1. Clickable mockups of the main window, picker, connect sheet, first run and settings **before M2 coding**, reviewed against the principles above.
2. A UI checklist per pull request: light and dark mode, VoiceOver, keyboard-only use, Reduce Motion, screenshots attached.
3. Dogfood from M2 on: the team uses swarm-term as its daily terminal, and UI issues get a label and their own triage.

## 10. Security

- Local socket in `$XDG_RUNTIME_DIR/swarm/` (macOS: `$TMPDIR/swarm-$UID/`), dir `0700`, socket `0600`; verify peer uid via `SO_PEERCRED` / `getpeereid` and reject mismatches.
- No network listener by default. Remote access is only through ssh as the same user.
- The daemon calls out only if an iPad was registered (`swarmd push`, off by default): ids and a word such as `permission`, never names or output (IPAD.md §9).
- Ring buffers live in memory only; no scrollback on disk by default (secrets). Spill-to-disk is opt-in and encrypted with a key that never leaves the session's shim (see "Scrollback beyond 16 MB").
- Env passed to new sessions is filtered (don't forward GUI-specific vars like `SSH_AUTH_SOCK` of the laptop to a remote host unless asked).
- **Dependency audit (2026-11-01, before 0.1):** Dependabot alerts are on for both repos, and `cargo audit` was run on both lockfiles.
  - **swarm-term:** no vulnerabilities. One warning: `atomic-polyfill` is unmaintained (via postcard).
  - **App fork:** 29 vulnerabilities, down to 10 after semver updates, `plist` 1.10 (drops `quick-xml` 0.30) and `zip` 9 with deflate only. None of the 10 can be fixed without a new major version upstream:
    - Not built for macOS: `quick-xml` 0.37 (Windows notifications and Wayland), and `zip` 7 (an optional ML feature).
    - Build time only: `rkyv` 0.7, inside the `cynic` code generator.
    - Warp's cloud and telemetry code: `crypto-bigint` 0.5, a timing issue reached through `p256`. Also `zstd` 0.13 and `zstd-safe` 7, whose issues are in decompressing legacy or seekable frames; they're used by OpenTelemetry export and the local search index.
  - **Dependabot** reported no alerts for swarm-term. For swarm-app it reported 12, from `Cargo.lock` and from the dev-only GraphQL codegen's `yarn.lock`. Fixes:
    - `zip` 9.2.2, including the critical alert.
    - `aws-smithy-json` 0.62.7. The AWS crates stay on versions that build with Rust 1.92.
    - In the GraphQL codegen: `shell-quote`, `@graphql-tools/executor-legacy-ws`, `@graphql-tools/utils` 12 and `minimatch` 11. Checked by regenerating `api/schema.graphql` offline.
  - **Still open:** the `zip` 7 alerts, which come only from `candle-core` behind the `onnx_candle` feature, which isn't built.

## 11. Tech choices (Rust)

**Where the code lives.** This repo (`arturborycki/swarm-term`) has the daemon, shim, client, `swarmctl`, scripts and this design. The Warp fork is checked out in `app/` (ignored here) as its own repo: branch `swarm` on `arturborycki/swarm-app` (private), with `warpdotdev/warp` as `upstream`. The checkout started as a partial clone, so pushing its full history first needed `git backfill` and the LFS objects of older commits.

| Concern | Choice |
|---|---|
| async runtime | `tokio` |
| PTY | `rustix`/`nix` `forkpty` directly in the shim (or `portable-pty`) |
| VT parsing (boundaries) | `vte` |
| terminal model (snapshots) | `alacritty_terminal` |
| serialization | `serde` + `postcard`, explicit protocol version |
| IDs | `ulid` |
| paths | `directories` |
| logging | `tracing` + rolling file appender |
| ssh (later, optional) | `russh` |

Repo layout (cargo workspace, as built):
```
crates/
  swarm-proto/    protocol types, framing, shared runtime/state/log paths
  swarm-shim/     library: per-session PTY holder, ring buffer, boundary scan, replay
  swarmd/         the daemon binary `swarmd` and the shim binary `swarm-shim`
                  (a thin main over the swarm-shim library), plus e2e tests
  swarmctl/       CLI
  swarm-client/   async client library used by both swarmctl and the GUI
scripts/          interactive-check.exp: drives swarmctl with vim/htop in a real pty
app/              the Warp fork (M2; git subtree or separate repo pinned by commit)
```

## 12. Roadmap

| Milestone | Scope | Exit criteria |
|---|---|---|
| **M0 – spike** ✅ | shim + `swarmctl attach` with raw passthrough (dtach-equivalent) | Run vim/htop, detach, reattach from another terminal |
| **M1 – daemon** ✅ | `swarmd` registry, protocol v1, multi-client, read-only attach, latest-active sizing, ring buffer, boundary replay, `ResumeFrom`, daemon restart re-adopts shims, `at-login` service (launchd / systemd) | Kill `swarmd`, sessions survive and re-appear |
| **D – UI design** ✅ (in parallel with M0–M1) | Clickable mockups of main window, session states, picker, connect sheet, menus, menu bar extra, settings, first run (§9b) | Mockups reviewed and agreed before M2 starts |
| **M2 – GUI local** | Warp fork with `daemon_tty` `TerminalManager`, runtime manager selection, replay guard, idempotent bootstrap, startup restore, window⇒tab, close/detach semantics, first-run sheet, start-mode setting (`with-app` / `at-login` via `SMAppService`), host-grouped tab bar, session-state indicators, local session picker, menus and shortcuts, Settings window, menu bar extra | Quit app with 5 tabs, reopen, identical blocks restored; §9b performance budgets met; UI checklist passes |
| **M3 – remote** | `swarmd bridge`, ssh transport, provisioning for Linux and macOS hosts, per-host start mode, session picker dropdown, reconnect | Laptop sleep/wake against remote host resumes without visual reset |
| **M4 – polish** | alt-screen snapshots, tab drag-out, `smallest` size policy, notifications and Dock badge, Sparkle updates, signed/notarized DMG and Homebrew cask, optional "restore after reboot" (recreate sessions with the same name/cwd/tab order, without the processes) | — |

M0–M1 are independent of Warp and de-risk the hard part; M2 is where most of the unknowns are.

**Status (2026-10-31): M0–M4 built**, on `feat/warp-fork` (this repo) and `swarm` (arturborycki/swarm-app). What was checked for each milestone's exit criteria:

- **M2:**
  - **Restore:** quitting with 5+ tabs and reopening brings back the same sessions, blocks, names, groups and tab order. This was checked many times during development.
  - **Performance budgets** (release build, Apple Silicon; see the table below for numbers): all met. The 16 MB case is met for what Warp keeps per block: the last 50,000 rows plus the block's start.
  - **UI checklist:**
    - Light and dark mode: checked. Swarm's title bar, host colors, sidebar dots and Settings pages follow the theme.
    - Keyboard-only: the main flows have shortcuts (⌘T, ⌘O, ⌃⌘H, ⌃⌘S/⌘B, ⌘, and ⌘W), and the menus cover the rest.
    - Reduce Motion: Swarm adds no animations.
    - Increase Contrast and the system accent color: followed (see "Visual work against the mockups").
    - VoiceOver: Warp announces the focused view, actions and events (`warpui_core::accessibility`). Swarm adds: tab switches read the tab's name, position, host and state ("build, tab 2 of 5, This Mac, running cargo"); sessions that end with an error, lose their connection or reconnect are announced. Checked without turning VoiceOver on, by recording the app's announcements (`AXAnnouncementRequested`) with an accessibility observer. A session exiting with code 3 gave "Session ended: … on this Mac exited with code 3." Dropping the ssh link to `orb` first gave one announcement per tab; it now waits 0.6 s and says it once per host: "4 sessions on orb lost their connection; reconnecting", then "4 sessions on orb reconnected" about 5 s later. Tab-switch announcements only run when VoiceOver is on (Warp checks `isVoiceOverEnabled`), so they haven't been heard yet.
  - **Start mode:** uses a launchd agent written by `swarmd service install`, not `SMAppService`. `SMAppService` needs a signed app with an embedded login-item helper; revisit when signing is set up.
- **M3:** a dropped connection resumes from the last offset (`ResumeFrom`) with no replay or visual reset. This was checked by killing the ssh connection and making the remote daemon unreachable.
  - **Sleep/wake:** a link that died during sleep looks open until ssh notices (`ServerAliveInterval=10`, 3 misses). On wake and when the network comes back, the app pings each remote daemon; one that doesn't answer within 4 s is dropped (`Client::close`), so its tabs reconnect at once, and tabs already retrying skip the rest of their backoff. Checked by freezing the VM's `swarmd bridge` (SIGSTOP): ssh stayed up, the ping failed in 4 s, and a new connection took 70 ms. A real laptop sleep/wake hasn't been tested.
- **M4:**
  - **Alt-screen snapshots:** on a full attach, the shim's vt100 model redraws the app's screen.
  - **Tab drag-out:** local tabs can be dragged into their own window; remote tabs only reorder.
  - **`smallest` size policy:** `swarmctl meta <id> size_policy=smallest`.
  - **Notifications and Dock badge:** a session that exits with an error, or a connection that gives up, sends a notification and counts on the badge. The badge shows once notifications (badges) are allowed for Swarm in System Settings.
  - **Restore after reboot:** opt-in, from Settings → Daemon or `swarmd restore on`.
  - **DMG and Homebrew cask:** `scripts/make-dmg.sh` and `packaging/homebrew/swarm.rb`.
  - **Update check:** Swarm → Check for Updates… compares the app with the latest GitHub release (see Distribution).
  - **Universal app:** `scripts/bundle-app.sh --universal`.
  - **Still needed, and it needs you:**
    - Signing and notarization: this Mac has only an "Apple Development" certificate; a "Developer ID Application" certificate and a notarytool profile are needed.
    - Publishing releases: the repo is private, so the update check finds nothing yet.
    - Sparkle's automatic install: it needs an EdDSA key, which should be yours, and a hosted appcast.
    - Hearing the tab-switch announcements with VoiceOver on.
    - A real laptop sleep/wake test against a remote host.
    - Running the x86_64 build on an Intel Mac or with Rosetta.

**Earlier status (2026-10-30):** M0, M1 and D are done on branch `feat/daemon-core`. M0–M1 are covered by end-to-end tests against real daemons, shims and shells (`crates/swarmd/tests/e2e.rs`) and by `scripts/interactive-check.exp` (vim and htop in a real pty, across a daemon restart). Verified on macOS (arm64) and Linux (Ubuntu, arm64, via OrbStack), including the `ssh host swarmd bridge` path. Next: M2, starting with an unchanged build of the Warp fork and the shell-integration spike (§13, risk 2).

## 13. Risks

1. **Codebase size and upstream churn.** Warp is about 1.8M lines and moves fast, so rebasing the fork will be ongoing work. Keep the diff concentrated in `daemon_tty`, the runtime selection in `pane_group`, the replay guard and feature flags. Rebase on a fixed schedule rather than tracking `main` continuously.
2. **Warp's shell-integration assumptions beyond bootstrap.** Some per-session state (history, completions, session id) is fetched or set through the PTY when a shell starts (§8a). Each piece must either be stored in the shim or re-derivable after reattach. This is the first task of M2.
3. **Replay must never write to the PTY.** This covers terminal queries (DA, cursor position reports) and Warp's `InitShell` hook alike. For replayed bytes the client must neither answer queries nor run hooks; it does so only for live bytes. Replay frames are marked, and `daemon_tty` gates everything the model would send back to the PTY.
4. Ring buffer memory with many sessions: cap global memory, evict from idle sessions first. **Built (2026-10-31):** `swarmd` checks every 10 s whether all sessions' scrollback together is over the cap, 512 MB by default (`SWARM_SCROLLBACK_TOTAL`, in bytes). If it is, the idlest sessions keep only their last 1 MB until the total is under 90% of the cap: exited sessions first, then detached ones, then the least recently active. The shim frees that memory, and a later replay starts within what's left. Tested end to end with a 6 MB cap: of two 4 MB sessions, the older one was trimmed to 1 MB and still replays; the newer one kept its scrollback. That test also found that a session's last activity could stay unpublished (updates are sent at most once a second), which left sizes and "last active" times stale. A one-second tick now sends it.
5. **Sockets disappearing under running sessions.** On Linux without lingering, systemd deletes `/run/user/<uid>` when the user's last login ends; the daemon and shims keep running, but their sockets and the daemon's lock go with the folder, so the next connection used to start a second, empty daemon (and, with restore on, a copy of every session). **Fixed (2026-11-08):**
   - The daemon and every shim check their socket every 3 s. While the folder can't be made (logged out: `/run/user/<uid>` is gone and only root can create it) they wait, saying so once in their log. Once it can, they make only the `swarm` folder again, never the folders above it, and bind their socket. A daemon whose lock or socket path a newer daemon took (a client started one at login) exits and leaves the sessions to it.
   - The daemon looks for shim sockets it doesn't know every 3 s and adopts them, and waits up to 3.5 s for a known session's socket to come back before failing a request. It only removes its socket at exit if the socket is still its own.
   - At start, a session from the snapshot counts as lost (restore) only if its shell is gone in this boot (`sessions.boot` records the boot) and its shim has no socket. Spilled output is cleaned up only after a 10 s grace and a second look, so sessions adopted late keep it, and they get the shim update and spill setting too.
   - A removed session's shim deletes its socket before answering, so the daemon can't adopt it again. A rebind and an in-place update can't overlap, and a replaced listener is closed.
   - Lingering itself can be turned on per host in Settings → Hosts. Where only an administrator may change it, the switch shows loginctl's "Access denied" with the `sudo` command, and the page says so up front.
   - Checked with real ssh logins on the Ubuntu VM (2026-11-09): with the daemon started over ssh and no lingering, systemd keeps the closing login's processes and `/run/user/<uid>`, and both sessions were intact at the next login. With the at-login service and no lingering, logout stops `user@<uid>.service`, which ends the daemon and every session and removes the folder; with restore on, the next login recreated each session once (same name, folder and command) and a further login made no copies. With lingering on, the same sessions kept running through the logout.
   - End-to-end tests remove the runtime folder under a running session, start a second daemon in between, and go through a logout during which the folder can't be made, with restore and spill on (no duplicates, the spill kept, one daemon left).
6. **Things that used to hang or crash a session (fixed 2026-11-08):**
   - `vt100` 0.15.2 panics on some ordinary output, more often after resizes (found by fuzzing: `screen.rs:867` and `:934`, a wide character in a one-column terminal). It ran under the session's lock, so a panic poisoned it and the session went deaf for good. The screen model is now called inside `catch_unwind` and started over when it fails (`swarm-shim/src/screen.rs`), the PTY reader survives any panic while handling output, and locks recover from poisoning.
   - Requests from the daemon to shims had no time limit, and the daemon adopted shims one at a time before accepting connections, so one stopped shim made the whole host unreachable. Every request now has a 5 s limit (20 s for `Remove` and `Upgrade`, which waits for the new program's first start), adoption runs in parallel, and a shim that didn't answer is tried again later.
   - Task handles of finished requests piled up for the life of a connection (the app lists sessions every 5 s); they're dropped as they finish. A client that never says hello is dropped after 30 s. A subscriber that falls behind gets every session's current state again.
   - Input for a program that has stopped reading (in raw mode the terminal stops taking it) was queued without limit; past 16 MiB it's dropped, with a log line.
   - A shim got its `CreateOpts` (command, folder, environment, name, UI metadata) on its command line, readable by other users with `ps`. It now reads them from a pipe (`--opts-stdin`).
   - Host names reach `ssh` and `scp` only after `--` and a check (`swarm_client::check_ssh_host`), so a host can't be read as an option such as `-oProxyCommand`.
7. **From a deep review (fixed 2026-11-09):**
   - **Output could hide sessions.** A title or folder set by output (OSC 0/2/7) was kept whole, and a session's info goes out in one frame, so a 17 MB title (`cat` of an untrusted file) dropped the session from every list, and a few 6 MB ones broke listing altogether. The scanner's vte now buffers OSC data in a fixed 4 KiB (no `std` feature), titles and folders are cut at 2 KiB, names at 256 bytes and UI metadata at 128 keys of 4 KiB. A reply too big to send fails that request instead of the connection.
   - **Another user could pose as the daemon** where the runtime folder is `/tmp/swarm-<uid>` (Linux without `XDG_RUNTIME_DIR`): clients connected to whatever listened there. Now the folder is made `0700` atomically, symlinks are refused, and every client (`swarm-client`, `swarmd start/stop/status/bridge`) checks the folder (`lstat`: owner, mode, not a symlink) and the listening process's uid before saying hello.
   - **A stream could wedge for good** when a client sent a lot without reading output: the relay waited to write input to the shim while the shim waited to write output to the relay. Output now goes through its own task on both sides, so input is always read. Reproduced end to end (wedged before, done in 7 s now).
   - **Keystrokes typed during an in-place update could be lost.** The daemon holds new input in the relays while the shim switches programs and sends it to the new one; pending input is counted under the session lock.
   - **Socket upkeep:** deleting only the daemon's socket no longer makes it exit (it tried to take its own lock again). Rescans never delete sockets (on macOS a stopped shim's full accept queue looks like nobody listening), and a shim that doesn't answer is retried less and less often (3 s up to 60 s). Shims adopted late get this build's shim program and the spill setting.
   - **Mixed builds:** the daemon asks its `swarm-shim` program for its build (`--build-id`). An older program gets session options on its command line as before, and sessions are never moved to it. Updates compare shims with that program's build, not the daemon's.
   - **Exit status and signals:** the shim waits for the shell without reaping it (`waitid` with `WNOWAIT`) and reaps under a lock the in-place update also takes, so an exit during an update keeps its status, and signals stop once the pid could belong to someone else.
   - **Secrets at rest:** the state handed to a new shim program (scrollback, spill key) goes through anonymous memory (`memfd` on Linux, unlinked POSIX shared memory on macOS), not a file. The session snapshot, logs and the app's hosts file are `0600` in `0700` folders. (A downgrade to a shim from before this change can't read macOS shared memory and keeps the session without its scrollback.)
   - **Smaller ones:** the restore snapshot keeps sessions not adopted yet for a minute; macOS's boot id is `kern.bootsessionuuid`; a shim that doesn't start within 20 s is reaped; `swarmd start/status/stop` give up on a daemon that doesn't answer; spilled output waiting for a slow disk is capped; a client's per-stream queue is bounded (a slow consumer resumes with `Lagged`); one event subscription per connection; resuming a stream after an update gets 20 s.

## 14. Open questions (need decisions)

None at the moment.

Decided:
- **Full Warp fork for the GUI, released under AGPL v3** (§8a). Building our own client on only the MIT crates (`warpui`) would mean rewriting the terminal model, blocks and input editor, which are the reason for choosing Warp. The fork is integrated through a new `daemon_tty` `TerminalManager`.
- **Daemon-side crates (`swarm-proto`, `swarm-shim`, `swarmd`, `swarmctl`, `swarm-client`) are separate programs talking over a socket protocol.** They don't depend on or copy Warp code, so they can use a permissive license (MIT/Apache-2.0). For the shim's terminal model use upstream `alacritty_terminal` / `vte` (Apache/MIT), not Warp's AGPL-licensed fork. `swarm-client` must stay permissive as well, since the AGPL app links it, which is allowed.
- Remote (and local) daemon hosts in v1: Linux and macOS (§9a).
- Daemon start mode is a per-host setting: `with-app` (default) or `at-login`; chosen on first run for the local machine and on first connect for each remote host (§3, §3a, §9).
- Tab close = **detach**; terminating is explicit (§8, item 6).
- Follows from that: on launch, only sessions whose tabs were open at quit are re-attached; detached ones wait in the picker (§8, item 5).
