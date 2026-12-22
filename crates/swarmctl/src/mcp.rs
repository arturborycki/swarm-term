//! `swarmctl mcp`: a Model Context Protocol server (JSON-RPC, one message
//! per line on standard input and output). Coding agents get tools to see and
//! drive Swarm sessions and to run the user's Lua actions. Each tool runs as
//! `swarmctl do -e <Lua>` with the tool's arguments, so it sees exactly what a
//! script would.

use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

struct Tool {
    name: &'static str,
    description: &'static str,
    schema: fn() -> Value,
    /// Lua run with the arguments in `swarm.args`; what it returns is the result.
    lua: &'static str,
}

fn session_prop() -> Value {
    json!({ "type": "string", "description": "Session id, id prefix or name" })
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "list_sessions",
        description: "List the terminal sessions Swarm runs on this machine: id, name, title, working directory, command, state, exit code, and the coding agent in it if any.",
        schema: || json!({ "type": "object", "properties": {} }),
        lua: r#"
local out = {}
for _, s in ipairs(swarm.sessions()) do
  local a = swarm.agent.state(s.id)
  table.insert(out, { id = s.id, name = s.name, title = s.title, cwd = s.cwd, command = s.command,
    state = s.state, exit_code = s.exit_code, group = s.meta and s.meta.group, agent = a and a.agent, agent_state = a and a.state })
end
return out"#,
    },
    Tool {
        name: "read_screen",
        description: "Read what a session's terminal shows now, as text (the visible screen; long lines unwrapped).",
        schema: || json!({ "type": "object", "properties": { "session": session_prop() }, "required": ["session"] }),
        lua: r#"
local c = swarm.capture{ session = swarm.args.session, unwrap = true }
local lines = c.lines
while #lines > 0 and lines[#lines]:match("^%s*$") do table.remove(lines) end
return table.concat(lines, "\n")"#,
    },
    Tool {
        name: "send_text",
        description: "Type text into a session, and press Enter unless enter is false. Use it to run a command in a shell session or answer a prompt.",
        schema: || {
            json!({ "type": "object", "properties": { "session": session_prop(), "text": { "type": "string" }, "enter": { "type": "boolean", "default": true } }, "required": ["session", "text"] })
        },
        lua: r#"
swarm.send{ session = swarm.args.session, text = swarm.args.text, enter = swarm.args.enter ~= false }
return "sent""#,
    },
    Tool {
        name: "send_keys",
        description: "Press keys in a session, such as [\"ctrl+c\"], [\"up\", \"enter\"] or [\"escape\"].",
        schema: || {
            json!({ "type": "object", "properties": { "session": session_prop(), "keys": { "type": "array", "items": { "type": "string" } } }, "required": ["session", "keys"] })
        },
        lua: r#"
swarm.send_key{ session = swarm.args.session, keys = swarm.args.keys }
return "pressed""#,
    },
    Tool {
        name: "start_session",
        description: "Start a new shell session (a new tab in the Swarm app), optionally typing a command into it. Returns its id and name. Use run_command instead to wait for a command's result.",
        schema: || {
            json!({ "type": "object", "properties": {
                "name": { "type": "string" },
                "cwd": { "type": "string", "description": "Working directory" },
                "command": { "type": "string", "description": "A command line to type once the shell is ready" },
                "open": { "type": "boolean", "default": true, "description": "Open it in the app" } } })
        },
        lua: r#"
local a = swarm.args
local s = swarm.new{ name = a.name, cwd = a.cwd, input = a.command, open = a.open, group = "mcp" }
return { id = s.id, name = s.name }"#,
    },
    Tool {
        name: "run_command",
        description: "Run a shell command in a session of its own that the user can watch, wait for it to finish (up to timeout seconds), and return its exit code and the last lines of its output.",
        schema: || {
            json!({ "type": "object", "properties": {
                "command": { "type": "string" },
                "cwd": { "type": "string" },
                "name": { "type": "string" },
                "timeout": { "type": "number", "default": 600 },
                "lines": { "type": "integer", "default": 60, "description": "How many output lines to return" },
                "open": { "type": "boolean", "default": true } }, "required": ["command"] })
        },
        lua: r#"
local a = swarm.args
local shell = os.getenv("SHELL") or "/bin/sh"
local s = swarm.new{ name = a.name or ("run: " .. a.command:sub(1, 40)), cwd = a.cwd, command = { shell, "-c", a.command },
                     open = a.open, group = "mcp" }
local deadline = os.time() + (a.timeout or 600)
local info = swarm.session(s.id)
while info and info.state == "running" and os.time() < deadline do
  swarm.sleep(0.25)
  info = swarm.session(s.id)
end
local c = swarm.capture{ session = s.id, unwrap = true }
local lines = c.lines
while #lines > 0 and lines[#lines]:match("^%s*$") do table.remove(lines) end
local n = a.lines or 60
local first = math.max(1, #lines - n + 1)
local tail = {}
for i = first, #lines do table.insert(tail, lines[i]) end
local done = info and info.state ~= "running"
return { session = s.id, finished = done, exit_code = info and info.exit_code, output = table.concat(tail, "\n"),
         note = (not done) and "still running; read_screen or wait_for_output to follow it" or nil }"#,
    },
    Tool {
        name: "wait_for_output",
        description: "Wait until a session prints a line containing text (or matching the regular expression pattern), up to timeout seconds. Something already on screen counts. Returns the matching line, or a timeout.",
        schema: || {
            json!({ "type": "object", "properties": {
                "session": session_prop(),
                "text": { "type": "string" },
                "pattern": { "type": "string", "description": "A regular expression (Rust syntax)" },
                "timeout": { "type": "number", "default": 60 } }, "required": ["session"] })
        },
        lua: r#"
local a = swarm.args
local m, why = swarm.wait_for{ session = a.session, text = a.text, pattern = a.pattern, timeout = a.timeout or 60 }
if not m then return { matched = false, why = why } end
return { matched = true, line = m.line, groups = m.groups }"#,
    },
    Tool {
        name: "search_output",
        description: "Search every session's output, scrollback included, for text. Returns the sessions and line numbers where it appears.",
        schema: || json!({ "type": "object", "properties": { "text": { "type": "string" }, "case_sensitive": { "type": "boolean" } }, "required": ["text"] }),
        lua: r#"return swarm.search(swarm.args.text, { case_sensitive = swarm.args.case_sensitive, max = 50 })"#,
    },
    Tool {
        name: "list_actions",
        description: "List the user's own Swarm actions (from init.lua and the project's trusted .swarm.lua): name, title, description and arguments.",
        schema: || json!({ "type": "object", "properties": {} }),
        lua: "",
    },
    Tool {
        name: "run_action",
        description: "Run one of the user's Swarm actions by name, with arguments as an object. Returns what the action returns.",
        schema: || json!({ "type": "object", "properties": { "name": { "type": "string" }, "args": { "type": "object" } }, "required": ["name"] }),
        lua: "",
    },
    Tool {
        name: "list_agents",
        description: "List the coding agents running in Swarm sessions (Claude Code, Codex, OpenCode, Pi): session, state (working, waiting, done…), what they wait for, their worktree and branch.",
        schema: || json!({ "type": "object", "properties": {} }),
        lua: r#"return swarm.agent.list()"#,
    },
    Tool {
        name: "agent_reply",
        description: "The last reply of the coding agent in a session.",
        schema: || json!({ "type": "object", "properties": { "session": session_prop() }, "required": ["session"] }),
        lua: r#"
local r, why = swarm.agent.last_reply(swarm.args.session)
return r or { error = why }"#,
    },
    Tool {
        name: "notify",
        description: "Send the user a notification (desktop, or where their notify settings say).",
        schema: || json!({ "type": "object", "properties": { "title": { "type": "string" }, "body": { "type": "string" } }, "required": ["body"] }),
        lua: r#"
local ok, why = swarm.notify{ title = swarm.args.title or "From your agent", body = swarm.args.body }
return ok and "sent" or { error = why }"#,
    },
];

