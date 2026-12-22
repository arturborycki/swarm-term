# Swarm

The macOS terminal for coding agents. Start Claude Code, Codex or another agent
on a task, each in its own git worktree, see on one board which of them needs
you, and review and merge what they did. Every tab is a session owned by a
small background daemon, `swarmd`, on your Mac or on a Linux or macOS server
over SSH. Close the window, quit the app, lose Wi-Fi or update Swarm: your
agents, shells, builds and servers keep running, and the tabs reattach with
their output.

![Swarm: an agent's session, the agent board with its Review, Keep, Create PR, Discard and Reply buttons, and the agent's diff, in one window](site/src/assets/shots/01-review.png)

**See it:** [a demo and how to run several agents at
once](https://swarm-term.com/blog/coding-agents/). There's also [why Swarm is
scripted in Lua](https://swarm-term.com/blog/why-lua/), and [Swarm for
iPad](https://swarm-term.com/blog/ipad/), to answer your agents away from the
desk.

**Download:** [swarm-term.com](https://swarm-term.com) or
[Releases](https://github.com/arturborycki/swarm-term/releases). macOS 13
Ventura or later, universal (Apple silicon and Intel), signed and notarized
by Apple. Swarm installs its own updates, and can download and install them
in the background (Settings → About). Or with Homebrew:

```bash
brew install --cask arturborycki/swarm/swarm
```

- **Persistent tabs:** sessions belong to `swarmd`, not to the app, so they
  survive the app quitting, crashing or updating.
- **AI coding agents keep working:** Claude Code, Codex, OpenCode, Pi and others
  started in a tab keep running when you close it or quit the app; on a
  server they also keep going while your Mac sleeps.
- **A branch and a tab per task:** File → New Agent… (⌃⌘A), or `swarmctl agent
  fix the login test`, starts an agent in a new git worktree. The agent board
  runs your tests on what each one did and shows how it went: send failures or
  review comments back, then merge it, open a pull request, or discard it.
- **Many at once:** give Claude Code and Codex the same task and keep the better
  result, or queue ten tasks and have three run at a time. The board warns when
  two agents change the same files and shows how full their context is.
- **Local or remote:** sessions run on this Mac or on Linux and macOS hosts
  through your own ssh setup. The app installs `swarmd` on a host itself and
  reconnects after sleep or network drops.
- **From an iPad:** [Swarm for iPad](https://swarm-term.com/ipad/)
  ([SwarmTerm on the App Store](https://apps.apple.com/app/swarmterm/id6848815615)) lists
  every coding agent on your hosts with Approve, Reply and Stop, starts new ones
  in git worktrees, reviews and merges their work, and opens your sessions as
  terminals, over SSH. Its source is in `ios/`.
- **See what needs you:** programs report working, blocked, done or failed,
  and Swarm shows it on the session, notifies you and badges the Dock icon.
  Go to Anything (⌘P) jumps to the session that is waiting, and the Activity
  view (⌘.) lists only sessions with something to report.
- **Find in every session:** Find in All Sessions (⇧⌘F) searches the output
  of all your sessions, on this Mac and connected hosts, detached ones and
  output kept on disk included, and opens the one you pick at the match.
- **Layouts:** save a window's tabs and panes, or write them in
  `~/.config/swarm/layouts/<name>.toml`, and start them all, local and remote,
  with File → Start Layout… or `swarmctl up <name>`. After a reboot, sessions
  can come back with their command running again, coding agents in their
  conversation, and programs that support it (OSC 7577) where they were.
- **An inbox for your agents:** the menu bar icon lists every session that
  needs you, on every host; a notification opens its session, and when Claude Code or
  OpenCode asks for permission, "Allow Once" answers it without switching apps.
  View → Agent Board lists the agents on this Mac and your hosts beside your
  sessions, with Approve and Stop.
- **Watch, share, export:** watch any session read-only, let another user on
  the machine watch one (`swarmctl share`), save a session's output as a web
  page, or record it for asciinema.
- **tmux keys if you want them:** turn on Ctrl-B (or Ctrl-A) prefix keys in
  Settings → Keyboard Shortcuts to split, move between, zoom and resize panes
  as in tmux.
- **Open what your sessions serve:** a dev server in a session shows up in Go
  to Anything as "Open localhost:3000"; on a remote host Swarm forwards the
  port over ssh first.
- **Splits and groups:** sessions sit in sidebar groups (This Mac, one per
  host, your own); drag any session onto a pane to show local and remote
  sessions side by side. Edit → Synchronize Inputs types into several at once.
- **Links, paths and commits by key:** ⇧⌘H puts a letter on each one on screen,
  in full-screen programs too. Type it to open that one, or with Shift to copy
  it.
- **Screenshots to remote agents:** ⌘V sends an image on the clipboard to the
  host and pastes its path, so Claude Code on a server can see it; dropped
  files work the same way.
- **Code review:** ⇧⌘+ shows the changes in a local repository beside your
  sessions.
- **A modern terminal on top:** the app is built on Warp's open-source engine
  (blocks, the input editor, completions), with its own design and no Warp
  account.
- **Updates without restarts:** a new `swarm-shim` takes over running sessions
  in place.
- **Scrollback:** 16 MB per session in memory, optionally more on disk,
  encrypted with a key only that session holds.
- **Lua configuration and automation:** `~/.config/swarm/init.lua` defines
  key bindings, sequences, modes and your own actions; `swarmctl do script.lua`
  drives sessions and reacts to their events (`swarm.on("exited", …)`) and
  their output (`swarm.on_output`), starts coding agents in git worktrees that
  it sets up and cleans away, waits on them, sends notifications, and runs as a service the daemon keeps
  alive. A repository's trusted `.swarm.lua` adds its own actions. Scripts
  also watch files, run on cron schedules, chain agents into pipelines, guard
  risky command lines, put links and status segments in the app, and come as
  packages (`swarmctl pkg`); `swarmctl mcp` gives coding agents the same
  tools. They can take webhooks from CI, read test results, load a project's
  secrets from the Keychain or 1Password, ask Claude about what's on screen and
  draw panels with buttons; `swarmctl repl` is a live prompt and `swarmctl
  config types` gives your editor completion. See
  [docs/LUA.md](docs/LUA.md).
- **Workspaces and tests:** `swarmctl workspace save api` keeps your open tabs,
  folders and running commands to start again later; `swarmctl test` shows the
  number of failures on the tab and `--failed` runs only those.
- **`swarmctl`:** list, start, attach to, rename, dump and end sessions, on
  this Mac or with `--host`; send keys, capture the screen and wait for
  programs from scripts and agents.

Docs: [swarm-term.com/docs](https://swarm-term.com/docs/). Design notes:
[docs/DESIGN.md](docs/DESIGN.md).

## What's here

| Path | What it is |
|---|---|
| `crates/swarm-proto` | Wire protocol, framing, shared paths, finding listening ports |
| `crates/swarm-shim` | Per-session process: PTY, child, scrollback, replay |
| `crates/swarmd` | The daemon (`swarmd`) and the shim binary (`swarm-shim`) |
| `crates/swarm-client` | Async client library (local socket or `ssh host swarmd bridge`), also used by the app |
| `crates/swarmctl` | Command-line client |
| `app/` (not in this repository) | The app: a fork of Warp, [arturborycki/swarm-app](https://github.com/arturborycki/swarm-app), checked out here |
| `scripts/` | App bundle, Linux builds, DMG, signing and icon scripts |
| `ios/` | Swarm for iPad: the SwiftUI app, its widget and notifications, and the Rust library it uses for SSH and `swarmd` (`ios/rust`) |
| `site/` | swarm-term.com (Astro, deployed on Cloudflare) |
| `packaging/homebrew/` | Homebrew cask and formula, copied to the [tap](https://github.com/arturborycki/homebrew-swarm) on each release |

## Build the daemon and swarmctl

```bash
cargo build --release
```

```bash
./target/release/swarmctl new --name work
```

Inside the session, press Ctrl-\ to detach. Then:

```bash
./target/release/swarmctl ls
```

```bash
./target/release/swarmctl attach work
```

Other commands: `swarmctl rename`, `kill`, `rm`, `info`, `meta`, `dump`,
`daemon status|stop|upgrade-shims`. For scripts and agents, `send`,
`send-key`, `capture` and `wait` drive a session without attaching to it
(`-s <session>`, or the session they run in), and `--json` prints JSON.
`swarmctl status` shows what programs report about themselves (the
Program Status Protocol, OSC 7501, plus bells, notifications and progress), `wait --until blocked,done`
waits for a program to need you, and `swarmctl events` streams changes. `swarmctl agents install`
has Claude Code, Codex, OpenCode and Pi report their state, replies and token use. `swarmctl ports` lists the
ports programs in sessions listen on, such as a dev server, and `swarmctl grep <text>` finds text in
every session's output. `swarmctl up <layout>` starts a layout, `swarmctl watch` and `swarmctl share`
watch sessions read-only (yours, or one shared with another local user), `swarmctl record` and
`dump --html` export output, and `swarmctl on-reboot` runs a command again when a session is
recreated after a reboot. The daemon starts on first use;
`swarmd stop` stops it without ending any session.

To start the daemon at login instead (launchd agent on macOS, systemd user unit
on Linux, which also turns on lingering so sessions survive logout):

```bash
./target/release/swarmctl daemon install-service
```

`daemon uninstall-service` goes back to starting it on demand; `daemon
service-status` shows the current mode.

### Remote hosts

Add `--host <ssh-host>` to any command to use the daemon on that machine
through your own ssh setup (keys, agent, `~/.ssh/config`). The host needs
`swarmd` and `swarm-shim` in `~/.local/share/swarm/bin/` (or `swarmd` on
`PATH`). The app installs them when it connects; to install them by hand, see
[Install on a server yourself](https://swarm-term.com/docs/#server-install).

```bash
./target/release/swarmctl --host devbox new --name build
```

## Build the app

The app's source is the Warp fork in
[arturborycki/swarm-app](https://github.com/arturborycki/swarm-app)
(AGPL-3.0). It builds inside this repository, because it uses
`crates/swarm-client`:

```bash
git clone -b swarm https://github.com/arturborycki/swarm-app.git app
```

You need Xcode, rustup (the fork pins its Rust version in
`app/rust-toolchain.toml`) and `cargo install cargo-bundle`. Then:

```bash
scripts/bundle-app.sh
```

That prints the path of a debug `Swarm.app`. `--release` builds an optimized
one, and `--universal` builds for both CPUs. Linux builds of the daemon, which
the app installs on Linux hosts, come from `scripts/build-linux.sh`.
`scripts/make-dmg.sh` packages a release; its header describes signing and
notarization.

## Tests

```bash
cargo test --workspace
```

The end-to-end tests in `crates/swarmd/tests/e2e.rs` start real daemons, shims
and shells. `scripts/interactive-check.exp` drives `swarmctl` with vim and htop
in a real pty:

```bash
cargo build && rm -rf /tmp/swx && mkdir -p /tmp/swx && expect scripts/interactive-check.exp $PWD/target/debug
```

## Issues and security

Report a bug in [Issues](https://github.com/arturborycki/swarm-term/issues) or
with the form at [swarm-term.com/report](https://swarm-term.com/report/). For
security problems, see [SECURITY.md](SECURITY.md).

## License

Everything in this repository (the daemon crates, `swarmctl`, the scripts and
the site) is licensed under either of [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. The app in
[swarm-app](https://github.com/arturborycki/swarm-app) follows Warp's
licensing: AGPL-3.0, with some components under MIT (see its `LICENSE-AGPL`
and `LICENSE-MIT`).

Unless you explicitly state otherwise, any contribution you intentionally
submit for inclusion in this repository shall be dual licensed as above,
without any additional terms or conditions.
