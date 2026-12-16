//! `swarmctl repl`: a Lua prompt connected to the sessions. Handlers and
//! timers set at the prompt run while it waits for the next line.

use std::io::{BufRead, IsTerminal};

use anyhow::Result;
use mlua::{Lua, MultiValue, Table, Value};
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::{Config, Editor};
use tokio::sync::{mpsc, oneshot};

use super::{idle_until, lua_anyhow, short_error, Runtime, STOP};

/// Completes `swarm.…` names.
#[derive(rustyline::Helper, rustyline::Hinter, rustyline::Highlighter, rustyline::Validator)]
struct Names(Vec<String>);

impl rustyline::completion::Completer for Names {
    type Candidate = String;

    fn complete(&self, line: &str, pos: usize, _: &rustyline::Context<'_>) -> rustyline::Result<(usize, Vec<String>)> {
        let before = &line[..pos];
        let from = before.rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).map_or(0, |i| i + 1);
        let word = &before[from..];
        // One level at a time: `swarm.` offers `swarm.agent`, not everything in it.
        let found = self.0.iter().filter(|n| !word.is_empty() && n.starts_with(word) && !n[word.len()..].contains('.')).cloned().collect();
        Ok((from, found))
    }
}

/// Every name under `swarm`, dotted.
fn names(lua: &Lua) -> Vec<String> {
    fn walk(prefix: &str, t: &Table, depth: u8, out: &mut Vec<String>) {
        for (k, v) in t.pairs::<String, Value>().flatten() {
            let name = format!("{prefix}.{k}");
            if let (Value::Table(t), true) = (&v, depth < 3) {
                walk(&name, t, depth + 1, out);
            }
            out.push(name);
        }
    }
    let mut out = vec!["swarm".to_string()];
    if let Ok(t) = lua.globals().get::<Table>("swarm") {
        walk("swarm", &t, 0, &mut out);
    }
    out.sort();
    out
}

type Ask = (&'static str, oneshot::Sender<Option<String>>);

/// Reads lines on a thread of its own, when asked with a prompt. `None` ends it.
fn reader(names: Vec<String>) -> mpsc::UnboundedSender<Ask> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Ask>();
    std::thread::spawn(move || {
        if !std::io::stdin().is_terminal() {
            let mut lines = std::io::stdin().lock().lines();
            while let Some((_, reply)) = rx.blocking_recv() {
                let _ = reply.send(lines.next().and_then(Result::ok));
            }
            return;
        }
        let history = swarm_proto::paths::state_dir().join("repl-history");
        let config = Config::builder().auto_add_history(false).completion_type(rustyline::CompletionType::List).build();
        let Ok(mut editor) = Editor::<Names, DefaultHistory>::with_config(config) else { return };
        editor.set_helper(Some(Names(names)));
        let _ = editor.load_history(&history);
        while let Some((prompt, reply)) = rx.blocking_recv() {
            let line = loop {
                match editor.readline(prompt) {
                    // Ctrl-C drops the line, as a shell does.
                    Err(ReadlineError::Interrupted) if prompt == PROMPT => continue,
                    Err(ReadlineError::Interrupted) => break Some(CANCEL.to_string()),
                    Err(_) => break None,
                    Ok(l) => {
                        if !l.trim().is_empty() && editor.add_history_entry(l.as_str()).unwrap_or(false) {
                            let _ = editor.save_history(&history);
                        }
                        break Some(l);
                    }
                }
            };
            let _ = reply.send(line);
        }
    });
    tx
}

const PROMPT: &str = "swarm> ";
const MORE: &str = "   ... ";
/// Ctrl-C in the middle of something longer than a line.
const CANCEL: &str = "\u{3}";

/// A value as the prompt shows it.
fn show(lua: &Lua, v: &Value) -> String {
    match v {
        Value::String(s) => format!("{:?}", s.to_string_lossy()),
        Value::Table(_) => super::from_lua(lua, v.clone())
            .ok()
            .filter(|j| j.as_object().is_none_or(|o| !o.is_empty()))
            .and_then(|j| serde_json::to_string_pretty(&j).ok())
            .unwrap_or_else(|| v.to_string().unwrap_or_else(|_| "table".into())),
        v => v.to_string().unwrap_or_else(|_| v.type_name().into()),
    }
}

