//! Only fixed labels and numbers leave this module. Never interpolate journal content.
use super::*;
use std::collections::BTreeMap;

pub fn classify(tool: &str, text: &str) -> Option<&'static str> {
    if text.starts_with("Interrupted: outcome unknown.")
        || text.starts_with("Previous turn interrupted; tool outcome unknown.")
    {
        return Some("outcome_unknown");
    }
    if tool != "edit" {
        return None;
    }
    if text.starts_with("Invalid edit retry: No matching current edit draft") {
        return Some("edit_invalid_draft");
    }
    if text.starts_with("Invalid edit retry: Unknown correction field .newText")
        || (text.starts_with("[edit draft ") && text.contains("unknown field `.newText`"))
    {
        return Some("edit_dot_new_text");
    }
    if text.starts_with("[edit draft ") && text.contains("Overlapping edits at lines") {
        return Some("edit_overlap");
    }
    Some(if text.starts_with("Edits applied. Verification failed") {
        "edit_applied_verify_failed"
    } else if text.starts_with("Edits applied. Verification ") {
        "edit_applied_verify_unknown"
    } else if text.starts_with("Error: duplicate path in edit.files:") {
        "edit_duplicate_path"
    } else if text.starts_with("[edit draft ") || text.starts_with("Error:") {
        if text.contains("Unread or truncated line") {
            "edit_unread"
        } else if text.contains("Stale or missing read view") {
            "edit_read_view"
        } else if text.contains("changed since preview") || text.contains("File changed since read")
        {
            "edit_changed"
        } else if text.contains("All edits are no-ops") {
            "edit_noop"
        } else if text.starts_with("[edit draft ") {
            "edit_preflight"
        } else {
            "edit_unknown"
        }
    } else {
        "edit_unknown"
    })
}

#[derive(Default, Serialize)]
pub struct Trace {
    main: u64,
    summaries: u64,
    reported: u64,
    invalid: u64,
    reported_input: u64,
    cached: u64,
    retries: u64,
    retry_refs: Vec<usize>,
    stable_prefix: u64,
    changed_prefix: u64,
    #[serde(skip)]
    latency: Vec<u64>,
}
impl Trace {
    pub fn collect(&mut self, v: &Value, id: usize) {
        for r in v["cache_trace"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["actor"] == "root")
        {
            if r["changes"]
                .as_array()
                .is_some_and(|c| c.iter().any(|s| s == "summary"))
            {
                self.summaries += 1;
                continue;
            }
            self.main += 1;
            if let Some(ms) = r["elapsed_ms"].as_u64() {
                self.latency.push(ms)
            }
            if let Some(n) = r["retries"].as_u64().filter(|n| *n > 0) {
                self.retries = self.retries.saturating_add(n);
                if self.retry_refs.len() < 10 && self.retry_refs.last() != Some(&id) {
                    self.retry_refs.push(id)
                }
            }
            if let (Some(prev), Some(common), Some(changes)) = (
                r["previous_messages"].as_u64(),
                r["common_messages"].as_u64(),
                r["changes"].as_array(),
            ) {
                if prev == common && changes.is_empty() {
                    self.stable_prefix += 1
                } else {
                    self.changed_prefix += 1
                }
            }
            if let (Some(i), Some(c)) = (r["input"].as_u64(), r["cached"].as_u64()) {
                if c > i {
                    self.invalid += 1;
                    continue;
                }
                self.reported += 1;
                self.reported_input = self.reported_input.saturating_add(i);
                self.cached = self.cached.saturating_add(c);
            }
        }
    }
    pub fn complete(&self, totals: &[u64; 5]) -> bool {
        self.main > 0
            && self.reported == self.main
            && self.main == totals[0]
            && self.reported_input == totals[1]
            && self.cached == totals[3]
    }
    pub fn report(mut self) -> Value {
        self.latency.sort_unstable();
        let mut v = json!(&self);
        v["reported_pct"] = json!((self.reported_input > 0).then(|| {
            (10000. * self.cached as f64 / self.reported_input as f64).round() / 100.
        }));
        v["p95_ms"] = json!(
            self.latency
                .get((self.latency.len() * 95).div_ceil(100).saturating_sub(1))
        );
        v["latency_samples"] = json!(self.latency.len());
        v
    }
}

