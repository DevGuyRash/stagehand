//! Coordinator tests using a process stand-in, not evidence of any Zomboid world/reset behavior.

use super::{Lab, fake_game, finish, report_of, text};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const SERVER: &str = r#"#!/bin/sh
set -efu
cache=
for arg in "$@"; do
    case "$arg" in -cachedir=*) cache=${arg#-cachedir=} ;; esac
done
test -n "$cache"
round=${cache%/server-cache}
# The next fake process refuses to start while the exact previous process still exists.
case "${round##*/}" in
    round-02)
        prior="${round%/round-02}/round-01/server-cache"
        test -f "$prior/quit-complete"
        IFS=' ' read -r previous_pid previous_start < "$prior/dirty"
        if [ -r "/proc/$previous_pid/stat" ] && IFS= read -r previous_stat < "/proc/$previous_pid/stat"; then
            set -- ${previous_stat##*) }
            test "${20}" != "$previous_start"
        fi
        ;;
esac
test ! -e "$cache/dirty"
IFS= read -r own_stat < "/proc/$$/stat"
set -- ${own_stat##*) }
printf '%s %s\n' "$$" "${20}" > "$cache/dirty"
printf 'SERVER STARTED\n' > "$cache/server-console.txt"
while IFS= read -r line; do
    if [ "$line" = quit ]; then
        printf 'quit\n' > "$cache/normal-quit"
        # Make teardown time distinguishable from the zero-second scenario itself.
        sleep 0.30
        printf 'done\n' > "$cache/quit-complete"
        exit 0
    fi
done
"#;

fn engine(lab: &Lab) -> PathBuf {
    let game = fake_game(&lab.path("game"));
    let java = game.join("jre64/bin/java");
    fs::write(&java, SERVER).unwrap();
    fs::set_permissions(java, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(lab.path("home/Zomboid")).unwrap();
    // Synthetic metadata for the stand-in. No installed game, real terms, display, or live server is used.
    fs::write(lab.path("home/Zomboid/options.ini"), "termsOfServiceVersion=1\n").unwrap();
    game
}

fn run(lab: &Lab, game: &Path, count: &str, evidence: &str, scenario: &str) -> std::process::Output {
    let owner = lab
        .cmd()
        .env("HOME", lab.path("home"))
        .args(["scenario", "--clients", "0", "--no-wait", "--attempts", "1", "--game"])
        .arg(game)
        .args(["--fresh-rounds", count, "--evidence", evidence, scenario])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    finish(owner, Duration::from_secs(20)).0
}

fn metric(lab: &Lab, root: &str) -> Value {
    serde_json::from_slice(&fs::read(lab.path(&format!("{root}/rounds.json"))).unwrap()).unwrap()
}

#[test]
fn fresh_rounds_get_new_owned_processes_and_evidence_after_prior_teardown() {
    let lab = Lab::quick(24.0);
    let game = engine(&lab);
    fs::write(lab.path("world.toml"), "name='separate world'\n[[step]]\nwait_s=0").unwrap();
    let out = run(&lab, &game, "2", "ev", "world.toml");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let mut cache_pids = Vec::new();
    for name in ["round-01", "round-02"] {
        let round = lab.path(&format!("ev/{name}"));
        assert!(round.join("server-cache/normal-quit").is_file());
        assert!(round.join("server-cache/quit-complete").is_file());
        cache_pids.push(fs::read_to_string(round.join("server-cache/dirty")).unwrap());
        let events = fs::read_to_string(round.join("events.jsonl")).unwrap();
        let kinds: Vec<_> = events
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap()["kind"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds.first().map(String::as_str), Some("session-start"));
        assert_eq!(kinds.last().map(String::as_str), Some("session-end"));
        assert_eq!(report_of(&lab, &format!("ev/{name}"))["checks"][1]["status"], "PASSED");
    }
    assert_ne!(cache_pids[0], cache_pids[1]);
    let summary = metric(&lab, "ev");
    assert_eq!(summary["mode"], "fresh-session");
    assert!(summary.get("staged_mods_sha256").is_none());
    assert!(summary.get("staged_mod_inputs_changed").is_none());
    assert_eq!(summary["require_lockstep"], false);
    assert_eq!(summary["requested_rounds"], 2);
    assert_eq!(summary["attempted_rounds"], 2);
    assert_eq!(summary["measured_rounds"], 2);
    assert_eq!(summary["passed_rounds"], 2);
    assert_eq!(summary["throughput_available"], true);
    let seconds = summary["wall_seconds"].as_f64().unwrap();
    let rate = summary["passed_rounds_per_hour"].as_f64().unwrap();
    // Both stand-ins deliberately take 0.30 s to finish after receiving the normal quit.
    assert!(seconds >= 0.55 && (rate * seconds - 7200.0).abs() < 0.01, "{summary}");
}

#[test]
fn fresh_rounds_do_not_count_a_failed_or_unrun_case() {
    let lab = Lab::quick(24.0);
    let game = engine(&lab);
    fs::write(lab.path("world.toml"), "name='no such event'\n[[step]]\nevent={kind='never-occurs'}\ntimeout_s=0")
        .unwrap();
    let out = run(&lab, &game, "3", "ev", "world.toml");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(lab.path("ev/round-01/server-cache/normal-quit").is_file());
    assert!(!lab.path("ev/round-02").exists());
    assert!(!lab.path("ev/round-03").exists());
    let checks = report_of(&lab, "ev")["checks"].clone();
    assert_eq!(checks[0]["status"], "FAILED");
    assert_eq!(checks[1]["status"], "NOT RUN");
    assert_eq!(checks[2]["status"], "NOT RUN");
    let summary = metric(&lab, "ev");
    assert_eq!(summary["requested_rounds"], 3);
    assert_eq!(summary["attempted_rounds"], 1);
    assert_eq!(summary["measured_rounds"], 1);
    assert_eq!(summary["passed_rounds"], 0);
    assert_eq!(summary["throughput_available"], true);
    assert_eq!(summary["passed_rounds_per_hour"], 0.0);
}

#[test]
fn fresh_rounds_keep_the_raw_console_but_do_not_count_a_dropped_protocol_line() {
    let lab = Lab::quick(24.0);
    let game = engine(&lab);
    let marker = "        printf 'quit\\n' > \"$cache/normal-quit\"";
    let append = r#"
        # One oversized physical line in the test's owned raw console, followed by another complete row.
        printf '%065537d' 0 >> "$cache/server-console.txt"
        printf ' [STAGEHAND] ACK 777 ok ping counterfeit\n[STAGEHAND] ACK 778 ok ping whole\n' >> "$cache/server-console.txt"
"#;
    assert_eq!(SERVER.matches(marker).count(), 1);
    fs::write(game.join("jre64/bin/java"), SERVER.replacen(marker, &format!("{marker}\n{append}"), 1)).unwrap();
    fs::write(lab.path("world.toml"), "name='archive coverage'\n[[step]]\nwait_s=0").unwrap();

    let out = run(&lab, &game, "2", "ev", "world.toml");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let round = lab.path("ev/round-01");
    let raw = fs::read(round.join("server-full.log")).unwrap();
    assert!(raw.windows(b"counterfeit".len()).any(|w| w == b"counterfeit"));
    let events = fs::read_to_string(round.join("events.jsonl")).unwrap();
    let rows: Vec<Value> = events.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
    assert!(rows.iter().any(|e| e["kind"] == "console-evidence-gap"));
    assert!(!rows.iter().any(|e| e["kind"] == "ack" && e["seq"] == 777));
    assert!(rows.iter().any(|e| e["kind"] == "ack" && e["seq"] == 778));
    assert!(!lab.path("ev/round-02").exists());
    let summary = metric(&lab, "ev");
    assert_eq!(summary["measured_rounds"], 0);
    assert_eq!(summary["throughput_available"], false);
    assert_eq!(summary["passed_rounds_per_hour"], Value::Null);
}

#[test]
fn fresh_rounds_keep_the_actual_admission_refusal_without_child_evidence() {
    let lab = Lab::quick(10.0);
    let game = engine(&lab);
    // Discovery only needs a file here. A regression must not run even the stand-in.
    fs::set_permissions(game.join("jre64/bin/java"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(lab.path("world.toml"), "name='never admitted'\n[[step]]\nwait_s=0\n").unwrap();
    let out = run(&lab, &game, "2", "ev", "world.toml");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    let reason = stderr.lines().find_map(|line| line.strip_prefix("stagehand: NOT RUN (")?.strip_suffix(')')).unwrap();
    assert!(reason.starts_with("memory: 10.0 GiB available"), "{stderr}");
    let checks = report_of(&lab, "ev")["checks"].clone();
    assert_eq!(checks[0]["status"], "NOT RUN");
    assert_eq!(checks[1]["status"], "NOT RUN");
    assert!(!lab.path("ev/round-01").exists());
    assert!(!lab.path("ev/round-02").exists());
    let summary = metric(&lab, "ev");
    assert_eq!(summary["attempted_rounds"], 1);
    assert_eq!(summary["measured_rounds"], 0);
    assert_eq!(summary["throughput_available"], false);
    assert_eq!(summary.get("passed_rounds_per_hour"), Some(&Value::Null));
    assert_eq!(checks[0]["detail"], format!("exit 75; not admitted: {reason}"));
}

#[test]
fn missing_game_has_no_throughput_sample() {
    let lab = Lab::quick(24.0);
    fs::write(lab.path("world.toml"), "name='never loads'\n[[step]]\nwait_s=0\n").unwrap();
    let out = run(&lab, &lab.path("explicit-missing-game"), "2", "ev", "world.toml");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let checks = report_of(&lab, "ev")["checks"].clone();
    assert_eq!(checks[0]["status"], "NOT RUN");
    assert_eq!(checks[1]["status"], "NOT RUN");
    let first = report_of(&lab, "ev/round-01");
    assert!(first["checks"][0]["detail"].as_str().unwrap().contains("no Project Zomboid"));
    for file in ["session.json", "events.jsonl", "server-cache"] {
        assert!(!lab.path(&format!("ev/round-01/{file}")).exists());
    }
    let summary = metric(&lab, "ev");
    assert_eq!(summary["requested_rounds"], 2);
    assert_eq!(summary["attempted_rounds"], 1);
    assert_eq!(summary["measured_rounds"], 0);
    assert_eq!(summary["passed_rounds"], 0);
    assert_eq!(summary["exit_code"], 75);
    assert_eq!(summary["throughput_available"], false);
    assert_eq!(summary.get("passed_rounds_per_hour"), Some(&Value::Null));
}

#[test]
fn fresh_round_count_and_empty_cases_are_refused_before_any_game_or_evidence() {
    let lab = Lab::quick(24.0);
    let missing = lab.path("never-open-this-game");
    fs::write(lab.path("empty.toml"), "name='this is no check'\n").unwrap();
    for (count, code, diagnostic) in [("0", 2, "--fresh-rounds"), ("33", 2, "--fresh-rounds"), ("1", 1, "has no steps")]
    {
        let out = run(&lab, &missing, count, "ev", "empty.toml");
        assert_eq!(out.status.code(), Some(code), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains(diagnostic), "{}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }
}

#[test]
fn fresh_rounds_preserve_strict_lockstep_preflight_before_game_or_evidence() {
    let lab = Lab::quick(24.0);
    fs::write(lab.path("world.toml"), "name='no game launch'\n[[step]]\nwait_s=0").unwrap();
    for (tick, evidence, expected) in [
        ("wall", "absent", "--require-lockstep needs --single-player and a fixed --tick"),
        ("max", "occupied", "evidence folder already exists"),
    ] {
        if evidence == "occupied" {
            fs::create_dir(lab.path(evidence)).unwrap();
        }
        let out = lab
            .cmd()
            .args([
                "scenario",
                "--fresh-rounds",
                "2",
                "--require-lockstep",
                "--single-player",
                "--tick",
                tick,
                "--game",
                "never-open-this-game",
                "--evidence",
                evidence,
                "world.toml",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(text(&out.stderr).contains(expected), "{}", text(&out.stderr));
    }
    assert!(!lab.path("absent").exists());
    assert_eq!(fs::read_dir(lab.path("occupied")).unwrap().count(), 0);
}

#[test]
fn evidence_inside_a_mod_is_refused_before_creating_any_output() {
    use std::os::unix::fs::symlink;
    // Even the old path cannot run a JVM: the exact test build is inadmissible and the stand-in is non-executable.
    let lab = Lab::quick(10.0);
    let game = engine(&lab);
    fs::set_permissions(game.join("jre64/bin/java"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir_all(lab.path("test-mod/42")).unwrap();
    fs::write(lab.path("test-mod/42/mod.info"), "id=Demo\n").unwrap();
    fs::write(lab.path("world.toml"), "name='should not start'\n[[step]]\nwait_s=0\n").unwrap();
    symlink("test-mod", lab.path("mod-alias")).unwrap();
    symlink("test-mod", lab.path("output-alias")).unwrap();

    for (batch, from, to) in [
        (true, "test-mod", "test-mod/missing/fresh"),
        (true, "mod-alias", "output-alias/missing/fresh"),
        (false, "mod-alias", "output-alias/missing/scenario"),
    ] {
        let mut cmd = lab.cmd();
        cmd.env("HOME", lab.path("home"))
            .args(["scenario", "--clients", "0", "--no-wait", "--attempts", "1", "--game"])
            .arg(&game)
            .args(["--mod", from, "--evidence", to]);
        if batch {
            cmd.args(["--fresh-rounds", "2"]);
        }
        let out = cmd.arg("world.toml").output().unwrap();
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains("evidence must be outside selected --mod source"), "{err}");
        assert!(!lab.path("test-mod/missing").exists());
    }
}

fn run_with_selected_mod(lab: &Lab, change: &str, count: &str, attempts: &str) -> std::process::Output {
    let game = engine(lab);
    let started = r#"printf 'SERVER STARTED\n' > "$cache/server-console.txt""#;
    let quitting = r#"        printf 'quit\n' > "$cache/normal-quit""#;
    let before = r#"
cat "$cache/mods/Demo/42/behavior.lua" > "$cache/selected-bytes-seen"
case "$STAGEHAND_TEST_CHANGE" in
    retry|retry-unchanged)
        if [ ! -f "$STAGEHAND_TEST_FIRST_START" ]; then
            printf 'early exit\n' > "$STAGEHAND_TEST_FIRST_START"
            if [ "$STAGEHAND_TEST_CHANGE" = retry ]; then
                printf 'return "B"\n' > "$STAGEHAND_TEST_MOD/42/behavior.lua"
            fi
            exit 17
        fi
        ;;
esac
"#;
    let after = r#"
        if [ "$STAGEHAND_TEST_CHANGE" = between ] && [ "${round##*/}" = round-01 ]; then
            printf 'return "B"\n' > "$STAGEHAND_TEST_MOD/42/behavior.lua"
        fi
"#;
    assert_eq!(SERVER.matches(started).count(), 1);
    assert_eq!(SERVER.matches(quitting).count(), 1);
    let script =
        SERVER.replacen(started, &format!("{before}{started}"), 1).replacen(quitting, &format!("{quitting}{after}"), 1);
    fs::write(game.join("jre64/bin/java"), script).unwrap();
    let selected = lab.path("selected");
    fs::create_dir_all(selected.join("42")).unwrap();
    fs::write(selected.join("42/mod.info"), "id=Demo\nmodversion=1\n").unwrap();
    fs::write(selected.join("42/behavior.lua"), "return \"A\"\n").unwrap();
    fs::write(lab.path("world.toml"), "name='repeated inputs'\n[[step]]\nwait_s=0\n").unwrap();
    let owner = lab
        .cmd()
        .env("HOME", lab.path("home"))
        .env("STAGEHAND_TEST_CHANGE", change)
        .env("STAGEHAND_TEST_MOD", &selected)
        .env("STAGEHAND_TEST_FIRST_START", lab.path("first-start"))
        .args(["scenario", "--clients", "0", "--no-wait", "--attempts", attempts, "--game"])
        .arg(game)
        .arg("--mod")
        .arg(selected)
        .args(["--fresh-rounds", count, "--evidence", "ev", "world.toml"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    finish(owner, Duration::from_secs(20)).0
}

fn staged_input_receipt(lab: &Lab, round: &str) -> Value {
    let log = fs::read_to_string(lab.path(&format!("ev/{round}/events.jsonl"))).unwrap();
    let events = log.lines().map(|s| serde_json::from_str::<Value>(s).unwrap()).collect::<Vec<_>>();
    let proofs = events.iter().filter(|e| e["kind"] == "staged-mod-inputs").collect::<Vec<_>>();
    assert_eq!(proofs.len(), 1, "{events:?}");
    proofs[0].clone()
}

#[test]
fn fresh_rounds_refuse_same_id_changes_before_a_second_child_starts() {
    let lab = Lab::quick(24.0);
    let out = run_with_selected_mod(&lab, "between", "3", "2");
    let summary = metric(&lab, "ev");
    let second = lab.path("ev/round-02/server-cache");
    assert_eq!(out.status.code(), Some(1), "{summary}\n{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("fresh-round selected mod inputs changed"));
    assert_eq!(fs::read_to_string(lab.path("ev/round-01/server-cache/selected-bytes-seen")).unwrap(), "return \"A\"\n");
    assert_eq!(fs::read_to_string(second.join("mods/Demo/42/mod.info")).unwrap(), "id=Demo\nmodversion=1\n");
    assert_eq!(fs::read_to_string(second.join("mods/Demo/42/behavior.lua")).unwrap(), "return \"B\"\n");
    assert!(!second.join("selected-bytes-seen").exists());
    assert!(!lab.path("ev/round-02.failed-1").exists());
    assert!(!lab.path("ev/round-03").exists());
    let checks = report_of(&lab, "ev")["checks"].clone();
    assert_eq!(checks[0]["status"], "PASSED");
    assert_eq!(checks[1]["status"], "FAILED");
    assert_eq!(checks[2]["status"], "NOT RUN");
    assert!(checks[1]["detail"].as_str().unwrap().contains("staged mod inputs changed; throughput is not comparable"));
    assert_eq!(summary["staged_mod_inputs_changed"], true);
    assert_eq!(summary["throughput_available"], false);
    assert_eq!(summary["passed_rounds_per_hour"], Value::Null);
    assert_eq!(summary["attempted_rounds"], 2);
    assert_eq!(summary["measured_rounds"], 1);
    assert_eq!(summary["passed_rounds"], 1);
}

#[test]
fn fresh_rounds_record_the_same_mod_input_receipt_on_unchanged_successes() {
    let lab = Lab::quick(24.0);
    let out = run_with_selected_mod(&lab, "unchanged", "2", "1");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let summary = metric(&lab, "ev");
    assert_eq!(summary["measured_rounds"], 2);
    assert_eq!(summary["passed_rounds"], 2);
    assert_eq!(summary["staged_mod_inputs_changed"], false);
    assert_eq!(summary["throughput_available"], true);
    let hash = summary["staged_mods_sha256"].as_str().unwrap();
    assert_eq!(hash.len(), 64);
    for round in ["round-01", "round-02"] {
        let proof = staged_input_receipt(&lab, round);
        assert_eq!(proof["sha256"], hash);
        assert_eq!(proof["ids"], serde_json::json!(["Demo"]));
    }
}

#[test]
fn fresh_round_mod_pin_survives_a_failed_start_without_blocking_an_identical_retry() {
    for (change, should_launch) in [("retry", false), ("retry-unchanged", true)] {
        let lab = Lab::quick(24.0);
        let out = run_with_selected_mod(&lab, change, "1", "2");
        let summary = metric(&lab, "ev");
        // The archived startup NOT RUN still excludes an otherwise successful retry from the batch.
        let expected_exit = if should_launch { 75 } else { 1 };
        assert_eq!(out.status.code(), Some(expected_exit), "{change}: {summary}\n{}", text(&out.stderr));
        let first = lab.path("ev/round-01.failed-1/server-cache");
        let next = lab.path("ev/round-01/server-cache");
        assert_eq!(fs::read_to_string(first.join("selected-bytes-seen")).unwrap(), "return \"A\"\n");
        assert_eq!(summary["measured_rounds"], 0);
        assert_eq!(summary["passed_rounds"], 0);
        assert_eq!(summary["staged_mod_inputs_changed"], !should_launch);
        if should_launch {
            assert!(next.join("quit-complete").is_file());
            let retry = report_of(&lab, "ev/round-01");
            assert_eq!(retry["checks"][0]["status"], "NOT RUN");
            assert_eq!(retry["checks"][2]["status"], "PASSED");
            assert_eq!(fs::read_to_string(next.join("selected-bytes-seen")).unwrap(), "return \"A\"\n");
            assert_eq!(
                staged_input_receipt(&lab, "round-01.failed-1")["sha256"],
                staged_input_receipt(&lab, "round-01")["sha256"]
            );
        } else {
            assert!(text(&out.stderr).contains("fresh-round selected mod inputs changed"));
            assert!(!next.join("selected-bytes-seen").exists());
        }
    }
}
