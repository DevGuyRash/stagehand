//! The coordinator and ownership are real; the shell only stands in for a disposable server's protocol.

use super::{Lab, QUICK, fake_game, finish, report_of, text};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RESET: &str = r#"
name = "restore"
[[step]]
send = "server reset-mutate"
expect_exact = "done"
timeout_s = 2
[[step]]
send = "server reset-witness"
expect_exact = "done"
then_event = { kind = "restored", field = "value", equals = 0 }
timeout_s = 1.5
"#;

const SERVER: &str = r#"#!/bin/bash
set -eu
cache=
for arg; do case "$arg" in -cachedir=*) cache=${arg#-cachedir=};; esac; done
[[ -n "$cache" ]] || exit 90
log="$cache/server-console.txt"
cmd="$cache/Lua/stagehand-cmd.txt"
printf 'SERVER STARTED\n' > "$log"
last=
before=
pending_late=
state=9
while :; do
    # A timed read can consume just a prefix of quit and then lose it on timeout.
    # Poll without consuming, then read the complete line (or exit if the owner went away).
    if IFS= read -r -t 0; then
        IFS= read -r control || exit 0
        [[ "$control" == quit ]] || continue
        sleep 0.15
        if [[ "$WARM_MODE" == archive-failure ]]; then
            # Raw console stays under the file limit; JSON's escaped quotes push the typed archive over it.
            printf -v filler '%*s' 45000 ''
            printf '[STAGEHAND] EV close-probe value=%s\n' "${filler// /\"}" >> "$log"
        fi
        if [[ "$WARM_MODE" == close-write-error ]]; then
            # Leave the last checkpoint readable but prevent replacement of the final verdict.
            mkdir "$cache/../report.tmp"
        elif [[ "$WARM_MODE" == close-refused ]]; then
            printf '[STAGEHAND] CLOCK-PILOT-RESTORE-FAILED synthetic\n' >> "$log"
        elif [[ "$WARM_MODE" == close-guard ]]; then
            printf '4.0\n' > "$STAGEHAND_AVAILABLE_FILE"
            sleep 1
        fi
        printf 'quit\n' > "$cache/quit-complete"
        exit 0
    fi
    if [[ -f "$cmd" ]] && read -r seq verb < "$cmd" && [[ "$seq" != "$last" ]]; then
        last=$seq
        case "$verb" in
          reset-mutate) state=0 ;;
          reset-witness)
              if [[ -z "$before" || "$WARM_MODE" == good || "$WARM_MODE" == ended || "$WARM_MODE" == late || "$WARM_MODE" == archive-failure || "$WARM_MODE" == close-* ]]; then
                  printf '[STAGEHAND] OBS %s 3 0.5 restored value=%s\tcontrolled actor\n' "$seq" "$state" >> "$log"
                  before=$seq
              elif [[ "$WARM_MODE" == stale ]]; then
                  # Matching state typed observation emitted after dispatch, but for the earlier reset.
                  printf '[STAGEHAND] OBS %s 4 0.5 restored value=%s\n' "$before" "$state" >> "$log"
              fi
              ;;
          case-a)
              [[ "$state" == 0 ]] || exit 91
              [[ "$WARM_MODE" != ended ]] || exit 0
              if [[ "$WARM_MODE" == fatal-pending ]]; then
                  printf 'STAGEHAND agent refused: fixture still has an unanswered command\n' >> "$log"
                  continue
              fi
              if [[ "$WARM_MODE" == late ]]; then
                  # A dispatched async verb remains pending past the host deadline.
                  pending_late=$seq
                  continue
              fi
              state=1
              ;;
          case-b)
              [[ "$state" == 0 ]] || exit 92
              if [[ -n "$pending_late" ]]; then
                  # Model an async effect arriving after the next clean reset readback, without a timing race.
                  state=99
                  printf '[STAGEHAND] OBS %s 9 0.5 late-effect value=%s\n' "$pending_late" "$state" >> "$log"
                  printf '[STAGEHAND] ACK %s ok case-a done\n' "$pending_late" >> "$log"
                  printf '[STAGEHAND] ACK %s fail case-b contaminated\n' "$seq" >> "$log"
                  pending_late=
                  continue
              fi
              state=2
              ;;

          *) exit 93 ;;
        esac
        printf '[STAGEHAND] ACK %s ok %s done\n' "$seq" "$verb" >> "$log"
    fi
    sleep 0.02