fn advice(code: &str) -> (&'static str, &'static str) {
    match code {
        "outcome_unknown" => (
            "check",
            "中断占位，不代表执行失败。先核对文件或外部状态，不要直接重放。",
        ),
        "pending" => (
            "check",
            "调用尚无配对结果。先确认进程是否仍在运行，再检查日志末尾。",
        ),
        "orphan" | "duplicate_ids" => ("check", "调用配对异常。检查重复 ID、截断及日志版本。"),
        "torn" => (
            "check",
            "已跳过未提交尾部。写入结束后重新读取，不要直接修改日志。",
        ),
        "edit_applied_verify_nonzero" => (
            "check",
            "编辑已写入，验证命令非零退出。核对失败阶段，避免重复应用补丁。",
        ),
        "edit_applied_verify_unknown" => ("check", "编辑已写入，验证结果无法确认。检查进程状态。"),
        "edit_applied_verify_failed" => (
            "check",
            "编辑已生效，失败的是验证。检查差异并单独重跑验证。",
        ),
        "edit_unread" => ("review", "编辑范围未读全。补读目标行，再复核草稿。"),
        "edit_read_view" => ("review", "读视图缺失或过期。检查跨进程续跑与文件版本。"),
        "edit_changed" => ("review", "预览或读取后文件变化。重新读取并检查并发写入。"),
        "edit_noop" => ("review", "编辑无实质变化。确认目标内容是否已存在。"),
        "edit_duplicate_path" => ("review", "批次路径重复。合并同一文件的编辑。"),
        "edit_preflight" => ("review", "草稿预检异常。核对原始参数与读取范围。"),
        "edit_dot_new_text" => (
            "check",
            "字段 .newText 非法，应为 newText。检查原始编辑及修正参数。",
        ),
        "edit_invalid_draft" => ("review", "草稿不匹配，核对最新未提交的草稿。"),
        "edit_overlap" => ("review", "编辑范围重叠，合并或缩小替换范围。"),
        "verification_conflict" => (
            "check",
            "工具未报错但输出含失败信号，检查管道退出状态并独立重跑。",
        ),
        "export_check_failed" => (
            "review",
            "有导出成功提示，但后续文件查找报错。核对验证路径。",
        ),
        "background_failed" => ("check", "后台通知报告异常终态或非零退出。"),
        "edit_unknown" => ("check", "编辑错误未分类。先核对逐文件写入结果。"),
        "same_args_after_error" => (
            "review",
            "同轮同工具在报错后再次使用完全相同参数。核对是否有新证据或暂时性故障。",
        ),
        "cache_exceeds_input" | "invalid_cache_trace" => {
            ("check", "缓存量超过输入。核实计量口径，排除异常样本。")
        }
        "tool_count_mismatch" => ("review", "遥测调用数与结果数不同。核对恢复占位及统计范围。"),
        "verification_failed" => ("review", "自动验证失败。检查后续是否针对同一目标复测。"),
        "interrupted" | "failed" | "budget_exhausted" => {
            ("review", "轮次未正常完成。查看后续恢复与独立验收。")
        }
        _ => ("info", "查看对应事件及后续结果，不能仅凭错误计数归因。"),
    }
}

