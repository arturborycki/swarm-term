# Lua configuration and automation

Swarm has one Lua file for configuration, `init.lua`, and runs Lua scripts
against your sessions with `swarmctl do`. Both use the `swarm` table.

Status: `swarmctl` loads and checks `init.lua`, runs custom actions and runs
scripts with event handlers, timers, commands and waits; scripts can drive the
app (splits, tabs, focus, any of its actions) and hear what happens in it. The app loads `init.lua` when it
starts and whenever the file (or a Lua file beside it) changes: its key
bindings, sequences, modes and settings apply in every window, and custom
actions are in the command palette. "Reload configuration (init.lua)" in the
palette loads it on demand and reports the result. Linux builds of `swarmctl`
are made without Lua (its C source can't be cross-built with `rust-lld`
alone); run scripts on the Mac with `--host` to reach a Linux host.

## The file

`$SWARM_CONFIG` if set, else `$XDG_CONFIG_HOME/swarm/init.lua`, else
`~/.config/swarm/init.lua`. `swarmctl config path` prints it.

It runs top to bottom each time it loads. It may `require` other files beside
it (`require("keys")` loads `keys.lua`). Its job is to define things:
bindings, modes, actions, settings. Calls that touch sessions
(`swarm.sessions`, `swarm.new`, …) aren't available while it loads; put them
in an action.

A bad call to a `swarm` function is skipped and reported with its file and
line; the rest of the file still loads. A mistake Lua itself can't get past,
such as a syntax error, fails the whole load.

```
$ swarmctl config check
path: /Users/you/.config/swarm/init.lua
exists: yes
bindings: 3
removals: 0
modes: 1
actions: 2
settings: 1
error init.lua:2: swarm.bind: expected a string, got table
swarmctl: the configuration has errors
```

`swarmctl config check other.lua` checks a draft. With `--json` it prints
everything the file sets up, as the app reads it.

## Key bindings

```lua
swarm.bind(key, action, args)   -- args: an optional table
swarm.bind(key, function(ctx, ev) ... end)
swarm.unbind(key)               -- every binding for the key, and the app's default
swarm.unbind(key, action)       -- only when bound to that action
```

A key is modifiers and one key joined by `+`, in any order and case:
`cmd` (`command`, `super`, `meta`, `win`), `ctrl` (`control`), `alt` (`opt`,
`option`), `shift`. The key is a character, `enter`, `escape`, `tab`, `space`,
`backspace`, `delete`, `insert`, arrows, `home`, `end`, `pageup`, `pagedown`,
or `f1`–`f24`; `[KeyA]` names a physical key by its W3C code. Write keys
unshifted: plus is `shift+=`.

The newest binding for a key wins. An action name with a dot (`pane.split`)
is the app's; one without is a custom action.

**Sequences:** keys joined by `>`: `swarm.bind("ctrl+b>c", "tab.new")`. A key
either runs an action or starts a sequence: binding both, the newer wins and
`config check` warns about the other.

**Modes:** a key prefixed with a mode name and `/` applies only while the mode
is active. For panes side by side and one above the other, bind all four arrows:

```lua
swarm.bind("cmd+shift+e", "client.mode.enter", { name = "resize" })
for _, d in ipairs({ "left", "right", "up", "down" }) do
  swarm.bind("resize/" .. d, "pane.resize", { direction = d })
end
swarm.mode("resize", { exclusive = true })
```

A mode exists once a key is bound in it, and Esc leaves it unless the mode
binds Esc. `exclusive = true` makes keys it doesn't bind do nothing while it's
active. `swarm.unbind("resize/left")` blocks the key in the mode, and
`swarm.unbind{ mode = "resize" }` removes the whole mode.

## Custom actions

```lua
swarm.action{
  name     = "dev_layout",           -- lowercase letters, digits, _; no dot
  title    = "Open Dev Layout",      -- shown in the palette
  description = "…", category = "Dev", keywords = { "server" },
  args     = { file = "string", ratio = "number?" },
  repeats  = false,
  run      = function(ctx, args) ... end,
}
```

Argument types: `string`, `number`, `integer`, `boolean`, `object`, `array`,
`any`; `?` makes one optional. An action without `args` takes anything; a
table with a `type` key is used as a JSON Schema. Bindings that pass wrong
arguments are warned about; the command line refuses them:

