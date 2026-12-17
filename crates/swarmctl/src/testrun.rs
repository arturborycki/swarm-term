//! Test results as data: what cargo, pytest, jest, vitest and go test print,
//! read into counts and a list of failures with where each one is, and the
//! command that runs only those again. For `swarmctl test` and `swarm.tests`.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Failure {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Results {
    /// `cargo`, `pytest`, `jest`, `vitest` or `go`.
    pub format: String,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    pub failures: Vec<Failure>,
}

pub const FORMATS: &[&str] = &["cargo", "pytest", "jest", "vitest", "go"];

macro_rules! re {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}

re!(ANSI, r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[ -/]+[0-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)");
re!(CARGO_RESULT, r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored");
re!(CARGO_TEST, r"^test (.+?)(?: - should panic)? \.\.\. FAILED");
re!(CARGO_PANIC, r"^thread '(.+?)'(?: \(\d+\))? panicked at (?:'(.*)', )?([^\s:][^:]*):(\d+):\d+:?$");
re!(CARGO_ERROR, r"^error(?:\[E\d+\])?: (.+)$");
re!(ARROW, r"^\s*--> (.+?):(\d+):\d+$");
re!(NEXTEST_FAIL, r"^\s+(?:FAIL|TIMEOUT|SIG\w+) \[[^\]]*\](?: \([^)]*\))? +(\S+) (\S+)$");
re!(NEXTEST_SUMMARY, r"^\s+Summary \[[^\]]*\].*?: (?:(\d+) passed)?(.*)$");
re!(PYTEST_FAIL, r"^(?:FAILED|ERROR) (\S+?\.py(?:::[^ ].*?)?)(?: - (.*))?$");
re!(PYTEST_WHERE, r"^(\S+\.py):(\d+): (\w.*)$");
re!(PYTEST_HEAD, r"^_{3,} (?:ERROR (?:at \w+ of|collecting) )?(\S.*?) _{3,}$");
re!(PYTEST_SUMMARY, r"^(?:=+ )?(.*\b(?:passed|failed|error|errors|skipped)\b.*) in [\d.]+s");
re!(COUNT, r"(\d+) (passed|failed|errors?|skipped|todo|pending|ignored|timed out)");
re!(JEST_FAIL, r"^\s*● (.+)$");
re!(JEST_AT, r"\(?((?:[\w@.~-]+/|/)*[\w@.-]+\.(?:[cm]?[jt]sx?|vue|svelte)):(\d+):\d+\)?$");
re!(JEST_SUMMARY, r"^Tests:\s+(.*)$");
re!(VITEST_FAIL, r"^\s*FAIL\s+(\S+\.(?:[cm]?[jt]sx?)) > (.+)$");
re!(VITEST_SUMMARY, r"^\s+Tests\s+(.*\d+ (?:passed|failed|skipped).*)$");
re!(GO_FAIL, r"^\s*--- FAIL: (\S+) \(");
re!(GO_PASS, r"^\s*--- PASS: (\S+) \(");
re!(GO_SKIP, r"^\s*--- SKIP: (\S+) \(");
re!(GO_WHERE, r"^\s+(\S+\.go):(\d+): (.*)$");
re!(GO_BUILD, r"^(\S+\.go):(\d+):\d+: (.*)$");
re!(GO_PKG, r"^(?:ok|FAIL|---)\s+\S+(?:\s+(?:[\d.]+s|\(cached\)|\[build failed\]))");

/// Which tool printed `text`.
fn detect(text: &str) -> Option<&'static str> {
    for l in text.lines() {
        if CARGO_RESULT.is_match(l) || CARGO_TEST.is_match(l) || NEXTEST_SUMMARY.is_match(l) || l.contains("could not compile `") {
            return Some("cargo");
        }
        if PYTEST_SUMMARY.is_match(l) || l.starts_with("=") && l.contains("test session starts") {
            return Some("pytest");
        }
        if JEST_SUMMARY.is_match(l) {
            return Some("jest");
        }
        if VITEST_FAIL.is_match(l) || VITEST_SUMMARY.is_match(l) {
            return Some("vitest");
        }
        if GO_FAIL.is_match(l) || GO_PASS.is_match(l) || GO_PKG.is_match(l) {
            return Some("go");
        }
    }
    None
}

/// Reads `output`; `None` when no test tool's output is in it.
pub fn parse(output: &str, format: Option<&str>) -> Option<Results> {
    let text = ANSI.replace_all(output, "").replace('\r', "");
    let format = match format {
        Some(f) => FORMATS.iter().find(|k| **k == f).copied()?,
        None => detect(&text)?,
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut r = match format {
        "cargo" => cargo(&lines),
        "pytest" => pytest(&lines),
        "go" => go(&lines),
        _ => jest(&lines),
    };
    r.format = format.to_string();
    r.failed = r.failed.max(r.failures.len() as u32);
    Some(r)
}

fn count(r: &mut Results, summary: &str) {
    for c in COUNT.captures_iter(summary) {
        let n: u32 = c[1].parse().unwrap_or(0);
        match &c[2] {
            "passed" => r.passed += n,
            "failed" | "error" | "errors" | "timed out" => r.failed += n,
            _ => r.skipped += n,
        }
    }
}

/// The failure called `name`, added if it isn't there.
fn failure<'a>(r: &'a mut Results, name: &str) -> &'a mut Failure {
    let i = r.failures.iter().position(|f| f.name == name).unwrap_or_else(|| {
        r.failures.push(Failure { name: name.to_string(), ..Default::default() });
        r.failures.len() - 1
    });
    &mut r.failures[i]
}

