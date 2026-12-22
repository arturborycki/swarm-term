# Lua configuration and automation

Swarm has one Lua file for configuration, `init.lua`, and runs Lua scripts
against your sessions with `swarmctl do`. Both use the `swarm` table.

```lua
-- ~/.config/swarm/init.lua
swarm.bind("ctrl+g>n", "tab.new")                       -- a key sequence
swarm.action{ name = "dev", title = "Start Dev Server", -- in the command palette
  run = function() swarm.new{ name = "dev", cwd = "~/src/web", run = "npm run dev" } end }
```

```
$ swarmctl config check                                  # what it sets up, and any mistakes
$ swarmctl do dev                                        # run an action
$ swarmctl do -e 'return #swarm.sessions()'              # or any Lua
$ swarmctl repl                                          # or try things out live
$ swarmctl config types                                  # completion and checks in your editor
```

| To… | See |
|---|---|
| bind keys, make modes and your own actions | [Key bindings](#key-bindings), [Custom actions](#custom-actions) |
| react to what happens in sessions | [Events](#events), [Watching output](#watching-output), [Watching files](#watching-files), [Timers](#timers) |
| open, split, focus and type into sessions | [Sessions](#sessions), [The app](#the-app), [Layouts](#layouts), [Workspaces](#workspaces) |
| run commands and tests | [Running commands](#running-commands), [Test results](#test-results), [Development servers](#development-servers) |
| start coding agents and wait on them | [Coding agents](#coding-agents), [Pipelines](#pipelines), [Coding agents through MCP](#coding-agents-through-mcp) |
| be told, or tell others | [Notifications and HTTP](#notifications-and-http), [Webhooks](#webhooks), [Asking Claude](#asking-claude) |
| show things in the app | [Badges](#badges), [Status segments](#status-segments), [Links in output](#links-in-output), [Panels](#panels) |
| keep a script running | [Services](#services) |
| stay safe | [Secrets](#secrets), [Command guards](#command-guards), [Project files](#project-files) |

The app loads `init.lua` when it starts and whenever it, or a Lua file beside
it, changes; "Reload configuration (init.lua)" in the palette does it on
demand and reports the result. `swarmctl` on Linux hosts is built without Lua:
run scripts on the Mac, with `--host` to reach a host.

## The file

`$SWARM_CONFIG` if set, else `$XDG_CONFIG_HOME/swarm/init.lua`, else
`~/.config/swarm/init.lua`. `swarmctl config path` prints it. **Swarm → Open
Configuration (init.lua)**, also in the command palette, opens it in your
editor, and makes it with a few commented examples if there is none. The
editor is the one chosen in Settings → Editor and Code Review, which can be
Swarm's own.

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

### In your editor

```
$ swarmctl config types
wrote /Users/you/.config/swarm/types/swarm.lua
wrote /Users/you/.config/swarm/.luarc.json
```

An editor that uses the Lua language server (the Lua extension for VS Code,
`lua_ls` in Neovim, and others) then completes `swarm.…` calls and their
options and points out mistakes in files under that folder. For scripts kept
elsewhere, add the `types` folder to that project's `workspace.library`. Run it
again after an update of Swarm. A `.luarc.json` of your own is left alone.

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

### The app's actions

| Name | Does |
|---|---|
| `tab.new`, `tab.close`, `tab.rename` | a new tab; close or rename this one |
| `tab.next`, `tab.previous` (`tab.prev`) | the tab beside this one |
| `tab.goto` | tab number `index`: 1 to 8, or -1 for the last |
| `pane.split` | split, towards `direction`: `left`, `right`, `up` or `down` |
| `pane.focus` (`pane.navigate`) | the pane in that `direction` |
| `pane.next`, `pane.previous` (`pane.prev`) | the next or previous pane |
| `pane.resize` | move this pane's divider in a `direction` |
| `pane.zoom` | fill the tab with this pane, and back |
| `pane.close`, `pane.rename`, `pane.find`, `pane.clear` | close, rename, search or clear this pane |
| `pane.hints` | label the links, paths and commits on screen, to open or copy one by typing its letters |
| `pane.send_key` | press `key` (`ctrl+c`, `enter`, `alt+b`…) in this pane, at the prompt too |
| `session.new`, `session.switch` (`session.open`) | a new session; the session picker |
| `host.connect` | Connect to Host |
| `window.new`, `window.close` | a new window; close this one |
| `panel.toggle` | show or hide script panels |
| `font.bigger`, `font.smaller`, `font.reset` | the text size |
| `settings.open`, `config.reload` | Settings; load `init.lua` again |
| `client.mode.enter`, `client.mode.exit`, `client.mode.exit_all` | a key mode: `name`, and `once = true` to leave after one key |

`client.tab.…` and `client.window.new` work too. Any other action of the app
goes by its name in the keyboard shortcuts file, which has a `:`
(`workspace:toggle_command_palette`).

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
it). `swarm.run(name, args)` (or `swarm.invoke`) runs one action from another or from a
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
| `agents.limit` | how many agents work at once (3) before tasks in the queue wait |
| `resume.defaults` | `false` turns off the built-in resume rules |
| `resume.trust.<agent>` | `false` never resumes that agent, or any other program by its name; `true` turns its rule back on |
| `resume.trust.<agent>.dir` | a folder (or list): resume only there and below |
| `notify.via` | `"desktop"`, `"ntfy"`, `"webhook"`, or a list: where `swarm.notify` goes by default |
| `notify.ntfy.topic`, `notify.ntfy.server`, `notify.ntfy.token` | the ntfy topic, server (`https://ntfy.sh` by default) and access token |
| `notify.webhook.url` | where `swarm.notify` posts its JSON |
| `notify.quiet` | quiet hours, such as `"22:00-08:00"`: desktop and ntfy notifications wait |
| `notify.unfocused` | `true`: none about a session that is on screen in front of you |
| `notify.digest` | `true`: while you're in another app, only what needs you; one summary of the rest when you're back |
| `notify.long_command` | seconds: the app notifies you when a command that took longer ends out of sight (`false`: never) |
| `ask.model` | the model `swarm.ask` uses |
| `ask.command` | a command (a list of words) that answers `swarm.ask` instead of Claude Code |

## Resume rules

With `swarmctl agents install` and `swarmctl daemon restore on`, a coding
agent comes back after a reboot in the conversation it was in. When Claude
Code, Codex or OpenCode reports to its session, the session's command to run again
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
| `codex` | `codex resume <id>` |
| `opencode` | `opencode --session <id>` |

Pi and newer versions of Codex say themselves how to resume them, as below.

```lua
swarm.set("resume.trust.claude.dir", "~/code")   -- only in projects under ~/code
swarm.set("resume.trust.codex", false)           -- never Codex
swarm.set("resume.trust.nvim", false)            -- another program, by its name
```

Programs that speak the Program Resume Protocol (OSC 7577) say themselves how
to bring them back, and need no rule: an editor can name the session file to
open again, for instance. The command they give wins over the rules above, and
one you set yourself wins over both. The same settings allow or refuse them.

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
| `panel` | | `panel`, `item`, `button`: a click in a script's panel (below) |
| `app` | | `name`, and what the app sent: other app events (`started`: an app connected) |
| `agent` | `agent_status` | `agent` (`claude`, `codex`, …), `state` (`working`, `waiting`, `done`, `error`, `idle`), `kind`, `msg`: a coding agent's state changed |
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
`debounce` (seconds without a change that end a batch, 0.2 by default), `ignore` (globs;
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
`swarm.app.queue` waits until the action that queued it has returned. `swarm.app.actions()` lists the names: those under
[The app's actions](#the-apps-actions), `pane.open` (show `session` in a pane: `direction`,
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

`swarm.version`, `swarm.host` (the `--host`, or nil), `swarm.platform` (`macos`
or `linux`) and `swarm.config_path` are there too. `swarm.quote(text)` quotes
text for a shell: `swarm.send{ text = "cd " .. swarm.quote(dir), enter = true }`.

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

Claude Code, Codex, OpenCode and Pi report their state, replies and token use
once `swarmctl agents install` has set them up (their state alone comes from Codex
0.163 and Pi 1.1 or later without it). [Other agents](#other-agents) count too when they report it
themselves.

| Call | Does |
|---|---|
| `swarm.agent.start{ agent, cwd, prompt, args, name, worktree, branch, base, path, group, meta, env, open, quiet }` | start `claude` (default), `codex`, `opencode`, `pi` or another agent's command in a new session (group `agents`). With `worktree` (a name, or `true`) it first makes a git worktree beside the repository, `<repo>-<name>` on branch `swarm/<name>` (or `path`, `branch`, from `base`). The command line is typed into the shell once, not run again after a reboot. With `quiet = true` the session notifies only when the agent needs you or fails, not when it finishes. Returns the session. |
| `swarm.agent.finish(s[, opts])` | end the agent's session and take its worktree away (see [Worktrees](#worktrees)) |
| `swarm.agent.changes(s)` | what it did in its worktree: the branch, its base, commits and uncommitted files |
| `swarm.agent.merge(s[, opts])` | merge its branch into the one it started from and finish it (see [Worktrees](#worktrees)) |
| `swarm.agent.discard(s[, opts])` | end it and delete its worktree and branch, whatever is in them |
| `swarm.agent.check(s)`, `swarm.agent.checked(s)` | run the check of its worktree, or read how the last one went (see [Checks](#checks-and-pull-requests)) |
| `swarm.agent.pr(s[, { title, body, base, draft }])` | push its branch and open a pull request with `gh`, or update the one it has |
| `swarm.agent.race{ agents = { "claude", "codex" }, prompt, … }` | several agents on one task, each in its own worktree; `rivals(s)` are the others, and `keep(s)` merges one and deletes the others' work |
| `swarm.agent.overlaps()` | by session id, the other agents that changed the same files: `{ name, session, files }` |
| `swarm.agent.usage(s)` | tokens as of its last turn: `context`, `window` (Codex and Pi), `output`, `input`, `cached`, `model`, and a `summary` |
| `swarm.agent.queue{ prompt, agent, cwd, name, here }` | add a task to the [queue](#the-queue); `queued()`, `unqueue(id)`, `start_queued(id)`, `run_queue()`, `pause_queue(on)` and `queue_paused()` work on it |
| `swarm.agent.name_for(task[, cwd])` | a short name for a task, such as `fix-login-test`; with a folder (or `true`, this one), one not taken in that repository |
| `swarm.agent.state([s])` | `agent`, `state`, `kind`, `msg`, or nil when no agent is there |
| `swarm.agent.list()` | every session with an agent, with `cwd`, `worktree`, `branch` |
| `swarm.agent.send(s, text)` / `{ session, text }` | type a message to the agent and press enter |
| `swarm.agent.wait{ session, state, timeout }` | wait until the agent is in `state` (a name or list; any change when nil). Returns at once if it already is. |
| `swarm.agent.last_reply([s])` | the agent's last answer, and the whole record (`agent`, `conversation`, `cwd`, `reply`, `at_ms`) |

The `agent` event fires on each change, so `swarm.on("agent", …)` follows
every agent on the machine. `swarm.meta{ session = s, set = { quiet = "1" } }`
makes any session quiet.

### Worktrees

A new worktree has only what's in git: no installed dependencies, no `.env`.
Say once how to prepare one, in init.lua or a trusted `.swarm.lua`:

```lua
-- .swarm.lua at the top of the repository
swarm.agent.worktrees{
  copy     = { ".env", "config/local.json" },   -- files git leaves out, from the repository
  setup    = "npm ci",                           -- runs in the agent's session before it starts
  port     = true,                               -- sets PORT to a free one
  check    = "npm test",                         -- says whether the work is good
  teardown = "docker compose down -v",           -- runs before the worktree is removed
}
```

`base` sets what branches start from. In init.lua, `dir` limits it to the
repositories under a folder; a `.swarm.lua` speaks for its own repository.
The same options work in `swarm.agent.start`, which win (`false` turns one
off). `setup` and `teardown` are shell commands run in the worktree, with
`SWARM_REPO` set to the repository. `setup` shows as the agent working; if it
fails, the agent isn't started and its state is `error`.

```lua
local r = swarm.agent.run{ worktree = "fix-login", prompt = "fix the login test" }
-- … look at the branch, merge it …
local done, why = swarm.agent.finish(r)
if not done then print(why) end        -- "uncommitted changes in …"
```

`swarm.agent.finish(s)` takes a session, or a result, and ends the session,
runs `teardown` and removes the worktree. It refuses while there are
uncommitted changes, unless `force = true`, which throws them away. The branch
goes only if its commits are merged; otherwise it stays. It returns
`worktree`, `branch` and `branch_deleted`, or nil and why.

`swarm.agent.merge(s)` first merges the branch into the one it started from, in
the repository's own checkout, and never pushes. It refuses while the agent is
working, has uncommitted files, or the checkout is on another branch, and undoes a merge that
conflicts. `swarm.agent.discard(s)` throws the work away: worktree, branch
and commits that were never merged. It doesn't ask, so ask first.

From a shell, `swarmctl agent fix the login test` starts Claude Code on a task
in a worktree and tab named after it (`--agent codex` for another agent,
`--agent claude,codex` for both on the same task, `--here` to work in the folder
itself). **File → New Agent…** (⌃⌘A) does the same in the app.

### Checks and pull requests

`check` is a shell command that passes when an agent's work is good, such as the
tests. The agent board runs it in the worktree when the agent is done, with
your shell's setup, `SWARM_REPO` and `PORT`, and shows how it went:
"check passed" or, for test runners it knows, "3 failed". **Send Failures**
gives the agent the end of the output to fix. `swarm.agent.check(s)` runs it
from a script and returns `ok`, `summary` and `output`;
`swarm.agent.checked(s)` is the last result, and its `current` is false once
the files changed.

`swarm.agent.merge(s)` refuses an agent whose check hasn't passed on the files
as they are, unless `unchecked = true`. It checks the agent's branch, not the
result of merging it.

`swarm.agent.pr(s)` pushes the branch to `origin` and opens a pull request with
the [GitHub CLI](https://cli.github.com), titled after the commit or the task.
Called again, it pushes the new commits.

```lua
local r = swarm.agent.run{ worktree = "fix-login", prompt = "fix the login test, then commit" }
local c = swarm.agent.check(r)
if c and not c.ok then swarm.agent.send(r.session.id, "The tests fail:\n" .. c.output) end
```

### The queue

Tasks can wait until there's an agent's place for them: `swarmctl agent
--queue fix the login test`, **Add to Queue** in New Agent, or
`swarm.agent.queue`. The agent board starts them in order while fewer than
`agents.limit` (3) agents on this machine are working or waiting for you.

```
swarmctl queue                     # what's waiting
swarmctl queue add tasks.txt       # one task per line; -a codex, --cwd DIR
swarmctl queue start 3             # now, whatever the limit
swarmctl queue rm 3
swarmctl queue pause               # none starts on its own; resume goes on
swarmctl queue run                 # without the board, until all have started
```

**Pause Queue** on the board does the same as `swarmctl queue pause`: tasks then
wait until you press **Start Now** on one or **Resume Queue**.

A task that couldn't start stays, with the reason. The queue, and whether
it's paused, is kept across restarts.

### Other agents

Any program that reports its state with the [Program Status
Protocol](https://swarm-term.com/docs/#program-status) (OSC 7501) can be
followed like Claude Code. Swarm knows `gemini`, `cursor-agent`,
`copilot`, `amp`, `aider` and `goose` by name, if they report, and takes
whatever `swarm.agent.start{ agent = "…" }` started for an agent. For another
one:

```lua
-- init.lua
swarm.agent.define{ name = "myagent", app = "my-agent-cli", command = "~/bin/myagent --chat",
                    approve = { "y", "enter" }, stop = "ctrl+c" }
```

`app` is the name it reports (a list for several; `name` by default),
`command` what `swarm.agent.start` types, `approve` the keys that answer yes
to a permission prompt and `stop` those that interrupt it (Escape by default).
Without `approve`, the agent board has no Approve button for it and `approve`
rules leave its prompts to you.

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
- `quiet`: on by default here, since the script gets the result: a helper
  notifies when it needs you or fails, not when it finishes. `quiet = false`
  for every notification.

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

When the app runs it shows the desktop ones itself, so a click opens the
session. `notify.quiet`, `notify.unfocused` and `notify.digest` (see Settings)
hold some back; the app's own notifications follow them too. What was held is
summed up in one notification when you're back or quiet hours end.
`urgent = true` gets through whatever the settings say. Quiet hours don't
apply to webhooks.

`swarm.http{ url, method, headers, body | json, timeout, follow }` makes an
HTTP(S) request with curl and returns `status`, `ok`, `body`, and `json` when
the answer is JSON; nil and why when there was no answer. `json` sends a
table as JSON; the method is POST when there is a body, GET otherwise.
`timeout` is 30 s by default.

## Webhooks

`swarm.serve` listens for HTTP requests and gives each to a function, so CI,
GitHub or a script on another machine can call in:

```lua
-- ~/.config/swarm/scripts/ci.lua, run with swarmctl service start ci …
swarm.serve({ port = 8787, path = "/github", github_secret = assert(swarm.secret("keychain:swarm-github")) }, function(req)
  local run = req.json and req.json.workflow_run
  if req.event ~= "workflow_run" or run.status ~= "completed" then return end
  local ok = run.conclusion == "success"
  swarm.badge{ session = "api", text = ok and "CI passed" or "CI failed", color = ok and "green" or "red" }
  if not ok then
    swarm.new{ name = "CI log", cwd = "~/src/api", run = "gh run view " .. math.tointeger(run.id) .. " --log-failed" }
    swarm.notify{ title = "CI failed", body = run.head_commit.message, session = "api" }
  end
end)
```

`swarm.serve(opts, fn)`: `port` (0 picks a free one), `host` (`127.0.0.1` by
default), `path` (only that one), `max_body` (1 MB), and what a request must
prove itself with: `token` (sent as `Authorization: Bearer …`,
`X-Swarm-Token` or `X-Gitlab-Token`) or `github_secret` (GitHub's signature is
checked). One of the two is required, on this machine too: any web page you
open can send requests to `127.0.0.1`. A request without it gets 401 and never
reaches the function.

`req` has `method`, `path`, `query`, `headers` (names in lowercase), `body`,
`json` when the body is JSON, and `event` (GitHub's or GitLab's). What the
function returns is the answer: nothing (204), text, or `{ status, body | json,
headers }`. It returns `{ id, port, url, stop() }`.

GitHub has to reach your Mac: `gh webhook forward --repo me/api
--events workflow_run --url http://127.0.0.1:8787/github --secret …` does that
without opening a port (so does a tunnel). Listening on another `host` sends
requests, tokens included, unencrypted.

## Test results

```
$ swarmctl test cargo test          # runs it, counts, shows "2 failed" on the tab
2 failed, 40 passed
  src/parser.rs:88: parser::nested — assertion `left == right` failed
  src/lexer.rs:12: lexer::utf8 — called `Option::unwrap()` on a `None` value
$ swarmctl test --failed            # only those two
```

It understands cargo (nextest too), pytest, jest, vitest and go test, ends with
the command's own status, and remembers the last run per folder: without a
command it runs that one again. Each failure starts with `file:line`, which
the app turns into a link.

| Call | Does |
|---|---|
| `swarm.tests.run(cmd, { cwd, session, env, timeout, format, badge })` | run a command in the session's folder and read its results; the count goes on the session's tab unless `badge = false`. nil and why when there are none in the output. |
| `swarm.tests.parse(text[, format])` | results from text you have |
| `swarm.tests.rerun(results[, cmd])` | the command that runs only the failed ones again, or nil |

Results have `ok`, `passed`, `failed`, `skipped`, `summary`, `format`, `list`
(a line per failure) and `failures` (`name`, `file`, `line`, `message`; a build
that failed is one called `build`); from `run` also `cmd`, `code` and `output`.

```lua
swarm.watch_files({ "src/**/*.rs" }, function()
  local r = swarm.tests.run("cargo test")
  if r and not r.ok then swarm.notify{ title = r.summary, body = r.list[1] } end
end)
```

## Workspaces

A workspace is a snapshot of the tabs open in the app: their panes, folders
and the commands running in them.

```
$ swarmctl workspace save api
saved api: 5 sessions in 3 tabs
$ swarmctl workspace restore api        # new sessions, the same commands (--no-run leaves them out)
$ swarmctl workspace ls
```

In Lua: `swarm.workspace.save(name)`, `.restore(name[, { run = false }])` (the
sessions), `.list()`, `.get(name)` and `.remove(name)`. A coding agent that
Swarm can resume comes back in its conversation. On another host only commands
set to run again after a reboot are known. Panes come back each split off the
one before, so a complicated arrangement may look different. Saved command
lines can have tokens in them: the files (in Swarm's state folder) are readable
by you only.

`swarm.app.tabs()` is what `save` uses: the app's windows, front one first,
each with `tabs`, each with `panes` (`session`, `host`, `name`, `split`).

## Secrets

Environment variables for a project, read from the Keychain or 1Password when
a shell enters its folder and dropped when it leaves:

```lua
-- init.lua
swarm.secrets{ dir = "~/src/api", env = {
  DATABASE_URL = "keychain:api-db",                -- or keychain:NAME/ACCOUNT
  STRIPE_KEY   = "op://Development/Stripe/key",    -- 1Password, through its op command
} }
```

```
# ~/.zshrc (or ~/.bashrc; or config.fish with `| source`)
eval "$(swarmctl secrets init zsh)"
```

The values are never typed, printed or written to a file, so they're in neither
scrollback nor history; programs you start there can read them, as with any
environment variable. A trusted `.swarm.lua` can declare them for its own
folder (without `dir`). `swarmctl secrets set NAME` saves one in the Keychain,
typed at a hidden prompt; `secrets ls` shows what applies here, never the
values; `secrets run -- cmd` runs one command with them.

In scripts, `swarm.secret("keychain:name")` returns a value (or nil and why),
and `swarm.secrets_env([dir])` a folder's as a table for `env`:
`swarm.new{ cwd = dir, env = swarm.secrets_env(dir) }`. Don't print them or
pass them in a command line.

## Development servers

```lua
-- init.lua (or a trusted .swarm.lua)
swarm.port{ port = 3000, name = "web", path = "/login", open = true }
```

Named ports show by name in Go to Anything and `swarmctl ports`. `open = true`
opens the page in the browser when the server starts, while a script with
`swarm.dev_servers()` runs (a service, say); `swarm.dev_servers(fn)` also calls
`fn(port)` for each one that starts.

`swarm.ports([session])` lists what sessions listen on (`port`, `pid`,
`program`, `name`, `url`, `session_id`). `swarm.free_port(3000)`, or `swarmctl
ports --free 3000`, stops whatever of yours holds a port, in a session or not;
`{ force = true }` (`--force`) kills it if it doesn't end when asked. With
nothing of yours there it returns `nil` and why, as it does when it can't look
(on a Mac without `lsof`).
`swarm.open(url)` opens a web address in the browser.

## Asking Claude

```lua
swarm.action{ name = "explain", title = "Explain This Error", run = function(ctx)
  local answer, why = swarm.ask{ prompt = "What went wrong, and what fixes it?", session = ctx.session_id, lines = 100 }
  swarm.notify{ title = "Claude", body = answer or why, session = ctx.session_id, urgent = true }
end }
```

`swarm.ask(prompt)` or `swarm.ask{ prompt, session, lines, text, model, timeout
}` returns the answer, or nil and why. It sends what `session` shows, its last
`lines`, or `text` along with the question. From a shell: `swarmctl ask why did
this fail` (the session it runs in), or `make 2>&1 | swarmctl ask`.

It runs Claude Code (`claude -p`) with your login, so there's no API key to set
up; it needs `claude` on the PATH and counts towards your plan. Claude gets no
tools, so it can only answer. **The text you include leaves your machine**:
mind what is on the screen. `swarm.set("ask.command", { "llm" })` sends it to
another program instead, on standard input.

## Panels

A script can draw a list with buttons beside your sessions:

```lua
swarm.panel{ name = "deploys", title = "Deploys",
  items = {
    { id = "api", text = "api", detail = "waiting for approval", color = "yellow", session = "api", buttons = { "Deploy", "Skip" } },
    { id = "web", text = "web", detail = "deployed 5 min ago", color = "green" },
  },
  on_click = function(ev) print(ev.item, ev.button) end }
```

Call it again with the same `name` to change it; `swarm.panel(name, false)`
takes it away, and so does the end of the script. An item has `text`, `detail`,
`color` (`red`, `green`, `yellow`, `blue`, `magenta`, `cyan`), `session` (a
click shows it) and up to six `buttons`: labels, or `{ id, label, input }`.
`on_click(ev)` gets `ev.item` and `ev.button` (nil for the item itself). A
button with an `input`, a placeholder, asks for text first, which is `ev.input`.
"Show or hide script panels" is in the palette, and `panel.toggle` is its name
for a key.

`swarm.agent.board()` is a panel of the coding agents on this machine, with
buttons to approve, stop and reply to them, and to review, merge or discard what
one did in its worktree. It also runs the [queue](#the-queue). **View → Agent Board** shows it without a script, with one for
each connected host that has agents, and keeps it on until you turn it off;
`swarmctl board` shows it until Ctrl-C (`--hide-empty`: no panel while there are
no agents). A script can also draw it, with a title of its own, say:

```lua
-- ~/.config/swarm/scripts/board.lua; in init.lua:
-- swarm.service{ name = "board", script = "~/.config/swarm/scripts/board.lua" }
swarm.agent.board{ title = "Helpers" }
```

## Trying things out

`swarmctl repl` is a Lua prompt connected to your sessions. It shows what each
line returns (`_` is the last answer), completes `swarm.…` names with Tab and
keeps its history. Timers and handlers you set run while it waits; they hear
every session. `local` variables last one line. Ctrl-D leaves.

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

It only loads once you trust it, since it runs code on your machine. Running
one of its actions before that says so:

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