```
$ swarmctl actions
NAME        TITLE            ARGS
dev_layout  Open Dev Layout  file, ratio?
$ swarmctl do dev_layout file=app.log ratio=0.4
$ swarmctl do dev_layout bogus=1
swarmctl: no argument named "bogus"; the action takes file, ratio?
```

`run` gets `ctx` (`session_id`, `session_name`, `host`, `app_id`, `origin`:
`api`, `key`, `palette`, `app` or `script`, and for a key `keybinding`) and
`args`: a binding's arguments, `name=value` words, or `--args '{"file": "x"}'`
(`--args @file.json` reads them from a file). From the app, an action acts on
the focused session. What it returns is printed as JSON (`--json` pretty-prints
it). `swarm.run(name, args)` runs one action from another or from a
script. An action that calls `swarm.on` or sets a timer keeps running like a
script (see Scripts). `swarmctl do name` runs the action even when a file
called `name` is in the current folder; write `./name` for the file.

## Asking a question

An action can stop, ask, and carry on with the answer:

```lua
swarm.action{
  name = "new_branch", title = "Git: New Branch…",
  run = function(ctx, args)
    local name, why = swarm.ui.input{ title = "New branch", value = "feature/", confirm = "Create branch" }
    if name == nil then return end           -- why: "cancelled", "timeout" or "unavailable"
    swarm.send{ text = "git switch -c " .. name, enter = true }
  end,
}
```

`swarm.ui.input{ title, placeholder, value, confirm, timeout }` returns the
text. `swarm.ui.pick{ title, items, multiple, … }` returns the chosen item's
`id` (a list of ids with `multiple = true`). An item is a string or a table:
`id` (required, unique), `title`, `subtitle`, `detail`, and with `multiple`,
`selected`. `allow_other = true` also offers "Other…": typed text comes back
as `{ text = "…" }`. At least one item and at most 2,000. `timeout` is in seconds: 300
by default, at most 3,600; a dialog that times out is closed.

Run from a terminal, the question is asked there. Run from the app (a key or
the palette) on macOS, it's a dialog.

## Settings

`swarm.set(key, value)`, only while the file loads. Unknown settings are
warnings, so one file works with older and newer versions.

| Setting | Values |
|---|---|
| `keys.prefix` | `"off"`, `"ctrl-b"`, `"ctrl-a"`: tmux-style prefix keys |
| `keys.defaults` | `false` drops every default shortcut of the app |
| `resume.defaults` | `false` turns off the built-in resume rules |
| `resume.trust.<agent>` | `false` never resumes that agent; `true` turns its rule back on |
| `resume.trust.<agent>.dir` | a folder (or list): resume only there and below |
| `notify.via` | `"desktop"`, `"ntfy"`, `"webhook"`, or a list: where `swarm.notify` goes by default |
| `notify.ntfy.topic`, `notify.ntfy.server`, `notify.ntfy.token` | the ntfy topic, server (`https://ntfy.sh` by default) and access token |
| `notify.webhook.url` | where `swarm.notify` posts its JSON |

## Resume rules

With `swarmctl agents install` and `swarmctl daemon restore on`, a coding
agent comes back after a reboot in the conversation it was in. When Claude
Code or Codex reports to its session, the session's command to run again
becomes the agent's resume command, built from the agent's real command line:

```
started as  claude --dangerously-skip-permissions --model opus -c "fix the tests"
resumed as  claude --resume 015d3962-… --dangerously-skip-permissions --model opus
```

Flags that shape the session (`--model`, `--permission-mode`, skip-permission
flags, `--add-dir`…) are kept; ones that pick a session or start a task
(`--continue`, `--resume`, the prompt) are dropped. An agent started with
`--print`, with a flag the rule doesn't know, or under something other than
the session's shell (a sandbox, say) isn't resumed. A command you set
yourself (`swarmctl on-reboot`, Run Again After Reboot) is never replaced, and
the agent's command is cleared when its conversation ends. The command is
worked out once per conversation (hooks run on every prompt and tool call), so
a change to these settings applies from the agent's next conversation.

| Agent | Resumed with |
|---|---|
| `claude` | `claude --resume <id>` |
| `codex` | `codex resume <id>` (when Codex reports its thread id) |

```lua
swarm.set("resume.trust.claude.dir", "~/code")   -- only in projects under ~/code
swarm.set("resume.trust.codex", false)           -- never Codex
```

## Scripts

```
swarmctl do script.lua [words…] [-s session] [--all] [--for 10m] [--fail-fast] [--args JSON]
swarmctl do -e 'return #swarm.sessions()'
echo 'print(swarm.host)' | swarmctl do -
```

