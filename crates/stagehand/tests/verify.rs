//! The verifier core against real processes: what passes, what fails, what the guard stopped, and the report.

#![cfg(unix)]

use stagehand::machine::{Config, Limits};
use stagehand::verify::{Report, Status, capture, judge};
use std::process::Command;
use std::time::Duration;

fn limits() -> Limits {
    let mut config = Config::default();
    // Memory is not what these checks are about: every threshold at 0, so the machine's own figure never stops them.
    config.memory.start_above_gib = 0.0;
    config.memory.stop_below_gib = 0.0;
    config.memory.kill_below_gib = 0.0;
    config.memory.poll_ms = 100;
    Limits::from_config(&config).unwrap()
}

fn sh(script: &str) -> Command {
    let mut c = Command::new("sh");
    c.args(["-c", script]);
    c
}

#[test]
fn a_check_passes_only_on_its_marker_with_no_fail_marker_and_status_zero() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("passes", "echo 'PASS all'", Status::Passed, ""),
        ("no marker", "echo done", Status::Failed, "no `PASS all` in its output"),
        ("fail marker", "echo 'PASS all'; echo 'FAIL one' >&2", Status::Failed, "fail marker: FAIL one"),
        ("bad status", "echo 'PASS all'; exit 4", Status::Failed, "exit status 4"),
    ];
    let mut report = Report::new();
    for (name, script, status, detail) in cases {
        let captured = capture(&sh(script), &limits(), None, &dir.path().join(format!("{name}.log"))).unwrap();
        let check = judge(name, &captured, "PASS all", &["FAIL"]);
        assert_eq!((check.status, check.detail.as_str()), (status, detail), "{name}");
        report.checks.push(check);
    }
    let captured =
        capture(&sh("sleep 30"), &limits(), Some(Duration::from_millis(500)), &dir.path().join("slow.log")).unwrap();
    let check = judge("slow", &captured, "PASS all", &["FAIL"]);
    assert_eq!(check.status, Status::Stopped);
    assert_eq!(check.detail, "deadline: still running after 0 s");
    assert!(check.seconds < 5.0);
    report.checks.push(check);

    assert!(!report.passed());
    report.write(dir.path()).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("report.json")).unwrap()).unwrap();
    let statuses: Vec<&str> =
        json["checks"].as_array().unwrap().iter().map(|c| c["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["PASSED", "FAILED", "FAILED", "FAILED", "STOPPED"]);
    let md = std::fs::read_to_string(dir.path().join("report.md")).unwrap();
    assert!(md.contains("1 passed, 3 failed, 0 not run, 1 stopped by the machine's guard."), "{md}");
    assert!(md.contains("| fail marker | FAILED |"), "{md}");
    assert!(!dir.path().join("report.tmp").exists() && !dir.path().join("report.json.tmp").exists());
}