pub fn compare(a: &Value, b: &Value) -> Result<Value> {
    fn session(r: &Value) -> Result<&Value> {
        let sessions = r["overview"]["sessions"]
            .as_array()
            .context("missing overview")?;
        ensure!(
            r["schema"] == 2 && sessions.len() == 1,
            "compare requires two schema 2 single-session reports"
        );
        Ok(&sessions[0])
    }
    let (left, right) = (session(a)?, session(b)?);
    let mut metrics = json!({});
    for path in [
        "/requests",
        "/input",
        "/output",
        "/observed_tools",
        "/errors",
        "/tools/edit",
        "/edit_errors",
        "/compactions",
        "/trace/reported_pct",
        "/trace/p95_ms",
        "/trace/retries",
    ] {
        let get = |s: &Value| -> Option<f64> {
            if path.starts_with("/trace/") && s["trace"]["main"] == 0 {
                return None;
            }
            if matches!(path, "/requests" | "/input" | "/output")
                && (s["measured_turns"] == 0 || s["measured_turns"] != s["turns"])
            {
                return None;
            }
            if path == "/tools/edit" {
                return Some(s["tools"]["edit"].as_f64().unwrap_or(0.));
            }
            s.pointer(path)?.as_f64()
        };
        let (x, y) = (get(left), get(right));
        metrics[path] = json!({"baseline":x,"candidate":y,"delta":x.zip(y).map(|(x,y)|((y-x)*100.).round()/100.)});
    }
    Ok(
        json!({"metrics":metrics,"status":[left["status"],right["status"]],"reported_samples":[[left["trace"]["reported"],left["trace"]["main"]],[right["trace"]["reported"],right["trace"]["main"]]],"note":"仅比较记录值；任务、模型及覆盖率可能不同。缓存差为百分点，null 表示不可用。"}),
    )
}

pub fn findings(data: &Evidence) -> Vec<Value> {
    let mut out = vec![];
    for s in &data.sessions {
        let mut groups = BTreeMap::<&str, (usize, Vec<usize>)>::new();
        let mut record = |key, count, refs: Vec<usize>| {
            let g = groups.entry(key).or_default();
            g.0 += count;
            g.1.extend(refs.into_iter().take(10 - g.1.len()));
        };
        if s["torn"] == true {
            record("torn", 1, vec![])
        }
        for key in ["pending", "duplicate_ids"] {
            if let Some(n) = s[key].as_u64().filter(|n| *n > 0) {
                record(
                    key,
                    n as usize,
                    if key == "pending" {
                        serde_json::from_value(s["pending_refs"].clone()).unwrap_or_default()
                    } else {
                        vec![]
                    },
                )
            }
        }
        if let Some(n) = s["trace"]["invalid"].as_u64().filter(|n| *n > 0) {
            record("invalid_cache_trace", n as usize, vec![])
        }
        let mut last = BTreeMap::new();
        let a = s["range"][0].as_u64().unwrap() as usize - 1;
        let b = s["range"][1].as_u64().unwrap() as usize;
        for r in &data.rows[a..b] {
            let id = r["ref"].as_u64().unwrap() as usize;
            if r["type"] == "end" {
                last.clear();
            }
            if r["orphan"] == true {
                record("orphan", 1, vec![id])
            }
            if r["observed_tools"].is_number() {
                record("tool_count_mismatch", 1, vec![id])
            }
            if let Some(code) = r["symptom"]
                .as_str()
                .or_else(|| r["status"].as_str().filter(|s| *s != "completed"))
                .or_else(|| {
                    (r["error"] == true)
                        .then(|| r["tool"].as_str().unwrap_or("verification_failed"))
                })
            {
                record(code, 1, vec![id])
            }
            if let (Some(tool), Some(args)) = (r["tool"].as_str(), r["args_group"].as_u64())
                && tool != "other"
                && let Some((true, prev)) = last.insert((tool, args), (r["error"] == true, id))
                && prev < r["call_ref"].as_u64().unwrap_or_default() as usize
            {
                record("same_args_after_error", 1, vec![prev, id])
            }
        }
        for (code, (count, refs)) in groups {
            let (level, next) = advice(code);
            out.push(json!({"session":s["session"],"code":code,"count":count,"refs":refs,"level":level,"next":next}));
        }
    }
    out.sort_by_key(|v| match v["level"].as_str() {
        Some("check") => 0,
        Some("review") => 1,
        _ => 2,
    });
    out
}
