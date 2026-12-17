//! What a host has ready: its layouts and Lua actions. And a session's output to keep.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde_json::{json, Value};
use swarm_client::swarm_proto::{CreateOpts, MetaUpdate, Size};

use crate::{diff, Connection, SwarmError};

const FIND_CTL: &str = include_str!("find-ctl.sh");
/// Starting a layout waits for every session's shell.
const START: Duration = Duration::from_secs(60);
/// Largest export. Output is kept up to 16 MB, and its colors take room on a page.
const MAX_EXPORT: usize = 64 * 1024 * 1024;

/// A session a layout started, and where it goes.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct LayoutPane {
    pub session: String,
    pub tab: u32,
    /// Below the tab's pane before it, instead of to its right.
    pub down: bool,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct StartedLayout {
    /// In order: a tab's first pane, then those split off it.
    pub panes: Vec<LayoutPane>,
    /// Sessions the layout started on other hosts, which this connection doesn't see.
    pub elsewhere: u32,
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    /// A web page with the output's colors.
    Page,
    Text,
}

/// An action defined in the host's `init.lua`, or in a folder's trusted `.swarm.lua`.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct HostAction {
    pub name: String,
    pub title: String,
    pub about: Option<String>,
    pub category: String,
    pub keywords: Vec<String>,
    pub inputs: Vec<ActionInput>,
    /// It describes what it takes in another way (a JSON Schema): ask for a JSON object.
    pub takes_json: bool,
}

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct ActionInput {
    pub name: String,
    /// `string`, `number`, `integer`, `boolean`, `object`, `array` or `any`.
    pub kind: String,
    pub optional: bool,
}

fn failed(reason: impl Into<String>) -> SwarmError {
    SwarmError::Failed { reason: reason.into() }
}

fn text(v: &Value) -> String {
    diff::visible(v.as_str().unwrap_or_default())
}

fn host_action(a: &Value) -> Option<HostAction> {
    // Its name goes back to the host as it is, so it isn't cleaned but has to be clean.
    let name = a["name"].as_str().filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))?;
    let title = Some(text(&a["title"])).filter(|t| !t.is_empty()).unwrap_or_else(|| name.into());
    let inputs = a["args"].as_object().into_iter().flatten().filter_map(|(name, kind)| {
        let kind = kind.as_str()?;
        Some(ActionInput { name: name.clone(), kind: kind.trim_end_matches('?').into(), optional: kind.ends_with('?') })
    });
    Some(HostAction {
        name: name.into(),
        title,
        about: a["description"].as_str().map(diff::visible).filter(|d| !d.is_empty()),
        category: text(&a["category"]),
        keywords: a["keywords"].as_array().into_iter().flatten().map(text).collect(),
        inputs: inputs.collect(),
        takes_json: a["schema"].is_object(),
    })
}

/// What the user typed for an action's inputs, as the JSON object it takes. Empty optional ones
/// are left out. `more`: the object typed for an action that takes one.
fn arguments(inputs: &[ActionInput], typed: &HashMap<String, String>, more: &str) -> Result<String, SwarmError> {
    let mut all = match more.trim() {
        "" => serde_json::Map::new(),
        more => match serde_json::from_str(more) {
            Ok(Value::Object(o)) => o,
            _ => return Err(failed("the arguments aren't a JSON object, like {\"name\": \"x\"}")),
        },
    };
    for input in inputs {
        let given = typed.get(&input.name).map(String::as_str).unwrap_or_default();
        if given.trim().is_empty() && (input.optional || input.kind != "string") {
            if input.optional {
                continue;
            }
            return Err(failed(format!("{} is missing", input.name)));
        }
        let number = given.trim().replace(',', ".");
        let value = match input.kind.as_str() {
            "string" => Some(json!(given)),
            "integer" => number.parse::<i64>().ok().map(Value::from),
            "number" => number.parse::<f64>().ok().filter(|n| n.is_finite()).map(Value::from),
            "boolean" => given.trim().parse::<bool>().ok().map(Value::from),
            "object" => serde_json::from_str(given).ok().filter(Value::is_object),
            "array" => serde_json::from_str(given).ok().filter(Value::is_array),
            // Anything: JSON if it is some, else the text itself.
            _ => Some(serde_json::from_str(given).unwrap_or_else(|_| json!(given))),
        };
        let wanted = match input.kind.as_str() {
            "object" | "array" => format!("a JSON {}", input.kind),
            "integer" => "a whole number".into(),
            kind => format!("a {kind}"),
        };
        all.insert(input.name.clone(), value.ok_or_else(|| failed(format!("{} has to be {wanted}", input.name)))?);
    }
    Ok(Value::Object(all).to_string())
}

