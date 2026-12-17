//! What `init.lua` sets up: key bindings, modes, custom actions and settings.
//! The app reads this model (`swarmctl config check --json`); swarmctl runs the actions.

use std::collections::BTreeMap;

use serde::Serialize;

use super::keyspec::{self, KeySpec};

/// Where a bound key leads.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Binding {
    /// Canonical key text, such as `ctrl+b>c` or `resize/left`.
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub keys: Vec<String>,
    /// An action: a client's (dotted, like `pane.split`) or a custom one.
    /// A Lua function bound directly is the hidden custom action `_key_<n>`.
    pub action: String,
    pub args: serde_json::Value,
    /// `init.lua:3`.
    pub source: String,
}

/// `swarm.unbind`: a key taken away from the client's defaults (or, in a
/// mode, blocked there).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Removal {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Only when bound to this action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    pub source: String,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Mode {
    pub exclusive: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Action {
    pub name: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub category: String,
    pub keywords: Vec<String>,
    /// Argument name to type (`string`, `number?`, …), or `None` to accept anything.
    pub args: Option<BTreeMap<String, String>>,
    /// A JSON Schema given instead of the simple form.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
    pub repeats: bool,
    /// Hidden from the palette: a Lua function bound straight to a key.
    pub hidden: bool,
    pub source: String,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warning,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Diagnostic {
    pub level: Level,
    /// `init.lua:3`, or empty when the problem isn't on one line.
    pub source: String,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let level = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        if self.source.is_empty() {
            write!(f, "{level} {}", self.message)
        } else {
            write!(f, "{level} {}: {}", self.source, self.message)
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Config {
    pub path: String,
    pub exists: bool,
    pub bindings: Vec<Binding>,
    pub removals: Vec<Removal>,
    pub modes: BTreeMap<String, Mode>,
    pub actions: BTreeMap<String, Action>,
    pub settings: BTreeMap<String, serde_json::Value>,
    /// Scripts the daemon keeps running (`swarm.service`, `swarmctl service up`).
    pub services: BTreeMap<String, Service>,
    /// Command guards (`swarm.guard`), in order.
    pub guards: Vec<super::guards::GuardInfo>,
    /// Status segments the app shows (`swarm.segment`), in order.
    pub segments: Vec<Segment>,
    /// Development servers' ports (`swarm.port`).
    pub ports: Vec<Port>,
    /// Environment variables read from a password store (`swarm.secrets`): references, not values.
    pub secrets: Vec<super::secrets::Secrets>,
    /// Rules that turn output into links (`swarm.link`), in order.
    pub links: Vec<Link>,
    /// The project file loaded after init.lua, if any (`.swarm.lua`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

/// `swarm.segment{ name, … }`: a piece of text the app shows in the status
/// area of a session's pane, from its `segment.<name>` metadata.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Segment {
    pub name: String,
    /// Shown before the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `left` or `right` (the default).
    pub align: String,
    pub source: String,
}

/// `swarm.link{ pattern, open | url | action }`: output that matches becomes a link.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Link {
    /// A regular expression (Rust syntax).
    pub pattern: String,
    /// What a click does: `file` (open `$1` at line `$2`, column `$3` in the
    /// editor), `url` (open the expanded `target`), or `action` (run the
    /// action named by `target`, with the match as arguments).
    pub open: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub source: String,
}

/// `swarm.port{ port, name, path, open }`.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Port {
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The page to open, from `/`.
    pub path: String,
    /// `swarm.dev_servers` opens it in the browser when the server starts.
    pub open: bool,
    pub source: String,
}

/// `swarm.service{ name, script, args, all, restart }`.
#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq)]
pub struct Service {
    pub name: String,
    /// The script's full path.
    pub script: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Hears every session (`swarmctl do --all`); the default.
    #[serde(default = "yes")]
    pub all: bool,
    /// `on-failure` (the default), `always` or `never`.
    #[serde(default = "on_failure")]
    pub restart: String,
    #[serde(default)]
    pub source: String,
}

fn yes() -> bool {
    true
}

fn on_failure() -> String {
    "on-failure".into()
}

pub const RESTART_POLICIES: &[&str] = &["on-failure", "always", "never"];

/// Valid service names: like action names, with `-` too.
pub fn valid_service_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Where notifications can go.
pub const NOTIFY_VIA: &[&str] = &["desktop", "ntfy", "webhook"];

/// The app's actions under their short names: what `swarm.bind` and
/// `swarm.app.perform` can name besides custom actions. The app also takes any
/// of its own binding names, which have a colon (`pane_group:add_right`).
/// Keep in step with `app_action` in swarm-app's `app/src/swarm/lua_config.rs`.
pub const APP_ACTIONS: &[&str] = &[
    "client.mode.enter",
    "client.mode.exit",
    "client.mode.exit_all",
    "client.tab.close",
    "client.tab.goto",
    "client.tab.new",
    "client.tab.next",
    "client.tab.previous",
    "client.window.new",
    "config.reload",
    "font.bigger",
    "font.reset",
    "font.smaller",
    "host.connect",
    "notify",
    "pane.clear",
    "pane.close",
    "pane.find",
    "pane.focus",
    "pane.hints",
    "pane.navigate",
    "pane.next",
    "pane.open",
    "pane.prev",
    "pane.previous",
    "pane.rename",
    "pane.resize",
    "pane.send_key",
    "pane.split",
    "pane.zoom",
    "panel.set",
    "review.open",
    "session.new",
    "session.open",
    "session.switch",
    "settings.open",
    "tab.close",
    "tab.goto",
    "tab.new",
    "tab.next",
    "tab.open",
    "tab.prev",
    "tab.previous",
    "tab.rename",
    "tabs.report",
    "window.close",
    "window.new",
];

/// `22:00-08:00` as minutes of the day.
pub fn quiet_hours(span: &str) -> Option<(u32, u32)> {
    let time = |t: &str| -> Option<u32> {
        let (h, m) = t.trim().split_once(':')?;
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(h * 60 + m)
    };
    let (from, to) = span.split_once('-')?;
    Some((time(from)?, time(to)?)).filter(|(a, b)| a != b)
}

/// Whether minute `now` of the day is in quiet hours `span` (which may cross midnight).
pub fn is_quiet(span: &str, now: u32) -> bool {
    quiet_hours(span).is_some_and(|(from, to)| if from < to { (from..to).contains(&now) } else { now >= from || now < to })
}

/// The types an action argument can have.
pub const ARG_TYPES: &[&str] = &["string", "number", "integer", "boolean", "object", "array", "any"];

/// Settings this version knows, with the values each takes. Unknown ones are
/// warnings, so one file works with older and newer versions.
pub enum SettingType {
    Bool,
    /// A whole number, from 1 to this.
    UpTo(i64),
    OneOf(&'static [&'static str]),
}

