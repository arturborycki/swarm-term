//! Coding agents, past starting them: checking what they did, pull requests, several on one
//! task, a queue of tasks, and what they use. The board (`more.rs`) shows all of it.

use std::path::PathBuf;

use anyhow::{Context, Result};
use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde_json::{json, Value as Json};

use super::{ext, from_lua, to_lua, Shared};

/// Tasks waiting for an agent, shared by the board, the app and `swarmctl queue`.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Queue {
    /// Ids are never used twice, so a click on an old panel can't hit another task.
    next: u64,
    tasks: Vec<Json>,
    /// Tasks only start when the user starts one.
    #[serde(default)]
    paused: bool,
}

fn queue_path() -> PathBuf {
    swarm_proto::paths::state_dir().join("agent-queue.json")
}

/// Runs `f` on the queue, which no other process touches meanwhile, and stores it if `f` says so.
fn with_queue<T>(f: impl FnOnce(&mut Queue) -> (T, bool)) -> Result<T> {
    use std::os::fd::AsRawFd;
    let path = queue_path();
    let dir = path.parent().context("no state folder")?;
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error()).context("lock the queue");
    }
    let mut queue: Queue = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Queue::default(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let (result, changed) = f(&mut queue);
    if changed {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&queue)?)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(result)
}

pub fn install(lua: &Lua, raw: &Table, st: &Shared) -> mlua::Result<()> {
    raw.set("queue_list", lua.create_function(|lua, ()| {
        let tasks = with_queue(|q| (q.tasks.clone(), false)).map_err(ext)?;
        let out = lua.create_table()?;
        for t in &tasks {
            out.push(to_lua(lua, t)?)?;
        }
        Ok(out)
    })?)?;
    // Adds a task at the end; one that has an id already goes back to the front.
    raw.set("queue_add", lua.create_function(|lua, task: Value| {
        let mut task = from_lua(lua, task)?;
        with_queue(|q| {
            let id = match task["id"].as_u64() {
                Some(id) => {
                    q.tasks.insert(0, task);
                    id
                }
                None => {
                    q.next += 1;
                    task["id"] = json!(q.next);
                    q.tasks.push(task);
                    q.next
                }
            };
            (id, true)
        })
        .map_err(ext)
    })?)?;
    raw.set("queue_paused", lua.create_function(|_, ()| with_queue(|q| (q.paused, false)).map_err(ext))?)?;
    raw.set("queue_pause", lua.create_function(|_, on: bool| {
        with_queue(|q| {
            let changed = q.paused != on;
            q.paused = on;
            ((), changed)
        })
        .map_err(ext)
    })?)?;
    // Takes a task out: whoever gets it is the only one who does.
    raw.set("queue_take", lua.create_function(|lua, id: u64| {
        let taken = with_queue(|q| {
            let at = q.tasks.iter().position(|t| t["id"].as_u64() == Some(id));
            (at.map(|i| q.tasks.remove(i)), at.is_some())
        })
        .map_err(ext)?;
        taken.map_or(Ok(Value::Nil), |t| to_lua(lua, &t))
    })?)?;
    let st = st.clone();
    raw.set("setting", lua.create_function(move |lua, key: String| {
        let value = st.borrow().config.settings.get(&key).cloned();
        value.map_or(Ok(Value::Nil), |v| lua.to_value(&v))
    })?)?;
    Ok(())
}

pub const PRELUDE: &str = r#"
local raw = ...
local wrap = raw.wrap
local agent = swarm.agent
local work_of, git_error, trim, count = raw.agent_work.of, raw.agent_work.git_error, raw.agent_work.trim, raw.agent_work.count

-- ---- Checks: the project's tests, run on what an agent did ----

-- Names the content of a worktree as it is, committed or not, without touching its index.
local TREE = [[i=$(git rev-parse --path-format=absolute --git-path index) && t=$(mktemp) && cp "$i" "$t" &&
GIT_INDEX_FILE="$t" git add -A && GIT_INDEX_FILE="$t" git write-tree; s=$?; rm -f "$t"; exit $s]]
local function tree_of(path)
  local r = swarm.exec({ "sh", "-c", TREE }, { cwd = path })
  return r and r.ok and trim(r.stdout):match("%x+$") or nil
