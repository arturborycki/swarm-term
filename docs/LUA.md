# Lua configuration and automation

Swarm has one Lua file for configuration, `init.lua`, and runs Lua scripts
against your sessions with `swarmctl do`. Both use the `swarm` table.

Status: `swarmctl` loads and checks `init.lua`, runs custom actions and runs
scripts with event handlers and timers. The app loads `init.lua` when it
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
is active: `swarm.bind("resize/left", "pane.resize", { direction = "left" })`.
A mode exists once a key is bound in it. `swarm.mode("resize", { exclusive =
true })` makes keys it doesn't bind do nothing while it's active.
`swarm.unbind("resize/left")` blocks the key in the mode, and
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

`run` gets `ctx` (`session_id`, `host`, `origin`: `api` or `script`) and
`args`. From the app, an action acts on the focused session. What it returns is
printed as JSON. `swarm.run(name, args)` runs one action from another or from a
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
`selected`. At least one item and at most 2,000. `timeout` is in seconds: 300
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
swarmctl do script.lua [words…] [-s session] [--all] [--for 10m] [--fail-fast]
```

The script runs top to bottom. If it called `swarm.on` or set a timer it keeps
running, calling handlers one at a time, until:

- a handler calls `swarm.stop(code)` (the exit status, 0 by default);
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
| `*` | | every event |

### Timers

`swarm.after(seconds, fn)` and `swarm.every(seconds, fn)` return an id for
`swarm.cancel(id)`. `swarm.sleep(seconds)` waits without blocking other work.

## Sessions

Each takes the session as `session = "id, id prefix or name"` in its table (or
a plain string where noted) and otherwise acts on the current one.

| Call | Does |
|---|---|
| `swarm.sessions()` | every session, as tables (`id`, `name`, `title`, `cwd`, `command`, `state`, `exit_code`, `foreground`, `meta`, …) |
| `swarm.session([s])` | one session, or nil |
| `swarm.new{ name, cwd, command, run, env, group, meta, open }` | start a session. `command`: a list (argv) or a string for `sh -c`; `run`: a line typed into the shell once it's ready, and run again after a reboot. `open = false` keeps it out of the app's tabs. |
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
