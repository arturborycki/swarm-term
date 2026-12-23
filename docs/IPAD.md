# Swarm for iPad — Design

Status: working app in `ios/` (2026-12-17), not released. Section 11 says what was checked and what wasn't. How the Mac app's features map to the iPad: [IPAD-FEATURES.md](IPAD-FEATURES.md).

## 1. Goal

Open the sessions that run on your servers from an iPad: see which ones wait for you, attach, type, and leave. The sessions live in `swarmd` on the host, so the app can be suspended, killed or moved to another network without anything being lost. The app only has to attach again.

Not a goal: local sessions (iOS has no shells or child processes), a general SSH client, or a port of the Mac app's blocks and input editor.

## 2. Architecture

```
┌──────────────── iPad ─────────────────┐          ┌───────── host ─────────┐
│ SwiftUI: hosts, sessions, terminal    │          │                        │
│   SwiftTerm view   DeviceKey          │          │ sshd                   │
│        │            (Secure Enclave)  │          │  └─ swarmd bridge      │
│ ─ ─ ─ UniFFI ─ ─ ─ ─ ─│─ ─ ─ ─ ─ ─ ─ ─│          │       │ unix socket    │
│ swarm-mobile (Rust)   │ signs         │   SSH    │     swarmd             │
│   swarm-client ── russh ──────────────┼──────────┼──▶    └─ swarm-shim …  │
└───────────────────────────────────────┘          └────────────────────────┘
```

It's a native app with the existing Rust client inside, not a port of the Mac app: that one's rendering and input are built for the desktop, and its license doesn't fit the App Store (section 8).

| Part | Where | Reused? |
|---|---|---|
| Protocol, framing | `crates/swarm-proto` | as is |
| Requests, events, attachments, lag handling, replay filter | `crates/swarm-client` | as is: `Client::handshake` takes any byte stream, so it runs over an SSH channel |
| SSH, key format, Swift interface | `ios/rust` (`swarm-mobile`) | new |
| Connection life cycle, screens | `ios/Swarm` | new |
| Terminal emulation and drawing | SwiftTerm | library |

No change to the daemon or the protocol was needed. `ios/rust` is a Cargo workspace of its own, like `app/`: the SSH and bindings crates (about 160 with theirs) stay out of the daemon's lock file, its build ID and its Linux builds. The cost is that `cargo test --workspace` at the root doesn't cover it.

### The Swift interface

`connect(target, key, signer, listener)` gives a `Connection`; its `attach` gives a `Terminal` (`input`, `resize`, `detach`). The rest of a connection is in three files: sessions and attachments (`lib.rs`), agents and their work (`agents.rs`), and files, ports, search and the host itself (`host.rs`). Swift implements three callbacks: the signer, a connection listener and a terminal listener.

- `input` and `resize` return at once and keep their order.
- Each attachment has its own thread, which waits for the terminal to parse each chunk. A long replay neither blocks the app nor fills memory; if the app is too slow, the client's `Lagged` handling attaches again where it stopped.
- Every chunk of output carries the offset where it ends. The app records it together with showing the chunk, so resuming neither skips nor repeats output.

## 3. Libraries compared

### Terminal view

| Library | License | For | Against |
|---|---|---|---|
| **SwiftTerm** (chosen) | MIT | Source Swift package with a UIKit view: touch selection, hardware keys, a key row, IME, accessibility, optional Metal. Takes bytes from anywhere and parses on the caller's thread. Active | 1.99 is the preview of 2.0, so the API may still move; pinned to 1.99.6 |
| libghostty | MIT | Fast, very complete emulation | The embedding API for views isn't declared stable. For iOS there is a third-party Swift package with prebuilt binaries: a supply-chain risk for an app that holds keys |
| xterm.js in a web view | MIT | Widely used, complete | A web view between every key and the screen; keyboard, selection and accessibility have to be rebuilt; more memory |
| `alacritty_terminal` + own view | Apache-2.0 | Same language as the client | Emulation only: drawing, selection, IME, keys and accessibility are ours to write |

libghostty is the one to look at again once its view API is stable. The view sits behind one class (`SessionTerminalView`), so it can be replaced.