fn short(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.chars().take(300).collect())
}

fn cargo(lines: &[&str]) -> Results {
    let mut r = Results::default();
    let mut panics: Vec<Failure> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if let Some(c) = CARGO_RESULT.captures(l) {
            let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
            r.passed += n(1);
            r.failed += n(2);
            r.skipped += n(3);
        } else if let Some(c) = NEXTEST_SUMMARY.captures(l) {
            r.passed += c.get(1).and_then(|n| n.as_str().parse().ok()).unwrap_or(0);
            count(&mut r, &c[2]);
        } else if let Some(c) = CARGO_TEST.captures(l) {
            failure(&mut r, &c[1]);
        } else if let Some(c) = NEXTEST_FAIL.captures(l) {
            failure(&mut r, &c[2]);
        } else if let Some(c) = CARGO_PANIC.captures(l) {
            let message = c.get(2).map(|m| m.as_str()).or_else(|| lines.get(i + 1).copied()).and_then(short);
            panics.push(Failure { name: c[1].into(), file: Some(c[3].into()), line: c[4].parse().ok(), message });
        } else if let (Some(c), Some(at)) = (CARGO_ERROR.captures(l), lines.iter().skip(i + 1).take(2).find_map(|l| ARROW.captures(l))) {
            r.failures.push(Failure { name: "build".into(), file: Some(at[1].into()), line: at[2].parse().ok(), message: short(&c[1]) });
        }
    }
    for p in panics {
        // A test's own panic: one on another thread, or that the test expects, isn't a failure.
        if let Some(f) = r.failures.iter_mut().find(|f| f.name == p.name && f.file.is_none()) {
            *f = p;
        }
    }
    r
}

fn pytest(lines: &[&str]) -> Results {
    let mut r = Results::default();
    // The traceback of each test, under its name: the last `file.py:12: Error` is where it failed.
    let mut sections: Vec<(String, Option<(String, u32)>)> = Vec::new();
    for l in lines {
        if let Some(c) = PYTEST_HEAD.captures(l) {
            sections.push((c[1].to_string(), None));
        } else if let Some(c) = PYTEST_WHERE.captures(l) {
            if let Some(s) = sections.last_mut() {
                s.1 = Some((c[1].into(), c[2].parse().unwrap_or(0)));
            }
        } else if let Some(c) = PYTEST_FAIL.captures(l) {
            let id = c[1].to_string();
            let test = id.split_once("::").map(|(_, t)| t.replace("::", ".")).unwrap_or_default();
            let at = sections.iter().find(|(n, at)| at.is_some() && (*n == test || *n == id)).and_then(|(_, at)| at.clone());
            let f = failure(&mut r, &id);
            f.message = c.get(2).and_then(|m| short(m.as_str()));
            f.file = Some(at.as_ref().map_or_else(|| id.split("::").next().unwrap_or(&id).to_string(), |a| a.0.clone()));
            f.line = at.map(|a| a.1).filter(|l| *l > 0);
        } else if let Some(c) = PYTEST_SUMMARY.captures(l) {
            count(&mut r, &c[1]);
        }
    }
    r
}

