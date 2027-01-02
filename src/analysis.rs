//! Local-only projections. Raw IDs, prompts, arguments and summaries never enter reports.
use super::*;
use journal::{ChatMessage as M, Entry, RunStatus as S, SessionPayload as P};
use std::collections::{BTreeMap, HashMap, HashSet};

enum CallMeta {
    Bash {
        search: bool,
        read: bool,
        glob: bool,
    },
    Edit {
        paths: Vec<String>,
    },
    Write {
        path: Option<String>,
    },
}

fn classify_bash_head(cmd: &str) -> (bool, bool, bool) {
    let (mut search, mut read, mut glob) = (false, false, false);
    for line in cmd.split([';', '\n']) {
        for and_seg in line.split("&&") {
            for seg in and_seg.split("||") {
                let head = seg.split('|').next().unwrap_or("").trim();
                if head.is_empty() {
                    continue;
                }
                let toks: Vec<&str> = head.split_whitespace().collect();
                let mut i = 0;
                while i < toks.len() && toks[i].contains('=') && !toks[i].starts_with('-') {
                    i += 1;
                }
                if i >= toks.len() {
                    continue;
                }
                let t0 = toks[i].rsplit('/').next().unwrap_or(toks[i]);
                let t1 = toks.get(i + 1).copied().unwrap_or("");
                if matches!(t0, "rg" | "grep" | "egrep" | "fgrep" | "ag" | "ack")
                    || (t0 == "git" && t1 == "grep")
                {
                    search = true;
                } else if matches!(t0, "find" | "fd") {
                    glob = true;
                } else if matches!(t0, "cat" | "head" | "tail" | "nl")
                    || (t0 == "sed"
                        && !toks[i + 1..]
                            .iter()
                            .any(|a| *a == "-i" || a.starts_with("-i")))
                {
                    read = true;
                }
            }
        }
    }
    (search, read, glob)
}

fn deferred_tool_label(name: &str) -> &'static str {
    match name {
        "glob" => "glob",
        "repo_map" => "repo_map",
        "web_fetch" => "web_fetch",
        "web_search" => "web_search",
        "history_ref" => "history_ref",
        "undo" => "undo",
        "subagent" => "subagent",
        "bg_task" => "bg_task",
        "mcp_search" => "mcp_search",
        "mcp_call" => "mcp_call",
        "tool_register" => "tool_register",
        "script_call" => "script_call",
        "skill" => "skill",
        "update_plan" => "update_plan",
        "schedule" => "schedule",
        _ => "plugin_tool",
    }
}

fn extract_loaded_tools(text: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("- `")
            && let Some((name, after)) = rest.split_once('`')
            && after.starts_with(" (loaded):")
        {
            out.push(deferred_tool_label(name));
        }
    }
    out
}

fn ms(e: &Entry) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(e.timestamp.as_ref()?)
        .ok()
        .map(|t| t.timestamp_millis())
}
fn gap(a: &Entry, b: &Entry) -> Option<i64> {
    ms(b)?.checked_sub(ms(a)?).filter(|n| *n >= 0)
}
fn check_budget(old: Option<&Value>, new: &Value) -> Vec<&'static str> {
    let mut flags = vec![];
    for (key, cap) in [("requests", "max_requests"), ("calls", "max_calls")] {
        if let Some(n) = new[key].as_u64() {
            if new[cap].as_u64().is_some_and(|x| x > 0 && n > x) {
                flags.push(if key == "calls" {
                    "calls_over_cap"
                } else {
                    "requests_over_cap"
                })
            }
            if old.and_then(|o| o[key].as_u64()).is_some_and(|x| x > n) {
                flags.push(if key == "calls" {
                    "calls_decreased"
                } else {
                    "requests_decreased"
                })
            }
        }
    }
    if let Some(old) = old {
        for k in ["max_requests", "max_calls", "deadline"] {
            if let (Some(a), Some(b)) = (old[k].as_u64(), new[k].as_u64())
                && a > 0
                && (b == 0 || b > a)
            {
                flags.push(match k {
                    "deadline" => "deadline_relaxed",
                    "max_calls" => "call_cap_relaxed",
                    _ => "request_cap_relaxed",
                })
            }
        }
        if old["final_only"] == true && new["final_only"] == false {
            flags.push("final_only_reset")
        }
    }
    flags
}