SwiftTerm's package runs a small build plugin that writes its version into a source file. Xcode asks once to trust it.

### SSH

| Library | License | Notes |
|---|---|---|
| **russh** (chosen) | Apache-2.0 | Rust, async: its channel plugs straight into `swarm-client`. Custom signers, so the key can stay in the Secure Enclave. Post-quantum key exchange (ML-KEM with X25519) |
| SwiftNIO SSH | Apache-2.0 | From Apple, supports Secure Enclave keys, but Swift: every byte would cross the language border twice |
| Citadel | MIT | A friendlier layer over SwiftNIO SSH; same objection |
| libssh2 | BSD-3-Clause | C, blocking style, needs a C crypto library built for iOS |

The build leaves out SHA-1, CBC and compression. Bindings are made by UniFFI (MPL-2.0, see section 8).

## 4. Security

**The device key.** One P-256 key per iPad, made in the Secure Enclave. It signs there and can't be exported or backed up. The Keychain holds only the blob that this Secure Enclave can use, readable while the iPad is unlocked and never synced (`WhenUnlockedThisDeviceOnly`). The Rust side gets the public key and a signer, never the private key. The Secure Enclave only does P-256, so the key is `ecdsa-sha2-nistp256`; a host that allows only Ed25519 user keys needs that changed.

- Without a Secure Enclave the key is an ordinary one in the Keychain, and the app says so.
- If reading the Keychain fails, the app reports it and doesn't make a new key.
- A new iPad means a new key. For a lost one, remove its line from `authorized_keys`; the line ends with the device's name.
- Sessions are only ever opened with the key, and there is no agent forwarding. A password is used for one thing: putting the key on a host (below).
- The app can be locked (off by default): it then opens with Face ID, Touch ID or the passcode. The lock is a window above everything, sheets included, and takes the keyboard from the sessions below. It guards the screen, not the key. *Later:* asking for each connection (`.userPresence`); the signer already runs where it may wait.

**Getting the key onto a host.** An iPad has no shell to copy the key with, so a host that refuses the key gets a *Set up this host* screen:
- If the host takes passwords, the user types theirs once. The app logs in with it, adds the key's line to `~/.ssh/authorized_keys` (once, leaving the rest of the file as it is), and connects with the key. Both of SSH's ways to ask are handled: `password`, and `keyboard-interactive` with one hidden question. A host that asks for more, such as a code, is told apart and not supported.
- The password goes only to a host whose key the user trusted. It isn't stored, logged or tried again by itself. It stays in memory until Swift and Rust free it, which neither promises to do by overwriting.
- If the host takes only keys, the screen says so and offers the line to copy or share, to be added from a computer that can log in.
- A host where `authorized_keys` was written and the key is still refused gets its own explanation (another key file, key kinds not allowed, permissions).

**Installing `swarmd`.** If the login works and `swarmd` is missing, the app offers to install it, and asks first. The Linux host downloads the release from GitHub itself; the app knows the SHA-256 of both archives, and nothing is installed unless it matches. It goes to `~/.local/share/swarm/bin`, for that user only. The version and hashes are in `ios/rust/src/ssh.rs` and have to be raised with each release. The app's own version and build number are the project's `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION`, for the app and both extensions; each upload needs a new build number. On a Mac, `swarmd` is found in Homebrew's folders and inside `Swarm.app`.

A narrower key line also works (tested), and is right for a host that should offer sessions only:

```
restrict,command="exec $HOME/.local/share/swarm/bin/swarmd bridge" ecdsa-sha2-nistp256 AAAA… Swarm on iPad
```

The key then can't forward ports or run other commands, so the app's changes, uploads, browser and host page don't work there. It isn't a sandbox: through `swarmd`, it can still open a shell as that user.

**Host keys.** Nothing is trusted silently.
- First connection: the app stops before logging in and shows the key's SHA-256 fingerprint. *Trust This Host* stores that exact key.
- Later, only that key is accepted, and the app asks for its kind only, so a host with several keys always shows the trusted one.
- A different key is refused with no "continue anyway". The way out is *Forget Host Key* in the host's settings. Changing a host's address or port forgets its key too.
- Host certificates aren't supported; a host that has one also has a plain key.

