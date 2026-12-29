//! Bounded, anonymized observations. No message snippets or command strings.
use super::*;
use journal::{ChatMessage, Entry, SessionPayload};
use std::collections::HashMap;

fn feedback(text: &str, first: bool) -> (&'static str, &'static str, &'static str) {
    let text = text
        .trim()
        .trim_end_matches(['。', '！', '!', '.'])
        .to_ascii_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|s| text.contains(s));
    if matches!(
        text.as_str(),
        "取消" | "停止" | "算了" | "不用做了" | "stop" | "cancel"
    ) {
        ("cancel", "stop_request", "high")
    } else if has(&["新任务", "另外一个任务", "new task"]) {
        ("new_task", "explicit_task", "high")
    } else if has(&[
        "不是我要的",
        "理解错了",
        "不符合需求",
        "不好用",
        "操作不便",
        "太慢了",
        "闪退",
        "又坏了",
        "无法使用",
        "难以阅读",
        "看得眼睛累",
        "hard to read",
        "不舒服",
        "不满意",
        "还是不行",
        "仍然不行",
        "报错了",
        "有问题",
        "看不清",
        "没修好",
        "doesn't work",
        "still broken",
    ]) && !has(&["没有问题", "没问题", "没有报错"])
    {
        ("defect", "negative_experience", "medium")
    } else if has(&[
        "重做",
        "重新做",
        "返工",
        "重写一遍",
        "再改一下",
        "redo this",
    ]) {
        ("rework", "redo_request", "medium")
    } else if has(&["需求变了", "换成", "改为", "改成", "instead of"]) {
        ("change", "replacement_request", "medium")
    } else if matches!(
        text.as_str(),
        "满意" | "很满意" | "非常满意" | "可以了" | "解决了" | "完美" | "looks good" | "works now"
    ) {
        ("satisfied", "explicit_approval", "high")
    } else if has(&[
        "更新一下",
        "继续",
        "接着",
        "下一步",
        "顺便",
        "再帮我",
        "continue",
    ]) {
        ("continue", "continuation_cue", "medium")
    } else if first {
        ("new_task", "first_message", "low")
    } else {
        ("unknown", "no_clear_cue", "low")
    }
}

fn category(text: &str) -> &'static str {
    let t = text.to_ascii_lowercase();
    for (name, terms) in [
        (
            "readability",
            &[
                "阅读",
                "看不清",
                "眼睛",
                "可读性",
                "hard to read",
                "readability",
            ][..],
        ),
        (
            "visual",
            &["颜色", "配色", "对比度", "布局", "字体", "contrast"],
        ),
        ("performance", &["太慢", "耗时", "卡顿", "延迟", "too slow"]),
        (
            "regression",
            &["又坏了", "以前可以", "回归问题", "regression"],
        ),
        (
            "requirement_mismatch",
            &["不是我要的", "理解错了", "不符合需求"],
        ),
        ("usability", &["操作不便", "难用", "不好用", "不方便"]),
        (
            "functional",
            &["报错", "闪退", "无法使用", "崩溃", "doesn't work"],
        ),
    ] {
        if terms.iter().any(|s| t.contains(s)) {
            return name;
        }
    }
    "unknown"
}

// Walk rows once. Prior observations stay within the inferred task; follow-up
// stops at the next user message. An edit may carry its own verification.
fn link_feedback(messages: &mut [Value], rows: &[Value]) {
    let (mut test, mut release, mut end) = (Value::Null, Value::Null, Value::Null);
    let mut interrupted = false;
    let Some(first) = messages.first() else {
        return;
    };
    let mut index = rows.partition_point(|r| r["sequence"].as_u64() < first["sequence"].as_u64());
    for i in 0..messages.len() {
        let until = messages
            .get(i + 1)
            .and_then(|m| m["sequence"].as_u64())
            .unwrap_or(u64::MAX);
        let m = &mut messages[i];
        if m["kind"] == "new_task" {
            test = Value::Null;
            release = Value::Null;
            end = Value::Null;
            interrupted = false;
        }
        m["prior_test_ok_ref"] = test.clone();
        m["prior_release_tui_ref"] = release.clone();
        m["prior_end_ref"] = end.clone();
        let resume = interrupted && m["kind"] == "continue";
        interrupted = false;
        while let Some(r) = rows
            .get(index)
            .filter(|r| r["sequence"].as_u64().unwrap() < until)
        {
            index += 1;
            let id = &r["ref"];
            let s = &r["signals"];
            if r["type"] == "end" {
                end = id.clone();
                interrupted = matches!(r["status"].as_str(), Some("cancelled" | "interrupted"));
            }
            if matches!(r["tool"].as_str(), Some("edit" | "write"))
                && (r["error"] == false || s["applied"] == true)
            {
                m["edit_ref"] = id.clone();
                m["retest_ok_ref"] = Value::Null;
            }
            if r["error"] == true
                || r["exit"].as_i64().is_some_and(|n| n != 0)
                || s["failure"].is_string()
                || s["runs_truncated"] == true
                || r["jobs"].as_array().is_some_and(|a| {
                    a.len() != 1
                        || !matches!(
                            a[0]["state"].as_str(),
                            Some("completed" | "succeeded" | "exited")
                        )
                        || a[0]["exit"].as_i64().is_some_and(|n| n != 0)
                        || !a[0]["signal"].is_null()
                })
            {
                continue;
            }
            if s["release_exe_selected"] == true {
                release = id.clone();
                m["release_tui_ref"] = id.clone();
            }
            if s["test_runs"].as_array().is_some_and(|a| {
                a.iter().any(|v| v["outcome"] == "ok")
                    && !a.iter().any(|v| v["outcome"] == "failed")
            }) {
                test = id.clone();
                if !m["edit_ref"].is_null() {
                    m["retest_ok_ref"] = id.clone();
                }
            }
        }
        m["relation"] = json!(match m["kind"].as_str() {
            Some("change") => "requirement_change",
            Some("defect") if !m["edit_ref"].is_null() => "defect_rework_candidate",
            Some("continue") if resume => "interruption_resume",
            Some("rework") => "rework_requested",
            _ => "unclassified",
        });
    }
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    steps: usize,
    covered: usize,
    tokens: u128,
    reads: usize,
    writes: usize,
}
struct Failure {
    start: Cursor,
    time: Option<i64>,
    command: Option<u64>,
    events: Vec<Value>,
    attempts: usize,
}

