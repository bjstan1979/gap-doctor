//! Conservative, append-only evidence. No shell execution or interpolation.
use super::*;
use std::collections::HashMap;

// Recognize simple command lists only. Unsupported control flow cannot prove a check.
fn stages(cmd: &str) -> Option<Vec<(&str, bool)>> {
    if cmd.len() > 16384 || cmd.contains(['\n', '`', '\\', '(', ')', '#', '<', '>']) {
        return None;
    }
    let mut out = vec![];
    let mut quote = None;
    let mut start = 0;
    let mut iter = cmd.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '|' => return None,
            ';' | '&' => {
                let and = c == '&';
                if and && iter.next()?.1 != '&' {
                    return None;
                }
                let s = cmd[start..i].trim();
                if s.is_empty() || out.len() >= 24 {
                    return None;
                }
                out.push((s, and));
                start = i + 1 + usize::from(and);
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return None;
    }
    let last = cmd[start..].trim();
    if last.is_empty() {
        return None;
    }
    out.push((last, false));
    Some(out)
}
fn output_path(s: &str) -> Option<&str> {
    let s = s
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(s);
    let s = s
        .strip_prefix("$HOME/")
        .or_else(|| s.strip_prefix("~/"))
        .or_else(|| s.starts_with('/').then_some(s))?;
    (s.ends_with(".md") && !s.contains(['$', '"', '\'', '*', '?', '[', ' '])).then_some(s)
}
fn export_check(cmd: &str, text: &str) -> Option<Value> {
    let list = stages(cmd)?;
    let errexit = list.first()?.0 == "set -e";
    // A failed left side of && followed by ';' can bypass errexit.
    let chained = list[..list.len() - 1].iter().all(|s| s.1);
    if !chained && (!errexit || list.iter().any(|s| s.1)) {
        return None;
    }
    let mut names = vec![];
    let mut path = None;
    let mut checked = false;
    for (s, _) in list {
        let name = if s == "set -e" && names.is_empty() {
            "errexit"
        } else if s.starts_with("cd ") && path.is_none() {
            "cd"
        } else if let Some(rest) = s.strip_prefix("gap-doctor export ")
            && path.is_none()
        {
            let (report, target) = rest
                .split_once(" -o ")
                .or_else(|| rest.split_once(" --output "))?;
            Uuid::parse_str(report).ok()?;
            path = Some(output_path(target)?);
            "export"
        } else if let Some(rest) = s.strip_prefix("grep -l '")
            && !checked
        {
            let (pattern, target) = rest.split_once("' ")?;
            if pattern.is_empty() || pattern.contains('\'') || output_path(target)? != path? {
                return None;
            }
            checked = true;
            "content_check"
        } else if checked && s == "git diff --check" {
            "diff_check"
        } else if checked && s.starts_with("git add ") {
            "stage"
        } else if checked && s.starts_with("git commit -m ") {
            "commit"
        } else {
            return None;
        };
        names.push(name);
    }
    if !checked {
        return None;
    }
    let absolute = path?.starts_with('/');
    let suffix = format!("/{}", path?.trim_start_matches('/'));
    let first = text.lines().find(|l| {
        l.starts_with('/')
            && if absolute {
                *l == suffix
            } else {
                l.ends_with(&suffix)
            }
    })?;
    if text.lines().filter(|l| *l == first).count() < 2 {
        return None;
    }
    Some(
        json!({"guard":if chained{"and_chain"}else{"errexit"},"stages":names,"matching_path_outputs":true}),
    )
}

#[derive(Default)]
pub struct Chain {
    export: Option<usize>,
    running: HashMap<u64, (usize, usize)>,
    writes: usize,
}
impl Chain {
    pub fn new_turn(&mut self) {
        self.export = None;
    }
    pub fn inspect(&mut self, cmd: &str, text: &str, id: usize, r: &mut Value) {
        if r["symptom"] == "export_check_failed" {
            self.export = Some(id);
            return;
        }
        if r["error"] == false
            && r["symptom"].is_null()
            && let Some(check) = export_check(cmd, text)
        {
            r["signals"]["shell_check"] = check;
            if let Some(prev) = self.export.take()
                && id - prev <= 16
            {
                r["signals"]["transition"] = json!({"from":prev,"state":"partial_export_check","target":"same_artifact_unconfirmed"});
            }
        }
    }
    pub fn observe(&mut self, r: &mut Value, id: usize) {
        if matches!(r["tool"].as_str(), Some("edit" | "write"))
            && (r["error"] == false || r["symptom"] == "edit_applied_verify_failed")
        {
            self.writes += 1;
        }
        if let Some(jobs) = r.get_mut("jobs").and_then(Value::as_array_mut) {
            for j in jobs {
                let Some(job) = j["job"].as_u64() else {
                    continue;
                };
                match j["state"].as_str() {
                    Some("running" | "starting" | "draining") => {
                        self.running.entry(job).or_insert((id, self.writes));
                    }
                    Some(
                        "completed" | "exited" | "succeeded" | "failed" | "cancelled" | "timed_out"
                        | "interrupted",
                    ) => {
                        if let Some((start, n)) = self.running.remove(&job) {
                            j["start_ref"] = json!(start);
                            j["write_signals_before_observation"] = json!(self.writes - n);
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(prev) = r["signals"]["recheck_of"].as_u64() {
            r["signals"]["transition"] = json!({"from":prev,"state":"recheck_exit_zero"});
        } else if let Some(prev) = r["draft_ref"].as_u64().or_else(|| r["follow_up"].as_u64()) {
            let state = if r["symptom"] == "verification_conflict" {
                "conflict"
            } else if r["symptom"] == "outcome_unknown" {
                "unknown"
            } else if r["error"] == true {
                "retry_error"
            } else if r["draft_ref"].is_number() {
                "draft_no_error"
            } else {
                "same_paths_no_error"
            };
            r["signals"]["transition"] = json!({"from":prev,"state":state});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guarded_export_only() {
        let base = "gap-doctor export 12345678-1234-1234-1234-123456789abc -o \"$HOME/SECRET.md\"";
        let check = "grep -l 'SECRET;content' ~/SECRET.md";
        let text = "/tmp/SECRET.md\n/tmp/SECRET.md\n";
        let cmd = format!(
            "set -e; cd ../demo; {base}; {check}; git diff --check;git add file; git commit -m 'ok'"
        );
        let mut chain = Chain::default();
        chain.inspect("", "", 11, &mut json!({"symptom":"export_check_failed"}));
        let mut row = json!({"error":false});
        chain.inspect(&cmd, text, 13, &mut row);
        assert_eq!(row["signals"]["transition"]["from"], 11);
        assert!(!row.to_string().contains("SECRET"));
        assert!(export_check(&format!("{base} && {check}"), text).is_some());
        for bad in [
            format!("{base}; {check}"),
            format!("set -e; {base} && {check}; git diff --check"),
            cmd.replace("~/SECRET", "~/other"),
            cmd.replace("; git diff", " | head; git diff"),
            cmd.replace("cd ../demo", "set +e"),
        ] {
            assert!(export_check(&bad, text).is_none())
        }
        assert!(export_check(&cmd, "/tmp/SECRET.md").is_none());
    }
}