**Output is untrusted.**
- What the terminal answers to *replayed* output is dropped, since the program already had its answer and a second one would arrive as typing. SwiftTerm parses synchronously, so the app knows exactly which answers belong to a replay, and needs no time window as `swarmctl attach` does.
- The shim answers program status queries (OSC 7501), so SwiftTerm's own answers to those are dropped always.
- A link opens only after the app showed its whole address; `localhost` opens in the browser pane. A program that wants to put text on the clipboard (OSC 52) has to wait for the user's yes, and none can read it. History neither asks nor rings again.
- Names and messages from sessions are cleaned of control characters by `swarm-client`. In changes and in an agent's prompt, control characters and those that reorder or hide text are drawn as visible signs.

**Commands on the host.** Besides `swarmd bridge`, the app runs its own scripts there (`ios/rust/src/*.sh`) over the same connection. They are fixed text; folders, branches, names and tasks go to them as arguments.
- Photos are drawn anew before they are sent, so they carry no place or camera details. Files get names of the host's choosing in `~/.cache/swarm/paste`, readable by that user only, and go after a week.
- The browser pane's port is open on the iPad's loopback address while the pane is. Other apps on the iPad could reach it then. It takes the host's own port number if it's free, because pages often name their port. Pages keep nothing: no cookies or caches outlast the pane, and a link to anywhere else asks first.

**App switcher.** iOS keeps a picture of the app's last screen, so sessions are covered when the app leaves the foreground.

## 5. Background and reconnecting

iOS suspends an app soon after it leaves the screen; with `beginBackgroundTask` it gets about 30 seconds. A suspended app runs no code, and its sockets may be taken away. No background mode fits a terminal, and using one meant for audio or location to stay alive would be grounds for rejection. So the app doesn't try:

| Moment | What happens |
|---|---|
| Leaves the screen | Keeps the connection for 15 seconds, for quick switches |
| Still away | Detaches and closes the connection itself, so the host knows at once and shows no ghost client |
| Back within 15 seconds | Checks that the host still answers (3 seconds at most) |
| Back later | Connects, then attaches each open terminal with `ResumeFrom(last offset shown)`: only the missed output is sent |
| That output left the 16 MB buffer | The daemon replays from the oldest safe point; the app resets the terminal first |
| Link lost while on screen | Noticed at once if the connection closes, within about 15 seconds if it goes silent; reconnects, with pauses growing from 1 to 30 seconds while the host can't be reached |
| Key refused, no `swarmd` | Stops and offers to set the host up |
| Host key wrong | Stops and explains. Trying again wouldn't help |

Two things to respect:
- **Servers punish failed connections.** OpenSSH 9.8 and later shut an address out for 15 seconds or more after a few connections that don't log in. The first look at a host key is such a connection. The app makes one, then waits for the user, and never retries refused logins by itself.
- **App killed by iOS.** The terminal's contents are gone, so a fresh launch replays in full. *First release:* reopen the last host and session.

### Window size
The session takes the size of the client that typed last (`docs/DESIGN.md` §7). Attaching from the iPad resizes it, and typing on the Mac takes the size back. Size changes are sent after 80 ms without another, because the keyboard sliding in and window resizing pass through many sizes.

## 6. Screens

- **The list.** Agents first, with how many wait; then every host with its sessions, in the groups the Mac app shows too. A host that needs something (a key to trust, a password, `swarmd`) says so in its place. Within a group: waiting first, then the newest. Not by activity: rows would change places under the finger. Marks use a shape and a color.
- **Agents.** A card for each, on every host. See below.
- **Terminals.** One to four side by side or stacked, from any hosts. Dragging a session from the list onto an edge opens it there. A capsule says when one is reconnecting or has ended; old output stays readable meanwhile. The layout returns when the app is opened again.
- **Beside them,** one of: the changes in the session's folder, or a browser for the host's servers.
- **Go to Anything.** One field for sessions, hosts, servers and actions, and for text in every session's output.
- **A host's page.** Versions, what listens, starting at login, returning after a reboot, agents' hooks, restarting and updating `swarmd`.