/// Runs this swarmctl with `args`: what it printed, and whether it worked.
async fn swarmctl(args: &[String]) -> (bool, String) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "swarmctl".into());
    let out = tokio::process::Command::new(exe).args(args).stdin(std::process::Stdio::null()).output().await;
    match out {
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if o.status.success() {
                // A plain string comes back as text, not as a JSON string.
                let stdout = match serde_json::from_str::<Value>(&stdout) {
                    Ok(Value::String(s)) => s,
                    _ => stdout,
                };
                (true, if stdout.is_empty() { stderr } else { stdout })
            } else {
                (false, if stderr.is_empty() { stdout } else { stderr.trim_start_matches("swarmctl: ").to_string() })
            }
        }
        Err(e) => (false, format!("can't run swarmctl: {e}")),
    }
}

pub(crate) async fn call(name: &str, args: &Value) -> (bool, String) {
    let Some(tool) = TOOLS.iter().find(|t| t.name == name) else { return (false, format!("no tool named {name}")) };
    let args_json = if args.is_object() { args.to_string() } else { "{}".to_string() };
    match tool.name {
        "list_actions" => swarmctl(&["--json".into(), "actions".into()]).await,
        "run_action" => {
            let Some(action) = args.get("name").and_then(|v| v.as_str()) else { return (false, "name is required".into()) };
            let a = args.get("args").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
            swarmctl(&["do".into(), action.into(), "--args".into(), a.to_string()]).await
        }
        _ => swarmctl(&["do".into(), "-e".into(), tool.lua.into(), "--args".into(), args_json]).await,
    }
}

fn tools_list() -> Value {
    let tools: Vec<Value> = TOOLS.iter().map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": (t.schema)() })).collect();
    json!({ "tools": tools })
}

/// The answer to one message, or None for a notification.
pub(crate) async fn handle(msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => {
            let version = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18");
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "swarm", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Swarm runs the user's terminal sessions. Use these tools to look at other sessions, run commands where the user can watch them, wait for output, and run the user's own actions."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools_list()),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if !TOOLS.iter().any(|t| t.name == name) {
                Err((-32602, format!("unknown tool {name}")))
            } else {
                let (ok, text) = call(name, &args).await;
                Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": !ok }))
            }
        }
        _ if id.is_none() => return None,
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        other => Err((-32601, format!("method not found: {other}"))),
    };
    let id = id?;
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    })
}

pub async fn serve() -> Result<i32> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(v) = rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if out.write_all(line.as_bytes()).await.is_err() || out.flush().await.is_err() {
                return;
            }
        }
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } }));
                continue;
            }
        };
        // Tools can take a while (run_command): answer each as it finishes.
        let tx = tx.clone();
        tokio::spawn(async move {
            if let Some(reply) = handle(msg).await {
                let _ = tx.send(reply);
            }
        });
    }
    drop(tx);
    let _ = writer.await;
    Ok(0)
}