The script runs top to bottom. What it returns is printed as JSON. If it called `swarm.on` or set a timer it keeps
running, calling handlers as things happen, until:

- anything calls `swarm.stop(code)` (the exit status, 0 by default): it stops
  at once, from the top level, a handler or a timer;
- `--for` runs out;
- the session it hears is removed (not with `--all`);
- Ctrl-C (status 130).

It hears one session: the one it runs in, or `-s`'s. `--all`, or running
outside a session without `-s`, hears every session. An error in a handler or
timer is printed and the script carries on; `--fail-fast` exits 1 instead.
Words after the script are in `swarm.args` (`name=value` words also by name).

### Events

```lua
swarm.on("cwd", function(ctx, ev)
  print(ctx.session_name, ev.cwd)
end)
```

`ctx` has `session_id`, `session_name`, `host`, `origin` (`event`). Calls in a
handler act on the event's session by default. `ev` has `type`, `session_id`,
`text` and:

| Event | Also called | Fields |
|---|---|---|
| `created` | `session_created` | `command`, `cwd` |
| `removed` | `session_destroyed` | |
| `exited` | `terminal.child_exited` | `status`, `code`, `signal` |
| `renamed` | | `old`, `new` |
| `title` | `terminal.title_changed` | `title` |
| `cwd` | `terminal.pwd_changed` | `cwd` |
| `foreground` | | `foreground` |
| `attached`, `detached` | | `client`, `readonly` |
| `status` | `program.status` | `state` (`working`, `blocked`, `done`, `failed`…), `app`, `record` |
| `bell` | `terminal.bell` | `bells` |
| `notification` | | `title`, `body` |
| `command` | `command_finished` | `code`: the exit code of a shell command |
| `resized` | `terminal.size_changed` | `cols`, `rows` |
| `ports` | `terminal.ports_changed` | `ports`: what the session's programs listen on (checked every 3 s while a script listens) |
| `focus` | `focus_changed` | `title`, `app`: a pane of the session got the focus in the app |
| `keymap` | `config_reloaded` | `bindings`, `problems`: the app loaded init.lua |
| `app` | | `name`, and what the app sent: other app events |
| `agent` | `agent_status` | `agent` (`claude`, `codex`), `state` (`working`, `waiting`, `done`, `error`, `idle`), `kind`, `msg`: a coding agent's state changed |
| `output` | `output_matched` | `line`, `match`, `groups`, `named`, `trigger`: an output trigger matched (below) |
| `*` | | every event |

`attached` is also called `pane_opened` and `block_created`, and `detached`
`pane_closed`: the app attaches a client for each pane that shows a session.

### Waiting for something

```lua
local ev = swarm.wait("command", 60)                       -- the next one, at most 60 s
local ev = swarm.wait("status", { state = "done", session = "agent" })
local ev, why = swarm.wait("cwd", function(ev) return ev.cwd:match("/src$") end, 30)
if not ev then print(why) end                              -- "timeout"
```

