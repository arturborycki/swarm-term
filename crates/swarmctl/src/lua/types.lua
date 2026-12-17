---@meta
-- The swarm table, for editors that use the Lua language server (LuaLS): completion, the
-- arguments of each call, and warnings about mistakes. Written by `swarmctl config types`,
-- which replaces this file: don't edit it. The reference: https://swarm-term.com/docs/lua/

---@alias swarm.SessionRef string A session's id, the start of its id, or its name.
---@alias swarm.Color "red"|"green"|"yellow"|"blue"|"magenta"|"cyan"
---@alias swarm.Direction "left"|"right"|"up"|"down"
---@alias swarm.AgentState "working"|"waiting"|"done"|"error"|"idle"
---@alias swarm.EventName "created"|"removed"|"exited"|"renamed"|"title"|"cwd"|"foreground"|"attached"|"detached"|"status"|"bell"|"notification"|"command"|"resized"|"ports"|"focus"|"keymap"|"panel"|"app"|"agent"|"output"|"*"
---@alias swarm.AppAction "tab.new"|"tab.close"|"tab.rename"|"tab.next"|"tab.previous"|"tab.goto"|"pane.split"|"pane.focus"|"pane.next"|"pane.previous"|"pane.resize"|"pane.zoom"|"pane.close"|"pane.rename"|"pane.find"|"pane.hints"|"pane.clear"|"pane.send_key"|"session.new"|"session.switch"|"host.connect"|"window.new"|"window.close"|"panel.toggle"|"review.open"|"font.bigger"|"font.smaller"|"font.reset"|"settings.open"|"config.reload"|"client.mode.enter"|"client.mode.exit"|"client.mode.exit_all"
---@alias swarm.Setting "keys.prefix"|"keys.defaults"|"resume.defaults"|"notify.via"|"notify.ntfy.topic"|"notify.ntfy.server"|"notify.ntfy.token"|"notify.webhook.url"|"notify.quiet"|"notify.unfocused"|"notify.digest"|"notify.long_command"|"ask.model"|"ask.command"

---@class swarm.Session
---@field id string
---@field name string?
---@field title string
---@field cwd string?
---@field command string[]
---@field state "running"|"exited"|string
---@field exit_code integer?
---@field foreground string? The program running in it, if not its shell.
---@field meta table<string, string>
---@field host string?

---@class swarm.Context
---@field session_id string?
---@field session_name string?
---@field host string?
---@field app_id string?
---@field origin "api"|"key"|"palette"|"app"|"script"|"event"|"link"|string
---@field keybinding string?

---What happened. Which fields are there depends on the event.
---@class swarm.Event
---@field type string
---@field session_id string?
---@field text string
---@field [string] any

---@class swarm.OutputEvent: swarm.Event
---@field line string
---@field match string
---@field groups table<integer, string>
---@field named table<string, string>
---@field partial boolean The line hasn't ended yet (a prompt).

---@class swarm.AgentStatus
---@field agent string
---@field state swarm.AgentState
---@field kind string? What it waits for: permission, question or auth.
---@field msg string?
---@field session_id string
---@field name string?
---@field cwd string?
---@field worktree string?
---@field branch string?
---@field task string? What it was asked to do.

---@class swarm.ExecResult
---@field ok boolean
---@field code integer?
---@field signal integer?
---@field stdout string
---@field stderr string
---@field timed_out boolean
---@field pid integer

---@class swarm.ExecOptions
---@field cwd string?
---@field env table<string, string|false>? false removes a variable.
---@field clear_env boolean?
---@field stdin string|true?
---@field timeout number? Seconds.
---@field stdout? false|fun(chunk: string)
---@field stderr? false|fun(chunk: string)
---@field detach boolean? Keeps running when the script ends.

---@class swarm.ExecHandle
---@field pid integer
---@field wait fun(self: swarm.ExecHandle, seconds?: number): swarm.ExecResult?
---@field running fun(self: swarm.ExecHandle): boolean
---@field write fun(self: swarm.ExecHandle, text: string)
---@field close_stdin fun(self: swarm.ExecHandle)
---@field kill fun(self: swarm.ExecHandle, signal?: string)

---@class swarm.NewOptions
---@field name string?
---@field cwd string?
---@field command string|string[]? The program, instead of your shell.
---@field run string? Typed into the shell once it's ready, and again after a reboot.
---@field env table<string, string>?
---@field group string?
---@field meta table<string, string>?
---@field open boolean? false keeps it out of the app's tabs.

