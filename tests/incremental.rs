#![cfg(unix)]
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};
#[test]
fn append_reuse_rewrite_and_failure() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    let path = root.join(".gap-harness/sessions/project/session.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mock = root.join("mock");
    let prompt = root.join("prompt");
    fs::write(&mock,"#!/bin/sh\ncat > \"$CAPTURE\"\nprintf '%s\\n' '{\"status\":\"completed\",\"text\":\"review body\"}'\n").unwrap();
    fs::set_permissions(&mock, fs::Permissions::from_mode(0o700)).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gap-doctor"))
            .env("GAP_HOME", root)
            .env("GAP_DOCTOR_HOME", root.join("data"))
            .env("GAP_HARNESS_BIN", &mock)
            .env("CAPTURE", &prompt)
            .args(args)
            .output()
            .unwrap()
    };
    let audit = || {
        let o = run(&["audit", "--review", "--incremental"]);
        assert!(o.status.success(), "{:?}", o);
        serde_json::from_slice::<Value>(&o.stdout).unwrap()
    };
    assert!(run(&["model", "codex/demo"]).status.success());
    let row = |i| {
        format!(
            "{}\n",
            json!({"type":"message","id":format!("e_{i}"),"message":{"role":"assistant","content":"private"}})
        )
    };
    fs::write(&path, row(1)).unwrap();
    let first = audit();
    assert_eq!(first["review"]["mode"], "full");
    fs::remove_file(&prompt).unwrap();
    assert_eq!(audit(), first);
    assert!(!prompt.exists());
    fs::write(&path, row(1) + &row(2)).unwrap();
    let next = audit();
    assert_eq!(next["review"]["base"], first["id"]);
    let s = fs::read_to_string(&prompt).unwrap();
    assert!(!s.contains("private"));
    let packet: Value = serde_json::from_str(s.lines().last().unwrap()).unwrap();
    assert_eq!(packet["previous_review"], "review body");
    assert_eq!(packet["events"].as_array().unwrap().len(), 1);
    assert_eq!(packet["events"][0]["ref"], 2);
    fs::write(&path, row(1) + &row(2) + "{").unwrap();
    assert!(
        !run(&["audit", "--review", "--incremental"])
            .status
            .success()
    );
    fs::write(&path, row(1) + &row(2) + &row(3)).unwrap();
    fs::rename(&mock, root.join("offline")).unwrap();
    assert!(
        !run(&["audit", "--review", "--incremental"])
            .status
            .success()
    );
    fs::rename(root.join("offline"), &mock).unwrap();
    assert_eq!(audit()["review"]["base"], next["id"]);
    fs::write(
        &path,
        row(1).replace("private", "changed") + &row(2) + &row(3) + &row(4),
    )
    .unwrap();
    assert_eq!(audit()["review"]["mode"], "full_fallback");
    assert!(!fs::read_to_string(&prompt).unwrap().contains("review body"));
    fs::write(&path, row(1)).unwrap();
    assert_eq!(audit()["review"]["mode"], "full_fallback");
    assert!(run(&["model", "codex/other"]).status.success());
    assert_eq!(audit()["review"]["mode"], "full_fallback");
}
