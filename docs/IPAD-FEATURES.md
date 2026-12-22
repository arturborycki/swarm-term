# The Mac app's features on iPad

Status: phases 1 to 4 are built (2026-12-17). Instant notifications wait for a relay to be run (IPAD.md §9). How the app itself works, its security and what is built: [IPAD.md](IPAD.md).

## 1. The host is the shell

An iPad can't run a shell, git or a coding agent. It doesn't need to: Swarm's sessions never run in the app on the Mac either, they run in `swarmd`. And the app already has a logged-in SSH connection to machines that have a shell, git and agents. One connection carries any number of channels:

```
                      one SSH connection, one device key
┌── iPad ──┐    ┌─────────────────────────────────────────────┐    ┌─── host ────┐
│ sessions │────│ swarmd bridge     sessions, status, search   │────│ swarmd      │
│ agents   │────│ exec              git, swarmctl … --json     │────│ sh          │
│ files    │────│ exec (cat)        images and files up, down  │────│ ~/          │
│ browser  │────│ direct-tcpip      localhost:3000 over there  │────│ dev server  │
└──────────┘    └─────────────────────────────────────────────┘    └─────────────┘
```

So each Mac feature falls in one of four groups:

| Group | Means | Examples |
|---|---|---|
| **A. The daemon already answers it** | Only screens to build | Rename, end, search, groups, peek, ports |
| **B. A command on the host answers it** | A channel and a screen | Diffs, worktrees, uploads, layouts |
| **C. The logic is in the wrong place** | Moves from the Mac-only Lua to something every host has | Approving, starting and merging agents |
| **D. It belongs to a desktop** | Left out, or replaced by what iPadOS has | Menu bar icon, a local shell, window glass |

**Your Mac is a host too.** With Remote Login on (System Settings → General → Sharing), the iPad opens the Mac's own sessions: same tabs, same output, same agents. This is the closest thing to "the Mac app on the iPad", and it needs nothing new in the daemon. The app looks for `swarmd` inside `Swarm.app` for this reason (built). It should be the first suggestion when adding a host. Limits: the Mac must be awake and reachable, at home over Wi-Fi or elsewhere through a VPN.

**What it costs.** The narrow key line in IPAD.md §4 (`restrict,command=…`) allows the first channel only. With it the app is a terminal and nothing more, so the ordinary line is the default, and the narrow one is a choice per host ("Sessions only") that hides the rest. Either way the key can open a shell, so the ordinary line gives an attacker little more.

## 2. Every feature, one by one

Phases are those of section 5. What was checked and how: IPAD.md section 11.

### Sessions

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Sessions outlive the app; reattach with output | The same | A | Built |
| Local or remote, reconnecting | Remote only; your Mac is one of the remotes | A | Built |
| Installs `swarmd` on a host | The host downloads the release and checks its hash (Linux). On a Mac: install Swarm | B | Built |
| Sign in to a host | Device key; a password once, to put the key there | – | Built |
| Rename, end, remove | Long press on a row, and the same items in the session's title menu. Ending asks first. Tab colors stay on the Mac: they aren't kept with the session | A | Built |
| Sidebar groups (`group` metadata), per host and your own | The same groups, read from and written to the same metadata, so both apps agree. All hosts in one list | A | Built |
| Badges and status segments (`segment.*` metadata) | Shown in the row and the title bar | A | Built |
| Go to Anything (⌘P) | The same: sessions on all hosts, ports, actions | A | Built |
| Find in All Sessions (⇧⌘F) | The same, on the hosts (`Request::Search`); opens the session at the match | A | Built |
| Activity view | The "Waiting for you" section, then failed and done | A | Built |
| Watch read-only | **Peek**, in a row's menu, shows the live screen without attaching, so nothing is resized (`Request::Screen`). "Only Watch" attaches read-only | A | Built |
| Layouts, `swarmctl up` | Choose a layout saved on the host and start it there (`swarmctl up`, also on Linux). Its first tab opens as panes; the others are in the list, in the layout's group | B | Built |
| Sessions that return after a reboot | Happens on the host; a switch on its page | B | Built |
| Export as a page, record | The whole output as a web page or text, through the share sheet (`swarmctl dump`). Recording: no | B | Built |