---@class swarm.SplitOptions: swarm.NewOptions
---@field direction swarm.Direction?
---@field focus boolean?
---@field beside swarm.SessionRef?

---@class swarm.ActionOptions
---@field name string
---@field title string?
---@field description string?
---@field category string?
---@field keywords string[]?
---@field args table<string, string>? "string", "number", "integer", "boolean", "object", "array" or "any"; a ? makes it optional.
---@field repeats boolean?
---@field run fun(ctx: swarm.Context, args: table): any

---@class swarm.WorktreeOptions
---@field copy string|string[]? Files git leaves out, copied from the repository (".env").
---@field setup string|false? A shell command run before the agent starts.
---@field check string|false? A shell command that says whether an agent's work is good: the tests, say.
---@field teardown string|false? A shell command run before the worktree is removed.
---@field port boolean|integer? Sets PORT: a free one, or this one.
---@field base string? What the branch starts from.

---@class swarm.AgentOptions: swarm.WorktreeOptions
---@field agent string? "claude" unless given.
---@field prompt string?
---@field cwd string?
---@field args string[]?
---@field name string?
---@field worktree string|boolean? A git worktree of its own, by this name.
---@field branch string?
---@field path string?
---@field group string?
---@field meta table<string, string>?
---@field env table<string, string>?
---@field open boolean?
---@field quiet boolean? Notify only when it needs you or fails.

---@class swarm.DriveOptions
---@field approve? true|string[]|fun(ev: swarm.Event, session: swarm.Session): boolean
---@field max_approvals integer?
---@field timeout number?
---@field on_waiting? fun(ev: swarm.Event, session: swarm.Session)
---@field on_done? fun(result: swarm.AgentResult)
---@field notify boolean?
---@field interrupt boolean?

---@class swarm.RunOptions: swarm.AgentOptions, swarm.DriveOptions

---@class swarm.AgentResult
---@field session swarm.Session
---@field name string
---@field state "done"|"error"|"timeout"
---@field ok boolean
---@field reply string?
---@field worktree string?
---@field branch string?

---@class swarm.TestResults
---@field ok boolean
---@field passed integer
---@field failed integer
---@field skipped integer
---@field summary string
---@field format string
---@field list string[] A line per failure.
---@field failures { name: string, file: string?, line: integer?, message: string? }[]
---@field cmd string?
---@field code integer?
---@field output string?

---@class swarm.PanelItem
---@field id string?
---@field text string
---@field detail string?
---@field color swarm.Color?
---@field session swarm.SessionRef?
---@field buttons (string|{ id: string, label: string, input: string? })[]? With `input`, a placeholder, the button asks for a line of text first.

---@class swarm.Request
---@field method string
---@field path string
---@field query table<string, string>
---@field headers table<string, string>
---@field body string
---@field json any
---@field event string?

---@class swarm.Port
---@field port integer
---@field pid integer
---@field program string
---@field name string?
---@field url string?
---@field session_id string?

---The session calls, on another host.
---@class swarm.Server
---@field host string
---@field sessions fun(): swarm.Session[]
---@field session fun(session: swarm.SessionRef): swarm.Session?
---@field new fun(options: swarm.NewOptions): swarm.Session
---@field send fun(options: { session: swarm.SessionRef, text: string, enter?: boolean })
---@field send_key fun(options: { session: swarm.SessionRef, keys: string[] })
---@field [string] function

---@class swarm
---@field args table The words after the script; name=value words also by name.
---@field version string
---@field host string? The host given with --host.
---@field platform "macos"|"linux"
---@field config_path string
swarm = {}

-- ---- init.lua: keys, actions, settings ----

---Runs an action when a key is pressed: "cmd+shift+e", "ctrl+b>c" (a sequence), "resize/left" (in a mode).
---@param key string
---@param action swarm.AppAction|string|fun(ctx: swarm.Context, ev: swarm.Event)
---@param args table?
function swarm.bind(key, action, args) end

---@param key string|{ mode: string }
---@param action string?
function swarm.unbind(key, action) end

---@param name string
---@param options { exclusive: boolean? }?
function swarm.mode(name, options) end

---@param filter { key: string?, mode: string?, action: string? }?
---@return table[]
function swarm.bindings(filter) end

---@return table[]
function swarm.modes() end

---Adds an action to the command palette and `swarmctl do`.
---@param action swarm.ActionOptions
function swarm.action(action) end

---@param key swarm.Setting|string
---@param value any
function swarm.set(key, value) end