pub const SETTINGS: &[(&str, SettingType, &str)] = &[
    ("agents.limit", SettingType::UpTo(50), "how many agents work at once before queued tasks wait"),
    (
        "keys.prefix",
        SettingType::OneOf(&["off", "ctrl-b", "ctrl-a"]),
        "tmux-style prefix keys in the app",
    ),
    ("keys.defaults", SettingType::Bool, "false leaves out every default shortcut the app has"),
    ("resume.defaults", SettingType::Bool, "false turns off the built-in resume rules"),
];

impl Config {
    pub fn error(&mut self, source: &str, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic { level: Level::Error, source: source.into(), message: message.into() });
    }

    pub fn warn(&mut self, source: &str, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic { level: Level::Warning, source: source.into(), message: message.into() });
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.level == Level::Error)
    }

    /// `swarm.bind`: the newest binding for a key wins, and a key either runs an
    /// action or starts a sequence; when both, the newer one wins (with a warning).
    pub fn bind(&mut self, spec: KeySpec, action: String, args: serde_json::Value, source: &str) {
        let key = spec.text();
        let mut shadowed = Vec::new();
        self.bindings.retain(|b| {
            if b.mode != spec.mode {
                return true;
            }
            if b.keys == spec.keys {
                return false;
            }
            let (short, long) = if b.keys.len() < spec.keys.len() { (&b.keys, &spec.keys) } else { (&spec.keys, &b.keys) };
            if long.starts_with(short) {
                shadowed.push(b.clone());
                return false;
            }
            true
        });
        for b in shadowed {
            self.warn(
                source,
                format!("{key} hides {} from {}: a key can't both run an action and start a sequence", b.key, b.source),
            );
        }
        if let Some(m) = &spec.mode {
            self.modes.entry(m.clone()).or_default();
            // Binding a key a mode blocked unblocks it.
            self.removals.retain(|r| !(r.mode.as_ref() == Some(m) && r.key == key && r.action.is_none()));
        }
        self.bindings.push(Binding { key, mode: spec.mode, keys: spec.keys, action, args, source: source.into() });
    }

    /// `swarm.unbind(key[, action])`. Returns how many of this file's bindings it removed.
    pub fn unbind(&mut self, spec: KeySpec, action: Option<String>, source: &str) -> usize {
        let key = spec.text();
        let before = self.bindings.len();
        self.bindings.retain(|b| !(b.key == key && action.as_ref().is_none_or(|a| *a == b.action)));
        let removed = before - self.bindings.len();
        if let Some(m) = &spec.mode {
            self.modes.entry(m.clone()).or_default();
        }
        self.removals.push(Removal { key, mode: spec.mode, action, source: source.into() });
        removed
    }

    /// `swarm.unbind(binding)`, with a table from `swarm.bindings()`: that one
    /// binding, and nothing of the app's. Returns 1, or 0 if it's gone already.
    pub fn unbind_one(&mut self, key: &str, mode: Option<&str>, source: &str) -> usize {
        let before = self.bindings.len();
        if let Some(i) = self.bindings.iter().position(|b| b.key == key && b.mode.as_deref() == mode && b.source == source) {
            self.bindings.remove(i);
        }
        before - self.bindings.len()
    }

    /// `swarm.unbind{ mode = "resize" }`.
    pub fn remove_mode(&mut self, mode: &str) {
        self.modes.remove(mode);
        self.bindings.retain(|b| b.mode.as_deref() != Some(mode));
        self.removals.retain(|r| r.mode.as_deref() != Some(mode));
    }

    pub fn define_action(&mut self, action: Action) {
        if let Some(old) = self.actions.get(&action.name) {
            let msg = format!("action {} was defined at {}; this one replaces it", action.name, old.source);
            let src = action.source.clone();
            self.warn(&src, msg);
        }
        self.actions.insert(action.name.clone(), action);
    }

    pub fn set(&mut self, key: &str, value: serde_json::Value, source: &str) {
        if let Some(rest) = key.strip_prefix("notify.") {
            let ok = match rest {
                "via" => {
                    let one = |v: &serde_json::Value| v.as_str().is_some_and(|s| NOTIFY_VIA.contains(&s));
                    one(&value) || value.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(one))
                }
                "quiet" => value.as_str().is_some_and(|v| quiet_hours(v).is_some()),
                "unfocused" | "digest" => value.is_boolean(),
                "long_command" => value.as_bool() == Some(false) || value.as_f64().is_some_and(|n| n >= 1.0),
                "ntfy.topic" | "ntfy.server" | "ntfy.token" | "webhook.url" => value.as_str().is_some_and(|s| !s.is_empty()),
                _ => {
                    self.warn(source, format!("swarm.set: this version doesn't know the setting {key:?}"));
                    return;
                }
            };
            if !ok {
                let want = match rest {
                    "via" => format!("{} (or a list of them)", NOTIFY_VIA.join(", ")),
                    "quiet" => "a time span such as \"22:00-08:00\"".into(),
                    "unfocused" | "digest" => "true or false".into(),
                    "long_command" => "a number of seconds, or false".into(),
                    _ => "text".into(),
                };
                self.error(source, format!("swarm.set: {key} takes {want}, not {value}"));
                return;
            }
            self.settings.insert(key.to_string(), value);
            return;
        }
        if key == "ask.model" || key == "ask.command" {
            let ok = if key == "ask.model" {
                value.as_str().is_some_and(|s| !s.is_empty() && !s.starts_with('-'))
            } else {
                value.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|v| v.is_string()))
            };
            if !ok {
                self.error(source, format!("swarm.set: {key} takes {}, not {value}", if key == "ask.model" { "a model's name" } else { "a command as a list of words" }));
                return;
            }
            self.settings.insert(key.to_string(), value);
            return;
        }
        if let Some(rest) = key.strip_prefix("resume.trust.") {
            let ok = match rest.split_once('.') {
                None => value.is_boolean(),
                Some((_, "dir")) => value.is_string() || value.as_array().is_some_and(|a| a.iter().all(|v| v.is_string())),
                Some(_) => {
                    self.warn(source, format!("swarm.set: this version doesn't know the setting {key:?}"));
                    return;
                }
            };
            if !ok {
                self.error(source, format!("swarm.set: {key} takes true or false (or, for .dir, a folder or a list of folders), not {value}"));
                return;
            }
            self.settings.insert(key.to_string(), value);
            return;
        }
        match SETTINGS.iter().find(|(k, _, _)| *k == key) {
            None => self.warn(source, format!("swarm.set: this version doesn't know the setting {key:?}")),
            Some((_, ty, _)) => {
                let ok = match ty {
                    SettingType::Bool => value.is_boolean(),
                    SettingType::UpTo(max) => value.as_i64().is_some_and(|n| (1..=*max).contains(&n)),
                    SettingType::OneOf(values) => value.as_str().is_some_and(|v| values.contains(&v)),
                };
                if !ok {
                    let want = match ty {
                        SettingType::Bool => "true or false".to_string(),
                        SettingType::UpTo(max) => format!("a whole number from 1 to {max}"),
                        SettingType::OneOf(v) => format!("one of {}", v.join(", ")),
                    };
                    self.error(source, format!("swarm.set: {key} takes {want}, not {value}"));
                    return;
                }
            }
        }
        self.settings.insert(key.to_string(), value);
    }

    /// Checks that only make sense once the whole file has loaded.
    pub fn finish(&mut self) {
        let mut found = Vec::new();
        for b in &self.bindings {
            if b.action.contains(':') {
                continue; // One of the app's editable bindings by its own name (`pane_group:add_right`).
            }
            if b.action.contains('.') {
                if !APP_ACTIONS.contains(&b.action.as_str()) {
                    found.push((b.source.clone(), format!("{} is bound to {}, which isn't one of the app's actions", b.key, b.action)));
                }
                continue;
            }
            match self.actions.get(&b.action) {
                None => found.push((b.source.clone(), format!("{} is bound to {}, which isn't an action defined here", b.key, b.action))),
                Some(a) => {
                    if let Err(e) = check_args(a, &b.args) {
                        found.push((b.source.clone(), format!("{}: {e}", b.key)));
                    }
                }
            }
        }
        for l in &self.links {
            if let (true, Some(a)) = (l.open == "action", &l.target) {
                if !self.actions.contains_key(a) {
                    found.push((l.source.clone(), format!("the link for {:?} runs {a}, which isn't an action defined here", l.pattern)));
                }
            }
        }
        for (src, msg) in found {
            self.warn(&src, msg);
        }
    }

    /// The summary `swarmctl config check` prints.
    pub fn summary(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!("path: {}\n", self.path));
        s.push_str(&format!("exists: {}\n", if self.exists { "yes" } else { "no" }));
        s.push_str(&format!("bindings: {}\n", self.bindings.len()));
        s.push_str(&format!("removals: {}\n", self.removals.len()));
        s.push_str(&format!("modes: {}\n", self.modes.len()));
        s.push_str(&format!("actions: {}\n", self.actions.values().filter(|a| !a.hidden).count()));
        s.push_str(&format!("settings: {}\n", self.settings.len()));
        s.push_str(&format!("services: {}\n", self.services.len()));
        s.push_str(&format!("guards: {}\n", self.guards.len()));
        s.push_str(&format!("segments: {}\n", self.segments.len()));
        s.push_str(&format!("links: {}\n", self.links.len()));
        s.push_str(&format!("ports: {}\n", self.ports.len()));
        s.push_str(&format!("secrets: {}\n", self.secrets.iter().map(|s| s.env.len()).sum::<usize>()));
        if let Some(p) = &self.project {
            s.push_str(&format!("project: {p}\n"));
        }
        s
    }
}