#[uniffi::export(async_runtime = "tokio")]
impl Connection {
    /// The names of the layouts saved on the host.
    pub async fn layouts(&self) -> Result<Vec<String>, SwarmError> {
        let list = r#"cd "$HOME/.config/swarm/layouts" 2>/dev/null || exit 0; for f in *.toml; do [ -f "$f" ] && echo "${f%.toml}"; done; exit 0"#;
        let said = self.link.run(list, &[], None, 64 * 1024, Duration::from_secs(20)).await?.text();
        // One that would show differently from what it is can't be chosen.
        Ok(said.lines().filter(|l| !l.is_empty() && diff::visible(l) == **l).map(String::from).collect())
    }

    /// Starts the sessions of the layout `name`, as `swarmctl up` does.
    pub async fn start_layout(&self, name: String) -> Result<StartedLayout, SwarmError> {
        let before: HashSet<String> = self.link.client.list().await?.into_iter().map(|i| i.id).collect();
        let said = self.link.run(&format!("{FIND_CTL}ctl up -- \"$1\" </dev/null"), &[&name], None, 4096, START).await?.text();
        let mut new: Vec<_> = self
            .link
            .client
            .list()
            .await?
            .into_iter()
            .filter(|i| !before.contains(&i.id) && i.ui.get("layout").is_some_and(|l| *l == name))
            .map(|i| {
                let number = |k: &str| i.ui.get(k).and_then(|v| v.parse().ok()).unwrap_or(0u32);
                let down = i.ui.get("layout.split").is_some_and(|s| s == "down");
                (number("layout.tab"), number("layout.pane"), down, i.id)
            })
            .collect();
        new.sort_unstable();
        for (_, _, _, id) in &new {
            // They're on screen here now; a Mac app that connects later needn't open them too.
            let ui = [("layout.open".to_string(), String::new())].into();
            let _ = self.link.client.set_meta(id, MetaUpdate { ui, ..Default::default() }).await;
        }
        // "started web: 3 sessions in 2 tabs"
        let all: u32 = said.rsplit(": ").next().and_then(|t| t.split(' ').next()?.parse().ok()).unwrap_or(0);
        Ok(StartedLayout {
            elsewhere: all.saturating_sub(new.len() as u32),
            panes: new.into_iter().map(|(tab, _, down, session)| LayoutPane { session, tab, down }).collect(),
        })
    }

    /// Everything the host still has of a session's output.
    pub async fn export_output(&self, id: String, kind: ExportKind) -> Result<Vec<u8>, SwarmError> {
        let how = match kind {
            ExportKind::Page => "ctl dump --html -- \"$1\"",
            ExportKind::Text => "ctl dump -- \"$1\"",
        };
        let ran = self.link.run(&format!("{FIND_CTL}{how}"), &[&id], None, MAX_EXPORT, Duration::from_secs(180)).await?;
        if ran.cut {
            return Err(failed("the output is larger than 64 MB"));
        }
        Ok(ran.out)
    }

