use serde_json::{Value, json};
use std::{fs, process::Command};
fn run(root: &std::path::Path, args: &[&str], ok: bool) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_gap-doctor"))
        .env("GAP_HOME", root)
        .env("GAP_DOCTOR_HOME", root.join("data"))
        .env("GAP_HARNESS_BIN", root.join("missing"))
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.success(), ok, "{:?}", output);
    String::from_utf8(output.stdout).unwrap()
}
fn fixture(rows: Vec<Value>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join(".gap-harness/sessions/work");
    fs::create_dir_all(&p).unwrap();
    let raw = rows
        .into_iter()
        .enumerate()
        .map(|(i, mut r)| {
            r["id"] = json!(format!("e_{}", i + 1));
            format!("{r}\n")
        })
        .collect::<String>();
    fs::write(p.join("t.jsonl"), raw).unwrap();
    dir
}
fn audit(rows: Vec<Value>) -> Value {
    let d = fixture(rows);
    let raw = run(d.path(), &["audit"], true);
    assert!(!raw.contains("SECRET"));
    let v: Value = serde_json::from_str(&raw).unwrap();
    v["analysis"][0].clone()
}
#[test]
fn test_evolution_and_external_acceptance() {
    let mut rows = vec![state("1", "running", 0)];
    for (i, text) in [
        "Ran 34 tests in 0.1s\nOK",
        "Ran 35 tests in 0.1s\nFAILED (failures=1, errors=2)",
        "Ran 34 tests in 0.1s\nOK",
    ]
    .iter()
    .enumerate()
    {
        let id = i.to_string();
        let mut c = call(&id);
        c["message"]["tool_calls"][0]["arguments"] = json!(
            json!({"command":"python3 -m unittest discover -s SECRET 2>&1 | tail -4"}).to_string()
        );
        c["timestamp"] = json!(format!("2026-01-01T00:00:0{}Z", i * 2 + 1));
        rows.push(c);
        let mut t = ok(&id, "bash");
        t["message"]["content"] = json!(text);
        t["timestamp"] = json!(format!("2026-01-01T00:00:0{}Z", i * 2 + 2));
        rows.push(t);
    }
    rows.push(state("1", "completed", 7));
    rows.push(state("2", "running", 30));
    let mut c = call("next");
    c["timestamp"] = json!("2026-01-01T00:00:31Z");
    rows.push(c);
    rows.push(state("2", "interrupted", 32));
    let d = fixture(rows);
    let raw = run(
        d.path(),
        &["audit", "--session", "t", "--acceptance", "16/16"],
        true,
    );
    assert!(!raw.contains("SECRET"));
    let r: Value = serde_json::from_str(&raw).unwrap();
    let v = &r["analysis"][0]["delivery"];
    assert_eq!(v["runtime"], "interrupted");
    assert_eq!(v["external"]["passed"], 16);
    assert_eq!(v["conflicts"], 1);
    assert_eq!(v["ok_to_failed"], 1);
    assert_eq!(v["count_drop_examples"][0]["after"], 34);
    assert_eq!(v["call_to_result"]["total_ms"], 3000);
    assert_eq!(v["result_to_next_assistant"]["total_ms"], 2000);
    assert_eq!(r["overview"]["sessions"][0]["errors"], 0);
    run(
        d.path(),
        &["audit", "--session", "t", "--acceptance", "17/16"],
        false,
    );
    let plain: Value = serde_json::from_str(&run(d.path(), &["audit"], true)).unwrap();
    assert!(plain["analysis"][0]["delivery"]["external"].is_null());
}
fn state(id: &str, s: &str, sec: u8) -> Value {
    json!({"timestamp":format!("2026-01-01T00:00:{sec:02}Z"),"type":"run","model":"SECRET","provider":"SECRET","status":s,"turn_id":id})
}
fn ok(id: &str, tool: &str) -> Value {
    json!({"type":"message","message":{"role":"tool","tool_call_id":id,"tool_name":tool,"content":"SECRET"}})
}
fn budget(n: u64, cap: u64) -> Value {
    json!({"type":"turn_budget","budget":{"requests":n,"max_requests":cap,"calls":n,"max_calls":0,"deadline":0,"final_only":n==3}})
}
#[test]
fn recovery_budget_and_effects() {
    let mut after = call("b");
    after["timestamp"] = json!("2026-01-01T00:00:09Z");
    let a = audit(vec![
        state("a", "running", 0),
        budget(3, 3),
        call("a"),
        ok("a", "edit"),
        state("a", "interrupted", 2),
        state("a", "running", 5),
        budget(1, 0),
        after,
        ok("b", "edit"),
        state("a", "completed", 10),
        state("b", "running", 11),
        budget(0, 0),
    ]);
    let r = &a["recoveries"][0];
    assert_eq!(r["same_turn"], true);
    assert_eq!(r["gap_ms"], 3000);
    assert_eq!(r["first_assistant_ms"], 4000);
    assert_eq!(a["budget_alerts"].as_array().unwrap().len(), 1);
    assert_eq!(
        a["budget_alerts"][0]["flags"],
        json!([
            "requests_decreased",
            "calls_decreased",
            "request_cap_relaxed",
            "final_only_reset"
        ])
    );
    assert_eq!(a["effect_alerts"][0]["code"], "same_args_across_recovery");
}
#[test]
fn new_turn_is_not_resume_and_unknown_is_not_failure() {
    let a = audit(vec![
        state("x", "running", 1),
        budget(2, 2),
        call("x"),
        error("x", "Interrupted: outcome unknown. SECRET"),
        state("x", "interrupted", 2),
        state("y", "running", 4),
        budget(0, 0),
        call("y"),
        ok("y", "edit"),
        budget(3, 2),
    ]);
    assert_eq!(a["recoveries"][0]["same_turn"], false);
    assert_eq!(a["effect_alerts"][0]["code"], "repeat_after_unknown");
    assert_eq!(
        a["budget_alerts"],
        json!([{"sequence":10,"flags":["requests_over_cap"]}])
    );
    assert_eq!(a["repeats"], json!([]));
}
#[test]
fn compaction_decisions_and_window() {
    let a = audit(vec![
        json!({"type":"message","message":{"role":"user","content":"SECRET"}}),
        call("a"),
        ok("a", "read"),
        json!({"type":"compaction","kept_from_index":2,"summary":"SECRET\n## Key Decisions\n- db=A\n- db=B\n- flag=true"}),
        call("b"),
        ok("b", "read"),
        json!({"type":"compaction","kept_from_index":6,"summary":"## Key Decisions\n- db=C"}),
    ]);
    let c = &a["compactions"][0];
    assert_eq!(c["unsafe_boundary"], true);
    assert_eq!(c["decision_conflicts"], 1);
    assert_eq!(c["last_evicted_request_verbatim"], true);
    assert_eq!(c["rereads"], json!([[2, 5]]));
    assert_eq!(a["compactions"][1]["missing_decisions"], 1);
    assert_eq!(a["compactions"][1]["changed_decisions"], 1);
}
#[test]
fn parallel_retry_charges_step_once() {
    let batch = |n| json!({"type":"message","message":{"role":"assistant","tool_calls":[{"id":format!("a{n}"),"arguments":"A"},{"id":format!("b{n}"),"arguments":"B"}]}});
    let span = json!({"actor":"root","success":true,"input":99,"output":8,"elapsed_ms":10});
    let mut end = state("a", "completed", 2);
    end["telemetry"] = json!({"cache_trace":[span,span]});
    let a = audit(vec![
        batch(1),
        error("a1", "SECRET"),
        error("b1", "SECRET"),
        batch(2),
        ok("a2", "edit"),
        ok("b2", "edit"),
        json!({"type":"auto_verify","is_error":false}),
        end,
    ]);
    assert_eq!(a["steps"][1]["results"], json!([5, 6]));
    assert_eq!(a["steps"][1]["verification"], json!([7]));
    assert_eq!(a["repeat_cost"]["input"], 99);
    assert_eq!(a["corrections"].as_array().unwrap().len(), 2);
}
#[test]
fn draft_and_unaligned_usage() {
    let mut retry = call("b");
    retry["message"]["tool_calls"][0] =
        json!({"id":"b","name":"edit","arguments":"{\"retry\":\"SECRET\"}"});
    let mut end = state("a", "completed", 2);
    end["telemetry"] = json!({"cache_trace":[{"actor":"root","success":true,"input":1}]});
    let a = audit(vec![
        call("a"),
        error("a", "[edit draft SECRET] Nothing written."),
        retry,
        ok("b", "edit"),
        end,
    ]);
    assert_eq!(a["corrections"][0]["link"], "draft_retry");
    assert!(a["repeat_cost"]["input"].is_null());
    assert_eq!(a["attributed"], 0);
}
#[test]
fn growth_and_long_history() {
    let a = audit(
        (0..5000)
            .map(|_| json!({"type":"message","message":{"role":"assistant","content":"SECRET"}}))
            .collect(),
    );
    let r = &a["resources"];
    assert_eq!(r["records"], 5000);
    assert_eq!(r["growth"].as_array().unwrap().len(), 50);
    assert_eq!(r["growth"][49]["bytes"], r["committed_bytes"]);
    assert!(r["growth"][0]["elapsed_ms"].is_null());
}
#[cfg(target_os = "linux")]
#[test]
fn monitor_live_process() {
    let d = fixture(vec![call("x")]);
    let pid = std::process::id().to_string();
    let out = run(
        d.path(),
        &[
            "monitor",
            "--pid",
            &pid,
            "--session",
            "t",
            "--samples",
            "2",
            "--interval-ms",
            "50",
        ],
        true,
    );
    let rows: Vec<Value> = out
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 3);
    assert!(rows[0]["rss_kib"].as_u64().unwrap() > 0);
    assert_eq!(rows[2]["journal_delta_bytes"], 0);
    run(
        d.path(),
        &["monitor", "--pid", &pid, "--session", "t", "--samples", "0"],
        false,
    );
}
#[test]
fn sqlite_only_and_legacy_import() {
    let d = fixture(vec![call("x")]);
    let path = d.path().join("data");
    let original = run(d.path(), &["audit"], true);
    assert!(!path.join("reports").exists());
    assert!(path.join("doctor.sqlite3").is_file());
    let mut v: Value = serde_json::from_str(&original).unwrap();
    let id = uuid::Uuid::now_v7().to_string();
    v["id"] = json!(id);
    v["review"] = json!({"model":"demo","diagnosis":"## 历史审核"});
    fs::create_dir(path.join("reports")).unwrap();
    let file = path.join("reports").join(format!("{id}.json"));
    fs::write(&file, v.to_string()).unwrap();
    for _ in 0..2 {
        assert_eq!(run(d.path(), &["reports"], true).lines().count(), 2);
    }
    fs::remove_file(file).unwrap();
    let saved: Value = serde_json::from_str(&run(d.path(), &["reports", &id], true)).unwrap();
    assert_eq!(v, saved);
    let output = run(d.path(), &["export", &id], true);
    let file = std::path::Path::new(output.trim());
    let md = fs::read_to_string(file).unwrap();
    assert!(md.contains("历史审核") && md.contains("脱敏证据索引") && !md.contains("SECRET"));
    let stripped = run(d.path(), &["export", &id, "--local-only"], true);
    assert!(
        !fs::read_to_string(stripped.trim())
            .unwrap()
            .contains("历史审核")
    );
    fs::write(file, "用户修改").unwrap();
    run(d.path(), &["export", &id], false);
    assert_eq!(fs::read_to_string(file).unwrap(), "用户修改");
    let db = rusqlite::Connection::open(path.join("doctor.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM sources WHERE report=?1", [id], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap(),
        1
    );
}
#[test]
fn replay_verification_conflict_and_draft_recheck() {
    let mut rows = vec![];
    for (id, args, text, failed) in [
        (
            "a",
            json!({"path":"SECRET","verify":"python SECRET 2>&1 | head -22"}),
            "Edits applied. Verification exit 0 (123 bytes)\nTraceback (most recent call last):\npexpect.exceptions.TIMEOUT: SECRET",
            false,
        ),
        (
            "b",
            json!({"path":"SECRET","verify":"python SECRET"}),
            "[edit draft SECRET] Nothing written.\nOverlapping edits at lines 1..2",
            true,
        ),
        (
            "c",
            json!({"retry":"SECRET"}),
            "Edits applied. Verification exit 0 (11 bytes)\n(no output)\nApplied 1 edit(s)\ntest result: FAILED.",
            false,
        ),
        (
            "d",
            json!({"path":"SECRET"}),
            "[edit draft x] Nothing written. unknown field `.newText`",
            true,
        ),
        (
            "e",
            json!({"retry":"x"}),
            "Invalid edit retry: No matching current edit draft.",
            true,
        ),
        (
            "f",
            json!({"path":"SECRET"}),
            "Edits applied. Verification exit 0 (123 bytes)\ntest result: ok. 14 passed; 0 failed;",
            false,
        ),
    ] {
        let mut c = call(id);
        c["message"]["tool_calls"][0]["arguments"] = json!(args.to_string());
        c["message"]["tool_calls"][0]["name"] = json!("edit");
        rows.push(c);
        let mut t = error(id, text);
        t["message"]["is_error"] = json!(failed);
        rows.push(t);
    }
    let d = fixture(rows);
    let raw = run(d.path(), &["audit"], true);
    assert!(!raw.contains("SECRET"));
    let report: Value = serde_json::from_str(&raw).unwrap();
    let r = &report["timeline"];
    assert_eq!(r[1]["symptom"], "verification_conflict");
    assert_eq!(r[3]["symptom"], "edit_overlap");
    assert_eq!(r[5]["signals"]["recheck_of"], 2);
    assert!(r[5]["symptom"].is_null());
    assert_eq!(r[7]["symptom"], "edit_dot_new_text");
    assert_eq!(r[9]["symptom"], "edit_invalid_draft");
    assert_eq!(r[11]["follow_up"], 8);
    assert_eq!(r[11]["signals"]["test_passes"], 14);
    assert_eq!(report["overview"]["sessions"][0]["errors"], 3);
}
#[test]
fn feedback_links_respect_boundaries() {
    let user = |s: &str| json!({"type":"message","message":{"role":"user","content":s}});
    let mut pass = ok("p", "bash");
    pass["message"]["content"] = json!("test result: ok. 1 passed; 0 failed");
    let mut fix = ok("f", "edit");
    fix["message"]["content"] =
        json!("Edits applied. Verification exit 0\ntest result: ok. 2 passed; 0 failed");
    let a = audit(vec![
        user("SECRET"),
        call("p"),
        pass,
        user("SECRET 看得眼睛不舒服"),
        call("f"),
        fix,
        state("1", "cancelled", 7),
        user("继续"),
        user("需求变了，改为 SECRET"),
        user("新任务 SECRET"),
        user("看不清"),
        user("继续"),
        call("other"),
        ok("other", "edit"),
    ]);
    let f = &a["outcomes"]["feedback"];
    assert_eq!(f[1]["category"], "readability");
    assert_eq!(f[1]["prior_test_ok_ref"], 2);
    assert_eq!(f[1]["relation"], "defect_rework_candidate");
    assert_eq!(f[1]["edit_ref"], 4);
    assert_eq!(f[1]["retest_ok_ref"], 4);
    assert_eq!(f[2]["relation"], "interruption_resume");
    assert_eq!(f[3]["relation"], "requirement_change");
    assert!(f[5]["prior_test_ok_ref"].is_null());
    assert!(f[5]["edit_ref"].is_null());
    assert_ne!(f[6]["relation"], "interruption_resume");
}
#[test]
fn recovery_and_feedback_are_redacted() {
    let user = |s: &str| json!({"type":"message","message":{"role":"user","content":s}});
    let mut rows = vec![user("SECRET"), user("SECRET 看得眼睛不舒服")];
    for i in 1..=2 {
        let id = i.to_string();
        let mut t = ok(&id, "bg_task");
        t["message"]["content"]=json!(json!({"id":format!("12345678-1234-1234-1234-123456789ab{i}"),"command":"cargo test SECRET -q","status":"failed","exit_code":101,"tail":format!("test result: FAILED. 83 passed; {} failed; 0 ignored",3-i)}).to_string());
        rows.extend([call(&id), t]);
    }
    let mut c = call("pass");
    c["message"]["tool_calls"][0]["arguments"]=json!(json!({"command":"cargo test SECRET && GAP_TEST_EXE=target/release/gap-harness python session_tui.py"}).to_string());
    let mut t = ok("pass", "bash");
    t["message"]["content"] = json!("test result: ok. 86 passed; 0 failed; 0 ignored\nPASS SECRET");
    rows.extend([c, t, user("继续"), call("pending")]);
    let a = audit(rows);
    let o = &a["outcomes"];
    assert_eq!(o["pending"], 1);
    assert_eq!(o["unfinished_jobs"], 0);
    assert_eq!(o["release_tui"][0]["pass_markers"], 1);
    assert_eq!(o["feedback"][1]["kind"], "defect");
    assert_eq!(o["feedback"][2]["kind"], "continue");
    assert_eq!(o["recovered"], 1);
    let chain = &o["chains"][0];
    assert_eq!(chain["steps"], 2);
    assert!(chain["tokens"].is_null());
    assert_eq!(chain["events"][0]["failed"], 2);
    assert_eq!(chain["events"][1]["failed"], 1);
    assert_eq!(chain["events"][2]["basis"], "same_suite");
}
#[test]
fn process_notice_and_edit_recovery_cost() {
    let uuid = "12345678-1234-1234-1234-123456789abc";
    let mut rows = vec![
        state("1", "running", 0),
        call("a"),
        json!({"type":"message","message":{"role":"tool","tool_name":"bg_task","tool_call_id":"a","content":json!({"id":uuid,"status":"running"}).to_string()}}),
        json!({"type":"message","message":{"role":"user","content":format!("[Background task update] Session events, not a new user request. Tail output included below (use bg_task status only if full output is needed).\n{uuid} cancelled signal=15 [process {{\"signal\":15}}] · SECRET")}}),
    ];
    for (id, code, header) in [("b", 1, "unknown"), ("c", 0, "exit 0")] {
        let mut c = call(id);
        c["message"]["tool_calls"][0]["arguments"] = json!(json!({"verify":"SECRET"}).to_string());
        let mut t = error(
            id,
            &format!("Edits applied. Verification {header} (0 bytes)\n"),
        );
        t["message"]["process"] = json!({"exit_code":code});
        t["message"]["is_error"] = json!(code != 0);
        rows.extend([c, t]);
    }
    let mut end = state("1", "completed", 8);
    end["telemetry"] = json!({"parent_requests":3,"cache_trace":vec![json!({"actor":"root","success":true,"input":10,"output":4});3]});
    rows.push(end);
    let a = audit(rows);
    let o = &a["outcomes"];
    assert_eq!(o["unfinished_jobs"], 0);
    assert_eq!(o["feedback_count"], 0);
    assert_eq!(o["chains"][0]["tokens"], 14);
    assert_eq!(o["chains"][0]["events"][1]["basis"], "same_command");
}
#[test]
fn replay_background_notices() {
    let uuid = "12345678-1234-1234-1234-123456789abc";
    let note = |id: &str| json!({"type":"message","message":{"role":"user","content":format!("[Background task update] Session events, not a new user request. Tail output included below (use bg_task status only if full output is needed).\n{id} completed exit=0 · SECRET\n  | {id} failed exit=1 · SECRET")}});
    let d = fixture(vec![
        call("a"),
        json!({"type":"message","message":{"role":"tool","tool_name":"bg_task","tool_call_id":"a","content":json!({"id":uuid,"status":"running"}).to_string()}}),
        note("unknown"),
        note(uuid),
        call("b"),
    ]);
    let raw = run(d.path(), &["audit"], true);
    assert!(!raw.contains(uuid) && !raw.contains("SECRET"));
    let report: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        report["timeline"][2]["jobs"],
        json!([{"job":1,"state":"completed","exit":0,"start_ref":2,"write_signals_before_observation":0}])
    );
    assert_eq!(report["overview"]["sessions"][0]["observed_tools"], 1);
    assert_ne!(report["analysis"][0]["steps"][1]["user_sequence"], 4);
}
fn call(id: &str) -> Value {
    json!({"type":"message","message":{"role":"assistant","tool_calls":[{"id":id,"arguments":"SECRET"}]}})
}
fn error(id: &str, text: &str) -> Value {
    json!({"type":"message","message":{"role":"tool","tool_call_id":id,"tool_name":"edit","content":text,"is_error":true}})
}
#[test]
fn edit_outcomes_and_pairs() {
    let d = fixture(vec![
        call("a"),
        error("a", "Edits applied. Verification failed SECRET"),
        call("b"),
        error(
            "b",
            "[edit draft SECRET] Nothing written. Unread or truncated lines",
        ),
        call("c"),
        error(
            "c",
            "Interrupted: outcome unknown. Inspect state before any retry.",
        ),
        call("d"),
    ]);
    let out = run(d.path(), &["audit"], true);
    assert!(!out.contains("SECRET"));
    let v: Value = serde_json::from_str(&out).unwrap();
    for code in [
        "edit_applied_verify_failed",
        "edit_unread",
        "same_args_after_error",
        "outcome_unknown",
        "pending",
    ] {
        assert!(out.contains(code), "{code}");
    }
    assert_eq!(v["overview"]["sessions"][0]["pending_refs"], json!([7]));
    let id = v["id"].as_str().unwrap();
    let event = run(d.path(), &["reports", id, "--event", "4"], true);
    let event: Value = serde_json::from_str(&event).unwrap();
    assert_eq!(event["event"]["call_ref"], 3);
    run(d.path(), &["reports", id, "--event", "0"], false);
    assert!(run(d.path(), &["audit", "--summary"], true).contains("编辑已生效"));
}
#[test]
fn trace_coverage_and_delta() {
    let d = fixture(vec![
        json!({"type":"run","model":"SECRET","provider":"SECRET","status":"completed","telemetry":{"total_requests":4,"cache_trace":[
 {"actor":"root","input":100,"cached":0,"elapsed_ms":3},{"actor":"root","input":300,"cached":200,"elapsed_ms":80,"retries":2,"previous_messages":1,"common_messages":1,"changes":[]},{"actor":"root","input":400,"cached":null},{"actor":"root","input":5,"cached":6},{"actor":"root","changes":["summary"],"input":100,"cached":100},{"actor":"SECRET","input":100,"cached":100}]}}),
    ]);
    let out = run(d.path(), &["audit"], true);
    assert!(!out.contains("SECRET"));
    let v: Value = serde_json::from_str(&out).unwrap();
    let s = &v["overview"]["sessions"][0];
    assert!(s["input"].is_null());
    assert_eq!(s["cache_complete"], false);
    let t = &s["trace"];
    assert_eq!(t["main"], 4);
    assert_eq!(t["reported"], 2);
    assert_eq!(t["reported_pct"], 50.);
    assert_eq!(t["invalid"], 1);
    assert_eq!(t["p95_ms"], 80);
    assert_eq!(t["stable_prefix"], 1);
    assert_eq!(t["retries"], 2);
    let id = v["id"].as_str().unwrap();
    let cmp: Value = serde_json::from_str(&run(d.path(), &["compare", id, id], true)).unwrap();
    assert_eq!(cmp["metrics"]["/requests"]["delta"], 0.);
    assert!(cmp["metrics"]["/input"]["delta"].is_null());
}
#[test]
fn reject_corruption_but_allow_incomplete_tail() {
    let d = fixture(vec![]);
    let p = d.path().join(".gap-harness/sessions/work/t.jsonl");
    fs::write(&p, "{bad").unwrap();
    run(d.path(), &["audit"], false);
    fs::write(&p, "{\"id\":").unwrap();
    assert!(run(d.path(), &["audit"], true).contains("\"torn\":true"));
}
#[test]
fn private_read_only_replay_and_consistency() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = root.join(".gap-harness/sessions/v2-work");
    fs::create_dir_all(&work).unwrap();
    let path = work.join("case.jsonl");
    let rows = [
        json!({"id":"e_1","type":"message","message":{"role":"user","content":"secret"}}),
        json!({"id":"e_2","type":"message","message":{"role":"assistant","content":"secret","tool_calls":[{"id":"secret","name":"read","arguments":"secret"}]}}),
        json!({"id":"e_3","type":"message","message":{"role":"tool","tool_call_id":"secret","tool_name":"read","content":"secret"}}),
        json!({"id":"e_4","type":"run","status":"completed","model":"secret","provider":"secret","telemetry":{"parent_tool_calls":4,"total_input_tokens":70,"total_cached_tokens":90}}),
        json!({"id":"e_5","_batch":{"first":5,"count":2,"index":0},"type":"message","message":{"role":"assistant","content":"secret"}}),
    ];
    let raw = rows.iter().map(|v| format!("{v}\n")).collect::<String>();
    fs::write(&path, &raw).unwrap();
    let out = run(root, &["audit", "--session", "case"], true);
    assert!(!out.contains("secret"));
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["timeline"].as_array().unwrap().len(), 3);
    assert_eq!(v["overview"]["sessions"][0]["torn"], true);
    for key in ["cache_exceeds_input", "tool_count_mismatch"] {
        assert!(out.contains(key))
    }
    let id = v["id"].as_str().unwrap();
    assert_eq!(out, run(root, &["reports", id], true));
    run(root, &["model", "codex/example"], true);
    assert_eq!(run(root, &["model"], true).trim(), "codex/example");
    run(root, &["audit", "--review"], false);
    assert_eq!(run(root, &["reports"], true).lines().count(), 2);
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    assert!(!root.join(".gap-harness/doctor.json").exists());
    run(root, &["audit", "--session", "../case"], false);
    fs::write(work.join("other.jsonl"), &raw).unwrap();
    let both = run(root, &["audit", "--last", "2"], true);
    let both: Value = serde_json::from_str(&both).unwrap();
    assert_eq!(both["overview"]["groups"][0]["observations"], 2);
    fs::write(
        &path,
        format!("{raw}{{\"id\":\"e_6\",\"type\":\"compaction\"}}\n"),
    )
    .unwrap();
    run(root, &["audit", "--session", "case"], false);
}