/// `string`, `number?` and so on.
pub fn valid_arg_type(t: &str) -> bool {
    ARG_TYPES.contains(&t.strip_suffix('?').unwrap_or(t))
}

/// Checks `args` (a JSON object) against what the action declares.
pub fn check_args(action: &Action, args: &serde_json::Value) -> Result<(), String> {
    let Some(spec) = &action.args else { return Ok(()) };
    let empty = serde_json::Map::new();
    let given = match args {
        serde_json::Value::Object(m) => m,
        serde_json::Value::Null => &empty,
        _ => return Err("arguments must be a table of names to values".into()),
    };
    let takes = || {
        if spec.is_empty() {
            "the action takes no arguments".to_string()
        } else {
            let names: Vec<String> =
                spec.iter().map(|(k, t)| if t.ends_with('?') { format!("{k}?") } else { k.clone() }).collect();
            format!("the action takes {}", names.join(", "))
        }
    };
    for (k, v) in given {
        let Some(t) = spec.get(k) else { return Err(format!("no argument named {k:?}; {}", takes())) };
        let base = t.strip_suffix('?').unwrap_or(t);
        let ok = match base {
            "string" => v.is_string(),
            "number" => v.is_number(),
            "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
            "boolean" => v.is_boolean(),
            "object" => v.is_object(),
            "array" => v.is_array(),
            _ => true,
        };
        if !ok {
            return Err(format!("argument {k} must be {base}, got {v}"));
        }
    }
    for (k, t) in spec {
        if !t.ends_with('?') && !given.contains_key(k) {
            return Err(format!("missing argument {k}; {}", takes()));
        }
    }
    Ok(())
}

