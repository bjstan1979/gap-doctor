//! Parse only known output shapes. Never copy paths, commands, or arbitrary labels.
use super::*;
use std::collections::HashMap;

pub const NOTICE: &str = "[Background task update] Session events, not a new user request. Tail output included below (use bg_task status only if full output is needed).";
pub fn notice(content: &str, jobs: &HashMap<String, usize>) -> Option<Value> {
    let mut lines = content.lines();
    if lines.next() != Some(NOTICE) {
        return None;
    }
    let mut states = vec![];
    let mut failed = false;
    for line in lines.filter(|l| !l.starts_with(' ')).take(32) {
        let Some((header, _)) = line.split_once(" · ") else {
            continue;
        };
        // The process annotation is untrusted JSON. Validate its shape and
        // agreement with the legacy fields, never copy it into the report.
        let (header, process) = match header.split_once(" [process ") {
            Some((prefix, raw)) => {
                let Some(p) = raw
                    .strip_suffix(']')
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .filter(Value::is_object)
                else {
                    continue;
                };
                (prefix, Some(p))
            }
            None => (header, None),
        };
        let mut fields = header.split_ascii_whitespace();
        let Some(job) = fields.next().and_then(|s| jobs.get(s)) else {
            continue;
        };
        let Some(
            state @ ("completed" | "failed" | "cancelled" | "interrupted" | "timed_out" | "exited"
            | "succeeded"),
        ) = fields.next()
        else {
            continue;
        };
        let Some((kind, num)) = fields.next().and_then(|s| s.split_once('=')) else {
            continue;
        };
        if fields.next().is_some() || !matches!(kind, "exit" | "signal") {
            continue;
        }
        let n = num.parse::<i32>().ok();
        if n.is_none() && num != "null" {
            continue;
        }
        if let Some(p) = process {
            let key = if kind == "signal" {
                "signal"
            } else {
                "exit_code"
            };
            if p.get(key).is_some_and(|v| *v != json!(n)) {
                continue;
            }
        }
        failed |= kind == "signal"
            || n.is_some_and(|n| n != 0)
            || matches!(state, "failed" | "timed_out");
        let mut s = json!({"job":job,"state":state});
        s[kind] = json!(n);
        states.push(s);
    }
    if states.is_empty() {
        return None;
    }
    let mut row = json!({"type":"background_notice","jobs":states});
    if failed {
        row["symptom"] = json!("background_failed")
    };
    Some(row)
}

