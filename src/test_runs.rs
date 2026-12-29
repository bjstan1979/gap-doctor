//! Output summaries are observations, not exit codes or counts of unique cases.
use super::*;
use std::collections::HashMap;

#[derive(Default, Serialize)]
struct Counts {
    total: Option<u64>,
    passed: Option<u64>,
    failed: Option<u64>,
    errors: Option<u64>,
    skipped: Option<u64>,
    filtered: Option<u64>,
}
fn num(s: &str) -> Option<u64> {
    s.parse::<u32>().ok().map(Into::into)
}
fn counts(s: &str) -> Counts {
    let mut c = Counts::default();
    for pair in s.split([',', ';']) {
        let mut w = pair.split_whitespace();
        let Some(n) = w.next().and_then(num) else {
            continue;
        };
        match w.next() {
            Some("passed") => c.passed = Some(n),
            Some("failed") => c.failed = Some(n),
            Some("error" | "errors") => c.errors = Some(n),
            Some("ignored" | "skipped") => c.skipped = Some(n),
            Some("filtered") => c.filtered = Some(n),
            _ => {}
        }
    }
    c.total = c
        .passed
        .map(|p| p + c.failed.unwrap_or(0) + c.errors.unwrap_or(0) + c.skipped.unwrap_or(0));
    c
}
fn run(framework: &str, bad: bool, c: Counts) -> Value {
    let mut v = json!(c);
    v.as_object_mut().unwrap().retain(|_, x| !x.is_null());
    v["framework"] = json!(framework);
    v["outcome"] = json!(if bad {
        "failed"
    } else if c.total == Some(0) {
        "empty"
    } else {
        "ok"
    });
    v
}
fn python(line: &str, ran: Option<u64>) -> Option<Value> {
    let bad = line.starts_with("FAILED (");
    if !bad && !(ran.is_some() && (line == "OK" || line.starts_with("OK ("))) {
        return None;
    }
    let mut c = Counts {
        total: ran,
        ..Default::default()
    };
    if line != "OK" {
        for part in line.split_once('(')?.1.strip_suffix(')')?.split(',') {
            let (k, v) = part.trim().split_once('=')?;
            let n = num(v)?;
            match k {
                "errors" => c.errors = Some(n),
                "failures" | "unexpected successes" => c.failed = Some(n),
                "skipped" => c.skipped = Some(n),
                "expected failures" => {}
                _ => return None,
            }
        }
    }
    if bad && c.errors.is_none() && c.failed.is_none() {
        return None;
    }
    Some(run("unittest", bad, c))
}
fn parse(cmd: &str, text: &str) -> (Vec<Value>, bool, bool) {
    let mut runs = vec![];
    let mut failed = false;
    let mut truncated = false;
    let mut ran = None;
    let mut node = Counts::default();
    let go = cmd.contains("go test");
    let pytest = cmd.contains("pytest");
    let node_cmd =
        cmd.contains("node --test") || cmd.contains("npm test") || cmd.contains("pnpm test");
    let mut add = |v: Value| {
        failed |= v["outcome"] == "failed";
        if runs.len() < 32 {
            runs.push(v)
        } else {
            truncated = true
        }
    };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(s) = line.strip_prefix("Ran ")
            && let Some((n, tail)) = s.split_once(' ')
            && (tail.starts_with("test in ") || tail.starts_with("tests in "))
        {
            ran = num(n);
            continue;
        }
        if let Some(v) = python(line, ran.take()) {
            add(v);
            continue;
        }
        if let Some(s) = line.strip_prefix("test result: ")
            && let Some((status, stats)) = s.split_once(". ")
            && matches!(status, "ok" | "FAILED")
        {
            add(run("cargo", status == "FAILED", counts(stats)));
            continue;
        }
        if pytest
            && let Some((s, elapsed)) = line.trim_matches('=').trim().rsplit_once(" in ")
            && elapsed
                .split_whitespace()
                .next()
                .is_some_and(|e| e.ends_with('s'))
        {
            let c = counts(s);
            if c.passed.is_some() || c.failed.is_some() || c.errors.is_some() {
                add(run(
                    "pytest",
                    c.failed.unwrap_or(0) + c.errors.unwrap_or(0) > 0,
                    c,
                ));
                continue;
            }
        }
        if go
            && (line == "PASS"
                || line == "FAIL"
                || line.starts_with("ok\t")
                || line.starts_with("ok  ")
                || line.starts_with("FAIL  ")
                || line.starts_with("FAIL\t"))
        {
            add(run("go", line.starts_with("FAIL"), Counts::default()));
            continue;
        }
        if node_cmd
            && let Some((key, n)) = line.trim_start_matches(['#', 'ℹ', ' ']).split_once(' ')
            && let Some(n) = num(n.trim())
        {
            match key {
                "tests" => node.total = Some(n),
                "pass" => node.passed = Some(n),
                "fail" => node.failed = Some(n),
                "skipped" => node.skipped = Some(n),
                _ => {}
            }
        }
    }
    if let (Some(_), Some(_), Some(n)) = (node.total, node.passed, node.failed) {
        add(run("node", n > 0, node))
    }
    (runs, failed, truncated)
}

