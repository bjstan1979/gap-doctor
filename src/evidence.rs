//! Only generated labels, ordinals, flags and numeric counters cross the provider boundary.
use super::*;
use crate::journal::{ChatMessage, RunStatus, SessionPayload};
use std::collections::{BTreeMap, HashMap};
fn label(tool: &str) -> &str {
    match tool {
        "read" | "edit" | "write" | "bash" | "bg_task" | "glob" | "grep" | "repo_map"
        | "web_fetch" | "web_search" | "history_ref" | "undo" | "subagent" | "tool_search"
        | "mcp_call" | "mcp_search" | "tool_register" | "script_call" | "skill" | "update_plan"
        | "schedule" => tool,
        _ => "other",
    }
}

#[derive(Default)]
struct Aliases<'a>(HashMap<&'a str, usize>);
impl<'a> Aliases<'a> {
    fn get(&mut self, key: &'a str) -> usize {
        let next = self.0.len() + 1;
        *self.0.entry(key).or_insert(next)
    }
}

#[derive(Default)]
pub(super) struct Evidence {
    pub sessions: Vec<Value>,
    pub analyses: Vec<Value>,
    pub sources: Vec<store::Source>,
    pub rows: Vec<Value>,
    pub groups: BTreeMap<String, Vec<usize>>,
    models: Vec<String>,
}