---Runs an action of yours.
---@param name string
---@param args table?
---@return any
function swarm.run(name, args) end

---@param name string
---@param args table?
---@return any
function swarm.invoke(name, args) end

---@param options { pattern: string, url: string?, action: string? }
function swarm.link(options) end

---@param options { pattern: string?, text: string?, action: "confirm"|"deny"|"warn"?, message: string?, dir: string|string[]?, when?: fun(cmd: string, ctx: table): boolean|string|nil }
function swarm.guard(options) end

---@param options { name: string, script: string, args: string[]?, all: boolean?, restart: "on-failure"|"always"|"never"? }
function swarm.service(options) end

---@return table[]
function swarm.services() end

---@param options { port: integer, name: string, path: string?, open: boolean? }
function swarm.port(options) end

---@param options { dir: string?, env: table<string, string> } References: "keychain:NAME" or "op://vault/item/field".
function swarm.secrets(options) end

---A package added with `swarmctl pkg add`.
---@param name string
---@return any
function swarm.require(name) end

-- ---- Sessions ----

---@return swarm.Session[]
function swarm.sessions() end

---@param session swarm.SessionRef?
---@return swarm.Session?
function swarm.session(session) end

---@param options swarm.NewOptions?
---@return swarm.Session
function swarm.new(options) end

---Types text into a session.
---@param text string|{ text: string, enter: boolean?, session: swarm.SessionRef? }
function swarm.send(text) end

---@param key string|{ keys: string[], session: swarm.SessionRef? }
function swarm.send_key(key) end

---What a session's screen shows.
---@param session swarm.SessionRef|{ session: swarm.SessionRef?, unwrap: boolean? }?
---@return { lines: string[], text: string, cursor: table, alt_screen: boolean }
function swarm.capture(session) end

---@param name string|{ name: string, session: swarm.SessionRef? }
function swarm.rename(name) end

---@param options { set: table<string, string|false>, session: swarm.SessionRef? }
---@return table<string, string>
function swarm.meta(options) end

---@param session swarm.SessionRef?
---@return table
function swarm.status(session) end

---@param session swarm.SessionRef|{ signal: string?, session: swarm.SessionRef? }?
function swarm.kill(session) end

---Ends a session and drops it.
---@param session swarm.SessionRef?
function swarm.remove(session) end

---@param badge string|false|{ text: string|false, color: swarm.Color?, session: swarm.SessionRef? }
function swarm.badge(badge) end

---@param segment string|{ name: string, text: string?, label: string?, align: "left"|"right"?, session: swarm.SessionRef? }
---@param text string?
---@param session swarm.SessionRef?
function swarm.segment(segment, text, session) end

---@param name string
---@param seconds number
---@param fn fun(session: swarm.Session): string?
---@param options { filter?: fun(session: swarm.Session): boolean }?
---@return integer timer
function swarm.segment_every(name, seconds, fn, options) end

---@param options { text: string?, keys: string[]?, enter: boolean?, group: string?, sessions: swarm.SessionRef[]?, filter?: fun(session: swarm.Session): boolean, hosts: string[]?, running: boolean? }
---@return { host: string?, id: string, name: string? }[]
function swarm.broadcast(options) end

---@param options { text: string?, pattern: string?, group: string?, sessions: swarm.SessionRef[]?, filter?: fun(session: swarm.Session): boolean, hosts: string[]? }
---@return { host: string?, session_id: string, name: string?, line: string }[]
function swarm.find(options) end

---Searches everything kept of every session's output.
---@param text string
---@param options { case_sensitive: boolean?, max: integer? }?
---@return { session_id: string, name: string?, hits: { line: string, offset: integer }[] }[]
function swarm.search(text, options) end

---@param layout string|table A layout's name, or one written as a table.
---@param options { host: string? }?
---@return swarm.Session[]
function swarm.up(layout, options) end

---@return string[]
function swarm.servers() end

---@param host string
---@return swarm.Server
function swarm.server(host) end

-- ---- Events, waiting and timers ----

---@param event swarm.EventName|string
---@param fn fun(ctx: swarm.Context, ev: swarm.Event)
---@param options table?
---@return integer
function swarm.on(event, fn, options) end

---@param id integer
---@return boolean
function swarm.off(id) end

---@param pattern string A regular expression (Rust syntax).
---@param fn fun(ctx: swarm.Context, ev: swarm.OutputEvent)
---@param options { session: swarm.SessionRef?, once: boolean?, ignore_case: boolean?, plain: boolean? }?
---@return integer
function swarm.on_output(pattern, fn, options) end