enum Entered {
    Ran,
    /// More lines are needed to make it whole.
    Unfinished,
}

async fn enter(lua: &Lua, code: &str) -> mlua::Result<Entered> {
    // `1 + 1` shows its value, as `return 1 + 1` would.
    let f = match lua.load(format!("return {code}")).set_name("=repl").into_function() {
        Ok(f) => f,
        Err(_) => match lua.load(code).set_name("=repl").into_function() {
            Ok(f) => f,
            Err(mlua::Error::SyntaxError { incomplete_input: true, .. }) => return Ok(Entered::Unfinished),
            Err(e) => return Err(e),
        },
    };
    let out = f.call_async::<MultiValue>(()).await?;
    if !out.is_empty() {
        let shown: Vec<String> = out.iter().map(|v| show(lua, v)).collect();
        println!("{}", shown.join("\t"));
        // The last answer, for the next line.
        lua.globals().set("_", out.front().cloned().unwrap_or(Value::Nil))?;
    }
    Ok(Entered::Ran)
}

impl Runtime {
    /// Runs the prompt until Ctrl-D or `swarm.stop()`. Returns the exit status.
    pub async fn repl(&self) -> Result<i32> {
        self.follow();
        if std::io::stdin().is_terminal() {
            println!("swarm {}: Lua with your sessions. Tab completes, Ctrl-D leaves.", swarm_proto::VERSION);
        }
        let lines = reader(names(&self.lua));
        let (lua, st) = (self.lua.clone(), self.state.clone());
        let main = async move {
            let mut code = String::new();
            loop {
                let (reply, line) = oneshot::channel();
                if lines.send((if code.is_empty() { PROMPT } else { MORE }, reply)).is_err() {
                    return;
                }
                let Some(Ok(Some(line))) = idle_until(&st, line, None).await else { return };
                if line == CANCEL {
                    code.clear();
                    continue;
                }
                code.push_str(&line);
                code.push('\n');
                if code.trim().is_empty() {
                    code.clear();
                    continue;
                }
                match enter(&lua, code.trim_end()).await {
                    // An empty line gives up on the rest.
                    Ok(Entered::Unfinished) if !line.trim().is_empty() => continue,
                    Ok(Entered::Unfinished) => eprintln!("that isn't finished; start again"),
                    Ok(Entered::Ran) => {}
                    Err(e) => {
                        let msg = short_error(&e);
                        if !msg.contains(STOP) {
                            eprintln!("{msg}");
                        }
                    }
                }
                code.clear();
            }
        };
        self.run_main(&self.main_task(), main).await.map_err(|e| anyhow::anyhow!("{}", lua_anyhow(mlua::Error::external(e.to_string()))))?;
        Ok(self.stopped().unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_run_or_ask_for_more() {
        let lua = Lua::new();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let run = |code: &str| rt.block_on(enter(&lua, code));
        assert!(matches!(run("x = 4"), Ok(Entered::Ran)));
        assert!(matches!(run("x + 1"), Ok(Entered::Ran)));
        assert_eq!(lua.globals().get::<i64>("_").unwrap(), 5);
        assert!(matches!(run("for i = 1, 2 do"), Ok(Entered::Unfinished)));
        assert!(run("x x").is_err());
        assert!(run("error('no')").is_err());
    }

    #[test]
    fn names_complete_one_level_at_a_time() {
        use rustyline::completion::Completer;
        let n = Names(["swarm", "swarm.agent", "swarm.agent.list", "swarm.app"].map(String::from).to_vec());
        let h = DefaultHistory::new();
        let (at, found) = n.complete("print(swarm.a", 13, &rustyline::Context::new(&h)).unwrap();
        assert_eq!((at, found), (6, vec!["swarm.agent".to_string(), "swarm.app".into()]));
    }
}