end

-- The end of `text`, whole lines, at most `max` bytes as JSON.
local function tail(text, max)
  text = trim(text)
  while #swarm.json.encode(text) > max do
    local cut = text:find("\n", math.max(1, #text - max + 1), true) or text:find("\n", 1, true)
    if not cut then return "" end
    text = text:sub(cut + 1)
  end
  return text
end

-- Runs the check of the agent's worktree (its tests) and remembers how it went.
function agent.check(session, o)
  o = o or {}
  local w, why = work_of(session)
  if not w then return nil, why end
  local m = w.session.meta or {}
  if not w.path then return nil, (w.session.name or "the session") .. " has no worktree" end
  local cmd = o.command or m["agent.check"]
  if not cmd then return nil, "no check is set: swarm.agent.worktrees{ check = … } in the project's .swarm.lua" end
  local tree = tree_of(w.path)
  local r, err = swarm.exec.session({ "/bin/sh", "-c", cmd }, {
    cwd = w.path, interactive = true, timeout = o.timeout or 1800, env = { SWARM_REPO = w.root, PORT = m["agent.port"] },
  })
  if not r then return nil, err end
  local c = { ok = r.ok, command = cmd, tree = tree, at = os.time() }
  local read, results = pcall(swarm.tests.parse, r.output)
  if r.ok then c.summary = "passed"
  elseif r.timed_out then c.summary = "took too long"
  elseif read and type(results) == "table" and (results.failed or 0) > 0 then c.summary = results.failed .. " failed"
  else c.summary = "failed (exit " .. tostring(r.code) .. ")" end
  local output = tail(r.output, 3500)
  if swarm.session(w.session.id) then
    swarm.meta{ session = w.session.id, set = { ["agent.checked"] = swarm.json.encode(c), ["agent.checked.output"] = output ~= "" and output or false } }
  end
  c.output = r.output
  c.current = true
  return c
end

-- How the last check went; `current` is whether the files are still what it ran on.
function agent.checked(session)
  local w = work_of(session)
  local m = w and w.session.meta or {}
  if not m["agent.checked"] then return nil end
  local ok, c = pcall(swarm.json.decode, m["agent.checked"])
  if not ok then return nil end
  c.output = m["agent.checked.output"]
  c.current = c.tree ~= nil and w.path ~= nil and c.tree == tree_of(w.path)
  return c
end

-- ---- Pull requests ----
local paths = (os.getenv("PATH") or "") .. ":/opt/homebrew/bin:/usr/local/bin"
local quiet = { GIT_TERMINAL_PROMPT = "0", GH_PROMPT_DISABLED = "1", PATH = paths }

-- Pushes the agent's branch and opens a pull request for it with `gh`; one it has gets the new commits.
function agent.pr(session, o)
  local w, why = work_of(session, o)
  if not w then return nil, why end
  o = w.options
  local c
  c, why = agent.changes(w.session.id)
  if not c then return nil, why end
  local m = w.session.meta
  local now = agent.state(w.session.id)
  if now and (now.state == "working" or now.state == "waiting") then return nil, (w.session.name or "the agent") .. " is still " .. now.state end
  if #c.uncommitted > 0 then return nil, count(#c.uncommitted, "file") .. " not committed in " .. w.path end
  if c.commits == 0 then return nil, "nothing to open a pull request for" end
  local remote = o.remote or "origin"
  local r = swarm.exec({ "git", "push", "--set-upstream", remote, w.branch }, { cwd = w.path, env = quiet })
  if not (r and r.ok) then return nil, "git push: " .. git_error(r) end
  if m["agent.pr"] then return { url = m["agent.pr"], branch = w.branch, base = c.base, updated = true } end
  local subjects = trim(swarm.exec({ "git", "log", "--reverse", "--format=%s", c.base .. "..HEAD" }, { cwd = w.path }).stdout)
  local title = o.title or (c.commits == 1 and subjects) or (m["agent.task"] or subjects):match("^[^\n]*")
  if utf8.len(title) and utf8.len(title) > 100 then title = title:sub(1, utf8.offset(title, 100) - 1) .. "…" end
  local body = o.body or (c.commits == 1 and "" or "- " .. subjects:gsub("\n", "\n- "))
  local cmd = { "gh", "pr", "create", "--head", w.branch, "--base", o.base or c.base, "--title", title, "--body", body }
  if o.draft then table.insert(cmd, "--draft") end
  r, why = swarm.exec(cmd, { cwd = w.path, env = quiet })
  if not r then return nil, "gh isn't installed (https://cli.github.com); the branch is pushed" end
  if not r.ok then return nil, "gh pr create: " .. trim(r.stderr) end
  local url = trim(r.stdout):match("https?://%S+$")
  if url then swarm.meta{ session = w.session.id, set = { ["agent.pr"] = url } } end
  return { url = url, branch = w.branch, base = o.base or c.base, updated = false }
end

-- ---- Several agents on one task ----

-- Starts an agent of each kind in `agents` on the same task, each in a worktree of its own.
function agent.race(o)
  o = o or {}
  if type(o.agents) ~= "table" or #o.agents < 2 then error("swarm.agent.race: agents is required: two or more", 2) end
  local name = o.name or agent.name_for(o.prompt, o.cwd or true)
  local id, seen, out = name .. "-" .. os.time(), {}, {}
  for _, kind in ipairs(o.agents) do
    local short = tostring(kind):match("([%w%-_.]+)[^/]*$") or "agent"
    seen[short] = (seen[short] or 0) + 1
    local own = name .. "-" .. short .. (seen[short] > 1 and "-" .. seen[short] or "")
    local d = {}
    for k, v in pairs(o) do if k ~= "agents" then d[k] = v end end
    d.agent, d.name, d.worktree = kind, own, own
    d.meta = { ["agent.race"] = id }
    for k, v in pairs(o.meta or {}) do d.meta[k] = v end
    out[#out + 1] = agent.start(d)
  end
  return out
end

-- The other agents on the same task.
function agent.rivals(session)
  local s = swarm.session(type(session) == "table" and (session.session or session).id or session)
  local race, out = s and s.meta and s.meta["agent.race"], {}
  if race then
    for _, other in ipairs(swarm.sessions()) do
      if other.id ~= s.id and other.meta and other.meta["agent.race"] == race then out[#out + 1] = other end
    end
  end
  return out
end

-- Merges one agent's work and throws away that of the others on the same task.
function agent.keep(session, o)
  local rivals = agent.rivals(session)
  local done, why = agent.merge(session, o)
  if not done then return nil, why end
  done.discarded = {}
  for _, s in ipairs(rivals) do
    local gone, err = agent.discard(s.id)
    if gone then table.insert(done.discarded, s.name)
    else done.left = (done.left and done.left .. "; " or "") .. s.name .. ": " .. err end
  end
  return done
end

-- Files that more than one agent changed in the same repository: { [session id] = { { name, files }, … } }.
-- Agents on the same task don't count: only one of them is kept.
function agent.overlaps()
  local all, out = {}, {}
  for _, s in ipairs(swarm.sessions()) do
    if s.meta and s.meta["agent.worktree"] then
      local c = agent.changes(s.id)
      if c then
        local set = {}
        for _, f in ipairs(c.paths) do set[f] = true end
        all[#all + 1] = { session = s, repo = c.repo, set = set, race = s.meta["agent.race"] }
      end
    end
  end
  for i, a in ipairs(all) do
    for j, b in ipairs(all) do
      if i ~= j and a.repo == b.repo and not (a.race and a.race == b.race) then
        local files = {}
        for f in pairs(a.set) do if b.set[f] then files[#files + 1] = f end end
        if #files > 0 then
          table.sort(files)
          out[a.session.id] = out[a.session.id] or {}
          table.insert(out[a.session.id], { name = b.session.name, session = b.session.id, files = files })
        end
      end
    end
  end
  return out
end

-- ---- Usage ----
local function short(n)
  if n >= 1e6 then return string.format("%.1fM", n / 1e6) end
  if n >= 1000 then return string.format("%.0fk", n / 1000) end
  return tostring(n)
end

-- The tokens an agent used, as of its last turn.
function agent.usage(session)
  local s = swarm.session(session)
  local text = s and s.meta and s.meta["agent.usage"]
  local ok, u = pcall(swarm.json.decode, text or "")
  if not (text and ok) then return nil end
  local parts = {}
  if (u.window or 0) > 0 then parts[1] = string.format("context %.0f%%", 100 * u.context / u.window)
  elseif (u.context or 0) > 0 then parts[1] = "context " .. short(u.context) end
  if (u.output or 0) > 0 then parts[#parts + 1] = short(u.output) .. " written" end
  u.summary = table.concat(parts, ", ")
  return u
end

-- ---- The queue ----
local function limit_of(o) return o and o.limit or raw.setting("agents.limit") or 3 end

-- Adds a task for an agent to start on when fewer than `agents.limit` are working.
function agent.queue(o)
  if type(o) == "string" then o = { prompt = o } end
  if type(o) ~= "table" or trim(o.prompt) == "" then error("swarm.agent.queue: prompt is required", 2) end
  local kinds = type(o.agent) == "table" and o.agent or { o.agent or "claude" }
  return raw.queue_add{ prompt = o.prompt, agent = table.concat(kinds, ","), cwd = raw.real_path(o.cwd or raw.cwd()), name = o.name, here = o.here or nil }
end

agent.queued = function() return raw.queue_list() end
-- While paused, tasks wait for `start_queued`; `false` goes on with them.
agent.pause_queue = function(on) raw.queue_pause(on ~= false) end
agent.queue_paused = function() return raw.queue_paused() end
agent.unqueue = function(id) return raw.queue_take(math.tointeger(tonumber(id)) or 0) end

-- How many agents are at it: those working or waiting for the user, and those that only just started.
local function busy()
  local n = 0
  for _, a in ipairs(agent.list()) do
    if a.state == "working" or a.state == "waiting" then n = n + 1
    elseif a.state == "idle" then
      local s = swarm.session(a.session_id)
      local st = swarm.status(a.session_id)
      -- Its shell takes a moment to start it, and it to say that it works.
      local young = s and os.time() - (s.created_ms or 0) // 1000 < 30
      if s and (s.foreground or young) and s.meta.agent and not s.meta["agent.turns"] and not s.meta["agent.program"] and not (st and st.headline) then n = n + 1 end
    end
  end
  return n
end

-- Starts a queued task now. From its folder, so that the project's .swarm.lua applies.
function agent.start_queued(id)
  local t = agent.unqueue(id)
  if not t then return nil, "no such task in the queue" end
  local cmd = { raw.swarmctl, "--json", "agent", "--agent", t.agent }
  if t.name then table.insert(cmd, "--name") table.insert(cmd, t.name) end
  if t.here then table.insert(cmd, "--here") end
  table.insert(cmd, "--")
  table.insert(cmd, t.prompt)
  local r, why = swarm.exec(cmd, { cwd = t.cwd })
  if r and r.ok then return swarm.json.decode(r.stdout) end
  -- It stays, with the reason, until someone starts it again or removes it.
  t.error = r and trim(r.stderr):gsub("^swarmctl: ", "") or why
  raw.queue_add(t)
  return nil, t.error
end

-- Starts queued tasks, in order, while fewer than the limit are working and it isn't paused. Returns how many.
function agent.run_queue(o)
  local n = 0
  for _, t in ipairs(raw.queue_list()) do
    -- Each time: starting one takes a while, and the user may have paused it meanwhile.
    if raw.queue_paused() then break end
    if not t.error then
      local _, commas = t.agent:gsub(",", "")
      local now = busy()
      if now > 0 and now + commas + 1 > limit_of(o) then break end
      if agent.start_queued(t.id) then n = n + 1 end
    end
  end
  return n
end

raw.queue_limit = limit_of

for _, k in ipairs({ "check", "checked", "pr", "race", "rivals", "keep", "overlaps", "usage", "queue", "queued", "unqueue", "start_queued", "run_queue", "pause_queue", "queue_paused" }) do
  agent[k] = wrap("swarm.agent." .. k, agent[k])
end
"#;