On a wide screen the list stays open; with less room it makes way for a terminal. A narrow window shows one column and one terminal. Hosts are typed in, since `~/.ssh/config` isn't reachable on iOS. Later: a QR code shown by the Mac app or `swarmctl` with address, user and host key, which also removes the fingerprint question.

Fingerprints and keys are shown without hyphenation: iOS otherwise adds hyphens where it breaks a long word, and they look like part of the key.

**Several hosts.** Every host marked "Keep connected" (the default) is connected while the app is open, each with its own state, so one that can't be reached never holds up the rest.

### Agents: approve and reply

A card has the agent's state, what it was asked to do, the end of its screen as it is now (`Request::Screen`), and what it changed.

- **Approve** types the agent's approving key with `Request::Write`, without attaching or resizing. The card shows the prompt itself. Just before sending, the app checks that the session is still blocked with the same record and shows the same screen; otherwise it refuses and shows what's there now. A late tap can't approve something else.
- **Reply** types text, as a paste when it has several lines, then Return. Other questions get 1, 2, 3, arrows and Return, for menus.
- **Which keys approve** is a table here too (`agents.rs`: Return for Claude Code and OpenCode, `y` for Codex). It has to match the one in `swarmctl`. Other agents, also those added with `swarm.agent.define`, get no Approve button. Pi asks only through its extensions, each in its own way, so it has none either.
- No "approve all", and no approval from a notification without showing the prompt.

### Agents: start, review, merge

- **Starting** asks for host, repository, agent and task. On a host whose `swarmctl` has Lua, it runs `swarmctl agent`, so the user's own settings for worktrees count. Elsewhere, as on Linux, the app's script makes the worktree and branch in the same way and with the same names.
- **Changes** are everything since the base: commits, what isn't committed, and new files.
- **Merge** follows the rules of `swarm.agent.merge`: refused while the agent works, with uncommitted files, when the repository is on another branch, or with a conflict, which leaves everything as it was. One rule more: the app names the commit the user reviewed, and refuses if there are newer ones. An agent with a check (`agent.check`) is merged by the host's own `swarmctl`, which has the check's result. Nothing is pushed.
- **Discard** asks, then deletes the session, worktree and branch.

### Windows

`AppModel` is what all windows share: hosts, connections, settings, the lock. `WindowModel` is one window: its panes, its sheets and its questions. A question from a session shows in the window that has it, and every window has its own cover.

A session has one terminal, with one attachment, so two windows can't fight over its size. It belongs to the window where it was opened last; another one that has it among its panes says so and offers to take it. iPadOS gives a window back with its identity, and the panes come from a file of that name. The first window after the app was closed continues with the panes used last.

### Layouts and actions

Both run the host's own `swarmctl`, with names and arguments passed as arguments, never as part of a command. `swarmctl up` starts a layout, and the sessions' metadata says which pane goes where. An action runs as the command of a new session, so its questions appear in a terminal, and it goes on when the iPad leaves. When it has ended and its sheet is closed, that session is removed.

## 7. Keyboard

**On-screen.** SwiftTerm's row above the keyboard has Esc, Ctrl, Tab, arrows and common symbols. Later: our own row, configurable, with Alt. The keyboard stays away when changes or a browser open beside the terminal.

**Writing a message.** A box under the terminal takes several lines with autocorrection or dictation, and photos, and sends them at once.

**Hardware.** Letters, Ctrl, Option as Meta, arrows and function keys go to the session. App shortcuts use Cmd only, which terminals don't use; holding Cmd lists them. Among them: Cmd+N new session, Shift+Cmd+N new agent, Cmd+P Go to Anything, Cmd+1…9 sessions, Cmd+D and Shift+Cmd+D split, Cmd+[ and Cmd+] panes, Shift+Cmd+W close the pane (detach; Cmd+W is iPadOS's, for the window), Option+Cmd+N new window, Shift+Cmd+H letters on links, paths and commits, Shift+Cmd+R layouts and actions, Cmd+F find, Cmd+E write a message, Shift+Cmd+G changes, Cmd+arrows from prompt to prompt, Cmd+plus/minus text size. iOS keeps some combinations for itself, such as Cmd+Tab, Cmd+Space and Cmd+H.