pub fn collect(rows: &[Value], entries: &[Entry], steps: &Value, session: &Value) -> Value {
    let mut messages = vec![];
    for (i, e) in entries.iter().enumerate() {
        if let SessionPayload::Message {
            message: ChatMessage::User { content },
        } = &e.payload
            && !content.trim().is_empty()
            && !content.starts_with("[Background task update]")
        {
            let (kind, basis, confidence) = feedback(content, messages.is_empty());
            messages
                .push(json!({"sequence":i+1,"category":category(content),"kind":kind,"basis":basis,"confidence":confidence}));
        }
    }
    link_feedback(&mut messages, rows);
    let mut jobs = HashMap::new();
    let mut active = std::collections::BTreeMap::<(bool, u64), Failure>::new();
    let mut chains = vec![];
    let mut cursor = Cursor::default();
    let mut release = vec![];
    for row in rows {
        if row["type"] == "assistant" {
            let usage = &steps[cursor.steps]["usage"];
            cursor.steps += 1;
            if let (Some(a), Some(b)) = (usage["input"].as_u64(), usage["output"].as_u64()) {
                cursor.covered += 1;
                cursor.tokens += a as u128 + b as u128;
            }
        }
        let sig = &row["signals"];
        match row["tool"].as_str() {
            Some("read" | "grep" | "glob") if row["error"] == false => cursor.reads += 1,
            Some("edit" | "write") if row["error"] == false || sig["applied"] == true => {
                cursor.writes += 1
            }
            _ => {}
        }
        if sig["release_exe_selected"] == true {
            release.push(json!({"ref":row["ref"],"pass_markers":sig["tui_pass_markers"]}));
        }
        let states = row["jobs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for j in states {
            if let Some(id) = j["job"].as_u64() {
                *jobs.entry(id).or_insert(false) |=
                    signals::terminal(j["state"].as_str().unwrap_or_default());
            }
        }
        let runs = sig["test_runs"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if row["check_group"].is_null() && runs.is_empty() {
            continue;
        }
        // A compound invocation needs all its observed suites to agree before closing a chain.
        let mut observed = std::collections::HashSet::new();
        for job in runs
            .iter()
            .map(|r| r["job"].as_u64())
            .chain(runs.is_empty().then_some(None))
        {
            if !observed.insert(job) {
                continue;
            }
            let source = if let Some(id) = job {
                states.iter().find(|j| j["job"] == id).unwrap_or(row)
            } else {
                row
            };
            let command = source["check_group"].as_u64();
            let group: Vec<_> = runs.iter().filter(|r| r["job"].as_u64() == job).collect();
            let suite = if group.len() == 1 {
                group[0]["command_group"].as_u64()
            } else {
                None
            };
            let Some(key) = suite
                .map(|s| (true, s))
                .or_else(|| command.map(|c| (false, c)))
            else {
                continue;
            };
            if group.is_empty()
                && sig["verification"].is_null()
                && sig["failure"].is_null()
                && !active.contains_key(&key)
            {
                continue;
            }
            let bad = group.iter().any(|r| r["outcome"] == "failed")
                || source["exit"].as_i64().is_some_and(|n| n != 0)
                || source["state"] == "failed"
                || (job.is_none()
                    && (sig["failure"].is_string() || sig["verification"] == "failed"));
            let good = source["error"] != true
                && source["signal"].is_null()
                && sig["runs_truncated"] != true
                && (job.is_none()
                    || matches!(
                        source["state"].as_str(),
                        Some("completed" | "succeeded" | "exited")
                    ))
                && (if group.is_empty() {
                    source["exit"] == 0 || sig["verification"] == "exit_zero"
                } else {
                    group.iter().any(|r| r["outcome"] == "ok")
                });
            if !bad && (!good || !active.contains_key(&key)) {
                continue;
            }
            let time = entries[row["sequence"].as_u64().unwrap() as usize - 1]
                .timestamp
                .as_deref()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.timestamp_millis());
            let f = active.entry(key).or_insert_with(|| Failure {
                start: cursor,
                time,
                command,
                events: vec![],
                attempts: 0,
            });
            let basis = if f.attempts == 0 {
                "initial"
            } else if command.is_some() && command == f.command {
                "same_command"
            } else {
                "same_suite"
            };
            let failures = group
                .iter()
                .filter_map(|r| {
                    r["failed"].as_u64().or(r["errors"].as_u64()).map(|_| {
                        r["failed"].as_u64().unwrap_or(0) + r["errors"].as_u64().unwrap_or(0)
                    })
                })
                .reduce(|a, b| a + b);
            f.attempts += 1;
            if f.events.len() == 6 {
                f.events.remove(1);
            }
            f.events.push(json!({"ref":row["ref"],"basis":basis,"failed":failures,"outcome":if bad {"failed"} else {"ok"},"reads":cursor.reads-f.start.reads,"writes":cursor.writes-f.start.writes}));
            if !bad {
                let start = f.start;
                let n = cursor.steps - start.steps;
                let covered = cursor.covered - start.covered;
                chains.push(json!({"events":f.events,"attempts":f.attempts,"steps":n,"elapsed_ms":time.zip(f.time).map(|(b,a)|b-a).filter(|n|*n>=0),"covered":covered,"tokens":(covered==n).then(||u64::try_from(cursor.tokens-start.tokens).ok()).flatten()}));
                active.remove(&key);
            }
        }
    }
    let recovered = chains.len();
    let total = recovered + active.len();
    chains.extend(
        active
            .into_values()
            .map(|f| json!({"events":f.events,"attempts":f.attempts})),
    );
    chains.sort_by_key(|c| c["events"][0]["ref"].as_u64());
    json!({"feedback_version":2,"unpaired":session["unpaired"],"pending":session["pending"],"jobs":jobs.len(),"unfinished_jobs":jobs.values().filter(|v|!**v).count(),"release_tui":release.iter().rev().take(4).collect::<Vec<_>>(),"feedback_count":messages.len(),"feedback":&messages[messages.len().saturating_sub(16)..],"recovered":recovered,"chains_total":total,"recovery_rate":(total>0).then(||recovered as f64/total as f64),"chains":&chains[total.saturating_sub(8)..]})
}