// Only opaque session-local command aliases enter reports. Ignore output filters.
#[derive(Default)]
pub struct Suites {
    tests: HashMap<(String, String), usize>,
    commands: HashMap<(String, String), usize>,
}
impl Suites {
    pub fn command(&mut self, cmd: &str, cwd: &str) -> usize {
        let next = self.commands.len() + 1;
        *self
            .commands
            .entry((cwd.to_owned(), cmd.trim().to_owned()))
            .or_insert(next)
    }
    pub fn inspect(&mut self, cmd: &str, cwd: &str, text: &str, r: &mut Value) -> bool {
        let (mut runs, bad, truncated) = parse(cmd, text);
        if runs.is_empty() {
            return false;
        }
        let mut candidates = cmd
            .lines()
            .flat_map(|l| l.split("&&"))
            .map(str::trim)
            .filter(|s| {
                [
                    "python3 -m unittest ",
                    "python -m unittest ",
                    "pytest ",
                    "python3 -m pytest ",
                    "go test ",
                    "cargo test ",
                    "node --test ",
                ]
                .iter()
                .any(|p| s.starts_with(p) || *s == p.trim_end())
            });
        if let Some(s) = candidates.next()
            && candidates.next().is_none()
            && runs.len() == 1
        {
            let target = s
                .split('|')
                .next()
                .unwrap_or_default()
                .trim()
                .trim_end_matches("2>&1")
                .trim();
            // Cargo quiet mode only changes reporting, not the test selector.
            let target = if target.starts_with("cargo test ") && !target.contains(" -- ") {
                target
                    .strip_suffix(" -q")
                    .or_else(|| target.strip_suffix(" --quiet"))
                    .unwrap_or(target)
            } else {
                target
            };
            let dir = cmd
                .split("&&")
                .next()
                .unwrap_or_default()
                .trim()
                .strip_prefix("cd ")
                .unwrap_or("");
            let next = self.tests.len() + 1;
            let group = self
                .tests
                .entry((format!("{cwd}\n{dir}"), target.into()))
                .or_insert(next);
            runs[0]["command_group"] = json!(group);
        }
        r["signals"]["test_runs"] = json!(runs);
        if truncated {
            r["signals"]["runs_truncated"] = json!(true)
        }
        bad
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summaries() {
        for (cmd, text, name) in [
            (
                "python3 -m unittest",
                "Ran 34 tests in 0.044s\n\nFAILED (failures=1, errors=26)",
                "unittest",
            ),
            ("pytest", "=== 1 failed, 3 passed in 0.02s ===", "pytest"),
            (
                "cargo test",
                "test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 filtered out;",
                "cargo",
            ),
            ("go test", "FAIL\tsecret\t0.02s", "go"),
            ("node --test", "# tests 4\n# pass 3\n# fail 1", "node"),
        ] {
            let (runs, bad, _) = parse(cmd, text);
            assert!(bad, "{name}");
            assert_eq!(runs[0]["framework"], name);
            assert!(!json!(runs).to_string().contains("secret"));
        }
        assert!(parse("echo OK", "OK\nFAIL\nERROR: blah").0.is_empty());
        assert_eq!(parse("", "Ran 0 tests in 0s\nOK").0[0]["outcome"], "empty");
    }
}