#[derive(Default)]
pub struct Tracker {
    pending: HashMap<String, usize>,
    drafts: HashMap<String, (usize, Option<String>)>,
    conflicts: HashMap<String, usize>,
}
impl Tracker {
    pub fn inspect(
        &mut self,
        call: &journal::Call,
        text: &str,
        id: usize,
        r: &mut Value,
        chain: &mut closure::Chain,
        suites: &mut test_runs::Suites,
    ) {
        let tool = r["tool"].as_str().unwrap_or("");
        if tool == "grep" {
            if r["error"] != true {
                if text.starts_with("No matches for '")
                    || text.starts_with("No files searched for '")
                {
                    r["signals"]["grep_miss"] = json!(true);
                }
                if text.contains("not a valid regex (")
                    && text.contains(", so it was searched as literal text")
                {
                    r["signals"]["grep_literal_fallback"] = json!(true);
                }
                if text
                    .lines()
                    .any(|l| l.starts_with("hint: ") && l.contains(" match(es) in "))
                {
                    r["signals"]["grep_has_variants"] = json!(true);
                }
                if text.contains("undecided at the regex step limit")
                    || text.contains("only partly searched at the regex step limit")
                {
                    r["signals"]["grep_budget_undecided"] = json!(true);
                }
                if text.contains("files not searched:")
                    || text.contains("candidate file(s) not searched")
                    || text.contains("walk capped at ")
                {
                    r["signals"]["grep_skipped"] = json!(true);
                }
            }
            return;
        }
        if tool == "read" {
            if r["error"] != true
                && text.starts_with("File: ")
                && text.contains("exceeds file length)")
            {
                r["signals"]["read_offset_exceeded"] = json!(true);
            }
            return;
        }
        if tool == "tool_search" {
            if r["error"] != true && text.starts_with("No matching tools found.") {
                r["signals"]["tool_search_miss"] = json!(true);
            }
            return;
        }
        let edit = tool == "edit";
        if !edit && tool != "bash" {
            return;
        }
        let args = serde_json::from_str::<Value>(&call.arguments).unwrap_or_default();
        let failed = r["error"] == true || r["exit"].as_i64().is_some_and(|c| c != 0);
        let mut output = text;
        let mut cmd = args[if edit { "verify" } else { "command" }]
            .as_str()
            .map(str::to_owned);
        if edit {
            if let Some((prev, verify)) =
                args["retry"].as_str().and_then(|key| self.drafts.get(key))
            {
                r["draft_ref"] = json!(prev);
                if cmd.is_none() {
                    cmd = verify.clone();
                }
            }
            if failed
                && let Some((key, _)) = text
                    .strip_prefix("[edit draft ")
                    .and_then(|s| s.split_once(']'))
            {
                self.drafts.insert(key.to_owned(), (id, cmd.clone()));
            }
            let mut paths: Vec<_> = args["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["path"].as_str())
                .chain(args["path"].as_str())
                .collect();
            paths.sort_unstable();
            if !paths.is_empty() {
                let key = serde_json::to_string(&paths).unwrap();
                if let Some(prev) = self.pending.remove(&key)
                    && id - prev <= 16
                {
                    r["follow_up"] = json!(prev)
                }
                if failed {
                    self.pending.insert(key, id);
                }
            }
            if !text.starts_with("Edits applied. Verification ") {
                return;
            }
            // Current harness headers give the byte length before the diff.
            if let Some((header, body)) = text.split_once('\n')
                && let Some(size) = header
                    .strip_suffix(" bytes)")
                    .and_then(|h| h.rsplit_once('('))
                    .and_then(|(_, n)| n.parse::<usize>().ok())
                && let Some((verify, rest)) = body.split_at_checked(size)
                && (rest.is_empty() || rest.starts_with('\n'))
            {
                output = verify;
            } else {
                for marker in ["\nApplied ", "\n=== "] {
                    output = output.split_once(marker).map_or(output, |p| p.0);
                }
            }
            r["signals"]["applied"] = json!(true);
            r["signals"]["verification"] =
                json!(if text.starts_with("Edits applied. Verification exit 0") {
                    "exit_zero"
                } else if text.starts_with("Edits applied. Verification failed") {
                    "failed"
                } else if r["exit"].as_i64().is_some_and(|c| c != 0) {
                    "exit_nonzero"
                } else {
                    "unknown"
                });
        }
        let cmd = cmd.as_deref().unwrap_or_default();
        let target = cmd
            .split(" | ")
            .next()
            .unwrap_or_default()
            .trim_end_matches(" 2>&1")
            .trim();
        let pipeline = cmd.contains(" | ");
        inspect_output(cmd, output, r);
        let cwd = args["cwd"].as_str().unwrap_or(".");
        if !cmd.is_empty() {
            r["check_group"] = json!(suites.command(cmd, cwd));
        }
        if failed
            && output.contains("✓ 已导出 Markdown")
            && output.lines().any(|l| {
                l.starts_with("grep:") && (l.contains("没有那个文件") || l.contains("No such file"))
            })
        {
            r["symptom"] = json!("export_check_failed")
        }
        let test_failure = suites.inspect(cmd, cwd, output, r);
        let failure = if test_failure
            || output
                .lines()
                .any(|l| l.starts_with("test result: FAILED."))
        {
            Some("test_failed")
        } else if output.contains("Traceback (most recent call last):")
            && output
                .lines()
                .any(|l| l.starts_with("pexpect.exceptions.TIMEOUT:"))
        {
            Some("pty_timeout")
        } else {
            None
        };
        if !edit && failure.is_none() {
            chain.inspect(cmd, output, id, r);
        }
        if failure.is_none()
            && !failed
            && !pipeline
            && (!edit || r["signals"]["verification"] == "exit_zero")
            && let Some(prev) = self.conflicts.remove(target)
        {
            r["signals"]["recheck_of"] = json!(prev);
        }
        if let Some(label) = failure {
            r["signals"]["failure"] = json!(label);
            r["signals"]["pipeline_hint"] = json!(pipeline);
            if !failed {
                r["symptom"] = json!("verification_conflict");
                if !target.is_empty() {
                    self.conflicts.insert(target.to_owned(), id);
                }
            }
        }
    }
}

fn inspect_output(cmd: &str, output: &str, r: &mut Value) {
    let mut passed = 0u64;
    for line in output.lines() {
        if let Some(n) = line
            .strip_prefix("test result: ok. ")
            .and_then(|s| s.split_once(" passed; 0 failed"))
            .and_then(|(n, _)| n.parse::<u32>().ok())
        {
            passed += u64::from(n)
        }
        if line.trim_start().starts_with("Finished `release` profile") {
            r["signals"]["release_finished"] = json!(true)
        }
        if cmd.contains("git commit")
            && line.starts_with('[')
            && line.contains("] ")
            && line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| s.len() >= 7 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            r["signals"]["commit_output"] = json!(true)
        }
        if cmd.contains("git push") && line.contains("..") && line.contains(" -> ") {
            r["signals"]["push_output"] = json!(true)
        }
    }
    if passed > 0 {
        r["signals"]["test_passes"] = json!(passed)
    }

