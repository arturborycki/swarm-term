# The Mac app's features on iPad

Status: design (2026-12-16). How the app itself works, its security and what is built: [IPAD.md](IPAD.md).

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

Phases are those of section 5. "Built" is in the prototype.

### Sessions

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Sessions outlive the app; reattach with output | The same | A | Built |
| Local or remote, reconnecting | Remote only; your Mac is one of the remotes | A | Built |
| Installs `swarmd` on a host | The host downloads the release and checks its hash (Linux). On a Mac: install Swarm | B | Built |
| Sign in to a host | Device key; a password once, to put the key there | – | Built |
| Rename, end, remove, color | Long press on a row, and the same items in the session's title menu. Ending asks first | A | 1 |
| Sidebar groups (`group` metadata), per host and your own | The same groups, read from and written to the same metadata, so both apps agree. All hosts in one list | A | 1 |
| Badges and status segments (`segment.*` metadata) | Shown in the row and the title bar | A | 2 |
| Go to Anything (⌘P) | The same: sessions on all hosts, ports, actions | A | 2 |
| Find in All Sessions (⇧⌘F) | The same, on the hosts (`Request::Search`); opens the session at the match | A | 2 |
| Activity view | The "Waiting for you" section, then failed and done | A | 1 |
| Watch read-only | **Peek**: long press shows the live screen without attaching, so nothing is resized (`Request::Screen`). "Watch" attaches read-only | A | 1 |
| Layouts, `swarmctl up` | Choose a layout saved on the host and start it there | B | 3 |
| Sessions that return after a reboot | Happens on the host; a switch in the host's settings | B | 3 |
| Export as a page, record | Export through the share sheet. Recording: no | B | 3 |