fn jest(lines: &[&str]) -> Results {
    let mut r = Results::default();
    let mut now: Option<String> = None;
    for l in lines {
        if let Some(c) = JEST_SUMMARY.captures(l).or_else(|| VITEST_SUMMARY.captures(l)) {
            count(&mut r, &c[1]);
            now = None;
        } else if let Some(c) = VITEST_FAIL.captures(l) {
            let name = c[2].trim().to_string();
            failure(&mut r, &name).file.get_or_insert_with(|| c[1].to_string());
            now = Some(name);
        } else if let Some(c) = JEST_FAIL.captures(l) {
            let name = c[1].trim().to_string();
            // "● Console" and the like are notes, not tests.
            now = (name.contains(" › ") || !["Console", "Validation Warning:", "Deprecation Warning:"].contains(&name.as_str())).then(|| {
                failure(&mut r, &name);
                name
            });
        } else if let Some(name) = now.clone() {
            let f = failure(&mut r, &name);
            if let Some(c) = JEST_AT.captures(l.trim_end()) {
                if f.line.is_none() && !c[1].contains("node_modules") {
                    f.file = Some(c[1].to_string());
                    f.line = c[2].parse().ok();
                }
            } else if f.message.is_none() {
                f.message = short(l);
            }
        }
    }
    r
}

fn go(lines: &[&str]) -> Results {
    let mut r = Results::default();
    let mut now: Option<String> = None;
    for l in lines {
        if let Some(c) = GO_FAIL.captures(l) {
            failure(&mut r, &c[1]);
            now = Some(c[1].to_string());
        } else if GO_PASS.is_match(l) {
            r.passed += 1;
            now = None;
        } else if GO_SKIP.is_match(l) {
            r.skipped += 1;
            now = None;
        } else if let Some(c) = GO_BUILD.captures(l) {
            r.failures.push(Failure { name: "build".into(), file: Some(c[1].into()), line: c[2].parse().ok(), message: short(&c[3]) });
        } else if let (Some(name), Some(c)) = (&now, GO_WHERE.captures(l)) {
            let f = failure(&mut r, &name.clone());
            if f.file.is_none() {
                (f.file, f.line, f.message) = (Some(c[1].into()), c[2].parse().ok(), short(&c[3]));
            }
        }
    }
    // A test with failed subtests fails too: only the subtests say why.
    let names: Vec<String> = r.failures.iter().map(|f| f.name.clone()).collect();
    r.failures.retain(|f| f.name == "build" || f.file.is_some() || !names.iter().any(|n| n.starts_with(&format!("{}/", f.name))));
    r
}

impl Results {
    pub fn ok(&self) -> bool {
        self.failed == 0
    }