---@param globs string|string[]
---@param fn fun(ctx: swarm.Context, ev: { files: string[], paths: string[] })
---@param options { cwd: string?, debounce: number?, ignore: string[]|false?, once: boolean? }?
---@return integer
function swarm.watch_files(globs, fn, options) end

---@param event swarm.EventName|string
---@param filter? number|table|fun(ev: swarm.Event): boolean
---@param timeout number?
---@return swarm.Event? ev
---@return string? why "timeout"
function swarm.wait(event, filter, timeout) end

---@param options string|{ pattern: string?, text: string?, session: swarm.SessionRef?, timeout: number?, screen: boolean?, ignore_case: boolean? }
---@return swarm.OutputEvent? ev
---@return string? why
function swarm.wait_for(options) end

---@param seconds number
function swarm.sleep(seconds) end

---@param seconds number
---@param fn fun(ctx: swarm.Context)
---@return integer timer
function swarm.after(seconds, fn) end

---@param seconds number
---@param fn fun(ctx: swarm.Context)
---@return integer timer
function swarm.every(seconds, fn) end

---@param schedule string "0 9 * * mon-fri", "@daily"…
---@param fn fun(ctx: swarm.Context)
---@return integer timer
function swarm.cron(schedule, fn) end

---@param schedule string
---@return integer when Unix seconds.
function swarm.cron_next(schedule) end

---@param timer integer
function swarm.cancel(timer) end

---@param timer integer
---@return boolean
function swarm.active(timer) end

---Ends the script.
---@param code integer? The exit status, 0 by default.
function swarm.stop(code) end

-- ---- Commands ----

---@class swarm.execlib
---@overload fun(cmd: string|string[], options?: swarm.ExecOptions): swarm.ExecResult?, string?
swarm.exec = {}

---@param cmd string|string[]
---@param options swarm.ExecOptions?
---@return swarm.ExecHandle
function swarm.exec.start(cmd, options) end

---Runs a command in a hidden session on the daemon's host.
---@param cmd string|string[]
---@param options { session: swarm.SessionRef?, cwd: string?, timeout: number?, max_bytes: integer? }?
---@return { code: integer?, output: string, timed_out: boolean, truncated: boolean, ok: boolean }
function swarm.exec.session(cmd, options) end

---Quotes text for a shell.
---@param text string
---@return string
function swarm.quote(text) end

swarm.tests = {}

---@param cmd string
---@param options { cwd: string?, session: swarm.SessionRef?, env: table<string, string>?, timeout: number?, format: string?, badge: boolean? }?
---@return swarm.TestResults? results
---@return string? why
function swarm.tests.run(cmd, options) end

---@param text string
---@param format string?
---@return swarm.TestResults? results
---@return string? why
function swarm.tests.parse(text, format) end

---@param results swarm.TestResults
---@param cmd string?
---@return string?
function swarm.tests.rerun(results, cmd) end

---@param session swarm.SessionRef?
---@return swarm.Port[]
function swarm.ports(session) end

---Stops whatever of yours listens on a port.
---@param port integer
---@param options { force: boolean? }?
---@return { pid: integer, program: string }? stopped
---@return string? why
function swarm.free_port(port, options) end

---@param fn? fun(port: swarm.Port)
function swarm.dev_servers(fn) end

---@param url string
function swarm.open(url) end

---@param reference string "keychain:NAME" or "op://vault/item/field"
---@return string? value
---@return string? why
function swarm.secret(reference) end

---@param dir string?
---@return table<string, string>
function swarm.secrets_env(dir) end

-- ---- The app ----

swarm.app = {}

---@param action swarm.AppAction|string
---@param args table?
---@return true?
---@return string? why
function swarm.app.perform(action, args) end

---@param action swarm.AppAction|string
---@param args table?
function swarm.app.queue(action, args) end

---@return string[]
function swarm.app.actions() end

---@return table[]
function swarm.app.tabs() end

---Starts a session in a pane beside the current one.
---@param options swarm.SplitOptions?
---@return swarm.Session session
---@return string? why
function swarm.split(options) end

---@param session swarm.SessionRef?
function swarm.focus(session) end

---@param session swarm.SessionRef?
function swarm.zoom(session) end

---@param panel string|{ name: string, title: string?, items: (string|swarm.PanelItem)[], on_click?: fun(ev: { item: string, button: string?, input: string? }) }
---@param show false?
function swarm.panel(panel, show) end