    /// The host's own actions, with those of session `id`'s folder.
    pub async fn actions(&self, id: Option<String>) -> Result<Vec<HostAction>, SwarmError> {
        let folder = self.folder(id.as_deref()).await?.unwrap_or_default();
        let script = format!("{FIND_CTL}cd -- \"$1\" 2>/dev/null || cd; ctl --json actions </dev/null");
        let said = self.link.run(&script, &[&folder], None, 1024 * 1024, Duration::from_secs(30)).await?.text();
        let all: Vec<Value> = serde_json::from_str(&said).map_err(|_| failed("the host's list of actions can't be read"))?;
        Ok(all.iter().filter_map(host_action).collect())
    }

    /// Runs an action on session `id`, in a session of its own whose id this returns. There it
    /// can ask questions and take its time, whatever happens to this connection.
    pub async fn run_action(
        &self,
        action: HostAction,
        id: Option<String>,
        typed: HashMap<String, String>,
        more: String,
        cols: u16,
        rows: u16,
    ) -> Result<String, SwarmError> {
        let args = arguments(&action.inputs, &typed, &more)?;
        let run = r#"if [ -n "$1" ]; then ctl do -s "$1" --args "$2" -- "$3"; else ctl do --args "$2" -- "$3"; fi"#;
        let command = ["/bin/sh", "-c", &format!("{FIND_CTL}{run}"), "sh", id.as_deref().unwrap_or_default(), &args, &action.name];
        let opts = CreateOpts {
            command: command.map(String::from).to_vec(),
            cwd: self.folder(id.as_deref()).await?,
            size: Size { cols, rows },
            name: Some(action.title),
            ..Default::default()
        };
        Ok(self.link.client.create(opts).await?.id)
    }
}

impl Connection {
    async fn folder(&self, id: Option<&str>) -> Result<Option<String>, SwarmError> {
        let Some(id) = id else { return Ok(None) };
        Ok(self.link.client.list().await?.into_iter().find(|i| i.id == id).and_then(|i| i.cwd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_inputs_become_what_the_action_takes() {
        let input = |name: &str, kind: &str| ActionInput { name: name.into(), kind: kind.trim_end_matches('?').into(), optional: kind.ends_with('?') };
        let inputs = [input("file", "string"), input("n", "integer"), input("ratio", "number?"), input("on", "boolean"), input("x", "any?")];
        let typed = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>();
        let good = arguments(&inputs, &typed(&[("file", "a b'$"), ("n", " 3 "), ("ratio", "0,5"), ("on", "true"), ("x", "[1]")]), "").unwrap();
        assert_eq!(serde_json::from_str::<Value>(&good).unwrap(), json!({"file": "a b'$", "n": 3, "ratio": 0.5, "on": true, "x": [1]}));
        let why = |pairs: &[(&str, &str)]| arguments(&inputs, &typed(pairs), "").unwrap_err().to_string();
        assert_eq!(why(&[("on", "true")]), "n is missing");
        assert_eq!(why(&[("n", "3.5"), ("on", "true")]), "n has to be a whole number");
        assert_eq!(arguments(&[], &typed(&[]), "{\"a\": 1}").unwrap(), r#"{"a":1}"#);
        assert!(arguments(&[], &typed(&[]), "[1]").is_err());
    }

    #[test]
    fn actions_are_read_from_the_hosts_list() {
        let a = host_action(&json!({"name": "dev", "title": "Start\u{1b}[2J", "category": "Dev", "keywords": ["x"], "args": {"file": "string", "n": "number?"}})).unwrap();
        assert!(!a.title.contains('\u{1b}') && !a.takes_json);
        assert_eq!(a.inputs.iter().map(|i| (i.name.as_str(), i.kind.as_str(), i.optional)).collect::<Vec<_>>(), [("file", "string", false), ("n", "number", true)]);
        assert!(host_action(&json!({"name": "free", "title": "", "args": null, "schema": {"type": "object"}})).unwrap().takes_json);
        assert!(host_action(&json!({"name": "-x y"})).is_none());
    }
}
