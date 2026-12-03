//! Opt-in check against the installed game's dedicated server, under the user's normal machine limits.
#![cfg(target_os = "linux")]

use std::fs;
use std::process::Command;

#[test]
#[ignore = "requires a local game, the user's recorded terms acceptance and a heavy slot"]
fn reset_checks_run_between_cases_and_stop_the_session_on_contamination() {
    let dir = tempfile::tempdir().unwrap();
    let reset = r#"
name = "baseline"
[[step]]
send = "server lua assert(not ResetTestDirty, 'dirty session'); ResetTestValue=0; return 'restored'"
expect = "restored"
[[step]]
send = "server lua return tostring(ResetTestValue)"
expect = "0"
"#;
    let change = r#"
name = "change"
[[step]]
send = "server lua assert(ResetTestValue==0); ResetTestValue=9; return 'changed from zero'"
expect = "changed from zero"
"#;
    let poison = r#"
name = "poison"
[[step]]
send = "server lua ResetTestDirty=true; return 'contaminated'"
expect = "contaminated"
"#;
    let unstarted = r#"
name = "unstarted"
[[step]]
send = "server lua error('UNREACHABLE_RESET_TEST_CASE')"
"#;
    for (name, contents) in [("reset", reset), ("change", change), ("poison", poison), ("unstarted", unstarted)] {
        fs::write(dir.path().join(format!("{name}.toml")), contents).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_stagehand"))
        .args(["scenario", "--clients", "0", "--wait-max", "7200", "--attempts", "1", "--evidence"])
        .arg(dir.path().join("ev"))
        .arg("--reset")
        .arg(dir.path().join("reset.toml"))
        .args(["change", "change", "poison", "unstarted", "change"].map(|name| dir.path().join(format!("{name}.toml"))))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("ev/report.json")).unwrap()).unwrap();
    let results: Vec<_> = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| {
            let name = r["name"].as_str().unwrap();
            (!name.contains(" / ") && name != "session").then(|| (name, r["status"].as_str().unwrap()))
        })
        .collect();
    assert_eq!(
        results,
        [
            ("baseline before case 1 (change)", "PASSED"),
            ("change", "PASSED"),
            ("baseline before case 2 (change)", "PASSED"),
            ("change", "PASSED"),
            ("baseline before case 3 (poison)", "PASSED"),
            ("poison", "PASSED"),
            ("baseline before case 4 (unstarted)", "FAILED"),
            ("unstarted", "NOT RUN"),
            ("change", "NOT RUN"),
        ]
    );
    let events = fs::read_to_string(dir.path().join("ev/events.jsonl")).unwrap();
    assert!(!events.contains("UNREACHABLE_RESET_TEST_CASE"));
}