    if cmd.contains("session_tui.py") {
        let count = output.lines().filter(|l| l.starts_with("PASS ")).count();
        if count > 0 {
            r["signals"]["tui_pass_markers"] = json!(count);
            if cmd.split_whitespace().any(|arg| {
                arg.starts_with("GAP_TEST_EXE=") && arg.contains("target/release/gap-harness")
            }) {
                r["signals"]["release_exe_selected"] = json!(true);
            }
        }
    }
}

pub fn terminal(state: &str) -> bool {
    matches!(
        state,
        "completed" | "exited" | "succeeded" | "failed" | "cancelled" | "interrupted" | "timed_out"
    )
}

// Only terminal tails are sampled. Multiple calls can return the same job log.
pub fn job_output(j: &Value, job: usize, suites: &mut test_runs::Suites, row: &mut Value) {
    let cmd = j["command"].as_str().unwrap_or("");
    let cwd = j["cwd"].as_str().unwrap_or(".");
    let text = j["tail"].as_str().unwrap_or("");
    let mut event = json!({});
    inspect_output(cmd, text, &mut event);
    if suites.inspect(cmd, cwd, text, &mut event) {
        event["signals"]["failure"] = json!("test_failed");
        if j["exit_code"] == 0 {
            row["symptom"] = json!("verification_conflict");
        }
    }
    if let Some(runs) = event
        .pointer_mut("/signals/test_runs")
        .and_then(Value::as_array_mut)
    {
        for run in runs {
            run["job"] = json!(job);
        }
    }
    if let Some(fields) = event["signals"].as_object() {
        for (key, value) in fields {
            if key == "test_runs" {
                let dest = row["signals"]["test_runs"].take();
                let mut runs = dest.as_array().cloned().unwrap_or_default();
                runs.extend(value.as_array().into_iter().flatten().cloned());
                if runs.len() > 32 {
                    runs.truncate(32);
                    row["signals"]["runs_truncated"] = json!(true);
                }
                row["signals"][key] = json!(runs);
            } else if value.is_u64() {
                row["signals"][key] = json!(
                    row["signals"][key]
                        .as_u64()
                        .unwrap_or_default()
                        .saturating_add(value.as_u64().unwrap())
                );
            } else {
                row["signals"][key] = value.clone();
            }
        }
    }
}