swarm.ui = {}

---@param options { title: string, placeholder: string?, value: string?, confirm: string?, timeout: number? }
---@return string? text
---@return "cancelled"|"timeout"|"unavailable"|nil why
function swarm.ui.input(options) end

---@param options { title: string, items: (string|{ id: string, title: string?, subtitle: string?, detail: string?, selected: boolean? })[], multiple: boolean?, allow_other: boolean?, confirm: string?, timeout: number? }
---@return string|string[]|{ text: string }|nil choice
---@return "cancelled"|"timeout"|"unavailable"|nil why
function swarm.ui.pick(options) end

swarm.workspace = {}

---@param name string
function swarm.workspace.save(name) end

---@param name string
---@param options { run: boolean? }?
---@return swarm.Session[]
function swarm.workspace.restore(name, options) end

---@return table[]
function swarm.workspace.list() end

---@param name string
---@return table?
function swarm.workspace.get(name) end

---@param name string
function swarm.workspace.remove(name) end

-- ---- Coding agents ----

swarm.agent = {}

---Teaches Swarm about an agent that reports its state with OSC 7501.
---@param options { name: string, app: string|string[]?, command: string?, approve: string|string[]?, stop: string|string[]? }
function swarm.agent.define(options) end

---How worktrees are prepared, for every agent started in a repository.
---@param options swarm.WorktreeOptions|{ dir: string? }
function swarm.agent.worktrees(options) end

---@param options swarm.AgentOptions?
---@return swarm.Session
function swarm.agent.start(options) end

---@class swarm.AgentChanges
---@field summary string "1 commit, 2 files +39 −2", say.
---@field commits integer
---@field files integer
---@field added integer
---@field removed integer
---@field paths string[] Every file it touched.
---@field uncommitted string[] Files with changes that aren't committed.
---@field worktree string
---@field branch string
---@field base string The branch it started from.
---@field repo string

---What an agent did in its worktree.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@return swarm.AgentChanges? changes
---@return string? why
function swarm.agent.changes(session) end

---Merges an agent's branch into the one it started from, on this machine, and finishes the agent.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@param options { teardown: string|false?, unchecked: boolean? }? `unchecked` merges even if its check didn't pass.
---@return { session: string?, merged: integer, into: string, worktree: string, branch: string, branch_deleted: boolean?, left: string? }? result
---@return string? why
function swarm.agent.merge(session, options) end

---Ends an agent and deletes its worktree and branch, whatever is in them.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@param options { teardown: string|false? }?
---@return { session: string?, worktree: string?, branch: string?, branch_deleted: boolean? }? result
---@return string? why
function swarm.agent.discard(session, options) end

---@class swarm.AgentCheck
---@field ok boolean
---@field summary string "passed" or "3 failed", say.
---@field command string
---@field output string?
---@field current boolean Whether the files are still as they were checked.
---@field at integer

---Runs the check of an agent's worktree (`check` in swarm.agent.worktrees) and keeps the result.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@param options { command: string?, timeout: number? }?
---@return swarm.AgentCheck? check
---@return string? why
function swarm.agent.check(session, options) end

---How the last check went; nil when none has run.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@return swarm.AgentCheck?
function swarm.agent.checked(session) end

---Pushes an agent's branch and opens a pull request for it with `gh`, or updates the one it has.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@param options { title: string?, body: string?, base: string?, draft: boolean?, remote: string? }?
---@return { url: string?, branch: string, base: string, updated: boolean }? pr
---@return string? why
function swarm.agent.pr(session, options) end

---Starts several agents on the same task, each in a worktree of its own.
---@param options swarm.AgentOptions|{ agents: string[] }
---@return swarm.Session[]
function swarm.agent.race(options) end

---The other agents on the same task.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@return swarm.Session[]
function swarm.agent.rivals(session) end

---Merges one agent's work and deletes that of the others on the same task.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@param options { teardown: string|false?, unchecked: boolean? }?
---@return table? result As swarm.agent.merge, with `discarded`: the others' names.
---@return string? why
function swarm.agent.keep(session, options) end

---Files that several agents changed in the same repository, by session id.
---@return table<string, { name: string, session: string, files: string[] }[]>
function swarm.agent.overlaps() end

---The tokens an agent used as of its last turn; nil when it doesn't say.
---@param session swarm.SessionRef?
---@return { context: integer, window: integer?, input: integer, cached: integer, output: integer, model: string?, summary: string }?
function swarm.agent.usage(session) end