#[test]
fn agent_friction_workarounds_plugin_and_tool_face() {
    let call_tool = |id: &str, name: &str, args: Value| {
        json!({
            "type": "message",
            "message": {
                "role": "assistant",
                "tool_calls": [{"id": id, "name": name, "arguments": args.to_string()}]
            }
        })
    };
    let tool_res = |id: &str, name: &str, content: &str, is_error: bool| {
        json!({
            "type": "message",
            "message": {
                "role": "tool",
                "tool_call_id": id,
                "tool_name": name,
                "content": content,
                "is_error": is_error
            }
        })
    };
    let rows = vec![
        state("t1", "running", 0),
        // 1) tool_search loads built-in deferred tool + custom plugin tool (early in run)
        call_tool("ts1", "tool_search", json!({"query": "SECRET"})),
        tool_res(
            "ts1",
            "tool_search",
            "- `glob` (loaded): Find files | params: pattern\n- `SECRET_custom_plugin` (loaded): Custom | params: x",
            false,
        ),
        // 2) tool_search miss
        call_tool("ts2", "tool_search", json!({"query": "SECRET_missing"})),
        tool_res(
            "ts2",
            "tool_search",
            "No matching tools found. Available deferred tools: glob, web_search",
            false,
        ),
        // 3) grep regex error -> bash rg workaround (grep_to_bash)
        call_tool("g1", "grep", json!({"pattern": "(?!SECRET)"})),
        tool_res(
            "g1",
            "grep",
            "Error: Invalid grep regex: (?!SECRET): look-around not supported",
            true,
        ),
        call_tool("b1", "bash", json!({"command": "rg -P '(?!SECRET)' src/"})),
        tool_res("b1", "bash", "src/SECRET.rs:1: hit", false),
        // 4) grep literal_fallback + miss + hints + undecided + skipped -> grep retry (grep_retry_pattern)
        call_tool("g2", "grep", json!({"pattern": "SECRET["})),
        tool_res(
            "g2",
            "grep",
            "No matches for 'SECRET[' in 10 searched file(s).\nhint: case-insensitive there are 2 match(es) in 1 file(s), e.g. src/SECRET.rs:1: hit\n… (not a valid regex (unclosed), so it was searched as literal text; 1 line(s) undecided at the regex step limit, simplify the pattern to check them; files not searched: 2 binary (NUL))",
            false,
        ),
        call_tool("g3", "grep", json!({"pattern": "SECRET_fixed"})),
        tool_res("g3", "grep", "src/SECRET.rs:1: hit", false),
        // 5) edit error on SECRET/a.rs -> write on SECRET/a.rs (edit_to_write)
        call_tool("e1", "edit", json!({"path": "SECRET/a.rs"})),
        tool_res(
            "e1",
            "edit",
            "[edit draft d1] Nothing written. Unread or truncated line",
            true,
        ),
        call_tool(
            "w1",
            "write",
            json!({"path": "SECRET/a.rs", "content": "SECRET"}),
        ),
        tool_res("w1", "write", "Wrote SECRET/a.rs", false),
        // 6) read not found -> bash cat workaround (read_to_bash)
        call_tool("r1", "read", json!({"path": "SECRET/missing.rs"})),
        tool_res(
            "r1",
            "read",
            "Error: Cannot read SECRET/missing.rs: No such file or directory (os error 2)",
            true,
        ),
        call_tool("b2", "bash", json!({"command": "cat SECRET/other.rs"})),
        tool_res("b2", "bash", "SECRET", false),
        // 7) plugin_blocked
        call_tool("b3", "bash", json!({"command": "rm -rf SECRET"})),
        tool_res("b3", "bash", "Error: Blocked by plugin SECRET_guard", true),
        // 8) piped build/test should NOT be counted as bash_read_bypass or bash_search_bypass
        call_tool(
            "b4",
            "bash",
            json!({"command": "cargo test SECRET 2>&1 | tail -20 | grep ok"}),
        ),
        tool_res("b4", "bash", "test result: ok. 1 passed; 0 failed", false),
        // 9) direct bash bypasses (head-of-pipeline search, read, glob)
        call_tool(
            "b5",
            "bash",
            json!({"command": "RUST_LOG=info rg SECRET src/ && find SECRET -name '*.rs'"}),
        ),
        tool_res("b5", "bash", "src/SECRET.rs", false),
        call_tool(
            "b6",
            "bash",
            json!({"command": "sed -n '1,20p' SECRET/file.rs"}),
        ),
        tool_res("b6", "bash", "SECRET", false),
        // 10) budget_blocked, edit_mixed_mode, web_fetch_failed, web_search_failed
        call_tool("g4", "grep", json!({"pattern": "SECRET"})),
        tool_res(
            "g4",
            "grep",
            "Blocked: turn resource limit reached; not executed",
            true,
        ),
        call_tool("e2", "edit", json!({"path": "SECRET/a.rs"})),
        tool_res(
            "e2",
            "edit",
            "Error: SECRET/a.rs: Use line edits or oldText separately",
            true,
        ),
        call_tool("wf1", "web_fetch", json!({"url": "https://SECRET.invalid"})),
        tool_res("wf1", "web_fetch", "Error: request timed out", true),
        call_tool("ws1", "web_search", json!({"query": "SECRET"})),
        tool_res("ws1", "web_search", "Error: upstream 503", true),
        state("t1", "completed", 15),
    ];
    let d = fixture(rows);
    let raw = run(d.path(), &["audit"], true);
    assert!(!raw.contains("SECRET"), "raw leaked SECRET: {raw}");
    let report: Value = serde_json::from_str(&raw).unwrap();
    let fr = &report["analysis"][0]["friction"];
    assert_eq!(fr["workarounds_total"], 4);
    assert_eq!(fr["workarounds"]["grep_to_bash"], 1);
    assert_eq!(fr["workarounds"]["grep_retry_pattern"], 1);
    assert_eq!(fr["workarounds"]["edit_to_write"], 1);
    assert_eq!(fr["workarounds"]["read_to_bash"], 1);
    assert_eq!(fr["bash_bypasses_total"], 3);
    assert_eq!(fr["bash_bypasses"]["bash_search_bypass"], 1);
    assert_eq!(fr["bash_bypasses"]["bash_glob_bypass"], 1);
    assert_eq!(fr["bash_bypasses"]["bash_read_bypass"], 1);
    assert_eq!(fr["grep_signals"]["grep_miss"], 1);
    assert_eq!(fr["grep_signals"]["grep_literal_fallback"], 1);
    assert_eq!(fr["grep_signals"]["grep_has_variants"], 1);
    assert_eq!(fr["grep_signals"]["grep_budget_undecided"], 1);
    assert_eq!(fr["grep_signals"]["grep_skipped"], 1);
    assert_eq!(fr["plugin_blocks"], 1);
    assert_eq!(fr["budget_blocks"], 1);
    assert_eq!(fr["tool_face"]["searches"], 2);
    assert_eq!(fr["tool_face"]["misses"], 1);
    assert_eq!(fr["tool_face"]["loaded"]["glob"], 1);
    assert_eq!(fr["tool_face"]["loaded"]["plugin_tool"], 1);
    assert_eq!(fr["tool_face"]["early_loaded"]["glob"], 1);
    for code in [
        "grep_regex_error",
        "read_not_found",
        "plugin_blocked",
        "budget_blocked",
        "edit_mixed_mode",
        "web_fetch_failed",
        "web_search_failed",
    ] {
        assert!(raw.contains(code), "missing symptom {code}");
    }
    let summary = run(d.path(), &["audit", "--summary"], true);
    assert!(!summary.contains("SECRET"), "summary leaked SECRET");
    assert!(summary.contains("Agent 摩擦与绕路"));
    assert!(summary.contains("grep_to_bash=1"));
    assert!(summary.contains("edit_to_write=1"));
    assert!(summary.contains("bash_search_bypass=1"));
}

