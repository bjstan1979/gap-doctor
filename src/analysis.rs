//! Local-only projections. Raw IDs, prompts, arguments and summaries never enter reports.
use super::*;
use journal::{ChatMessage as M, Entry, RunStatus as S, SessionPayload as P};
use std::collections::{HashMap, HashSet};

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
    let trace = v["cache_trace"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["actor"] == "root"
                && !r["changes"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|x| x == "summary"))
        })
        .collect::<Vec<_>>();
    if trace.len() != steps.len()
        || trace.iter().any(|r| r["success"] != true)
        || v["parent_requests"]
            .as_u64()
            .is_some_and(|n| n != steps.len() as u64)
    {
        return;
    }
    for (step, r) in steps.iter_mut().zip(trace) {
        step["usage"] = json!({"input":r["input"].as_u64(),"output":r["output"].as_u64(),"elapsed_ms":r["elapsed_ms"].as_u64(),"retries":r["retries"].as_u64()});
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
                for c in tool_calls.iter().filter(|c| c.name == "edit") {
                    if let Ok(args) = serde_json::from_str::<Value>(&c.arguments)
                        && let Some(origin) = args["retry"].as_str().and_then(|d| drafts.get(d))
                    {
                        retries.insert(c.id.as_str(), *origin);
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
    Ok(
        json!({"signals":rows.iter().filter(|r|r["jobs"].is_array() || r["signals"].is_object() || r["follow_up"].is_number()).map(|r|json!({"ref":r["ref"],"sequence":r["sequence"],"jobs":r["jobs"],"signals":r["signals"],"follow_up":r["follow_up"],"error":r["error"],"symptom":r["symptom"]})).collect::<Vec<_>>(),"steps":steps,"attributed":attributed,"corrections":corrections,"repeats":repeated,"repeat_cost":costs,"repeat_result_bytes":bytes,"recoveries":recoveries,"budget_snapshots":snapshots,"budget_alerts":checks,"effect_alerts":effects,"compactions":packs,"resources":{"committed_bytes":entries.last().map_or(0,|e|e.end_offset),"records":entries.len(),"doctor_parse_us":parse_us,"growth":growth}}),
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