/// Turns `key=value` words from the command line into arguments, typed by the
/// action's declaration (undeclared values are guessed: numbers, true/false,
/// JSON objects and arrays, else strings).
#[cfg(test)]
pub fn parse_cli_args(action: &Action, words: &[String]) -> Result<serde_json::Value, String> {
    let value = parse_cli_words(action, words)?;
    check_args(action, &value)?;
    Ok(value)
}

/// `name=value` words typed by what the action declares, unchecked.
pub fn parse_cli_words(action: &Action, words: &[String]) -> Result<serde_json::Value, String> {
    let mut out = serde_json::Map::new();
    for w in words {
        let Some((k, v)) = w.split_once('=') else {
            return Err(format!("expected name=value, got {w:?}"));
        };
        let declared = action.args.as_ref().and_then(|a| a.get(k)).map(|t| t.trim_end_matches('?').to_string());
        let value = match declared.as_deref() {
            Some("string") => serde_json::Value::String(v.into()),
            Some("number") | Some("integer") => {
                serde_json::from_str::<serde_json::Number>(v).map(serde_json::Value::Number).map_err(|_| format!("{k}: {v:?} isn't a number"))?
            }
            Some("boolean") => match v {
                "true" | "yes" | "on" | "1" => serde_json::Value::Bool(true),
                "false" | "no" | "off" | "0" => serde_json::Value::Bool(false),
                _ => return Err(format!("{k}: {v:?} isn't true or false")),
            },
            Some("object") | Some("array") => serde_json::from_str(v).map_err(|e| format!("{k}: {e}"))?,
            _ => guess(v),
        };
        out.insert(k.to_string(), value);
    }
    Ok(serde_json::Value::Object(out))
}