---Adds a task for an agent to start on when fewer than `agents.limit` are working.
---@param options string|{ prompt: string, agent: string|string[]|nil, cwd: string?, name: string?, here: boolean? }
---@return integer id
function swarm.agent.queue(options) end

---@return { id: integer, prompt: string, agent: string, cwd: string, name: string?, error: string? }[]
function swarm.agent.queued() end

---Takes a task out of the queue.
---@param id integer
---@return table? task
function swarm.agent.unqueue(id) end

---Starts a queued task now, whatever the limit.
---@param id integer
---@return table? started
---@return string? why
function swarm.agent.start_queued(id) end

---While it's paused, queued tasks don't start on their own, only with `start_queued`; `false` resumes it.
---@param paused boolean?
function swarm.agent.pause_queue(paused) end

---@return boolean
function swarm.agent.queue_paused() end

---Starts queued tasks while fewer than the limit are working and the queue isn't paused.
---@param options { limit: integer? }?
---@return integer started
function swarm.agent.run_queue(options) end

---A short name for a task, such as "fix-login-test"; with `cwd`, one not taken in the repository there (`true`: the current folder).
---@param task string
---@param cwd string|true?
---@return string
function swarm.agent.name_for(task, cwd) end

---Ends an agent's session and removes its worktree, unless work would be lost.
---@param session swarm.SessionRef|swarm.Session|swarm.AgentResult
---@param options { force: boolean?, teardown: string|false? }?
---@return { session: string?, worktree: string?, branch: string?, branch_deleted: boolean? }? result
---@return string? why
function swarm.agent.finish(session, options) end

---@param session swarm.SessionRef?
---@return swarm.AgentStatus?
function swarm.agent.state(session) end

---@return swarm.AgentStatus[]
function swarm.agent.list() end

---@param session swarm.SessionRef|{ session: swarm.SessionRef, text: string }
---@param text string?
function swarm.agent.send(session, text) end

---@param options swarm.SessionRef|{ session: swarm.SessionRef, state: swarm.AgentState|swarm.AgentState[]?, timeout: number? }
---@return swarm.AgentStatus? status
---@return string? why
function swarm.agent.wait(options) end

---@param session swarm.SessionRef?
---@return string? reply
---@return table|string|nil record
function swarm.agent.last_reply(session) end

---@param options swarm.RunOptions
---@return swarm.AgentResult
function swarm.agent.run(options) end

---@param agents swarm.AgentOptions[]
---@param options swarm.RunOptions?
---@return swarm.AgentResult[]
function swarm.agent.parallel(agents, options) end

---@param steps table[]
---@param options swarm.RunOptions|{ keep_going: boolean?, on_step?: fun(i: integer, result: any) }?
---@return swarm.AgentResult|swarm.AgentResult[] last
---@return string? why
function swarm.agent.pipeline(steps, options) end

---@param sessions (swarm.Session|string)[]
---@param options swarm.DriveOptions?
---@return swarm.AgentResult[]
function swarm.agent.drive(sessions, options) end

---@param options { name: string?, title: string?, hide_empty: boolean? }?
function swarm.agent.board(options) end

---@param question string|{ prompt: string, session: swarm.SessionRef?, lines: integer?, text: string?, model: string?, timeout: number? }
---@return string? answer
---@return string? why
function swarm.ask(question) end

-- ---- Notifications, HTTP, JSON and logs ----

---@param options { title: string?, body: string?, via: string|string[]?, session: swarm.SessionRef?, urgent: boolean?, topic: string?, server: string?, priority: string?, tags: string|string[]?, click: string?, url: string? }
---@return true?
---@return string? why
function swarm.notify(options) end

---@param options { url: string, method: string?, headers: table<string, string>?, body: string?, json: any, timeout: number?, follow: boolean? }
---@return { status: integer, ok: boolean, body: string, json: any }? response
---@return string? why
function swarm.http(options) end

---@param options { port: integer, host: string?, path: string?, max_body: integer?, token: string?, github_secret: string? }
---@param fn fun(request: swarm.Request): nil|string|{ status: integer?, body: string?, json: any, headers: table<string, string>? }
---@return { id: integer, port: integer, url: string, stop: fun() }
function swarm.serve(options, fn) end

swarm.json = {}

---@param value any
---@return string? text
---@return string? why
function swarm.json.encode(value) end

---@param text string
---@return any value
---@return string? why
function swarm.json.decode(text) end

---@param level "debug"|"info"|"warn"|"error"|string
---@param message string?
function swarm.log(level, message) end