impl Evidence {
    pub fn add(&mut self, path: &Path) -> Result<()> {
        let started = std::time::Instant::now();
        let (entries, torn, digest) = journal::read(path)?;
        self.sources.push((store::key(path), digest));
        let parse_us = started.elapsed().as_micros();
        let sid = self.sessions.len() + 1;
        let mut calls = HashMap::new();
        let mut args = Aliases::default();
        let mut jobs = HashMap::<String, usize>::new();
        let mut sampled = std::collections::HashSet::new();
        let mut tracker = signals::Tracker::default();
        let mut chain = closure::Chain::default();
        let mut suites = test_runs::Suites::default();
        let mut failed = 0;
        let mut counts = BTreeMap::new();
        let mut status = None;
        let mut observed = 0u64;
        let mut model = 0;
        let mut turns = 0;
        let mut totals = [0u64; 5];
        let mut samples = [0usize; 5];
        let mut measured = 0;
        let mut trace = diagnosis::Trace::default();
        let mut collisions = 0usize;
        let mut missing = 0;
        let start = self.rows.len();
        for (n, e) in entries.iter().enumerate() {
            let mut row = match &e.payload {
                SessionPayload::Run {
                    status: s,
                    model: m,
                    provider,
                    telemetry,
                    ..
                } => {
                    status = Some(*s);
                    let name = format!("{provider:?}/{m}");
                    model = self
                        .models
                        .iter()
                        .position(|key| key == &name)
                        .unwrap_or_else(|| {
                            self.models.push(name);
                            self.models.len() - 1
                        })
                        + 1;
                    if *s == RunStatus::Running {
                        tracker = signals::Tracker::default();
                        chain.new_turn();
                        observed = 0;
                        continue;
                    }
                    turns += 1;
                    let mut row = json!({"type":"end","status":s,"model":model});
                    if let Some(v) = telemetry {
                        measured += 1;
                        trace.collect(v, self.rows.len() + 1);
                        for (i, k) in [
                            "total_requests",
                            "total_input_tokens",
                            "total_output_tokens",
                            "total_cached_tokens",
                            "parent_tool_calls",
                        ]
                        .iter()
                        .enumerate()
                        {
                            if let Some(num) = v[k].as_u64() {
                                samples[i] += 1;
                                totals[i] = totals[i].saturating_add(num);
                                row[k] = json!(num);
                            }
                        }
                        if let (Some(input), Some(hit)) = (
                            v["total_input_tokens"].as_u64(),
                            v["total_cached_tokens"].as_u64(),
                        ) && hit > input
                        {
                            row["symptom"] = json!("cache_exceeds_input");
                        }
                        if v["parent_tool_calls"]
                            .as_u64()
                            .is_some_and(|n| n != observed)
                        {
                            row["observed_tools"] = json!(observed);
                            self.groups
                                .entry("tool_count_mismatch".into())
                                .or_default()
                                .push(self.rows.len() + 1);
                        }
                        observed = 0;
                        row["wall_s"] = json!(v["wall_s"].as_f64());
                    }
                    row
                }
                SessionPayload::Message {
                    message:
                        ChatMessage::Assistant {
                            tool_calls,
                            content,
                            ..
                        },
                } => {
                    for c in tool_calls {
                        if calls
                            .insert(
                                c.id.as_str(),
                                (
                                    args.get(&c.arguments),
                                    c.arguments.len(),
                                    self.rows.len() + 1,
                                    c,
                                ),
                            )
                            .is_some()
                        {
                            collisions += 1;
                        }
                    }
                    json!({"type":"assistant","calls":tool_calls.len(),"bytes":content.len()})
                }
                SessionPayload::Message {
                    message:
                        ChatMessage::Tool {
                            tool_call_id,
                            tool_name,
                            process,
                            content,
                            is_error,
                            ..
                        },
                } => {
                    observed += 1;
                    let tool = label(tool_name);
                    *counts.entry(tool).or_insert(0usize) += 1;
                    let mut r =
                        json!({"type":"tool","tool":tool,"error":is_error,"bytes":content.len()});
                    if let Some(exit) = process.as_ref().and_then(|v| v["exit_code"].as_i64()) {
                        r["exit"] = json!(exit);
                    }
                    if let Some((group, size, origin, c)) = calls.remove(tool_call_id.as_str()) {
                        tracker.inspect(
                            c,
                            content,
                            self.rows.len() + 1,
                            &mut r,
                            &mut chain,
                            &mut suites,
                        );
                        r["call_ref"] = json!(origin);
                        r["args_group"] = json!(group);
                        r["args_bytes"] = json!(size);
                    } else {
                        missing += 1;
                        r["orphan"] = json!(true);
                    }
                    if *is_error {
                        failed += 1;
                    }
                    if tool == "bash"
                        && *is_error
                        && content.starts_with("Error: Cannot start shell:")
                    {
                        r["symptom"] = json!("shell_launch");
                    }
                    if *is_error && let Some(code) = diagnosis::classify(tool, content) {
                        r["symptom"] = json!(if code == "edit_applied_verify_unknown"
                            && r["exit"].as_i64().is_some_and(|v| v != 0)
                        {
                            "edit_applied_verify_nonzero"
                        } else {
                            code
                        });
                    }
                    if tool == "bg_task"
                        && content.len() <= 256 * 1024
                        && let Ok(v) = serde_json::from_str::<Value>(content)
                    {
                        let mut states = vec![];
                        for j in v
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or(std::slice::from_ref(&v))
                            .iter()
                            .take(32)
                        {
                            let Some(id) =
                                j["id"].as_str().filter(|id| Uuid::parse_str(id).is_ok())
                            else {
                                continue;
                            };
                            let next = jobs.len() + 1;
                            let job = *jobs.entry(id.to_owned()).or_insert(next);
                            let state = j["status"]
                                .as_str()
                                .filter(|s| {
                                    matches!(
                                        *s,
                                        "starting"
                                            | "running"
                                            | "draining"
                                            | "failed"
                                            | "completed"
                                            | "succeeded"
                                            | "exited"
                                            | "interrupted"
                                            | "cancelled"
                                            | "timed_out"
                                            | "unreadable"
                                    )
                                })
                                .unwrap_or("unknown");
                            let worker = j["worker_error"].is_string();
                            if worker {
                                r["symptom"] = json!("background_worker_error");
                            }
                            if signals::terminal(state)
                                && j["tail"].as_str().is_some_and(|s| !s.is_empty())
                                && sampled.insert(job)
                            {
                                signals::job_output(j, job, &mut suites, &mut r);
                            }
                            let check_group = j["command"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(|cmd| suites.command(cmd, j["cwd"].as_str().unwrap_or(".")));
                            states.push(json!({"job":job,"state":state,"check_group":check_group,"signal":j["signal"].as_i64(),"worker_error":worker,"conflicting_warning":worker && state=="draining" && j["warning"].as_str().is_some_and(|s|s.starts_with("This process ends with the current turn")),"exit":j["exit_code"].as_i64()}));
                        }
                        r["jobs"] = json!(states);
                    }
                    r
                }
                SessionPayload::Message {
                    message: ChatMessage::User { content },
                } => {
                    let Some(note) = signals::notice(content, &jobs) else {
                        continue;
                    };
                    note
                }
                SessionPayload::Compaction { .. } => json!({"type":"compaction"}),
                SessionPayload::AutoVerify { is_error, .. } => {
                    json!({"type":"verification","error":is_error})
                }
                _ => continue,
            };
            ensure!(
                self.rows.len() < 50_000,
                "audit too large; select fewer sessions"
            );
            let index = self.rows.len() + 1;
            chain.observe(&mut row, index);
            row["ref"] = json!(index);
            row["session"] = json!(sid);
            row["sequence"] = json!(n + 1);
            let key = row["symptom"]
                .as_str()
                .or_else(|| row["tool"].as_str().filter(|_| row["error"] == true))
                .or_else(|| row["status"].as_str().filter(|s| *s != "completed"));
            if let Some(k) = key {
                self.groups.entry(k.into()).or_default().push(index);
            }
            self.rows.push(row);
        }
        let rows = &self.rows[start..];
        let mut pending = calls.values().map(|v| v.2).collect::<Vec<_>>();
        pending.sort_unstable();
        pending.truncate(10);
        let mut session = json!({"session":sid,"model":model,"turns":turns,"measured_turns":measured,"status":status,"cache_complete":turns>0 && measured==turns && trace.complete(&totals),"torn":torn,"tools":counts,"errors":failed,"unpaired":missing+calls.len()+collisions,"pending":calls.len(),"pending_refs":pending,"duplicate_ids":collisions,"range":[start+1,self.rows.len()],"requests":totals[0],"input":totals[1],"output":totals[2],"cached":totals[3],"tool_calls":totals[4]});
        for (i, name) in ["requests", "input", "output", "cached", "tool_calls"]
            .iter()
            .enumerate()
        {
            if turns == 0 || samples[i] != turns {
                session[*name] = Value::Null;
                session["cache_complete"] = json!(false);
            }
        }
        session["trace"] = trace.report();
        session["observed_tools"] = json!(rows.iter().filter(|r| r["type"] == "tool").count());
        session["compactions"] = json!(rows.iter().filter(|r| r["type"] == "compaction").count());
        session["edit_errors"] = json!(
            rows.iter()
                .filter(|r| r["tool"] == "edit" && r["error"] == true)
                .count()
        );
        let mut analysis = analysis::analyze(&entries, rows, parse_us)?;
        let outcomes = outcomes::collect(rows, &entries, &analysis["steps"], &session);
        session["unfinished_jobs"] = outcomes["unfinished_jobs"].clone();
        session["outcomes"] = outcomes.clone();
        analysis["outcomes"] = outcomes;
        let metrics = delivery::summarize(rows, &entries, &session["status"]);
        analysis["delivery"] = metrics.clone();
        session["delivery"] = metrics;
        self.analyses.push(analysis);
        self.sessions.push(session);
        Ok(())
    }

    pub fn overview(&self) -> Value {
        let groups=self.groups.iter().map(|(k,v)|json!({"symptom":k,"observations":v.len(),"refs":v.iter().take(10).collect::<Vec<_>>() })).collect::<Vec<_>>();
        json!({"sessions":self.sessions,"events":self.rows.len(),"groups":groups})
    }
}

// Keep the first and last portions plus symptom references in a bounded packet.
impl Evidence {
    pub fn packet(&self) -> Value {
        self.packet_since(0)
    }
    pub fn packet_since(&self, skip: usize) -> Value {
        let mut refs = std::collections::BTreeSet::new();
        for list in self.groups.values() {
            refs.extend(list.iter().copied().filter(|i| *i > skip).take(12))
        }
        for s in &self.sessions {
            let a = s["range"][0].as_u64().unwrap() as usize;
            let b = s["range"][1].as_u64().unwrap() as usize;
            if a <= b {
                refs.insert(a);
                refs.insert(b);
            }
        }
        for s in &self.sessions {
            for id in s["pending_refs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
            {
                refs.insert(id as usize);
            }
        }
        for r in self
            .rows
            .iter()
            .skip(skip)
            .filter(|r| {
                r["jobs"].is_array() || r["signals"].is_object() || r["follow_up"].is_number()
            })
            .take(80)
        {
            refs.insert(r["ref"].as_u64().unwrap() as usize);
        }
        for r in self
            .rows
            .iter()
            .skip(skip)
            .filter(|r| r["signals"]["transition"].is_object())
            .take(48)
        {
            refs.insert(r["ref"].as_u64().unwrap() as usize);
        }
        refs.retain(|i| *i > skip);
        let mut left = 48_000;
        let mut rows = Vec::new();
        for id in refs
            .iter()
            .copied()
            .chain((skip + 1..=self.rows.len()).filter(|i| !refs.contains(i)))
        {
            let r = &self.rows[id - 1];
            let size = r.to_string().len();
            if size <= left {
                rows.push(r);
                left -= size
            }
            if left < 64 {
                break;
            }
        }
        rows.sort_by_key(|r| r["ref"].as_u64());
        json!({"overview":self.overview(),"omitted_rows":self.rows.len()-skip-rows.len(),"events":rows})
    }
}
