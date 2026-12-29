//! Local timeline metrics and explicitly supplied independent acceptance counts.
use super::*;
use std::collections::HashMap;

#[derive(Default)]
struct Intervals {
    samples: usize,
    total: i64,
    max: Option<(i64, u64, u64)>,
    missing: usize,
    buckets: [usize; 4],
}
impl Intervals {
    fn add(&mut self, a: &Value, b: &Value, entries: &[journal::Entry]) {
        let entry = |r: &Value| &entries[r["sequence"].as_u64().unwrap() as usize - 1];
        let time = |e: &journal::Entry| {
            chrono::DateTime::parse_from_rfc3339(e.timestamp.as_ref()?)
                .ok()
                .map(|t| t.timestamp_micros())
        };
        if let Some(ms) = time(entry(b))
            .zip(time(entry(a)))
            .and_then(|(b, a)| b.checked_sub(a))
            .filter(|v| *v >= 0)
        {
            self.buckets[match ms {
                0..100_000 => 0,
                100_000..1_000_000 => 1,
                1_000_000..10_000_000 => 2,
                _ => 3,
            }] += 1;
            self.samples += 1;
            self.total = self.total.saturating_add(ms);
            self.max = self.max.max(Some((
                ms,
                a["ref"].as_u64().unwrap(),
                b["ref"].as_u64().unwrap(),
            )));
        } else {
            self.missing += 1
        }
    }
    fn value(&self) -> Value {
        json!({"samples":self.samples,"missing":self.missing,"buckets_ms":self.buckets,"total_ms":(self.samples>0).then_some(self.total/1000),"longest":self.max.map(|(us,from,to)|json!({"ms":us/1000,"from":from,"to":to}))})
    }
}
#[derive(Default)]
struct Last {
    ok: bool,
    n: Option<(u64, u64)>,
}
pub fn summarize(rows: &[Value], entries: &[journal::Entry], status: &Value) -> Value {
    let mut tools = Intervals::default();
    let mut next = Intervals::default();
    let mut calls = HashMap::new();
    let mut prev = None;
    let mut prior = HashMap::<u64, Last>::new();
    let mut first = None;
    let mut after = 0;
    let mut cycles = 0;
    let mut filtered = 0;
    let mut largest = None;
    let mut passed_executions = 0u64;
    let mut last_ok = None;
    let mut after_last = 0;
    let mut summaries = 0;
    let mut truncated = false;
    let mut drops = vec![];
    let mut last = Value::Null;
    let mut bad = 0;
    let mut ok = 0;
    let mut conflicts = 0;
    let mut final_text = false;
    let mut attempt = 0;
    let mut idx = 0;
    for r in rows {
        let seq = r["sequence"].as_u64().unwrap() as usize;
        for e in &entries[idx..seq] {
            if matches!(
                e.payload,
                journal::SessionPayload::Run {
                    status: journal::RunStatus::Running,
                    ..
                }
            ) {
                attempt += 1;
                prev = None;
                calls.clear();
                final_text = false;
            }
        }
        idx = seq;
        let id = r["ref"].as_u64().unwrap();
        match r["type"].as_str() {
            Some("assistant") => {
                if let Some(p) = prev.take() {
                    next.add(p, r, entries)
                }
                if last_ok.is_some() {
                    after_last += 1;
                }
                if first.is_some() {
                    after += 1
                }
                final_text = r["calls"] == 0 && r["bytes"].as_u64().unwrap_or(0) > 0;
                if r["calls"] == 1 {
                    calls.insert(id, r);
                }
            }
            Some("end") => {
                prev = None;
                calls.clear();
            }
            Some("tool") => {
                if let Some(a) = r["call_ref"].as_u64().and_then(|i| calls.remove(&i)) {
                    tools.add(a, r, entries)
                }
                prev = Some(r);
            }
            _ => {}
        }
        if r["symptom"] == "verification_conflict" {
            conflicts += 1
        }
        truncated |= r["signals"]["runs_truncated"] == true;
        for run in r["signals"]["test_runs"].as_array().into_iter().flatten() {
            summaries += 1;
            if run["framework"] == "cargo" {
                passed_executions += run["passed"].as_u64().unwrap_or(0);
                if run["filtered"] == 0 {
                    largest = largest.max(run["total"].as_u64());
                } else if run["filtered"].as_u64().is_some_and(|n| n > 0) {
                    filtered += 1;
                }
            }
            let passed = run["outcome"] == "ok";
            let failed = run["outcome"] == "failed";
            if passed {
                last_ok = Some(id);
                after_last = 0;
                ok += 1;
                first.get_or_insert(id);
            }
            if failed {
                bad += 1;
            }
            if let Some(group) = run["command_group"].as_u64() {
                let old = prior.entry(group).or_default();
                if old.ok && failed {
                    cycles += 1
                }
                if passed || failed {
                    old.ok = passed
                }
                if let Some(n) = run["total"].as_u64() {
                    if let Some((from, m)) = old.n
                        && m > n
                        && drops.len() < 8
                    {
                        drops.push(json!({"from":from,"to":id,"before":m,"after":n}))
                    }
                    old.n = Some((id, n));
                }
            }
            last = json!({"ref":id,"framework":run["framework"],"outcome":run["outcome"],"total":run["total"],"attempt":attempt});
        }
    }
    if entries[idx..].iter().any(|e| {
        matches!(
            e.payload,
            journal::SessionPayload::Run {
                status: journal::RunStatus::Running,
                ..
            }
        )
    }) {
        final_text = false;
    }
    json!({"summaries":summaries,"truncated":truncated,"last_ok_ref":last_ok,"steps_after_last_ok":last_ok.map(|_|after_last),"cargo_passed_executions":passed_executions,"cargo_filtered_runs":filtered,"largest_unfiltered_cargo_total":largest,"runtime":status,"final_text_observed":final_text,"last_test_summary":last,"external":null,"ok_summaries":ok,"failed_summaries":bad,"conflicts":conflicts,"first_ok_ref":first,"assistant_steps_after_first_ok":first.map(|_|after),"ok_to_failed":cycles,"count_drop_examples":drops,"call_to_result":tools.value(),"result_to_next_assistant":next.value()})
}