**Pointer and touch.** Scrolling moves through the scrollback; programs that ask for the mouse get it. Long press selects.

## 8. Licensing and the App Store

- **No code from `app/`.** It's AGPL-3.0 with other people's copyright. The App Store's terms add restrictions the AGPL doesn't allow, and we can't grant an exception for code that isn't ours. Nothing in `ios/` was copied from it.
- **Our crates** are MIT or Apache-2.0: fine. The app can have any license; it's under the repo's for now.
- **Dependencies:** SwiftTerm is MIT. The Rust tree is MIT, Apache-2.0, BSD, ISC and Unicode, plus UniFFI under MPL-2.0. The MPL covers only UniFFI's own files: the app must say where their source is and publish changes to them (there are none). `ios/scripts/licenses.py` collects the notices for the app's license screen.
- **Encryption.** The app contains its own standard cryptography, so it isn't exempt: `ITSAppUsesNonExemptEncryption` is yes. For the US that normally means self-classification as mass-market software with a yearly report; distributing in France needs a French declaration, or France can be left out. This has to be confirmed before submitting; it isn't legal advice.
- **Review.** Reviewers need a host to connect to: a throwaway server with a demo account whose key setup works from their device. The app runs no downloaded code on the device, so rule 2.5.2 isn't a concern.
- **Privacy policy.** `ios/Privacy.txt` says what the app keeps and sends. The app shows it in its settings, and the website at `swarm-term.com/privacy/ipad/`, the address for App Store Connect. `ios/Shared/PrivacyInfo.xcprivacy` declares the system features that Apple wants a reason for, and that nothing is collected; it's in the app and both extensions. All of these, and the privacy answers in App Store Connect, have to change together with the app.
- **Local network.** iOS asks the user before connecting to hosts on the same network; the reason text is in `Info.plist`.
- **Account.** The Simulator needs none. A free Apple ID can install on one's own iPad for a week at a time, after taking push (`aps-environment`) out of `Swarm.entitlements`. TestFlight, push notifications and the App Store need the paid developer program.

## 9. Changes that would help in the daemon

None is needed for the prototype. New requests go at the end of the enums, and older daemons close the connection on them, so the app must check the version first.

1. **A shorter replay.** `AttachMode::Full` can send 16 MB, which is slow and costly over a mobile network. `ResumeFrom(end - n)` starts anywhere, perhaps inside an escape sequence. A mode "at most n bytes, from a safe point, with the screen snapshot" would fix that.
2. **Approving keys, and starting and merging agents,** in one place (section 6). They are Lua in `swarmctl`, which the Linux builds leave out, so the app has its own copy of the rules. `swarmctl agents … --json` in plain Rust would serve both, and Linux users without a Mac.

### Notifications (built 2026-12-17)

A suspended app can't be told anything, except through Apple's push service, which takes messages only from the app's maker. So there is a relay with the maker's key between a host and the iPad:

```
 iPad ── push token ──▶ relay ── ticket ──▶ iPad ── over SSH ──▶ swarmd (push.json)
 swarmd ── ticket, ids, "permission" ──▶ relay ──▶ Apple ──▶ iPad, which adds the names
```

- **The relay** (`ios/relay`) keeps nothing. A *ticket* is the push token, encrypted with a key only the relay has, with an end date. Hosts hold tickets, never tokens, and a ticket is good for one purpose.
- **It can't tell much:** a message has the host's and session's ids, which mean something only on that iPad, and one word (`permission`, `question`, `auth`, `waiting`, `done`, `failed`). No names, folders, prompts or output. It does see each host's address, as any server does, and when something happens. The texts are the relay's own, so a host can't make it say something else.
- **The host's side** is `swarmd push` (`add`, `ls`, `rm`, `test`), opt-in per iPad, over the iPad's own SSH connection. The daemon waits ten seconds before it tells, since the user may be right there; what was answered or seen by then isn't sent. It posts with the host's `curl`, so it needs no TLS of its own. A ticket that stopped working is forgotten.
- **On the iPad,** a notification extension looks up the names in a file it shares with the app and the widget (`Shared/Board.swift`). With the app's lock on, that file has no names, and neither have notifications.
- **A Live Activity** per host shows how many agents wait, work and are done. Its ticket lasts twelve hours, like the activity itself.
- **Nothing is approved from a notification.** It leads to the card with the prompt.