done
"#;

fn engine(lab: &Lab) -> PathBuf {
    let game = fake_game(&lab.path("game"));
    let java = game.join("jre64/bin/java");
    fs::write(&java, SERVER).unwrap();
    fs::set_permissions(java, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(lab.path("home/Zomboid")).unwrap();
    fs::write(lab.path("home/Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    fs::write(lab.path("reset.toml"), RESET).unwrap();
    for (file, verb) in [("a", "case-a"), ("b", "case-b")] {
        fs::write(
            lab.path(&format!("{file}.toml")),
            format!("name='{file}'\n[[step]]\nsend='server {verb}'\nexpect_exact='done'\ntimeout_s=2\n"),
        )
        .unwrap();
    }
    game
}

fn run(lab: &Lab, game: &Path, mode: &str) -> Output {
    run_command(lab.cmd(), lab, game, mode)
}

fn run_command(mut command: Command, lab: &Lab, game: &Path, mode: &str) -> Output {
    let child = command
        .env("HOME", lab.path("home"))
        .env("WARM_MODE", mode)
        .args(["scenario", "--clients", "0", "--no-wait", "--attempts", "1", "--game"])
        .arg(game)
        .args(["--reset", "reset.toml", "--evidence", "ev", "a.toml", "b.toml", "a.toml"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    finish(child, Duration::from_secs(20)).0
}

fn read_results(lab: &Lab) -> (Value, Vec<Value>) {
    let summary = serde_json::from_slice(&fs::read(lab.path("ev/rounds.json")).unwrap()).unwrap();
    let log = fs::read_to_string(lab.path("ev/events.jsonl")).unwrap();
    let events: Vec<Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(events.iter().filter(|row| row["kind"] == "session-start").count(), 1);
    assert_eq!(events.last().unwrap()["kind"], "session-end", "owner shutdown must precede batch completion");
    (summary, events)
}

fn sent(events: &[Value]) -> Vec<u64> {
    events.iter().filter(|row| row["kind"] == "send").map(|row| row["seq"].as_u64().unwrap()).collect()
}

#[test]
fn warm_reset_plays_a_b_a_in_one_session_with_three_fresh_receipts() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run(&lab, &game, "good");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(lab.path("ev/server-cache/quit-complete").exists());
    let (summary, events) = read_results(&lab);
    let sent = sent(&events);
    assert_eq!(sent.len(), 9);
    let reset_receipts: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "restored" && row["command_observation"] == true)
        .map(|row| row["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(reset_receipts, [sent[1], sent[4], sent[7]]);
    assert_eq!(summary["mode"], "warm-reset");
    assert_eq!(summary["passed_resets"], 3);
    assert_eq!(summary["measured_rounds"], 3);
    assert_eq!(summary["passed_rounds"], 3);
    assert_eq!(summary["throughput_available"], true);
    let seconds = summary["wall_seconds"].as_f64().unwrap();
    let rate = summary["passed_rounds_per_hour"].as_f64().unwrap();
    assert!(seconds >= 0.14 && (rate * seconds - 10800.0).abs() < 0.01, "{summary}");
}

fn capped_command(lab: &Lab) -> Command {
    let command = lab.cmd();
    let mut capped = Command::new("/bin/bash");
    capped
        .args(["-c", "trap '' XFSZ; ulimit -Sf 64; exec \"$@\"", "stagehand-test"])
        .arg(command.get_program())
        .args(command.get_args())
        .current_dir(command.get_current_dir().unwrap());
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            capped.env(key, value);
        } else {
            capped.env_remove(key);
        }
    }
    capped
}

fn run_plain(lab: &Lab, game: &Path, mode: &str, fresh: bool) -> Output {
    fs::write(lab.path("plain.toml"), "name='plain'\n[[step]]\nwait_s=0\n").unwrap();
    let mut command = capped_command(lab);
    if fresh {
        command.args(["scenario", "--fresh-rounds", "2"]);
    } else {
        command.arg("scenario");
    }
    let child = command
        .env("HOME", lab.path("home"))
        .env("WARM_MODE", mode)
        .args(["--clients", "0", "--no-wait", "--attempts", "1", "--game"])
        .arg(game)
        .args(["--evidence", "ev", "plain.toml"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    finish(child, Duration::from_secs(20)).0
}

fn assert_archive_failure(fresh: bool) {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run_plain(&lab, &game, "archive-failure", fresh);
    let dir = if fresh { "ev/round-01" } else { "ev" };
    assert!(lab.path(dir).join("server-cache/quit-complete").exists(), "{}", text(&out.stderr));
    assert_eq!(fs::metadata(lab.path(dir).join("events.jsonl")).unwrap().len(), 65536);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let report = report_of(&lab, dir);
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "raw event archive" && row["status"] == "FAILED"),
        "{report}"
    );
    if fresh {
        assert!(!lab.path("ev/round-02").exists());
        let summary: Value = serde_json::from_slice(&fs::read(lab.path("ev/rounds.json")).unwrap()).unwrap();
        assert_eq!(summary["measured_rounds"], 0, "{summary}");
    }
}

#[test]
fn plain_scenario_fails_if_the_raw_archive_fails_during_close() {
    assert_archive_failure(false);
}

#[test]
fn fresh_round_report_fails_if_the_raw_archive_fails_during_close() {
    assert_archive_failure(true);
}

#[test]
fn an_unwritable_final_report_cannot_leave_a_passing_checkpoint() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run_plain(&lab, &game, "close-write-error", false);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("report.tmp"));
    let report = report_of(&lab, "ev");
    let checks = report["checks"].as_array().unwrap();
    assert!(checks.iter().any(|row| row["name"] == "plain" && row["status"] == "PASSED"), "{report}");
    assert!(checks.iter().any(|row| row["name"] == "session close" && row["status"] == "NOT RUN"), "{report}");
}

#[test]
fn warm_reset_does_not_qualify_a_clock_restore_refusal_during_close() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run(&lab, &game, "close-refused");
    let (summary, events) = read_results(&lab);
    assert_eq!(summary["case_passes"], 3, "{summary}");
    assert!(events.iter().any(|e| e["kind"] == "fatal" && e["line"].as_str().unwrap().contains("RESTORE-FAILED")));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(summary["measured_rounds"], 0, "{summary}");
    assert_eq!(summary["throughput_available"], false);
    let report = report_of(&lab, "ev");
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["status"] == "FAILED" && row["detail"].as_str().unwrap().contains("RESTORE-FAILED") }),
        "{report}"
    );
}