pub fn accept(data: &mut Evidence, s: &str) -> Result<()> {
    let (p, n) = s
        .split_once('/')
        .context("--acceptance 需填写通过数/总数")?;
    let p = p.parse::<u32>()?;
    let n = n.parse::<u32>()?;
    ensure!(n > 0 && p <= n, "无效验收计数");
    let value = json!({"source":"user_supplied","passed":p,"total":n});
    data.analyses[0]["delivery"]["external"] = value.clone();
    data.sessions[0]["delivery"]["external"] = value;
    Ok(())
}
fn show(v: &Value) -> String {
    v.as_u64().map_or_else(|| "未知".into(), |n| n.to_string())
}
pub fn summary(d: &Value) -> String {
    if !d.is_object() {
        return String::new();
    }
    let mut s = format!(
        "运行 {} · 末轮收尾正文 {} · 外部验收 {}\n",
        d["runtime"].as_str().unwrap_or("未知"),
        if d["final_text_observed"] == true {
            "已观测"
        } else {
            "未观测"
        },
        if d["external"].is_object() {
            format!(
                "{}/{}（用户提供）",
                d["external"]["passed"], d["external"]["total"]
            )
        } else {
            "未提供".into()
        }
    );
    let t = &d["last_test_summary"];
    if t.is_object() {
        s += &format!(
            "末条测试摘要 ref {} · {} {} · 记录规模 {}（非独立验收）\n测试摘要 OK {} / 失败 {} · 验证冲突 {} · 首次 OK ref {} 后助手步数 {} · 同命令组转失败 {} 次\n",
            t["ref"],
            t["framework"].as_str().unwrap_or("?"),
            t["outcome"].as_str().unwrap_or("?"),
            show(&t["total"]),
            d["ok_summaries"],
            d["failed_summaries"],
            d["conflicts"],
            show(&d["first_ok_ref"]),
            show(&d["assistant_steps_after_first_ok"]),
            d["ok_to_failed"]
        );
        if d["last_ok_ref"].is_number() {
            s += &format!(
                "最后 OK ref {} 后助手步数 {}（按会话，不等于浪费）\n",
                d["last_ok_ref"], d["steps_after_last_ok"]
            );
        }
        if d["cargo_passed_executions"].as_u64().is_some_and(|n| n > 0) {
            s += &format!(
                "Cargo 累计通过 {} 次（未去重）· 过滤运行 {} 次 · 最大未过滤摘要规模 {}（含忽略）\n",
                d["cargo_passed_executions"],
                d["cargo_filtered_runs"],
                show(&d["largest_unfiltered_cargo_total"])
            );
        }
        if d["truncated"] == true {
            s += "单次结果超过 32 条摘要，统计不完整\n";
        }
        for v in d["count_drop_examples"].as_array().into_iter().flatten() {
            s += &format!(
                "ref {} → {} · 同命令组测试数下降 {} → {}，需核对范围\n",
                v["from"], v["to"], v["before"], v["after"]
            );
        }
    }
    for (key, label) in [
        ("call_to_result", "单调用→结果"),
        ("result_to_next_assistant", "末结果→下次助手事件"),
    ] {
        let v = &d[key];
        if let Some(ms) = v["total_ms"].as_u64() {
            let m = &v["longest"];
            s += &format!(
                "{label} · 时间戳估算 {ms} ms / {} 段 · 最长 {} ms (ref {}→{})\n",
                v["samples"], m["ms"], m["from"], m["to"]
            );
        }
    }
    s
}