### The terminal

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Splits | Two to four panes in landscape; drag a session from the list onto an edge | A | 2 |
| Synchronize Inputs | A switch on a split | A | 3 |
| Several windows | iPadOS windows, one session each or the whole app | A | 3 |
| Copy, paste, links, commit and path hints (⇧⌘H) | Selection and paste first; then hints on a hardware keyboard, and a tap on a link with a question first | – | 1, 3 |
| Screenshot to a remote agent (⌘V) | **Better here**: paste, drop from Photos or Files, or take a photo. Uploaded to the host, its path typed in | B | 1 |
| Blocks, completions, input editor | Not a port (that code can't be used, IPAD.md §8). From the shell's own marks (OSC 133): jump from prompt to prompt, copy one command's output. And a **compose box**: write several lines with autocorrect or dictation, then send | – | 2 |
| tmux-style prefix keys | Not planned; Cmd shortcuts instead | – | – |
| Themes, fonts, text size | Text size by pinch, a few themes, light and dark | – | 1 |

### Coding agents

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Agent board | The app's first screen: every agent on every host (section 3) | A | 1 |
| Approve, Stop | On each card, showing the prompt itself. Needs the key table (section 4) | C | 1 |
| Reply | A compose box on the card | A | 1 |
| New Agent: worktree, branch, tab | Form: host, repository, agent, task by typing or dictation. Runs on the host | C | 2 |
| Review the diff | Files and changes, read with a finger or the keyboard. `git diff` in the agent's worktree, whose path, branch and base are in the session's metadata already | B | 2 |
| Merge, discard | Buttons under the diff. Merge is refused, as on the Mac, while there are uncommitted files or a conflict. Discard asks | C | 2 |
| Pipelines, approval rules, Lua actions | Started from the iPad, run on a host that has Lua (a Mac). Not edited here | B | 3 |

### Around it

| On the Mac | On the iPad | Group | Phase |
|---|---|---|---|
| Open localhost:3000 of a host | A browser pane beside the session, through a forward that lives as long as the app is on screen | A | 2 |
| Code review panel (local repositories) | The same diff screen as for agents, for a session's folder | B | 2 |
| Notifications, "Allow Once" | Only while connected, until there is a push relay (IPAD.md §9). "Allow Once" opens the card with the prompt; it never approves unseen | – | 4 |
| Menu bar icon | Widget and Live Activity: how many agents wait, and where | – | 4 |
| Hosts page: version, start at login, restart | The same page, over `exec` | B | 2 |
| Development server ports | Listed under the session (`Request::Ports`) | A | 2 |
| `init.lua` and key bindings | Not read on the iPad. Shortcuts are the app's own | D | – |
| A shell on this machine | None on iPadOS. A small always-on host is the substitute | D | – |
| Self-updates, default terminal, window glass | The App Store, and no equivalent | D | – |

**What the iPad can do that the Mac app can't:** photograph a whiteboard or an error on another screen and hand it to an agent; dictate a task; read diffs on the sofa; approve from a widget's link in seconds; use Shortcuts and Siri ("start an agent on…"), which call the same functions as the buttons.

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

## 4. What has to change elsewhere

The important finding: starting, reviewing, merging and approving agents is Lua inside `swarmctl`, and the **Linux `swarmctl` is built without Lua**. The Mac app can run it locally and reach over; an iPad has nothing local. Copying the logic into Swift would give two versions of "is it safe to merge?".

1. **Agents in Rust, on every host.** Move `start`, `changes`, `merge`, `discard` and the table of approving keys from `lua/extras.rs` to plain Rust in `swarmctl`, with the Lua calling it. Then `swarmctl agents start|changes|merge|discard|approve … --json` works on any host, over `exec`. Agents added with `swarm.agent.define` live in `init.lua`, so hosts without Lua know only the built-in ones; the app shows no Approve button for the others.
2. **A shorter replay** (IPAD.md §9.1), for mobile networks.
3. **Nothing in the protocol** for phases 1 and 2. Feature by feature, the app checks the host's version and says "update swarmd on devbox" instead of failing.

Number 1 touches files that the 0.2.0 work is changing, so it should come after that is merged.

On the iPad side: `Connection` gets `run(command)`, `upload(data, name)` and `forward(port)`, with limits on output and time; several connections at once; the list model merged over hosts.

**Safety of the new channels**
- Commands are fixed programs with quoted arguments. Names, branches and paths come from the host and are data: never pasted into a command, always after `--` where the program takes it.
- The path typed after an upload is the app's own (`~/.cache/swarm/paste/<random>.png`, mode 600, removed after a week), not the photo's file name.
- The forward listens on the iPad's loopback address only, on a random port, while its pane is open. Pages load in a web view with its own storage, apart from Safari.
- Diffs, like output, are untrusted text: drawn as text, with control characters visible.

## 5. Order of work

Sizes are relative: S, M, L.

| Phase | What you can do after it | Contains |
|---|---|---|
| **1. Daily use** | Leave the Mac at home and keep agents moving | All hosts at once (M) · agent cards with reply and stop (M), approve (S, after §4.1's key table) · rename, end, groups, peek (S) · copy, paste, text size, themes (M) · images to agents (S) · compose box with dictation (S) · plus the release items in IPAD.md §10 |
| **2. The whole loop** | Start a task, review it, merge it, all from the iPad | §4.1 (M) · New Agent (S) · diff, merge, discard (L) · splits (M) · browser pane and ports (M) · search and Go to Anything (M) · prompt marks (S) · host page (S) |
| **3. Comfort** | Match habits from the Mac | Windows · layouts · hints · synchronized input · Lua actions · export · Shortcuts |
| **4. Reach** | Be told, without looking | Push relay, notifications, widget, Live Activity |

**Recommended next:** all hosts at once, then agent cards. Everything later is shown in that list, and Reply, Stop and Open need no change outside `ios/`.

## 6. Decisions to make

1. **Agents first or terminal first?** This design opens on agents. If you mostly want shells on servers, the sidebar stays as it is and phase 1 starts with copy, paste and splits.
2. **Moving the agent logic to Rust** (§4.1) is work in `swarmctl` that also benefits Linux users without a Mac. Without it, phase 2 works only for agents on your Macs.
3. **The push relay** is a server of ours to run. Phases 1 to 3 don't need it.
