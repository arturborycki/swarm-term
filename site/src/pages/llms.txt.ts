import type { APIRoute } from 'astro';
import { APP_REPO, DMG, IPAD_APP_STORE, REPO, VERSION } from '../site';
import { GUIDES } from '../guides';
import { POSTS } from '../posts';

// llms.txt (https://llmstxt.org): a plain-text summary for AI assistants that answer questions
// about Swarm.
export const GET: APIRoute = () =>
  new Response(
    `# Swarm

> Swarm is a free macOS terminal for coding agents such as Claude Code and Codex: start each on a task in its own git worktree, see on one board which needs you, then test, review and merge its work. Every tab is a session owned by a background daemon (swarmd), on your Mac or on a Linux or macOS server over SSH, so shells, builds and servers keep running when you close the window, quit the app, lose the network or update Swarm. It is built on Warp's open-source terminal engine and needs no account.

- Current version: ${VERSION}, for macOS 13 Ventura or later, Apple silicon and Intel; signed and notarized by Apple, and it installs its own updates.
- Download: ${DMG}
- Homebrew: brew install --cask arturborycki/swarm/swarm
- iPad: Swarm for iPad, called SwarmTerm on the App Store (${IPAD_APP_STORE}; https://swarm-term.com/ipad/; iPadOS 17 or later, free, no account), connects to swarmd on your Mac and Linux hosts over SSH. It lists every coding agent with Approve, Reply and Stop, starts agents in git worktrees, reviews and merges their work, and opens sessions as terminals, up to four side by side. Its SSH key is made in the iPad's Secure Enclave; it installs swarmd on Linux hosts itself.
- Compared with tmux or GNU screen: same goal (sessions that outlive the terminal and the connection), but sessions belong to a daemon and appear as native tabs with scrollback, command blocks and completions, instead of a multiplexer inside a terminal.
- AI coding agents: Claude Code, Codex, OpenCode, Pi and similar agents started in a Swarm tab keep running when the tab closes or the app quits; on a server they also keep running while the Mac sleeps. Swarm runs the agents you have installed and has no model of its own.
- Starting agents: File → New Agent… (⌃⌘A) or swarmctl agent <task> starts one in a new git worktree, branch and tab; -a claude,codex gives the same task to both, and Keep merges the better result. swarmctl queue add tasks.txt queues tasks, three at a time by default (agents.limit), and the queue can be paused.
- Agent board (View → Agent Board): each agent's state and last message, with Approve, Stop and Reply; for agents on this Mac also a check (the project's tests, set in .swarm.lua) with Send Failures, Review with line comments sent to the agent, Merge, Create PR (through gh) and Discard. It warns when two agents change the same files and shows token usage.
- After a reboot: with swarmctl daemon restore on, Claude Code, Codex, OpenCode and Pi come back in their conversation, and other programs can with the Program Resume Protocol (OSC 7577).
- Open or Copy by Key (⇧⌘H): letters on every link, path and commit on screen; type them to open or, with Shift, copy.
- Splits and groups: sessions sit in sidebar groups (This Mac, one per host, your own); any session, local or remote, can be shown beside others in split panes.
- Finding sessions: Go to Anything (⌘P) jumps to tabs, detached sessions and hosts, and to sessions by state ("needs you"); the Activity view (⌘.) lists sessions that need you, finished or failed; notifications and a Dock badge flag them. A Scratch Terminal (⌥⌘T) floats over every window.
- Search: Find in All Sessions (⇧⌘F) searches every session's output (this Mac and connected hosts, detached sessions, output kept on disk) and opens the session you pick with Find on the text; swarmctl grep <text> does it from the command line.
- tmux-style keys: optional Ctrl-B or Ctrl-A prefix keys (Settings → Keyboard Shortcuts) to split (% and "), move between panes (arrows), zoom (z), close (x), switch tabs (n, p, 1-9) and resize panes (r, then arrows).
- Ports: a dev server in a session shows up in Go to Anything as "Open localhost:3000"; on a remote host Swarm forwards the port over ssh with your own config first. Any port can be forwarded by typing it.
- Updates: Swarm installs its own signed updates; it can download them in the background and install them while it isn't in use (Settings → About). Help → Copy Debug Info copies versions and daemon state for bug reports.
- Remote hosts: uses your ssh config and keys, installs swarmd on the host, reconnects after sleep or network drops.
- Linux servers can also be set up by hand: static builds of swarmd for x86_64 and aarch64 are at https://swarm-term.com/docs/#server-install; unpack into ~/.local/share/swarm/bin.
- Command line: swarmctl ls, new, attach, rename, info, dump, kill and rm, locally or with --host <ssh host>. For scripts and agents: swarmctl send, send-key, capture (the screen as text) and wait (exit status), with --json. swarmctl status shows what programs report through the Program Status Protocol (OSC 7501: working, blocked, done, error), bells and notifications; wait --until blocked,done waits for one; swarmctl events streams changes. swarmctl agents install adds hooks so Claude Code and Codex report working, waiting for permission and done. swarmctl ports lists the TCP ports programs in sessions listen on (a dev server), and the app's Go to Anything (⌘P) opens them, forwarding from remote hosts.
- Lua: ~/.config/swarm/init.lua sets key bindings, key sequences, modes, custom actions, links, status segments, command guards and services; swarmctl do runs scripts that drive sessions and the app, react to events, output, file changes, cron schedules and webhooks, start coding agents in git worktrees and chain them into pipelines, read test results, load secrets from the Keychain or 1Password and draw panels with buttons. swarmctl repl is a live prompt; swarmctl mcp offers the same to coding agents over MCP.
- Workspaces and tests: swarmctl workspace save and restore keep the open tabs with their folders and running commands; swarmctl test shows the number of failed tests on the tab and --failed runs only those (cargo, pytest, jest, vitest, go).
- Scrollback: 16 MB per session in memory, optionally more on disk, encrypted.
- License: the app (a Warp fork) is AGPL-3.0; the daemon crates are MIT or Apache-2.0.
- Source: ${REPO} (daemon, swarmctl, site) and ${APP_REPO} (the app).

## Docs

- [Install and use Swarm](https://swarm-term.com/docs/): install, sessions and tabs, remote hosts, scrollback, swarmctl, the daemon, troubleshooting.
- [Lua reference](https://swarm-term.com/docs/lua/): configuration and automation, every function, event and setting.
- [Changelog](https://swarm-term.com/changelog/): what changed in each version.
${POSTS.map((post) => `- [${post.title}](https://swarm-term.com${post.href}): ${post.summary}`).join('\n')}
${GUIDES.map((guide) => `- [${guide.title}](https://swarm-term.com${guide.href}): ${guide.summary}`).join('\n')}

## Optional

- [Release news](https://swarm-term.com/news/): an optional email when a new version is out.
- [Report an issue](https://swarm-term.com/report/): bug reports by email to info@swarm-term.com.
- [Privacy](https://swarm-term.com/privacy/): no cookies or tracking; download and update totals without IP addresses.
`,
    { headers: { 'Content-Type': 'text/plain; charset=utf-8' } },
  );