The filter is a table (`session` names a session; the other fields must equal
the event's) or a function.

Handlers and timers keep running while a script, or another handler, waits in
`swarm.wait`, `swarm.sleep`, `swarm.exec`, `swarm.split` and the like. Between two waits
nothing interrupts your code. One function never runs twice at once: its next
event waits until it has returned, and a `swarm.every` timer that comes due
while its function still runs skips that turn.

### Watching output

```lua
swarm.on_output([=[error\[(E\d+)\]]=], function(ctx, ev)
  print(ctx.session_name, ev.groups[1], ev.line)
end)
swarm.on_output([[Listening on (?P<url>http\S+)]], function(ctx, ev)
  swarm.notify{ title = ctx.session_name, body = ev.named.url }
end, { session = "web", once = true })

local m = swarm.wait_for{ session = "web", text = "compiled successfully", timeout = 120 }
local m = swarm.wait_for("ready")          -- the current session, no time limit
```

`swarm.on_output(pattern, fn[, opts])` calls `fn(ctx, ev)` for each line of
output that matches: a regular expression (Rust syntax, `(?P<name>…)` for
named groups), or plain text with `plain = true`. `opts`: `session` (only
there; every session the script hears otherwise), `once`, `ignore_case`,
`plain`. It returns an id for `swarm.off(id)`. Output is read as text: colours
and other escape sequences are dropped, a carriage return starts the line
again. A line that hasn't ended yet (a prompt such as `Password:`) is matched
too, once, with `ev.partial = true`. Watching output doesn't count as someone
attaching to the session: `attached` events and the app's "attached
elsewhere" ignore it.

`swarm.wait_for{ pattern | text, session, timeout, screen, ignore_case }`
waits for a match and returns the `output` event, or nil and `"timeout"`. It
looks at the screen first, so something already shown counts, unless
`screen = false`.

### Watching files

```lua
swarm.watch_files({ "src/**/*.rs", "Cargo.toml" }, function(ctx, ev)
  swarm.badge{ session = "tests", text = "running" }
  swarm.send{ session = "tests", text = "cargo test", enter = true }
end)
```

`swarm.watch_files(globs, fn[, opts])` calls `fn(ctx, ev)` when files that
match change: once per batch, so saving ten files is one call. `ev.files`
lists them relative to the folder, `ev.paths` in full. Globs are relative to
`opts.cwd`, else the session's folder, else the current one. `opts`:
`debounce` (seconds to gather a batch, 0.2 by default), `ignore` (globs;
`.git`, `target`, `node_modules` and `*.swp` by default, `false` for none),
`once`. It returns an id for `swarm.off(id)`.

### Timers

`swarm.after(seconds, fn)` and `swarm.every(seconds, fn)` return an id for
`swarm.cancel(id)`; `swarm.active(id)` says whether it's still set. Their
function gets `ctx`. `swarm.sleep(seconds)` waits without blocking other work.

`swarm.cron(schedule, fn)` runs `fn` on a cron schedule in local time: five
fields (minute, hour, day of the month, month, day of the week; `*`, lists,
ranges, `/` steps and names like `mon-fri` or `jan`), or `@hourly`, `@daily`,
`@weekly`, `@monthly`, `@yearly`. It returns a timer id. In a service it keeps
running: a morning `git pull` across repositories is

```lua
-- ~/.config/swarm/scripts/morning.lua, run with swarmctl service start morning …
swarm.cron("0 9 * * mon-fri", function()
  for _, repo in ipairs({ "~/src/api", "~/src/web" }) do swarm.exec({ "git", "pull", "--ff-only" }, { cwd = repo }) end
  swarm.notify{ title = "Pulled", body = "api and web are up to date" }
end)
```

`swarm.cron_next(schedule)` is when it next runs (Unix seconds).

## Running commands

```lua
local r = swarm.exec({ "git", "status", "--short" }, { cwd = "~/code/web", timeout = 10 })
if r.ok then print(r.stdout) else print(r.code, r.stderr) end

local h = swarm.exec.start({ "tail", "-f", "app.log" }, {
  stdout = function(line) if line:match("ERROR") then swarm.send("# saw an error") end end,
})
h:wait(5); h:kill()

local out = swarm.exec.session("npm test", { session = "web", timeout = 120 })
```

`swarm.exec(cmd, opts)` runs a command where swarmctl runs, without blocking
handlers and timers, and returns `code`, `signal`, `stdout`, `stderr`,
`timed_out`, `ok` and `pid` (or nil and why, when it can't start). A list is
run as is; a string goes to `/bin/sh -c`. Options: `cwd` (`~` works), `env`
(a value of `false` removes a variable), `clear_env`, `stdin` (text),
`timeout` (seconds: SIGTERM, then SIGKILL 2 s later), `stdout`/`stderr`
(`false` drops them).

`swarm.exec.start` returns a handle at once: `h.pid`, `h:wait([secs])` (the
result, or nil while it runs), `h:running()`, `h:write(text)` and
`h:close_stdin()` (with `stdin = true`), `h:kill([signal])`. `stdout` and
`stderr` can be functions called with each chunk. A command still running
when the script ends is stopped unless it was started with `detach = true`.

`swarm.exec.session(cmd, opts)` runs the command in a hidden session on the
daemon's host (with `--host`, the remote one) through your login shell, and
returns `code`, `output`, `timed_out`, `truncated` and `ok`. `session` (or
`block`) runs it in that session's folder; `cwd`, `timeout` (10 s by
default) and `max_bytes` (1 MB) work too.

## The app

Scripts and actions can ask the app to do things; the daemon passes them on.

```lua
swarm.app.perform("pane.split", { direction = "down" })      -- now
swarm.app.queue("tab.next")                                  -- once the action returns
local s = swarm.split{ direction = "right", cwd = "~/code/web", run = "npm run dev" }
swarm.focus(s.id); swarm.zoom(s.id)                          -- zoom takes the pane; alone it zooms the script's own
```

`run` is typed once the app has shown the new pane and set its shell up, so
the command's output shows in the pane (and a program that reads input, such
as `npm run dev` or an agent, never gets the app's setup text).

`swarm.app.perform(name, args)` returns true, or nil and why (no app is
connected). `args.session` picks the pane (the current session by default).
`swarm.app.queue` waits until the action that queued it has returned. `swarm.app.actions()` lists the names: every short name
under Key bindings, `pane.open` (show `session` in a pane: `direction`,
`focus`, `beside`), `tab.open`, `pane.zoom`, `config.reload`, and any
editable binding name with a `:` (`workspace:toggle_command_palette`).

`swarm.split{ direction, focus, beside, … }` starts a session (the `swarm.new`
options) and shows it in a pane beside the current one; it returns the
session. `swarm.focus([s])` and `swarm.zoom([s])` bring a session's pane to
the front and zoom it.

An action run from the app asks that app instance (`ctx.app_id`); a script run
elsewhere asks whichever app shows the session, or the front window when none
does.

## Layouts

```lua
local sessions = swarm.up("dev")                              -- ~/.config/swarm/layouts/dev.toml
swarm.up{ name = "logs", tabs = { { run = "tail -f a.log", panes = { { run = "tail -f b.log", split = "down" } } } } }
```

`swarm.up(layout[, { host = … }])` starts a layout by name, or one written as
a table shaped like the TOML file, and returns its sessions. A tab is its first
pane; `panes` are the ones split off it. The app opens
them as it does for `swarmctl up`.

## Other hosts

```lua
for _, host in ipairs(swarm.servers()) do
  local srv = swarm.server(host)
  for _, s in ipairs(srv.sessions()) do print(host, s.name, s.state) end
end
swarm.server("build-box").send{ session = "ci", text = "make", enter = true }
```

`swarm.servers()` lists the hosts Swarm knows. `swarm.server(host)` has the
session calls below for that host's daemon, connected over ssh when first
used; they need `session =` (there is no current session there), except
`srv.new{…}`, which starts a session there. `swarm.up(layout, { host = … })`
starts a layout there.

## JSON, logs and the configuration

`swarm.json.encode(value)` and `swarm.json.decode(text)` return nil and why on
failure. `swarm.log([level,] message)` writes to standard error (`debug` only
with `SWARM_DEBUG` set). `swarm.bindings{ key, mode, action }` lists init.lua's
bindings (`key`, `mode`, `action`, `args`, `source`; `fn` for a function
binding) and `swarm.modes()` its modes. `swarm.bind`, `swarm.unbind` and
`swarm.mode` only have an effect while init.lua loads.

## Sessions

Each takes the session as `session = "id, id prefix or name"` in its table (or
a plain string where noted) and otherwise acts on the current one.

| Call | Does |
|---|---|
| `swarm.sessions()` | every session, as tables (`id`, `name`, `title`, `cwd`, `command`, `state`, `exit_code`, `foreground`, `meta`, …) |
| `swarm.session([s])` | one session, or nil |
| `swarm.new{ name, cwd, command, run, env, group, meta, open }` | start a session. `command`: a list (argv) or a string for `sh -c`; `run`: a line typed into the shell once it's ready, and run again after a reboot. The app shows it in a background tab; `open = false` keeps it out of the app's tabs. |
| `swarm.send(text)` / `swarm.send{ text, enter, session }` | type text |
| `swarm.send_key(key)` / `swarm.send_key{ keys = {…}, session }` | press keys (`ctrl+c`, `enter`, `up`…) |
| `swarm.capture([s])` / `{ session, unwrap }` | the screen: `lines`, `text`, `cursor`, `alt_screen` |
| `swarm.rename(name)` / `{ name, session }` | rename (empty clears) |
| `swarm.meta{ set = { k = v }, session }` | set session metadata; returns it all |
| `swarm.status([s])` | program status: `state`, `headline`, `bells`, `last_exit`, `notification` |
| `swarm.kill([s])` / `{ signal = "TERM", session }` | signal the session's process (HUP by default) |
| `swarm.remove([s])` | end and drop the session |

`swarm.version`, `swarm.host` (the `--host`, or nil) and `swarm.config_path`
are there too.

## Badges

```lua
swarm.badge("deploying")                        -- the current session
swarm.badge{ session = "api", text = "3 failing", color = "red" }
swarm.badge(false)                              -- clear it
```

A badge is a short label (24 characters at most) shown after the session's
name on its tab and pane title in the app. It is session metadata (`badge`,
`badge.color`), so it stays until cleared and other scripts can read it.
`swarm.server(host).badge{…}` sets one on another host.

## Many sessions at once

```lua
swarm.broadcast{ text = "git pull", enter = true, group = "services" }
swarm.broadcast{ keys = { "ctrl+c" }, filter = function(s) return s.name:match("^test") end }
for _, hit in ipairs(swarm.find{ pattern = "FAIL%s" }) do print(hit.name, hit.line) end
for _, f in ipairs(swarm.search("connection refused")) do print(f.name, #f.hits) end
```

`swarm.broadcast{ text | keys, enter, group, sessions, filter, hosts, running }`
types into (or presses keys in) every session that fits and returns the list
(`host`, `id`, `name`). `group` matches the `group` metadata, `sessions` is a
list of names or ids, `filter` a function given each session, `hosts` a list
of hosts (`"local"` for this machine; this machine alone by default).
`running = false` includes sessions whose program has exited.

`swarm.find{ text | pattern, group, sessions, filter, hosts }` looks through
what is on each session's screen (`pattern` is a Lua pattern) and returns the
lines found (`host`, `session_id`, `name`, `line`). `swarm.search(text[, {
case_sensitive, max }])` asks the daemon to search everything it keeps of
every session's output, scrollback included, and returns `session_id`, `name`
and `hits` (`line`, `offset`) per session.

## Coding agents

```lua
local s = swarm.agent.start{ agent = "claude", cwd = "~/src/app", worktree = "fix-tests",
                             prompt = "make the failing tests pass" }
local ev = swarm.agent.wait{ session = s.id, state = { "waiting", "done" }, timeout = 1800 }
if ev and ev.state == "waiting" then
  swarm.notify{ title = s.name .. " needs you", body = ev.msg or "" }
end
print(swarm.agent.last_reply(s.id))
```

These rely on the hooks `swarmctl agents install` sets up for Claude Code and
Codex.

| Call | Does |
|---|---|
| `swarm.agent.start{ agent, cwd, prompt, args, name, worktree, branch, base, path, group, meta, env, open }` | start `claude` (default) or `codex` in a new session (group `agents`). With `worktree` (a name, or `true`) it first makes a git worktree beside the repository, `<repo>-<name>` on branch `swarm/<name>` (or `path`, `branch`, from `base`). The command line is typed into the shell once, not run again after a reboot. Returns the session. |
| `swarm.agent.state([s])` | `agent`, `state`, `kind`, `msg`, or nil when no agent is there |
| `swarm.agent.list()` | every session with an agent, with `cwd`, `worktree`, `branch` |
| `swarm.agent.send(s, text)` / `{ session, text }` | type a message to the agent and press enter |
| `swarm.agent.wait{ session, state, timeout }` | wait until the agent is in `state` (a name or list; any change when nil). Returns at once if it already is. |
| `swarm.agent.last_reply([s])` | the agent's last answer, and the whole record (`agent`, `conversation`, `cwd`, `reply`, `at_ms`) |

The `agent` event fires on each change, so `swarm.on("agent", …)` follows
every agent on the machine.

### Pipelines

```lua
local r, err = swarm.agent.pipeline({
  { name = "plan", prompt = "Plan how to split the parser into modules. Reply with the plan only." },
  { -- a list runs at once
    { name = "lexer", worktree = true, prompt = function(plan) return "Do the lexer part of this plan:\n" .. plan.reply end },
    { name = "ast",   worktree = true, prompt = function(plan) return "Do the AST part of this plan:\n" .. plan.reply end },
  },
  { name = "review", prompt = function(done) return "Review branches " .. done[1].branch .. " and " .. done[2].branch end },
}, { cwd = "~/src/parser", approve = { "permission to use Read", "permission to use Grep" }, timeout = 3600 })
```

| Call | Does |
|---|---|
| `swarm.agent.run{ …start's options, approve, timeout, … }` | start one agent and wait until it's done; returns a result |
| `swarm.agent.parallel({ def, … }, opts)` | start several at once (`worktree = true` gives each its own) and wait for all; returns the results in order |
| `swarm.agent.pipeline(steps, opts)` | run steps in order: a step is an agent's table or a list of them run at once. A `prompt` can be a function of the previous step's result (or results). Stops at the first step that fails unless `keep_going`, returning what it has and why. |
| `swarm.agent.drive(sessions, opts)` | wait on agents already started |

A result has `name`, `session`, `state` (`done`, `error`, `timeout`), `ok`,
`reply`, `worktree` and `branch`. Options (for the whole pipeline, or one step):

- `approve`: answer permission prompts. `true` approves all of them, a list of
  Lua patterns those whose message matches, a function `(ev, session)` decides.
  Otherwise the user is notified (`notify = false` to skip) or `on_waiting(ev,
  session)` is called. `max_approvals` caps how many.
- `timeout`: seconds for the step. An agent still working then is
  interrupted (Escape; `interrupt = false` leaves it) and reported as `timeout`.
- `on_done(result)`, and `on_step(i, result)` for a pipeline.
- `agent`, `cwd`, `args` as defaults for every step.

## Notifications and HTTP

```lua
swarm.notify{ title = "Build done", body = "all green" }               -- notify.via, or the desktop
swarm.notify{ via = "ntfy", topic = "my-builds", body = "failed", priority = "high" }
local r, err = swarm.http{ url = "https://api.github.com/repos/o/r/pulls", headers = { Accept = "application/json" } }
if r and r.ok then print(#r.json) end
swarm.http{ url = hook, json = { text = "deployed" } }                  -- POST
```

`swarm.notify{ title, body, via, session }` sends to each of `via` (a name or a
list; the `notify.via` setting, else `desktop`): `desktop` (Notification
Center on macOS, `notify-send` on Linux), `ntfy` (`topic`, `server`,
`priority`, `tags`, `click`), `webhook` (`url`; posts `title`, `body`,
`session` and `host` as JSON). It returns `true` (and what failed, if some
did), or nil and why when nothing got through.

`swarm.http{ url, method, headers, body | json, timeout, follow }` makes an
HTTP(S) request with curl and returns `status`, `ok`, `body`, and `json` when
the answer is JSON; nil and why when there was no answer. `json` sends a
table as JSON; the method is POST when there is a body, GET otherwise.
`timeout` is 30 s by default.

## Services

A service is a script the daemon keeps running: in a session of its own
(`service:<name>`, group `services`, not opened in the app), started again
when it fails, and after a reboot.

```lua
-- init.lua
swarm.service{ name = "notify-agents", script = "~/.config/swarm/scripts/notify-agents.lua" }
```

```
swarmctl service up                          # start what init.lua declares
swarmctl service start watcher ./watch.lua -- arg1 name=value
swarmctl service ls
swarmctl service logs watcher -n 100
swarmctl service restart watcher
swarmctl service stop watcher
```

`swarm.service{ name, script, args, all, restart }` declares one (only in
init.lua). A service hears every session unless `all = false` (`--scoped`).
`restart` is `on-failure` (the default: started again, waiting longer each
time up to a minute, unless it ended with status 0), `always` or `never`.
`swarm.services()` lists the declared ones.

## Project files

A repository can carry its own `.swarm.lua`. When a script or action runs in a
directory under it (the session's directory, or the current one), Swarm
loads it after init.lua, so its actions and services are there while you
work in that project:

```lua
-- .swarm.lua at the top of the repository
swarm.action{ name = "test", title = "Run the tests",
  run = function(ctx) swarm.new{ name = "tests", run = "cargo test" } end }
swarm.action{ name = "dev", title = "Start the dev layout", run = function() swarm.up("app-dev") end }
```

It only loads once you trust it, since it runs code on your machine:

```
swarmctl project status            # which file applies here, and whether it's trusted (--json)
swarmctl project trust             # after reading it
swarmctl project untrust
swarmctl project list
```

Trust is kept per file with a hash of its contents: a changed file is not
loaded until you trust it again. A project file can't bind keys, define modes
or change settings; those stay in init.lua.

## Command guards

```lua
-- init.lua (or a trusted .swarm.lua)
swarm.guard{ pattern = [[\brm\s+-rf\s+/(\s|$)]], action = "deny", message = "not the whole disk" }
swarm.guard{ pattern = [[git push .*(--force|-f\b)]] }                       -- asks first
swarm.guard{ text = "kubectl", when = function(cmd, ctx)
  if cmd:find("prod") then return "kubectl against prod" end                  -- the reason shown
end }
swarm.guard{ text = "terraform apply", dir = "~/src/infra", message = "did you plan?" }
```

```
# ~/.zshrc (or ~/.bashrc, bash 4 or later; or config.fish with `| source`)
eval "$(swarmctl guard init zsh)"
```

Before the shell runs a command line, it asks `swarmctl guard check`. A guard
matches by `pattern` (a regular expression) or `text`, optionally only under
`dir` (a folder or a list), and only if `when(cmd, ctx)` returns true or a
message (`ctx` has `cwd`, `session_id`, `match`). `action`:
`confirm` (the default: "Run it anyway? [y/N]"), `deny`, or `warn` (prints the
message and runs it). In zsh and fish a stopped line stays in the editor; in
bash it goes to the history.

`swarmctl guard check -- <line>` exits 0 (run it), 2 (ask) or 3 (don't), with
the reasons on standard error (`--json` for both, `--ask` to ask on the
terminal itself). `swarmctl guard ls` lists the guards that apply here. Guards
are a seatbelt for slips, not a sandbox: a script can always run what it likes.

## Packages

```
swarmctl pkg add github:someone/swarm-k8s      # or @v1.2, gitlab:…, codeberg:…, a git URL
swarmctl pkg ls
swarmctl pkg update [name]
swarmctl pkg rm k8s
```

```lua
local k8s = swarm.require("k8s")              -- the package's init.lua
local prompt = swarm.require("k8s/prompt")    -- prompt.lua (or prompt/init.lua) in it
```

`pkg add` clones the repository into Swarm's state folder and lists its Lua
files: read them, since adding a package is trusting it. A `swarm-` prefix is
dropped from the name (`--name` picks another). `swarm.require` loads a
package only as it was in the commit you added or last updated to: another
commit is refused until `swarmctl pkg update` takes it, and so is a file that
was edited. A module is loaded
once per script and gets its name as `...`.

## Coding agents through MCP

`swarmctl mcp` is a Model Context Protocol server, so Claude Code, Codex and
other agents can use Swarm:

```
claude mcp add swarm -- swarmctl mcp
codex mcp add swarm -- swarmctl mcp
```

| Tool | Does |
|---|---|
| `list_sessions` | sessions, with their folder, state and agent |
| `read_screen` | what a session shows |
| `send_text`, `send_keys` | type into a session, press keys |
| `start_session` | a new tab, optionally running a command |
| `run_command` | run a command in a tab of its own, wait, and return its exit code and output |
| `wait_for_output` | wait for a line in a session |
| `search_output` | search every session's scrollback |
| `list_actions`, `run_action` | your init.lua and project actions |
| `list_agents`, `agent_reply` | the other agents and their last replies |
| `notify` | notify you |

Each tool runs as `swarmctl do` would, as you, so an agent that can call them
can do what your scripts can.

## Status segments

```lua
-- init.lua
swarm.segment{ name = "git", label = "", align = "left" }
swarm.segment{ name = "ci" }

-- a service that keeps them current
swarm.segment_every("git", 5, function(s)
  local r = swarm.exec({ "git", "branch", "--show-current" }, { cwd = s.cwd })
  return r.ok and r.stdout:gsub("%s+$", "") or nil
end)
swarm.segment{ session = "api", name = "ci", text = "passing" }
```

The app shows a session's segments in its pane header, after its name and
badge: left-aligned ones first, then the rest, each in the order init.lua
declares them (with `label` in front). In a script, `swarm.segment{ name, text,
session }` (or `swarm.segment(name, text[, session])`) sets one and a nil text
clears it; it is session metadata (`segment.<name>`), so a segment set
without declaring it shows too. `swarm.segment_every(name, seconds, fn)` sets
it on each running session to `fn(session)` every so often, only when it
changes, and returns a timer id.

## Links in output

```lua
-- init.lua
swarm.link{ pattern = [[#(\d+)]], url = "https://github.com/me/app/issues/$1" }
swarm.link{ pattern = [[(?:--> )?([\w./-]+\.rs):(\d+):(\d+)]] }          -- opens the file at line and column
swarm.link{ pattern = [[\b[A-Z]+-\d+\b]], action = "open_ticket" }        -- runs an action
```

Text in a terminal that matches a rule becomes a link, opened the way the
app opens URLs. `url` is opened with `$0`…`$9` replaced by the
match and its groups; it must start with `https://` or `http://`. With
`action`, the action runs with `{ match = …, groups = { ["0"] = …, … } }` as
its arguments and `ctx.origin` `link`. With neither, `$1` (or the whole match)
is a file, relative to the session's folder, opened in your editor at line
`$2` and column `$3`. Rules are matched in order, one terminal row at a
time; the app's own URL and file detection still apply elsewhere. Links
come from init.lua only.
