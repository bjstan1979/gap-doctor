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