**Without a relay** the app notifies while it's connected, and iPadOS wakes it now and then (`BGAppRefreshTask`) to look. That may take a long time, and works only while the iPad is unlocked, because the device key can't be used when it's locked. Weakening that for a late notification isn't worth it.

A host needs a `swarmd` with `push`, newer than 0.2.0; with an older one its page says so, and the app falls back to looking itself.

## 10. Phases

| Phase | Contains | Leaves out |
|---|---|---|
| **0. Prototype** (built) | Device key, host key checks, hosts, session list with status, new session, attach, type, resize, resume after suspension and lost links | |
| **The Mac app's features** (built) | Phases 1 to 3 of IPAD-FEATURES.md; lock, privacy cover, themes, shortcuts, license screen, icon | |
| **Notifications** (built, the relay not run yet) | Relay, `swarmd push`, notifications, widget, Live Activity | |
| **1. TestFlight** | Trying it on a real iPad with a hardware keyboard; VoiceOver pass; our own key row; the relay on a server; more tests of the Swift side | |
| **2. App Store** | Shorter replay; hosts by QR code; jump hosts; iPhone layout; demo host and export paperwork | Local sessions: not possible on iPadOS |

## 11. What was checked

```bash
ios/scripts/build-rust.sh          # the Rust library and its Swift bindings, into ios/build
open ios/Swarm.xcodeproj           # Xcode asks once to trust SwiftTerm's build plugin
ios/scripts/test-host.sh start     # an isolated sshd and swarmd in the OrbStack machine
```

In the app: copy the key, pass it to `test-host.sh authorize '<line>'`, add the host, compare the fingerprint with the one `start` printed.

**Checked on 2026-12-16** against the OrbStack machine (OpenSSH 10.2, swarmd 0.1.19), with its own runtime and state folders:

- In the iPhone 17 Simulator (iOS 27.0): the key made through the Secure Enclave API; the fingerprint question; the list with a waiting agent; attaching with replay; typing; rotation resizing the session (46×24 to 86×6 and back); letting go 15 seconds after leaving, and resuming with the output printed meanwhile; `htop` drawn on a fresh attach; a killed SSH connection replaced within seconds; no stray input from replayed queries.
- In the iPad Pro 11-inch Simulator (iOS 27.2), portrait and landscape: adding a host; one, two and three columns, with the terminal resized to match each time (96×45 in portrait, 140×18 in landscape with the keyboard, confirmed by the host); `htop` redrawn at each size; letting go in the background and resuming.
- In the same iPad Simulator, against `cargo run --example password-host` (an SSH server on this Mac with a made-up password and an empty home folder): a host that doesn't know the key; the password; the key added; `swarmd` missing, the install refused with a reason on a Mac; then a session on macOS's `swarmd`.
- `cargo test` in `ios/rust` covers the password setup without a screen: both ways to ask, a wrong password, a host that wants more or takes only keys, a host that isn't trusted. The install script was run in the OrbStack machine with a home folder of its own and local archives, with a right and a wrong hash.
- `cargo test -- --ignored` covers the rest of the path without a screen, plus an unknown key, a changed host key and a host key of another kind.