### The terminal

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Splits | Two to four panes in landscape; drag a session from the list onto an edge | A | Built |
| Synchronize Inputs | "Type in All Panes" | A | Built |
| Several windows | iPadOS windows, for one session or the whole app, each with its own panes, which return with it. A session's terminal is in one window at a time; the others offer to take it | A | Built |
| Copy, paste, links, commit and path hints (⇧⌘H) | Selection and paste; a tap on a link, with a question first; and letters on every link, path and commit, to type or to tap. Links open, the rest is copied, since the files are on the host | – | Built |
| Screenshot to a remote agent (⌘V) | **Better here**: paste, drop from Photos or Files, or take a photo. Uploaded to the host, its path typed in | B | Built |
| Blocks, completions, input editor | Not a port (that code can't be used, IPAD.md §8). From the shell's own marks (OSC 133): jump from prompt to prompt, copy one command's output. And a **compose box**: write several lines with autocorrect or dictation, then send | – | Built |
| tmux-style prefix keys | Not planned; Cmd shortcuts instead | – | – |
| Themes, fonts, text size | Text size by pinch, a few themes, light and dark | – | Built |

### Coding agents

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Agent board | The app's first screen: every agent on every host (section 3) | A | Built |
| Approve, Stop | On each card, showing the prompt itself, for Claude Code, Codex and OpenCode | C | Built |
| Reply | A compose box on the card | A | Built |
| New Agent: worktree, branch, tab | Form: host, repository, agent, task by typing or dictation. Runs on the host | C | Built |
| Review the diff | Files and changes, read with a finger or the keyboard. `git diff` in the agent's worktree, whose path, branch and base are in the session's metadata already | B | Built |
| Merge, discard | Buttons under the diff. Merge is refused, as on the Mac, while there are uncommitted files or a conflict. Discard asks | C | Built |
| Pipelines, approval rules, Lua actions | Started from the iPad, run on a host that has Lua (a Mac), in a session of their own: there they can ask, take hours, and go on without the iPad. Not edited here | B | Built |

### Around it

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Open localhost:3000 of a host | A browser pane beside the session, through a forward that lives as long as the app is on screen | A | Built |
| Code review panel (local repositories) | The same diff screen as for agents, for a session's folder | B | Built |
| Notifications, "Allow Once" | With a push relay, at once (IPAD.md §9). Without one, when the app is connected, and when iPadOS lets it look in the background. A notification opens the card with the prompt; nothing is approved unseen | – | Built; the relay has to be run |
| Menu bar icon | Widget and Live Activity: how many agents wait, and where. A row in the widget opens its session | – | Built |
| Hosts page: version, start at login, restart | The same page, over `exec` | B | Built |
| Development server ports | Listed under the session (`Request::Ports`) | A | Built |
| `init.lua` and key bindings | Not read on the iPad. Shortcuts are the app's own | D | – |
| A shell on this machine | None on iPadOS. A small always-on host is the substitute | D | – |
| Self-updates, default terminal, window glass | The App Store, and no equivalent | D | – |

**What the iPad can do that the Mac app can't:** photograph a whiteboard or an error on another screen and hand it to an agent; dictate a task; read diffs on the sofa; approve from a widget's link in seconds; use Shortcuts and Siri (built: start an agent, start a layout, open a session, show who waits), which call the same functions as the buttons. They open the app and wait for its lock. None approves: that takes seeing what's asked.

## 3. Screens

The sidebar leads with work instead of machines. Hosts move to their own section, because with your Mac and two servers the question is "what needs me?", not "which machine?".

```
┌────────────────────┬──────────────────────────────────────────────────────────┐
│ ⌕ Go to anything   │  parser · devbox            [Diff 4] [:3000] [⊞] [⋯]     │
│                    ├────────────────────────────────┬─────────────────────────┤
│ ▣ Agents        2 !│                                │ Changes against main    │
│                    │  ● Running the tests…          │  src/lexer.rs   +48 −12 │
│ DEVBOX             │                                │  src/token.rs   +9      │
│ ! parser   claude  │                                │  tests/lexer.rs +31     │
│ ◐ build    cargo   │   the terminal                 │ ─────────────────────── │
│ ● api      zsh     │                                │  - fn next(&mut self)   │
│ MY MAC             │                                │  + fn next(&mut self,   │
│ ● notes    nvim    │                                │  +         mode: Mode)  │
│ ✓ docs     codex   │                                │                         │
│                    │                                │ [Discard…]     [Merge…] │
│ + New   ⚙ Hosts    │ esc ctrl tab ↑ ↓ ← →  📷  ✎    │                         │
└────────────────────┴────────────────────────────────┴─────────────────────────┘
```

- **Agents** opens at launch when something waits. A card per agent: state, what it asks, the last lines of its screen; Approve, Stop, Reply, Open (IPAD.md §6 has the rules for approving).
- **The right pane** shows one thing beside the terminal: changes, a browser, or a second session. In portrait it's a sheet.
- **The key row** gets a camera or photo button and a compose button.
- **Narrow windows** show one column. The same layout is the start of an iPhone version.

**Connections.** Today the app holds one host at a time. The agent list needs all of them: every host marked "Keep connected" (the default) is connected while the app is on screen, each with its own state, and one unreachable host never blocks the rest. All of them are let go 15 seconds after leaving, as now.

## 4. What it needs from the host

Starting, reviewing, merging and approving agents is Lua inside `swarmctl`, and the **Linux `swarmctl` is built without Lua**. The first plan was to move that logic to plain Rust in `swarmctl`. The app takes another way for now, so that it works with hosts as they are:

1. **The host's own `swarmctl` where it has Lua** (Macs): for starting an agent, so that settings in `init.lua` and `.swarm.lua` count, and for merging an agent that has a check.
2. **The app's script everywhere else** (`ios/rust/src/work.sh`), with the same rules and names.

The cost is a second copy of the rules for a safe merge. `ios/rust/tests/work.rs` runs both ways through the same test, so they can't drift apart unnoticed there. Moving them into `swarmctl` is still the better end: then Linux users without a Mac have them too, and the script goes.

Nothing in the protocol or the daemon had to change. A shorter replay (IPAD.md §9.1) would help on mobile networks.

**Safety of the new channels**
- Commands are fixed programs with quoted arguments. Names, branches and paths come from the host and are data: never pasted into a command, always after `--` where the program takes it.
- The path typed after an upload is the app's own (`~/.cache/swarm/paste/<random>.png`, mode 600, removed after a week), not the photo's file name.
- The forward listens on the iPad's loopback address only, on the server's own port number if it's free, while its pane is open. Pages load in a web view with its own storage, apart from Safari.
- Diffs, like output, are untrusted text: drawn as text, with control characters visible.

## 5. Order of work

Sizes are relative: S, M, L.

| Phase | What you can do after it | Contains |
|---|---|---|
| **1. Daily use** (built) | Leave the Mac at home and keep agents moving | All hosts at once (M) · agent cards with reply and stop (M), approve (S) · rename, end, groups, peek (S) · copy, paste, text size, themes (M) · images to agents (S) · compose box with dictation (S) · plus the release items in IPAD.md §10 |
| **2. The whole loop** (built) | Start a task, review it, merge it, all from the iPad | New Agent (S) · diff, merge, discard (L) · splits (M) · browser pane and ports (M) · search and Go to Anything (M) · prompt marks (S) · host page (S) |
| **3. Comfort** (built) | Match habits from the Mac | Windows · layouts · hints · Lua actions · export · Shortcuts |
| **4. Reach** (built) | Be told, without looking | Push relay, notifications, widget, Live Activity |

**Recommended next:** a real iPad, with a hardware keyboard and a real agent (IPAD.md §11 lists what that would settle). And running the relay, without which notifications come late.

## 6. Decisions to make

1. **Moving the agent logic to Rust** in `swarmctl` (§4), so there is one copy and Linux has it too.
2. **Running the push relay** (`ios/relay/README.md`): a small server, with an APNs key from the app's developer account. Everything else works without it.