fn guess(v: &str) -> serde_json::Value {
    if v == "true" || v == "false" {
        return serde_json::Value::Bool(v == "true");
    }
    if let Ok(n) = serde_json::from_str::<serde_json::Number>(v) {
        return serde_json::Value::Number(n);
    }
    if v.starts_with('{') || v.starts_with('[') {
        if let Ok(j) = serde_json::from_str(v) {
            return j;
        }
    }
    serde_json::Value::String(v.into())
}

/// Valid custom action names: lowercase letters, digits and `_`, no dot.
pub fn valid_action_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn parse_key(text: &str) -> Result<KeySpec, String> {
    keyspec::parse(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(s: &str) -> KeySpec {
        keyspec::parse(s).unwrap()
    }

    fn action(args: &[(&str, &str)]) -> Action {
        Action {
            name: "dev".into(),
            title: "Dev".into(),
            description: None,
            category: "Actions".into(),
            keywords: vec![],
            args: Some(args.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
            schema: None,
            repeats: false,
            hidden: false,
            source: "init.lua:1".into(),
        }
    }

    #[test]
    fn the_newest_binding_wins() {
        let mut c = Config::default();
        c.bind(key("cmd+d"), "pane.split".into(), json!({"direction": "right"}), "a:1");
        c.bind(key("Cmd+D"), "pane.zoom".into(), json!(null), "a:2");
        assert_eq!(c.bindings.len(), 1);
        assert_eq!(c.bindings[0].action, "pane.zoom");
    }

    #[test]
    fn a_key_runs_an_action_or_starts_a_sequence() {
        let mut c = Config::default();
        c.bind(key("cmd+k"), "pane.zoom".into(), json!(null), "a:1");
        c.bind(key("cmd+k>s"), "session.switch".into(), json!(null), "a:2");
        assert_eq!(c.bindings.iter().map(|b| b.key.as_str()).collect::<Vec<_>>(), vec!["cmd+k>s"]);
        assert_eq!(c.diagnostics.len(), 1);
        // Modes are separate.
        c.bind(key("resize/cmd+k"), "pane.zoom".into(), json!(null), "a:3");
        assert_eq!(c.bindings.len(), 2);
        assert!(c.modes.contains_key("resize"));
    }

    #[test]
    fn unbind_removes_and_records() {
        let mut c = Config::default();
        c.bind(key("ctrl+b>c"), "client.tab.new".into(), json!(null), "a:1");
        c.bind(key("cmd+t"), "client.tab.new".into(), json!(null), "a:2");
        c.unbind(key("cmd+t"), Some("pane.zoom".into()), "a:3");
        assert_eq!(c.bindings.len(), 2, "only when bound to that action");
        c.unbind(key("ctrl+b"), None, "a:4");
        assert_eq!(c.bindings.len(), 2, "unbinding a key leaves its sequences");
        c.unbind(key("ctrl+b>c"), None, "a:5");
        assert_eq!(c.bindings.len(), 1);
        assert_eq!(c.removals.len(), 3);
        c.bind(key("resize/left"), "pane.resize".into(), json!({}), "a:6");
        c.remove_mode("resize");
        assert!(c.modes.is_empty());
        assert_eq!(c.bindings.len(), 1);
    }

    #[test]
    fn settings_are_checked() {
        let mut c = Config::default();
        c.set("keys.prefix", json!("ctrl-b"), "a:1");
        c.set("keys.prefix", json!("ctrl-x"), "a:2");
        c.set("future.thing", json!(1), "a:3");
        assert_eq!(c.settings.get("keys.prefix"), Some(&json!("ctrl-b")));
        assert!(c.has_errors());
        assert_eq!(c.diagnostics.iter().filter(|d| d.level == Level::Warning).count(), 1);
    }

    #[test]
    fn arguments_are_checked() {
        let a = action(&[("file", "string"), ("ratio", "number?")]);
        assert!(check_args(&a, &json!({"file": "x"})).is_ok());
        assert!(check_args(&a, &json!({"file": "x", "ratio": 0.5})).is_ok());
        assert!(check_args(&a, &json!({"ratio": 0.5})).unwrap_err().contains("missing argument file"));
        let e = check_args(&a, &json!({"file": "x", "bogus": 1})).unwrap_err();
        assert_eq!(e, "no argument named \"bogus\"; the action takes file, ratio?");
        let v = parse_cli_args(&a, &["file=app.log".into(), "ratio=0.4".into()]).unwrap();
        assert_eq!(v, json!({"file": "app.log", "ratio": 0.4}));
        assert!(parse_cli_args(&a, &["file=1".into()]).is_ok(), "a declared string stays a string");
        assert!(parse_cli_args(&a, &["ratio=x".into(), "file=a".into()]).is_err());
    }

    #[test]
    fn unknown_actions_are_warned_about_at_the_end() {
        let mut c = Config::default();
        c.bind(key("cmd+e"), "scratch".into(), json!(null), "a:1");
        c.bind(key("cmd+f"), "pane.zoom".into(), json!(null), "a:2");
        c.finish();
        assert_eq!(c.diagnostics.len(), 1);
        assert!(c.diagnostics[0].message.contains("scratch"));
    }
}