pub fn summary(o: &Value) -> String {
    if !o.is_object() {
        return String::new();
    }
    let mut s = format!(
        "工具未配对 {}（待返回 {}） · 后台未见终态 {}/{} · 失败链恢复 {}/{}\n",
        o["unpaired"],
        o["pending"],
        o["unfinished_jobs"],
        o["jobs"],
        o["recovered"],
        o["chains_total"]
    );
    for c in o["chains"].as_array().into_iter().flatten() {
        let path = c["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                format!(
                    "#{} {}{}",
                    e["ref"],
                    e["outcome"].as_str().unwrap_or("?"),
                    e["failed"]
                        .as_u64()
                        .map(|n| format!("({n})"))
                        .unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(" → ");
        s += &format!(
            "{path} · {}\n",
            if c["steps"].is_null() {
                "未见恢复".into()
            } else {
                format!(
                    "{} 步 / {} ms / {} Token",
                    c["steps"],
                    c["elapsed_ms"]
                        .as_u64()
                        .map_or_else(|| "未知".into(), |v| v.to_string()),
                    c["tokens"]
                        .as_u64()
                        .map_or_else(|| "未知".into(), |v| v.to_string())
                )
            }
        );
    }
    for r in o["release_tui"].as_array().into_iter().flatten() {
        s += &format!(
            "Release TUI #{} · PASS 标记 {}\n",
            r["ref"], r["pass_markers"]
        );
    }
    for m in o["feedback"].as_array().into_iter().flatten() {
        s += &format!(
            "用户信号（推测）序号 {} · {} / {} / {} / {} · {}\n",
            m["sequence"], m["kind"], m["category"], m["basis"], m["confidence"], m["relation"]
        );
        if m["kind"] == "defect" && m["category"].is_string() {
            let reference = |k: &str| {
                m[k].as_u64()
                    .map_or_else(|| "未见".into(), |id| format!("#{id}"))
            };
            s += &format!(
                "  此前测试通过 {} · Release TUI {} → 反馈后编辑 {} · 复验通过 {}（仅时间关联）\n",
                reference("prior_test_ok_ref"),
                reference("prior_release_tui_ref"),
                reference("edit_ref"),
                reference("retest_ok_ref")
            );
        }
    }
    s
}