#[test]
fn fresh_round_guard_stop_during_close_cannot_pass() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run_plain(&lab, &game, "close-guard", true);
    let events = fs::read_to_string(lab.path("ev/round-01/events.jsonl")).unwrap();
    assert!(events.contains(r#""kind":"guard-stop""#), "{events}");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    assert!(!lab.path("ev/round-02").exists());
    let summary: Value = serde_json::from_slice(&fs::read(lab.path("ev/rounds.json")).unwrap()).unwrap();
    assert_eq!(summary["attempted_rounds"], 1, "{summary}");
    assert_eq!(summary["measured_rounds"], 0, "{summary}");
    assert_eq!(summary["throughput_available"], false);
    for dir in ["ev", "ev/round-01"] {
        let report = report_of(&lab, dir);
        assert!(report["checks"].as_array().unwrap().iter().any(|row| row["status"] == "STOPPED"), "{report}");
    }
}

#[test]
fn warm_reset_does_not_qualify_rounds_if_the_raw_archive_fails_during_close() {
    for (mode, expected) in [("good", 0), ("archive-failure", 1)] {
        let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
        let game = engine(&lab);
        let out = run_command(capped_command(&lab), &lab, &game, mode);
        assert!(lab.path("ev/server-cache/quit-complete").exists(), "{}", text(&out.stderr));
        let summary: Value = serde_json::from_slice(&fs::read(lab.path("ev/rounds.json")).unwrap()).unwrap();
        assert_eq!(summary["case_passes"], 3, "{summary}");
        if mode == "archive-failure" {
            let events = fs::read_to_string(lab.path("ev/events.jsonl")).unwrap();
            assert!(!events.contains(r#""kind":"session-end""#), "the archive must actually fail on close");
            assert_eq!(fs::metadata(lab.path("ev/events.jsonl")).unwrap().len(), 65536);
            assert_eq!(summary["measured_rounds"], 0, "{summary}");
            assert_eq!(summary.get("passed_rounds"), Some(&Value::Null));
            assert_eq!(summary["throughput_available"], false);
            assert_eq!(summary.get("passed_rounds_per_hour"), Some(&Value::Null));
            assert!(
                report_of(&lab, "ev")["checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| { row["name"] == "raw event archive" && row["status"] == "FAILED" })
            );
        } else {
            assert_eq!(summary["measured_rounds"], 3, "{summary}");
            assert_eq!(summary["passed_rounds"], 3, "{summary}");
            assert_eq!(summary["throughput_available"], true);
            assert!(summary["passed_rounds_per_hour"].as_f64().unwrap() > 0.0);
        }
        assert_eq!(out.status.code(), Some(expected), "{mode}: {}", text(&out.stderr));
    }
}

#[test]
fn warm_reset_cannot_use_an_observation_envelope_as_its_only_state_witness() {
    for (field, value) in [("world_age_hours", "0.5"), ("update", "3"), ("actor", "'controlled actor'")] {
        let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
        let game = engine(&lab);
        // Both commands simply read the still-dirty synthetic value 9. The old preflight lets the header alone pass.
        let reset = RESET
            .replace("server reset-mutate", "server reset-witness")
            .replace("field = \"value\", equals = 0", &format!("field = \"{field}\", equals = {value}"));
        fs::write(lab.path("reset.toml"), reset).unwrap();
        for file in ["a", "b"] {
            fs::write(lab.path(&format!("{file}.toml")), format!("name='{file}'\n[[step]]\nwait_s=0\n")).unwrap();
        }
        let out = run(&lab, &game, "good");
        let summary = fs::read_to_string(lab.path("ev/rounds.json")).ok();
        let unchanged = fs::read_to_string(lab.path("ev/events.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains(r#""value":9"#))
            .count();
        assert_eq!(
            out.status.code(),
            Some(1),
            "{field}: {}, {unchanged} receipts still show dirty state: {summary:?}",
            text(&out.stderr)
        );
        assert!(text(&out.stderr).contains("receipt metadata") && text(&out.stderr).contains(field));
        assert!(!lab.path("ev").exists());
    }
}

#[test]
fn warm_reset_refuses_absent_and_late_stale_receipts_after_a_clean_ack() {
    for mode in ["absent", "stale"] {
        let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
        let game = engine(&lab);
        let out = run(&lab, &game, mode);
        assert_eq!(out.status.code(), Some(1), "{mode}: {}", text(&out.stderr));
        assert!(lab.path("ev/server-cache/quit-complete").exists());
        let (summary, events) = read_results(&lab);
        let sent = sent(&events);
        assert_eq!(sent.len(), 5, "{mode}: no case B or further reset should run");
        assert!(events.iter().any(|row| row["kind"] == "ack" && row["seq"] == sent[4] && row["ok"] == true));
        let reset_receipts: Vec<_> =
            events.iter().filter(|row| row["kind"] == "restored").map(|row| row["seq"].as_u64().unwrap()).collect();
        assert_eq!(reset_receipts, vec![sent[1]; if mode == "stale" { 2 } else { 1 }]);
        let report = report_of(&lab, "ev");
        let checks = report["checks"].as_array().unwrap();
        assert!(
            checks
                .iter()
                .any(|row| row["status"] == "FAILED"
                    && row["detail"].as_str().unwrap_or_default().contains("no correlated")),
            "{mode}: {report}"
        );
        for tail in ["round-02: b", "round-03: a"] {
            assert!(checks.iter().any(|row| row["name"] == tail && row["status"] == "NOT RUN"), "{mode}: {report}");
        }
        assert_eq!(summary["attempted_resets"], 2);
        assert_eq!(summary["passed_resets"], 1);
        assert_eq!(summary["attempted_rounds"], 1);
        assert_eq!(summary["measured_rounds"], 1);
        assert_eq!(summary["passed_rounds"], 1);
        assert_eq!(summary["throughput_available"], true);
        assert!(summary["passed_rounds_per_hour"].as_f64().unwrap() > 0.0);
    }
}

#[test]
fn warm_reset_does_not_dispatch_another_reset_when_the_session_ends() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run(&lab, &game, "ended");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let (summary, events) = read_results(&lab);
    assert_eq!(sent(&events).len(), 3);
    assert_eq!(summary["attempted_resets"], 1);
    assert_eq!(summary["passed_rounds"], 0);
    let result = report_of(&lab, "ev");
    let rows = result["checks"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["name"] == "round-01: a" && row["status"] == "STOPPED"), "{result}");
    assert!(rows.iter().any(|row| row["name"] == "round-02: b" && row["status"] == "NOT RUN"), "{result}");
}

#[test]
fn warm_reset_does_not_cross_a_pending_command_into_the_next_round() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run(&lab, &game, "late");
    let (summary, events) = read_results(&lab);
    let late = events.iter().filter(|row| row["kind"] == "late-effect").count();
    assert_eq!(late, 0, "the unanswered first case mutated state after the next reset");
    assert_eq!(sent(&events).len(), 3, "do not send any later reset or case after an unresolved command");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    assert!(lab.path("ev/server-cache/quit-complete").exists());
    assert_eq!(summary["attempted_resets"], 1);
    assert_eq!(summary["passed_resets"], 1);
    assert_eq!(summary["attempted_rounds"], 1);
    assert_eq!(summary["measured_rounds"], 0);
    assert_eq!(summary["passed_rounds"], 0);
    assert_eq!(summary["throughput_available"], false);
    assert_eq!(summary.get("passed_rounds_per_hour"), Some(&Value::Null));
    let report = report_of(&lab, "ev");
    let rows = report["checks"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["name"] == "round-01: a" && r["status"] == "STOPPED"), "{report}");
    assert!(rows.iter().any(|r| r["name"] == "round-02: b" && r["status"] == "NOT RUN"), "{report}");
    assert!(rows.iter().any(|r| r["name"] == "round-03: a" && r["status"] == "NOT RUN"), "{report}");
}

#[test]
fn warm_reset_keeps_pending_evidence_when_a_fatal_health_check_overrides_send() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let out = run(&lab, &game, "fatal-pending");
    let (summary, events) = read_results(&lab);
    assert_eq!(sent(&events).len(), 3);
    assert_eq!(summary["attempted_resets"], 1, "an unresolved dispatch must stop before the next reset");
    assert_eq!(summary["passed_resets"], 1);
    assert_eq!(summary["attempted_rounds"], 1);
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let report = report_of(&lab, "ev");
    let rows = report["checks"].as_array().unwrap();
    assert!(
        rows.iter().any(|r| {
            r["status"] == "STOPPED"
                && r["detail"].as_str().is_some_and(|msg| {
                    msg.contains("command may still be pending") && msg.contains("STAGEHAND agent refused")
                })
        }),
        "{report}"
    );
    assert!(rows.iter().any(|r| r["name"] == "round-02: b" && r["status"] == "NOT RUN"), "{report}");
}

#[test]
fn warm_reset_can_continue_after_an_acknowledged_assertion_failure() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{QUICK}"), 32.0);
    let game = engine(&lab);
    let case_a = lab.path("a.toml");
    let a = fs::read_to_string(&case_a).unwrap().replace("expect_exact='done'", "expect_exact='different'");
    fs::write(case_a, a).unwrap();
    let out = run(&lab, &game, "good");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let (summary, events) = read_results(&lab);
    assert_eq!(sent(&events).len(), 9);
    assert_eq!(summary["attempted_resets"], 3);
    assert_eq!(summary["passed_resets"], 3);
    assert_eq!(summary["attempted_rounds"], 3);
    assert_eq!(summary["passed_rounds"], 1);
}