#[test]
fn request_spans_fallback_populates_trace_and_step_usage() {
    let rows = vec![
        json!({"schema":1,"type":"meta","session_id":"spans","cwd":"/w","model":"m","created_at":"2027-01-01T00:00:00Z"}),
        json!({"type":"message","timestamp":"2027-01-01T00:00:00Z","message":{"role":"user","content":"go"}}),
        json!({"type":"message","timestamp":"2027-01-01T00:00:01Z","message":{"role":"assistant","content":"","tool_calls":[{"id":"r1","name":"read","arguments":"{\"path\":\"a.rs\"}"}]}}),
        json!({"type":"message","timestamp":"2027-01-01T00:00:02Z","message":{"role":"tool","tool_call_id":"r1","tool_name":"read","content":"1: ok","is_error":false}}),
        json!({"type":"message","timestamp":"2027-01-01T00:00:05Z","message":{"role":"assistant","content":"done"}}),
        json!({
            "type":"run",
            "model":"m",
            "provider":"p",
            "status":"completed",
            "timestamp":"2027-01-01T00:00:06Z",
            "telemetry":{
                "parent_requests":2,
                "parent_input_tokens":3000,
                "parent_output_tokens":300,
                "parent_cached_tokens":2400,
                "request_spans":[
                    {"actor":"root","is_subagent":false,"succeeded":true,"duration_ms":1200,"input_tokens":1000,"cached_tokens":800,"output_tokens":100,"retries":0},
                    {"actor":"worker-1","is_subagent":true,"succeeded":true,"duration_ms":9000,"input_tokens":5000,"cached_tokens":0,"output_tokens":500,"retries":2},
                    {"actor":"root","is_subagent":false,"succeeded":true,"duration_ms":2400,"input_tokens":2000,"cached_tokens":1600,"output_tokens":200,"retries":1}
                ]
            }
        }),
        state("t1", "completed", 1),
    ];
    let d = fixture(rows);
    let raw = run(d.path(), &["audit"], true);
    let report: Value = serde_json::from_str(&raw).unwrap();
    let trace = &report["overview"]["sessions"][0]["trace"];
    assert_eq!(trace["main"], 2);
    assert_eq!(trace["reported"], 2);
    assert_eq!(trace["reported_input"], 3000);
    assert_eq!(trace["cached"], 2400);
    assert_eq!(trace["retries"], 1);
    assert_eq!(trace["p95_ms"], 2400);
    let steps = report["analysis"][0]["steps"].as_array().unwrap();
    assert_eq!(steps[0]["usage"]["elapsed_ms"], 1200);
    assert_eq!(steps[1]["usage"]["elapsed_ms"], 2400);
    assert_eq!(steps[1]["usage"]["retries"], 1);
}