    /// `2 failed, 40 passed`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        for (n, what) in [(self.failed, "failed"), (self.passed, "passed"), (self.skipped, "skipped")] {
            if n > 0 {
                parts.push(format!("{n} {what}"));
            }
        }
        if parts.is_empty() {
            return "no tests ran".into();
        }
        parts.join(", ")
    }

    /// `cmd` changed to run only the tests that failed; `None` when none did,
    /// or the build failed and everything has to run again.
    pub fn rerun(&self, cmd: &str) -> Option<String> {
        let names: Vec<&str> = self.failures.iter().map(|f| f.name.as_str()).filter(|n| *n != "build").collect();
        if names.is_empty() {
            return None;
        }
        let quote = super::lua::shell_quote;
        let through_npm = ["npm ", "pnpm "].iter().any(|p| cmd.trim_start().starts_with(p)) && !cmd.contains(" -- ");
        Some(match self.format.as_str() {
            "cargo" if cmd.contains("nextest") => {
                let filter: Vec<String> = names.iter().map(|n| format!("test(={n})")).collect();
                format!("{cmd} -E {}", quote(&filter.join(" + ")))
            }
            "cargo" => {
                let names: Vec<String> = names.iter().map(|n| quote(n)).collect();
                format!("{cmd}{} --exact {}", if cmd.contains(" -- ") { "" } else { " --" }, names.join(" "))
            }
            "pytest" => format!("{cmd} --last-failed"),
            "go" => {
                let mut top: Vec<&str> = names.iter().map(|n| n.split('/').next().unwrap_or(n)).collect();
                top.dedup();
                format!("{cmd} -run {}", quote(&format!("^({})$", top.join("|"))))
            }
            // The whole name, with a space for each level.
            _ => {
                let names: Vec<String> = names.iter().map(|n| regex::escape(&n.replace(" › ", " ").replace(" > ", " "))).collect();
                format!("{cmd}{} -t {}", if through_npm { " --" } else { "" }, quote(&names.join("|")))
            }
        })
    }

    /// The failures as lines, each starting with `file:line` so it's a link.
    pub fn list(&self) -> Vec<String> {
        self.failures
            .iter()
            .map(|f| {
                let at = match (&f.file, f.line) {
                    (Some(p), Some(l)) => format!("{p}:{l}: "),
                    (Some(p), None) => format!("{p}: "),
                    _ => String::new(),
                };
                let why = f.message.as_ref().map(|m| format!(" — {m}")).unwrap_or_default();
                format!("{at}{}{why}", f.name)
            })
            .collect()
    }
}

/// The last run in a folder, for `--failed`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastRun {
    pub cmd: String,
    pub results: Results,
}

fn last_file(dir: &Path) -> PathBuf {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let key = super::lua::project::digest(dir.display().to_string().as_bytes());
    swarm_proto::paths::state_dir().join("tests").join(format!("{}.json", &key[..16]))
}

pub fn remember(dir: &Path, run: &LastRun) {
    let path = last_file(dir);
    if let (Some(parent), Ok(text)) = (path.parent(), serde_json::to_string(run)) {
        let _ = std::fs::create_dir_all(parent).and_then(|()| std::fs::write(&path, text));
    }
}