#[test]
fn warm_reset_missing_game_keeps_start_diagnostic_without_throughput() {
    let lab = Lab::quick(24.0);
    fs::write(lab.path("reset.toml"), RESET).unwrap();
    for name in ["a", "b"] {
        fs::write(lab.path(&format!("{name}.toml")), format!("name='{name}'\n[[step]]\nwait_s=0\n")).unwrap();
    }
    let out = run(&lab, &lab.path("explicit-missing-game"), "good");
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let report = report_of(&lab, "ev");
    assert_eq!(report["checks"][0]["status"], "NOT RUN");
    assert!(report["checks"][0]["detail"].as_str().unwrap().contains("no Project Zomboid"));
    for file in ["session.json", "events.jsonl", "server-cache"] {
        assert!(!lab.path(&format!("ev/{file}")).exists());
    }
    let summary: Value = serde_json::from_slice(&fs::read(lab.path("ev/rounds.json")).unwrap()).unwrap();
    assert_eq!(summary["attempted_rounds"], 0);
    assert_eq!(summary["measured_rounds"], 0);
    assert_eq!(summary["throughput_available"], false);
    assert_eq!(summary.get("passed_rounds_per_hour"), Some(&Value::Null));
}

#[test]
fn warm_reset_preflight_rejects_non_witnesses_and_unbounded_attempts() {
    let lab = Lab::quick(24.0);
    fs::write(lab.path("world.toml"), "name='no game launch'\n[[step]]\nwait_s=0\n").unwrap();
    for (reset, attempts, diagnostic) in [
        ("[[step]]\nsend='server ping'\n", "1", "final send must have an exact then_event"),
        ("[[step]]\nspeed=100\n", "1", "must end with a successful send"),
        ("[[step]]\nwait_s=0\n", "1", "must end with a successful send"),
        ("[[step]]\nevent={ kind='state',field='clean',equals=true }\n", "1", "must end with a successful send"),
        (
            "[[step]]\nsend='server ping'\nthen_event={ kind='state',field='clean',contains='yes' }\n",
            "1",
            "must use equals",
        ),
        (
            "[[step]]\nsend='server ping'\nthen_event={ kind='state',field='kind',equals='state' }\n",
            "1",
            "receipt metadata",
        ),
        (
            "[[step]]\nsend='server ping'\nthen_event={ kind='state',field='clean',equals=true }\ntimeout_s=301\n",
            "1",
            "declares over 300 s",
        ),
        (RESET, "4", "requires --attempts in 1..=3"),
    ] {
        let fixture = if reset == RESET { RESET.to_owned() } else { format!("name='bad reset'\n{reset}") };
        fs::write(lab.path("reset.toml"), fixture).unwrap();
        let out = lab
            .cmd()
            .args([
                "scenario",
                "--reset",
                "reset.toml",
                "--clients",
                "0",
                "--attempts",
                attempts,
                "--game",
                "missing",
                "--evidence",
                "ev",
                "world.toml",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(text(&out.stderr).contains(diagnostic), "{}", text(&out.stderr));
        assert!(!lab.path("ev").exists());
    }

    fs::write(lab.path("reset.toml"), RESET).unwrap();
    let out = lab
        .cmd()
        .args(["scenario", "--reset", "reset.toml", "--clients", "0", "--evidence", "ev"])
        .args(["world.toml"; 33])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("requires 1 to 32 case files"), "{}", text(&out.stderr));
    assert!(!lab.path("ev").exists());
}

#[test]
fn warm_reset_is_exclusive_with_cold_rounds_and_keeps_strict_preflight() {
    let lab = Lab::quick(24.0);
    fs::write(lab.path("world.toml"), "name='no game launch'\n[[step]]\nwait_s=0\n").unwrap();
    fs::write(lab.path("reset.toml"), RESET).unwrap();
    let cold = lab
        .cmd()
        .args(["scenario", "--fresh-rounds", "2", "--reset", "reset.toml", "--evidence", "ev", "world.toml"])
        .output()
        .unwrap();
    assert_eq!(cold.status.code(), Some(2));
    assert!(text(&cold.stderr).contains("cannot be used with"), "{}", text(&cold.stderr));
    let strict = lab
        .cmd()
        .args([
            "scenario",
            "--reset",
            "reset.toml",
            "--require-lockstep",
            "--clients",
            "0",
            "--game",
            "missing",
            "--evidence",
            "ev",
            "world.toml",
        ])
        .output()
        .unwrap();
    assert_eq!(strict.status.code(), Some(1));
    assert!(text(&strict.stderr).contains("--require-lockstep needs --single-player and a fixed --tick"));
    assert!(!lab.path("ev").exists());
}
