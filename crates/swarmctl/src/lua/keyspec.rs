//! Key names in `swarm.bind`: `cmd+d`, `ctrl+b>c` (a sequence), `resize/left`
//! (a key in a mode), `ctrl+[KeyA]` (a physical key).

/// A parsed binding: the mode it's in, if any, and its keys in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySpec {
    pub mode: Option<String>,
    /// Each key written the one way: modifiers in a fixed order, then the key.
    pub keys: Vec<String>,
}

impl KeySpec {
    /// The canonical text, such as `resize/ctrl+b>c`.
    pub fn text(&self) -> String {
        let keys = self.keys.join(">");
        match &self.mode {
            Some(m) => format!("{m}/{keys}"),
            None => keys,
        }
    }
}

/// Modifiers in the order they're written back, with the other names each one goes by.
const MODIFIERS: &[(&str, &[&str])] = &[
    ("ctrl", &["control"]),
    ("alt", &["opt", "option"]),
    ("shift", &[]),
    ("cmd", &["command", "super", "meta", "win"]),
];

const NAMED: &[&str] = &[
    "enter", "escape", "tab", "space", "backspace", "delete", "insert", "left", "right", "up", "down", "home",
    "end", "pageup", "pagedown",
];

/// Other spellings of named keys.
const ALIASES: &[(&str, &str)] = &[
    ("return", "enter"),
    ("esc", "escape"),
    ("del", "delete"),
    ("pgup", "pageup"),
    ("pgdn", "pagedown"),
    ("arrowleft", "left"),
    ("arrowright", "right"),
    ("arrowup", "up"),
    ("arrowdown", "down"),
];

pub fn valid_mode_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub fn parse(text: &str) -> Result<KeySpec, String> {
    let (mode, rest) = match text.split_once('/') {
        // `ctrl+/` and `/` are keys, not modes.
        Some((m, k)) if !m.is_empty() && !k.is_empty() && !m.contains('+') => (Some(m), k),
        _ => (None, text),
    };
    if let Some(m) = mode {
        if !valid_mode_name(m) {
            return Err(format!("mode name {m:?}: use lowercase letters, digits, _ and -"));
        }
    }
    let keys = split_sequence(rest).into_iter().map(parse_key).collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Err("no key".into());
    }
    Ok(KeySpec { mode: mode.map(str::to_string), keys })
}

/// Splits `ctrl+b>c` at `>`, keeping a `>` that is the key itself (`ctrl+>` isn't valid
/// anyway, but `>` alone is reported as a bad key rather than as an empty sequence).
fn split_sequence(text: &str) -> Vec<&str> {
    if text == ">" {
        return vec![text];
    }
    text.split('>').collect()
}

fn parse_key(text: &str) -> Result<String, String> {
    if text.is_empty() {
        return Err("empty key in a sequence".into());
    }
    if text.chars().any(char::is_whitespace) {
        return Err(format!("{text:?}: keys have no spaces (write space for the space bar)"));
    }
    let mut parts: Vec<&str> = text.split('+').collect();
    // `cmd++` has an empty last part: there's no `+` key; write `shift+=`.
    let key = parts.pop().unwrap_or_default();
    if key.is_empty() {
        return Err(format!("{text:?}: write + as shift+= (keys are matched unshifted)"));
    }
    let mut mods = [false; 4];
    for m in parts {
        let lower = m.to_ascii_lowercase();
        let Some(i) = MODIFIERS.iter().position(|(name, also)| *name == lower || also.contains(&lower.as_str())) else {
            return Err(format!("{text:?}: unknown modifier {m:?} (cmd, ctrl, alt, shift)"));
        };
        if mods[i] {
            return Err(format!("{text:?}: {} twice", MODIFIERS[i].0));
        }
        mods[i] = true;
    }
    let key = parse_key_name(key).map_err(|e| format!("{text:?}: {e}"))?;
    let mut out = String::new();
    for (i, (name, _)) in MODIFIERS.iter().enumerate() {
        if mods[i] {
            out.push_str(name);
            out.push('+');
        }
    }
    out.push_str(&key);
    Ok(out)
}

fn parse_key_name(key: &str) -> Result<String, String> {
    // A physical key by its W3C KeyboardEvent.code: [KeyA], [Digit1].
    if let Some(code) = key.strip_prefix('[').and_then(|k| k.strip_suffix(']')) {
        if !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(format!("[{code}]"));
        }
        return Err(format!("bad physical key {key:?} (like [KeyA] or [Digit1])"));
    }
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_uppercase() {
            // `cmd+D` and `cmd+d` are the same key.
            return Ok(c.to_lowercase().collect());
        }
        return Ok(c.to_string());
    }
    let lower = key.to_ascii_lowercase();
    if NAMED.contains(&lower.as_str()) {
        return Ok(lower);
    }
    if let Some((_, to)) = ALIASES.iter().find(|(from, _)| *from == lower) {
        return Ok((*to).to_string());
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        if (1..=24).contains(&n) {
            return Ok(lower);
        }
    }
    Err(format!("unknown key {key:?} (a character, or enter, escape, tab, space, left, f1…)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(s: &str) -> String {
        parse(s).unwrap().text()
    }

    #[test]
    fn keys_are_written_one_way() {
        assert_eq!(canon("shift+cmd+d"), "shift+cmd+d");
        assert_eq!(canon("Cmd+Shift+D"), "shift+cmd+d");
        assert_eq!(canon("command+option+control+x"), "ctrl+alt+cmd+x");
        assert_eq!(canon("ctrl+Return"), "ctrl+enter");
        assert_eq!(canon("ctrl+[KeyA]"), "ctrl+[KeyA]");
        assert_eq!(canon("f12"), "f12");
        assert_eq!(canon("cmd+,"), "cmd+,");
        assert_eq!(canon("ctrl+/"), "ctrl+/");
        assert_eq!(canon("/"), "/");
    }

    #[test]
    fn sequences_and_modes() {
        let s = parse("ctrl+b>shift+5").unwrap();
        assert_eq!(s.keys, vec!["ctrl+b", "shift+5"]);
        assert_eq!(s.mode, None);
        let m = parse("resize/shift+left").unwrap();
        assert_eq!(m.mode.as_deref(), Some("resize"));
        assert_eq!(m.text(), "resize/shift+left");
        assert_eq!(canon("resize/g>g"), "resize/g>g");
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(parse("cmd++").is_err());
        assert!(parse("hyper+d").is_err());
        assert!(parse("cmd+cmd+d").is_err());
        assert!(parse("ctrl+b>").is_err());
        assert!(parse("Resize/left").is_err());
        assert!(parse("cmd+bogus").is_err());
        assert!(parse("f25").is_err());
        assert!(parse("").is_err());
        assert!(parse("[Key A]").is_err());
    }
}