pub fn last(dir: &Path) -> Option<LastRun> {
    serde_json::from_str(&std::fs::read_to_string(last_file(dir)).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, file: &str, line: u32, message: &str) -> Failure {
        Failure { name: name.into(), file: Some(file.into()), line: Some(line), message: Some(message.into()) }
    }

    #[test]
    fn cargo_test() {
        let out = "running 3 tests\ntest a::ok ... ok\ntest a::bad ... \x1b[31mFAILED\x1b[0m\ntest b::skip ... ignored\n\nfailures:\n\n---- a::bad stdout ----\n\nthread 'a::bad' (123) panicked at src/a.rs:12:5:\nassertion `left == right` failed\n  left: 1\n\ntest result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n     Running tests/e2e.rs\ntest result: ok. 4 passed; 0 failed; 0 ignored; 0 measured\n";
        let r = parse(out, None).unwrap();
        assert_eq!((r.format.as_str(), r.passed, r.failed, r.skipped), ("cargo", 5, 1, 1));
        assert_eq!(r.failures, vec![f("a::bad", "src/a.rs", 12, "assertion `left == right` failed")]);
        assert_eq!(r.summary(), "1 failed, 5 passed, 1 skipped");
        assert_eq!(r.rerun("cargo test -p x").unwrap(), "cargo test -p x -- --exact a::bad");
        assert_eq!(r.rerun("cargo test -- --nocapture").unwrap(), "cargo test -- --nocapture --exact a::bad");
        assert_eq!(r.list(), vec!["src/a.rs:12: a::bad — assertion `left == right` failed"]);
    }

    #[test]
    fn cargo_that_does_not_build() {
        let out = "error[E0308]: mismatched types\n  --> src/lib.rs:3:9\n   |\nerror: could not compile `x` (lib) due to 1 previous error\n";
        let r = parse(out, None).unwrap();
        assert_eq!(r.failures, vec![f("build", "src/lib.rs", 3, "mismatched types")]);
        assert!(!r.ok() && r.rerun("cargo test").is_none());
    }

    #[test]
    fn nextest() {
        let out = "        PASS [   0.005s] x a::ok\n        FAIL [   0.006s] x a::bad\n------------\n     Summary [   0.007s] 2 tests run: 1 passed, 1 failed, 3 skipped\n        FAIL [   0.006s] x a::bad\n";
        let r = parse(out, None).unwrap();
        assert_eq!((r.passed, r.failed, r.skipped, r.failures.len()), (1, 1, 3, 1));
        assert_eq!(r.rerun("cargo nextest run").unwrap(), "cargo nextest run -E 'test(=a::bad)'");
    }

    #[test]
    fn pytest_results() {
        let out = "============ test session starts ============\ntests/test_a.py .F.\n\n========= FAILURES =========\n________ TestX.test_b ________\n\n    def test_b(self):\n>       assert 1 == 2\nE       assert 1 == 2\n\ntests/test_a.py:9: AssertionError\n===== short test summary info =====\nFAILED tests/test_a.py::TestX::test_b - assert 1 == 2\nERROR tests/test_c.py - ImportError: no\n===== 1 failed, 2 passed, 1 skipped, 1 error in 0.12s =====\n";
        let r = parse(out, None).unwrap();
        assert_eq!((r.format.as_str(), r.passed, r.failed, r.skipped), ("pytest", 2, 2, 1));
        assert_eq!(r.failures[0], f("tests/test_a.py::TestX::test_b", "tests/test_a.py", 9, "assert 1 == 2"));
        assert_eq!(r.failures[1].file.as_deref(), Some("tests/test_c.py"));
        assert_eq!(r.rerun("pytest -q").unwrap(), "pytest -q --last-failed");
        let quiet = "FAILED test_a.py::TestX::test_b - assert 1 == 2\n1 failed, 1 passed in 0.01s\n";
        let r = parse(quiet, None).unwrap();
        assert_eq!((r.format.as_str(), r.passed, r.failed), ("pytest", 1, 1));
    }

    #[test]
    fn jest_and_vitest_results() {
        let out = "FAIL src/sum.test.js\n  ● math › adds (all)\n\n    expect(received).toBe(expected)\n\n      at Object.toBe (node_modules/x/y.js:1:2)\n      at Object.<anonymous> (src/sum.test.js:5:21)\n\nTests:       1 failed, 2 passed, 3 total\n";
        let r = parse(out, None).unwrap();
        assert_eq!((r.format.as_str(), r.passed, r.failed), ("jest", 2, 1));
        assert_eq!(r.failures, vec![f("math › adds (all)", "src/sum.test.js", 5, "expect(received).toBe(expected)")]);
        assert_eq!(r.rerun("npm test").unwrap(), r"npm test -- -t 'math adds \(all\)'");
        let out = " FAIL  src/a.test.ts > math > adds\nAssertionError: expected 1 to be 2\n ❯ src/a.test.ts:6:17\n\n Test Files  1 failed (1)\n      Tests  1 failed | 1 passed (2)\n";
        let r = parse(out, None).unwrap();
        assert_eq!((r.format.as_str(), r.passed, r.failed), ("vitest", 1, 1));
        assert_eq!(r.failures, vec![f("math > adds", "src/a.test.ts", 6, "AssertionError: expected 1 to be 2")]);
    }

    #[test]
    fn go_test() {
        let out = "--- FAIL: TestAdd (0.00s)\n    --- FAIL: TestAdd/neg (0.00s)\n        add_test.go:14: got 1, want 2\n--- PASS: TestSub (0.00s)\nFAIL\nFAIL\texample.com/x\t0.004s\n";
        let r = parse(out, None).unwrap();
        assert_eq!((r.format.as_str(), r.passed, r.failed), ("go", 1, 1));
        assert_eq!(r.failures, vec![f("TestAdd/neg", "add_test.go", 14, "got 1, want 2")]);
        assert_eq!(r.rerun("go test ./...").unwrap(), "go test ./... -run '^(TestAdd)$'");
        assert!(parse("hello\nworld\n", None).is_none());
    }
}