// Link usage only when the entire completed run has an unambiguous positional match.
fn attach_usage(steps: &mut [Value], v: &Value) {
    if v["parent_requests"]
        .as_u64()
        .is_some_and(|n| n != steps.len() as u64)
    {
        return;
    }
    if let Some(entries) = v["cache_trace"].as_array().filter(|a| !a.is_empty()) {
        let trace = entries
            .iter()
            .filter(|r| {
                r["actor"] == "root"
                    && !r["changes"]
                        .as_array()
                        .is_some_and(|c| c.iter().any(|x| x == "summary"))
            })
            .collect::<Vec<_>>();
        if trace.len() != steps.len() || trace.iter().any(|r| r["success"] != true) {
            return;
        }
        for (step, r) in steps.iter_mut().zip(trace) {
            step["usage"] = json!({"input":r["input"].as_u64(),"output":r["output"].as_u64(),"elapsed_ms":r["elapsed_ms"].as_u64(),"retries":r["retries"].as_u64()});
        }
        return;
    }
    let spans = v["request_spans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["actor"] == "root" && r["is_subagent"] != true)
        .collect::<Vec<_>>();
    if spans.len() != steps.len() || spans.iter().any(|r| r["succeeded"] != true) {
        return;
    }
    for (step, r) in steps.iter_mut().zip(spans) {
        step["usage"] = json!({"input":r["input_tokens"].as_u64(),"output":r["output_tokens"].as_u64(),"elapsed_ms":r["duration_ms"].as_u64(),"retries":r["retries"].as_u64()});
    }
}

fn summarize_cost(steps: &[Value], marked: &HashSet<usize>) -> Value {
    let mut totals = [0u64; 3];
    let mut covered = 0;
    for &i in marked {
        let u = &steps[i]["usage"];
        if let (Some(a), Some(b), Some(c)) = (
            u["input"].as_u64(),
            u["output"].as_u64(),
            u["elapsed_ms"].as_u64(),
        ) {
            for (t, n) in totals.iter_mut().zip([a, b, c]) {
                *t = t.saturating_add(n)
            }
            covered += 1;
        }
    }
    json!({"steps":marked.len(),"covered":covered,"input":(covered>0).then_some(totals[0]),"output":(covered>0).then_some(totals[1]),"elapsed_ms":(covered>0).then_some(totals[2])})
}

// Restrict contradiction hints to simple, explicit decision assignments. Never export values.
fn decisions(summary: &str) -> (HashMap<&str, &str>, usize) {
    let mut active = false;
    let mut fence = false;
    let mut map = HashMap::new();
    let mut conflicts = HashSet::new();
    for line in summary.lines().map(str::trim) {
        if line.starts_with("```") || line.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        if line.starts_with("## ") {
            active = matches!(line, "## Key Decisions" | "## Inherited Key Decisions");
            continue;
        }
        if active
            && let Some((key, value)) = line.strip_prefix("- ").and_then(|x| x.split_once('='))
        {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
                && !value.is_empty()
                && map.insert(key, value).is_some_and(|old| old != value)
            {
                conflicts.insert(key);
            }
        }
    }
    (map, conflicts.len())
}

pub fn analyze(entries: &[Entry], rows: &[Value], parse_us: u128) -> Result<Value> {
    let by_seq: HashMap<_, _> = rows
        .iter()
        .map(|r| (r["sequence"].as_u64().unwrap() as usize, r))
        .collect();
    let mut steps: Vec<Value> = vec![];
    let mut owners = HashMap::new();
    let mut start = 0;
    let mut checks = vec![];
    let mut recoveries = vec![];
    let mut growth = vec![];
    let mut packs: Vec<Value> = vec![];
    let mut old_budget = None;
    let mut snapshots = 0;
    let mut previous: Option<(Option<&str>, S, usize)> = None;
    let mut repeated = vec![];
    let mut effects = vec![];
    let mut marked = HashSet::new();
    let mut bytes = 0u64;
    let mut seen = HashMap::new();
    let mut uncertain = HashMap::new();
    let mut written = HashMap::new();
    let mut reads = HashMap::new();
    let mut drafts = HashMap::new();
    let mut retries = HashMap::new();
    let mut corrections = vec![];
    let mut request = None;
    let mut first_request = None;
    let mut checkpoint = 0;
    let mut total_calls = 0usize;
    let mut after_resume = false;
    let mut previous_summary = None;
    let mut prior_decisions = HashMap::new();
    let mut user_rows = Vec::new();
    let mut window_start = 0;
    let mut resumed_at = None;
    let mut pending_budget = None;
    let mut attempt = 0;
    let mut call_meta: HashMap<&str, CallMeta> = HashMap::new();
    let mut last_grep_friction: Option<(usize, usize, &'static str)> = None;
    let mut last_edit_error: Option<(usize, usize, Vec<String>)> = None;
    let mut last_read_error: Option<(usize, usize)> = None;
    let mut workaround_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut workaround_examples: Vec<Value> = vec![];
    let mut bash_bypasses: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut grep_signals: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut tool_searches = 0usize;
    let mut tool_search_misses = 0usize;
    let mut tool_face_loaded: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut tool_face_early: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut plugin_blocks = 0usize;
    let mut budget_blocks = 0usize;
    for (i, e) in entries.iter().enumerate() {
        let seq = i + 1;
        let row = by_seq.get(&seq).copied().unwrap_or(&Value::Null);
        let id = row["ref"].as_u64().unwrap_or_default() as usize;
        if seq.is_multiple_of(100) || seq == entries.len() {
            growth
                .push(json!({"sequence":seq,"bytes":e.end_offset,"elapsed_ms":gap(&entries[0],e)}));
        }
        match &e.payload {
            P::Run {
                turn_id,
                status,
                telemetry,
                ..
            } => {
                if *status == S::Running {
                    attempt += 1;
                    pending_budget = None;
                    start = steps.len();
                    seen.clear();
                    drafts.clear();
                    last_grep_friction = None;
                    last_edit_error = None;
                    last_read_error = None;
                    after_resume = false;
                    if let Some((old, s, j)) = previous
                        && matches!(s, S::Interrupted | S::Running)
                    {
                        let same = old.zip(turn_id.as_deref()).map(|(a, b)| a == b);
                        after_resume = same == Some(true);
                        if after_resume {
                            resumed_at = Some(i);
                            if old_budget.is_some() {
                                pending_budget = Some(seq);
                            }
                        }
                        recoveries.push(json!({"from_sequence":j+1,"to_sequence":seq,"same_turn":same,"gap_ms":gap(&entries[j],e),"previous":s,"repeated_request":request.zip(first_request).map(|((k,a),(l,b)):( (usize,&str),(usize,&str) )|k!=l && a==b)}));
                    }
                    if !after_resume {
                        resumed_at = None;
                        old_budget = None;
                        written.clear();
                        first_request = request;
                    }
                } else {
                    if let Some(v) = telemetry {
                        attach_usage(&mut steps[start..], v);
                    }
                    start = steps.len();
                    seen.clear();
                    drafts.clear();
                    last_grep_friction = None;
                    last_edit_error = None;
                    last_read_error = None;
                }
                previous = Some((turn_id.as_deref(), *status, i));
            }
            P::TurnBudget { budget } => {
                pending_budget = None;
                snapshots += 1;
                let flags = check_budget(old_budget, budget);
                if !flags.is_empty() {
                    checks.push(json!({"sequence":seq,"flags":flags}));
                }
                old_budget = Some(budget);
            }
            P::Message {
                message: M::User { content },
            } => {
                if content.starts_with(signals::NOTICE) || row["type"] == "background_notice" {
                    continue;
                }
                request = Some((i, content.as_str()));
                if !content.trim().is_empty() {
                    user_rows.push((i, content.as_str()));
                }
            }
            P::Message {
                message: M::Assistant { tool_calls, .. },
            } => {
                if let Some(j) = resumed_at.take()
                    && let Some(link) = recoveries.last_mut()
                {
                    link["first_assistant_ms"] = json!(gap(&entries[j], e));
                }
                if let Some(sequence) = pending_budget.take() {
                    checks
                        .push(json!({"sequence":sequence,"flags":["resume_budget_not_observed"]}));
                }
                total_calls += tool_calls.len();
                ensure!(total_calls <= 100_000, "too many calls for analysis");
                owners.insert(id, steps.len());
                steps.push(
                    json!({"ref":id,"attempt":attempt,"user_sequence":request.map(|(j,_)|j+1),"expected":tool_calls.len(),"results":[],"verification":[]}),
                );
                for c in tool_calls {
                    match c.name.as_str() {
                        "edit" => {
                            if let Ok(args) = serde_json::from_str::<Value>(&c.arguments) {
                                if let Some(origin) =
                                    args["retry"].as_str().and_then(|d| drafts.get(d))
                                {
                                    retries.insert(c.id.as_str(), *origin);
                                }
                                let paths: Vec<String> = args["files"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|f| f["path"].as_str().map(str::to_owned))
                                    .chain(args["path"].as_str().map(str::to_owned))
                                    .collect();
                                call_meta.insert(c.id.as_str(), CallMeta::Edit { paths });
                            }
                        }
                        "write" => {
                            if let Ok(args) = serde_json::from_str::<Value>(&c.arguments) {
                                call_meta.insert(
                                    c.id.as_str(),
                                    CallMeta::Write {
                                        path: args["path"].as_str().map(str::to_owned),
                                    },
                                );
                            }
                        }
                        "bash" => {
                            if let Ok(args) = serde_json::from_str::<Value>(&c.arguments)
                                && let Some(cmd) = args["command"].as_str()
                            {
                                let (search, read, glob) = classify_bash_head(cmd);
                                call_meta
                                    .insert(c.id.as_str(), CallMeta::Bash { search, read, glob });
                            }
                        }
                        _ => {}
                    }
                }
            }
            P::Message {
                message:
                    M::Tool {
                        tool_call_id,
                        content,
                        ..
                    },
            } => {
                let Some(origin) = row["call_ref"].as_u64().map(|x| x as usize) else {
                    continue;
                };
                let step = owners[&origin];
                let tool = row["tool"].as_str().unwrap();
                let key = (tool, row["args_group"].as_u64().unwrap());
                let failed = row["error"] == true;
                steps[step]["results"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(id));
                if tool == "other" {
                    continue;
                }
                let unknown = row["symptom"] == "outcome_unknown";
                if let Some(draft) = content
                    .strip_prefix("[edit draft ")
                    .and_then(|t| t.split_once(']'))
                    .map(|v| v.0)
                    && tool == "edit"
                    && failed
                {
                    drafts.insert(draft, id);
                }
                let retry = retries.remove(tool_call_id.as_str());
                let prior = seen.insert(key, (id, failed));
                let mut reason = None;
                if let Some((p, err)) = prior
                    && p < origin
                    && (err || matches!(tool, "read" | "edit" | "write"))
                {
                    reason = Some((p, if err { "after_error" } else { "same_args" }));
                }
                if let Some(p) = retry {
                    reason = Some((p, "draft_retry"));
                }
                if let Some((p, k)) = reason {
                    marked.insert(step);
                    bytes = bytes.saturating_add(row["bytes"].as_u64().unwrap_or(0));
                    repeated.push(json!({"from":p,"to":id,"step":origin,"kind":k,"tool":tool}));
                    if k != "same_args" {
                        corrections.push(json!({"error_ref":p,"step":origin,"result_ref":id,"link":k,"outcome":if unknown{"unknown"}else if row["symptom"]=="verification_conflict"{"conflicting_evidence"}else if row["symptom"]=="edit_applied_verify_failed"{"applied_verify_failed"}else if failed{"error"}else{"ok"}}));
                    }
                }
                if matches!(
                    tool,
                    "bash"
                        | "edit"
                        | "write"
                        | "bg_task"
                        | "mcp_call"
                        | "schedule"
                        | "undo"
                        | "subagent"
                ) {
                    if let Some(p) = uncertain.remove(&key).filter(|p| *p < origin) {
                        effects.push(json!({"code":"repeat_after_unknown","from":p,"to":id}));
                    }
                    if unknown {
                        uncertain.insert(key, id);
                    }
                    if after_resume && let Some(p) = written.get(&key).filter(|p| **p < checkpoint)
                    {
                        effects.push(json!({"code":"same_args_across_recovery","from":p,"to":id}));
                    }
                    if !failed || row["signals"]["applied"] == true {
                        written.insert(key, id);
                    }
                }
                if !packs.is_empty()
                    && steps.len() <= packs.last().unwrap()["step"].as_u64().unwrap() as usize + 10
                    && origin > packs.last().unwrap()["ref"].as_u64().unwrap() as usize
                {
                    let pack = packs.last_mut().unwrap();
                    if tool == "read"
                        && let Some(p) = reads
                            .get(&key)
                            .filter(|p| **p < pack["ref"].as_u64().unwrap() as usize)
                    {
                        pack["rereads"].as_array_mut().unwrap().push(json!([p, id]));
                    }
                    if matches!(
                        row["symptom"].as_str(),
                        Some("edit_unread" | "edit_read_view")
                    ) {
                        pack["view_errors"].as_array_mut().unwrap().push(json!(id));
                    }
                }
                let meta = call_meta.remove(tool_call_id.as_str());
                if row["symptom"] == "plugin_blocked" {
                    plugin_blocks += 1;
                }
                if row["symptom"] == "budget_blocked" {
                    budget_blocks += 1;
                }
                if tool == "tool_search" {
                    tool_searches += 1;
                    if row["signals"]["tool_search_miss"] == true
                        || row["symptom"] == "tool_search_miss"
                    {
                        tool_search_misses += 1;
                    } else if !failed {
                        let early = step.saturating_sub(start) < 3;
                        for loaded in extract_loaded_tools(content) {
                            *tool_face_loaded.entry(loaded).or_insert(0) += 1;
                            if early {
                                *tool_face_early.entry(loaded).or_insert(0) += 1;
                            }
                        }
                    }
                }
                if tool == "grep" {
                    for sig in [
                        "grep_miss",
                        "grep_literal_fallback",
                        "grep_has_variants",
                        "grep_budget_undecided",
                        "grep_skipped",
                    ] {
                        if row["signals"][sig] == true {
                            *grep_signals.entry(sig).or_insert(0) += 1;
                        }
                    }
                }
                let mut record_workaround =
                    |kind: &'static str, from: usize, cause: Option<&'static str>| {
                        *workaround_counts.entry(kind).or_insert(0) += 1;
                        if workaround_examples.len() < 32 {
                            let mut ex = json!({"kind": kind, "from": from, "to": id});
                            if let Some(c) = cause {
                                ex["cause"] = json!(c);
                            }
                            workaround_examples.push(ex);
                        }
                    };
                let mut matched_bash_workaround = false;
                if let Some((prev_ref, prev_step, cause)) = last_grep_friction {
                    if step.saturating_sub(prev_step) > 3 {
                        last_grep_friction = None;
                    } else if prev_ref < origin {
                        match tool {
                            "bash" => {
                                if matches!(meta, Some(CallMeta::Bash { search: true, .. })) {
                                    record_workaround("grep_to_bash", prev_ref, Some(cause));
                                    matched_bash_workaround = true;
                                    last_grep_friction = None;
                                }
                            }
                            "grep" => {
                                let same_args = prior.is_some_and(|(p, _)| p == prev_ref);
                                if !same_args && step.saturating_sub(prev_step) <= 2 {
                                    record_workaround("grep_retry_pattern", prev_ref, Some(cause));
                                    last_grep_friction = None;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some((prev_ref, prev_step, ref edit_paths)) = last_edit_error {
                    if step.saturating_sub(prev_step) > 3 {
                        last_edit_error = None;
                    } else if prev_ref < origin
                        && tool == "write"
                        && let Some(CallMeta::Write { path: Some(ref wp) }) = meta
                        && (edit_paths.is_empty() || edit_paths.iter().any(|ep| ep == wp))
                    {
                        record_workaround("edit_to_write", prev_ref, None);
                        last_edit_error = None;
                    }
                }
                if let Some((prev_ref, prev_step)) = last_read_error {
                    if step.saturating_sub(prev_step) > 3 {
                        last_read_error = None;
                    } else if prev_ref < origin {
                        match tool {
                            "bash" => {
                                if matches!(meta, Some(CallMeta::Bash { read: true, .. })) {
                                    record_workaround("read_to_bash", prev_ref, None);
                                    matched_bash_workaround = true;
                                    last_read_error = None;
                                }
                            }
                            "read" => {
                                let same_args = prior.is_some_and(|(p, _)| p == prev_ref);
                                if !same_args && step.saturating_sub(prev_step) <= 2 {
                                    record_workaround("read_retry_after_error", prev_ref, None);
                                    last_read_error = None;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if tool == "bash"
                    && !matched_bash_workaround
                    && let Some(CallMeta::Bash { search, read, glob }) = meta
                {
                    if search {
                        *bash_bypasses.entry("bash_search_bypass").or_insert(0) += 1;
                    }
                    if read {
                        *bash_bypasses.entry("bash_read_bypass").or_insert(0) += 1;
                    }
                    if glob {
                        *bash_bypasses.entry("bash_glob_bypass").or_insert(0) += 1;
                    }
                }
                if tool == "grep" {
                    let cause = if failed {
                        Some("error")
                    } else if row["signals"]["grep_literal_fallback"] == true {
                        Some("literal_fallback")
                    } else if row["signals"]["grep_miss"] == true {
                        Some("miss")
                    } else {
                        None
                    };
                    if let Some(c) = cause {
                        last_grep_friction = Some((id, step, c));
                    } else {
                        last_grep_friction = None;
                    }
                } else if tool == "edit" {
                    if failed && row["signals"]["applied"] != true {
                        let paths = match meta {
                            Some(CallMeta::Edit { paths }) => paths,
                            _ => vec![],
                        };
                        last_edit_error = Some((id, step, paths));
                    } else if !failed {
                        last_edit_error = None;
                    }
                } else if tool == "read" {
                    if failed || row["signals"]["read_offset_exceeded"] == true {
                        last_read_error = Some((id, step));
                    } else {
                        last_read_error = None;
                    }
                }
                if tool == "read" && !failed {
                    reads.insert(key, id);
                }
            }
            P::AutoVerify { .. } => {
                if steps.len() > start {
                    steps.last_mut().unwrap()["verification"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!(id));
                }
            }
            P::Compaction {
                summary,
                kept_from_index,
            } => {
                let split = kept_from_index.map(|k| {
                    k > i
                        || k < window_start
                        || matches!(
                            entries.get(k).map(|e| &e.payload),
                            Some(P::Message {
                                message: M::Tool { .. }
                            })
                        )
                });
                let body = summary.as_deref();
                let size = body.map(str::len);
                let mut exact = None;
                if let (Some(k), Some(s)) = (*kept_from_index, body)
                    && k >= window_start
                    && k <= i
                {
                    let end = user_rows.partition_point(|(j, _)| *j < k);
                    if let Some((_, text)) =
                        user_rows[..end].last().filter(|(j, _)| *j >= window_start)
                    {
                        exact = Some(s.contains(*text));
                    }
                    window_start = k;
                }
                let (current, conflicts) = decisions(body.unwrap_or_default());
                let changed = current
                    .iter()
                    .filter(|(k, v)| prior_decisions.get(*k).is_some_and(|old| old != *v))
                    .count();
                let missing = prior_decisions
                    .keys()
                    .filter(|k| !current.contains_key(*k))
                    .count();
                prior_decisions = current;
                packs.push(json!({"ref":id,"step":steps.len(),"summary_bytes":size,"previous_bytes":previous_summary,"empty":body.map(|s|s.trim().is_empty()),"unsafe_boundary":split,"decision_conflicts":conflicts,"changed_decisions":changed,"missing_decisions":missing,"last_evicted_request_verbatim":exact,"rereads":[],"view_errors":[]}));
                previous_summary = size;
            }
            _ => {}
        }
        if matches!(
            e.payload,
            P::Run {
                status: S::Running,
                ..
            }
        ) {
            checkpoint = rows.partition_point(|r| r["sequence"].as_u64().unwrap() < seq as u64)
                + rows.first().and_then(|r| r["ref"].as_u64()).unwrap_or(1) as usize;
        }
    }
    for step in &mut steps {
        let actual = step["results"].as_array().unwrap().len();
        step["paired"] = json!(step["expected"] == actual);
    }
    let costs = summarize_cost(&steps, &marked);
    let attributed = steps.iter().filter(|s| s.get("usage").is_some()).count();
    let workaround_total: usize = workaround_counts.values().sum();
    let bash_bypasses_total: usize = bash_bypasses.values().sum();
    let friction = json!({
        "workarounds_total": workaround_total,
        "workarounds": workaround_counts,
        "workaround_examples": workaround_examples,
        "bash_bypasses_total": bash_bypasses_total,
        "bash_bypasses": bash_bypasses,
        "grep_signals": grep_signals,
        "plugin_blocks": plugin_blocks,
        "budget_blocks": budget_blocks,
        "tool_face": {
            "searches": tool_searches,
            "misses": tool_search_misses,
            "loaded": tool_face_loaded,
            "early_loaded": tool_face_early,
        }
    });
    Ok(
        json!({"signals":rows.iter().filter(|r|r["jobs"].is_array() || r["signals"].is_object() || r["follow_up"].is_number()).map(|r|json!({"ref":r["ref"],"sequence":r["sequence"],"jobs":r["jobs"],"signals":r["signals"],"follow_up":r["follow_up"],"error":r["error"],"symptom":r["symptom"]})).collect::<Vec<_>>(),"steps":steps,"attributed":attributed,"corrections":corrections,"repeats":repeated,"repeat_cost":costs,"repeat_result_bytes":bytes,"recoveries":recoveries,"budget_snapshots":snapshots,"budget_alerts":checks,"effect_alerts":effects,"compactions":packs,"friction":friction,"resources":{"committed_bytes":entries.last().map_or(0,|e|e.end_offset),"records":entries.len(),"doctor_parse_us":parse_us,"growth":growth}}),
    )
}

pub fn summary(i: usize, a: &Value) -> String {
    let count = |key: &str| a[key].as_array().map_or(0, Vec::len);
    let cost = &a["repeat_cost"];
    let r = &a["resources"];
    let mut text = format!(
        "\n#{i} 执行链 {} 步 · 可对齐 {} · 纠错关联 {} · 重复候选 {}\n关联成本覆盖 {}/{} 步：输入 {} / 输出 {} / {} ms（非净浪费）\n中断后启动 {} · 预算异常 {}/{} 快照 · 副作用复查 {}\n日志 {} 条 / {} B · Doctor 读取解析 {} μs\n",
        count("steps"),
        a["attributed"],
        count("corrections"),
        count("repeats"),
        cost["covered"],
        cost["steps"],
        cost["input"],
        cost["output"],
        cost["elapsed_ms"],
        count("recoveries"),
        count("budget_alerts"),
        a["budget_snapshots"],
        count("effect_alerts"),
        r["records"],
        r["committed_bytes"],
        r["doctor_parse_us"]
    );
    for c in a["compactions"].as_array().into_iter().flatten().take(10) {
        text += &format!(
            "压缩 ref {} · 摘要 {} B · 边界异常 {} · 决策冲突 {} · 后续重读 {} · 读视图错误 {}\n",
            c["ref"],
            c["summary_bytes"],
            c["unsafe_boundary"],
            c["decision_conflicts"],
            c["rereads"].as_array().map_or(0, Vec::len),
            c["view_errors"]
        );
    }
    text += &outcomes::summary(&a["outcomes"]);
    text += &delivery::summary(&a["delivery"]);
    let fr = &a["friction"];
    if fr.is_object() {
        let wa_total = fr["workarounds_total"].as_u64().unwrap_or(0);
        let bp_total = fr["bash_bypasses_total"].as_u64().unwrap_or(0);
        let p_blocks = fr["plugin_blocks"].as_u64().unwrap_or(0);
        let b_blocks = fr["budget_blocks"].as_u64().unwrap_or(0);
        let tf_searches = fr["tool_face"]["searches"].as_u64().unwrap_or(0);
        let tf_misses = fr["tool_face"]["misses"].as_u64().unwrap_or(0);
        let grep_sig_total: u64 = fr["grep_signals"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, v)| v.as_u64())
            .sum();
        if wa_total > 0
            || bp_total > 0
            || p_blocks > 0
            || b_blocks > 0
            || tf_searches > 0
            || grep_sig_total > 0
        {
            text += &format!(
                "Agent 摩擦与绕路：报错后绕路 {wa_total} · bash 直绕 {bp_total} · grep 信号 {grep_sig_total} · 插件拦截 {p_blocks} · 预算拦截 {b_blocks} · tool_search {tf_searches}（未命中 {tf_misses}）\n"
            );
            if let Some(map) = fr["workarounds"].as_object().filter(|m| !m.is_empty()) {
                let parts: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
                text += &format!("  绕路分布：{}\n", parts.join(", "));
            }
            if let Some(map) = fr["bash_bypasses"].as_object().filter(|m| !m.is_empty()) {
                let parts: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
                text += &format!("  bash 直绕：{}\n", parts.join(", "));
            }
            if let Some(map) = fr["grep_signals"].as_object().filter(|m| !m.is_empty()) {
                let parts: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
                text += &format!("  grep 信号：{}\n", parts.join(", "));
            }
            if let Some(map) = fr["tool_face"]["loaded"]
                .as_object()
                .filter(|m| !m.is_empty())
            {
                let parts: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
                text += &format!("  延迟工具加载：{}\n", parts.join(", "));
            }
            if let Some(map) = fr["tool_face"]["early_loaded"]
                .as_object()
                .filter(|m| !m.is_empty())
            {
                let parts: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
                text += &format!("  前 3 步高频唤醒：{}\n", parts.join(", "));
            }
        }
    }
    if let Some(events) = a["signals"].as_array().filter(|v| !v.is_empty()) {
        text += "后续验证（仅为证据，不代表验收通过）\n";
        for e in events
            .iter()
            .filter(|e| e["signals"]["transition"].is_object())
            .rev()
            .take(16)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let t = &e["signals"]["transition"];
            let label = match t["state"].as_str() {
                Some("partial_export_check") => {
                    "部分复核：CLI 导出及内容检查有通过迹象，未确认原文件"
                }
                Some("recheck_exit_zero") => "重跑退出零，验收范围待确认",
                Some("retry_error") => "后续操作仍报错",
                Some("draft_no_error") => "草稿重试未报错",
                Some("same_paths_no_error") => "同路径再编辑未报错",
                Some("conflict") => "验证信号冲突",
                _ => "结果未知",
            };
            text += &format!("ref {} → {} · {label}\n", t["from"], e["ref"]);
        }
        text += "输出与后续操作（最近 24 条）\n";
        for e in events.iter().rev().take(24).rev() {
            let id = &e["ref"];
            for job in e["jobs"].as_array().into_iter().flatten() {
                if let Some(n) = job["write_signals_before_observation"].as_u64() {
                    text += &format!(
                        "ref {} → {id} · 两次后台观测间 {n} 条编辑/写入信号，版本未知\n",
                        job["start_ref"]
                    );
                }
                text += &format!(
                    "ref {id} · 后台 #{} {} exit={} signal={}\n",
                    job["job"],
                    job["state"].as_str().unwrap_or("?"),
                    job["exit"],
                    job["signal"]
                );
            }
            if let Some(prev) = e["follow_up"].as_u64() {
                text += &format!(
                    "ref {prev} → {id} · 同路径再编辑，工具报错={}\n",
                    e["error"]
                );
            }
            if e["signals"].is_object() {
                text += &format!("ref {id} · {}\n", e["signals"]);
            }
        }
    }
    for k in [
        "effect_alerts",
        "budget_alerts",
        "recoveries",
        "corrections",
    ] {
        for f in a[k].as_array().into_iter().flatten().take(12) {
            text += &format!("{k}: {f}\n");
        }
    }
    text
}