The features of IPAD-FEATURES.md, phases 1 and 2, in the iPad Pro 11-inch Simulator with two hosts at once: the OrbStack machine, and this Mac's `swarmd` 0.2.0 behind the test SSH server, with a stand-in for a coding agent.
- An agent started from the form, its prompt on the card, approved, its changes reviewed, asked to commit, merged; the host's repository had the commit, and the worktree and branch were gone. Another one discarded.
- Two hosts' terminals side by side, the divider, dragging a session to an edge, typing in both, the layout after a restart, both hosts let go after 15 seconds and resumed with the missed output.
- A server's page in the browser pane; search in output and by name; peek; the host page and restarting `swarmd` with a session that went on; a photo sent to Linux, without its place; OSC 52 asking, and not asking again on replay; copying a command's output; light and dark themes; the lock with the Simulator's Face ID.
- `cargo test --test work` in `ios/rust` runs the same without a screen, against this repository's `swarmd`, with and without Lua on the host: starting, every reason to refuse a merge, conflicts, discarding, approving only what was seen, uploads, ports, search and the host page. `scripts/test-swift.sh` tests the panes.

Phase 3, on 2026-12-17, in the same iPad Simulator against this Mac's `swarmd` 0.2.0 behind the test SSH server:
- A layout of two tabs, its first one opened as three panes. A second window for one session, made smaller; the terminal taken from one window to the other, typing following it; both windows back after a restart; the lock over a window.
- Letters on links, paths and commits in wide, narrow and split panes; a link to the host's server opening beside the terminal, another one asking first.
- An action with arguments, asking its question, and removed when done. An output exported as a page to the share sheet. The session shortcut run from the Shortcuts app.
- `cargo test --test work` covers layouts, export and actions without a screen, and `scripts/test-swift.sh` what counts as a link, path or commit. `swarmctl up` and `dump` were also run in the OrbStack machine.

Phase 4, on 2026-12-17, in the same place, with `ios/relay`'s Simulator example in Apple's place and stand-in agents:
- Turning notifications on; the token traded for a ticket and put on the host; an agent that asks, and ten seconds later the notification and the Live Activity's numbers at the relay; a banner over another page of the app, and none over the agent's own; the tap leading to the cards; the host page's test.
- The Live Activity on the Lock Screen. The widget in its previews and on the Home Screen, changing when an agent was answered; a tap on a row opening the session. Without a relay, the app's own notification, with names.
- `swarmd push` from end to end in `crates/swarmd/tests/e2e.rs`, on macOS and Linux; the relay against a server that speaks Apple's HTTP/2 (`cargo test` in `ios/relay`); the app's side in `tests/work.rs`; names and links in `scripts/test-swift.sh`. Xcode builds both extensions.

Building with `Swarm.xcodeproj`, on 2026-12-17 with Xcode 27.3 and SwiftTerm's build plugin trusted: the app with both extensions, for the Simulator and as a release for a real iPad, the latter unsigned.

For 1.1, on 2026-12-22: `cargo test --test work` also starts stand-ins for OpenCode and Pi on a task and approves OpenCode's prompt. `tests/host.rs` ran against the OrbStack machine, by its port on localhost. In the iPad Pro 11-inch Simulator, with stand-ins on a test host: the host's page lists OpenCode and Pi, both start on a task, OpenCode's card has Approve and it goes on, and Pi's has the keys to answer with.

**Not checked yet:**
- Apple's push service itself, for which there's no key yet: real delivery, the notification extension running (the Simulator doesn't run it), and Live Activities updated by push.
- Looking in the background without a relay; the Simulator has no background refresh. The widget on the Lock Screen.
- Choosing hints by their letters, which takes a hardware keyboard. Tapping them works.
- Starting an agent or a layout, and listing who waits, from Shortcuts; Siri.
- Starting, reviewing and merging on a real Linux host. The test machine has no git, so there the scripts were only checked for syntax with its `sh`; they ran on macOS.
- A real coding agent. The stand-in reports its state as the real ones' hooks do.
- Updating `swarmd` from the host page with GitHub's real release. The install script was run with it in the OrbStack machine, for 0.2.1.
- Setup against OpenSSH's own password login; the test server is russh's.
- The shortcuts and typing on a hardware keyboard, the camera, VoiceOver, and dropping pictures from other apps.
- Two windows side by side, and other iPad sizes.
- A real device: Secure Enclave hardware, real suspension, mobile networks.
- Speed and memory with a full 16 MB replay.

**Choices made for now, for the user to decide:** iOS 17 as the minimum, the bundle ID `dev.swarm.mobile`, iPad only.
