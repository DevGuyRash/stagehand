use super::{Lab, all_gone, fake_game, gone, report_of, text, wait_for};
use serde_json::Value;
use stagehand::machine::guard;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

// The process itself records its birth ticks (field 22, the twentieth value after the closing parenthesis).
// Requiring the final LF prevents using an incomplete receipt.
const RECORD_ID: &str = r#"
record_id() {
    receipt=$1
    IFS= read -r stat < "/proc/$$/stat"
    set -- ${stat##*) }
    printf '%s %s\n' "$$" "${20}" > "$receipt"
}
"#;

const FAKE_SERVER: &str = r#"
cache=
for arg in "$@"; do
    case "$arg" in -cachedir=*) cache=${arg#-cachedir=} ;; esac
done
record_id "$cache/fake-process"
# A still-booting engine hasn't opened its console yet and cannot answer quit. The stand-in must also leave on its
# own even if its owner died before it published a receipt.
if [ "$FAKE_READY" = no ]; then exec /bin/sleep 20; fi
printf 'SERVER STARTED\n' > "$cache/server-console.txt"
while IFS= read -r line; do
    case "$line" in
        quit) printf 'quit\n' > "$cache/fake-quit"; exit 0 ;;
        after) printf 'ran\n' > "$cache/fake-after" ;;
    esac
done
"#;

fn executable(path: &Path, script: &str) {
    fs::write(path, format!("#!/bin/sh\nset -efu\n{RECORD_ID}\n{script}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

struct OwnedChild(Option<Child>);

impl OwnedChild {
    fn spawn(command: &mut Command) -> Self {
        Self(Some(command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()))
    }

    fn signal(&self, signal: &str) {
        let pid = self.0.as_ref().unwrap().id().to_string();
        assert!(Command::new("kill").args([signal, &pid]).status().unwrap().success());
    }

    fn finish(&mut self, within: Duration) -> Output {
        let child = self.0.as_mut().unwrap();
        assert!(wait_for(|| child.try_wait().unwrap(), within).is_some(), "stagehand did not finish within {within:?}");
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            // Our retained Child handle, never a stale lab-wide numeric PID.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const SERVER: &str = "ev/server-cache/fake-process";
const DISPLAY: &str = "display-process";

fn identity(path: &Path) -> Option<(u32, u64)> {
    let line = fs::read_to_string(path).ok()?;
    let (pid, start) = line.strip_suffix('\n')?.split_once(' ')?;
    let pid: u32 = pid.parse().ok()?;
    let start = start.parse().ok()?;
    (pid > 1).then_some((pid, start))
}

fn owned_pid(lab: &Lab, receipt: &str) -> u32 {
    wait_for(
        || {
            let (pid, start) = identity(&lab.path(receipt))?;
            (guard::start_time(pid) == Some(start)).then_some(pid)
        },
        Duration::from_secs(10),
    )
    .unwrap_or_else(|| panic!("no live owned process in {receipt}"))
}

struct Fakes<'a>(&'a Lab);

impl Drop for Fakes<'_> {
    fn drop(&mut self) {
        for receipt in [SERVER, DISPLAY] {
            if let Some((pid, start)) = identity(&self.0.path(receipt))
                && guard::start_time(pid) == Some(start)
            {
                // Each stand-in is one process (the blocking ones exec sleep; the ready server uses built-ins).
                let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).stderr(Stdio::null()).status();
                let _ = all_gone(&[pid]);
            }
        }
    }
}

struct Active<'a> {
    // Fields drop in declaration order: end and reap the owner before inspecting its stand-ins.
    owner: OwnedChild,
    _fakes: Fakes<'a>,
}

fn boot<'a>(lab: &'a Lab, verb: &str, ready: bool, clients: &str, args: &[&str]) -> Active<'a> {
    let game = fake_game(&lab.path("game"));
    executable(&game.join("jre64/bin/java"), FAKE_SERVER);
    fs::create_dir_all(lab.path("home/Zomboid")).unwrap();
    // A synthetic file for a shell-script stand-in, never an acceptance in an installed game.
    fs::write(lab.path("home/Zomboid/options.ini"), "termsOfServiceVersion=1\n").unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(lab.path("tools")).chain(std::env::split_paths(&path))).unwrap();
    let fakes = Fakes(lab);
    let owner = OwnedChild::spawn(
        lab.cmd()
            .env("HOME", lab.path("home"))
            .env("PATH", path)
            .env("FAKE_READY", if ready { "yes" } else { "no" })
            .env("FAKE_DISPLAY_PROCESS", lab.path(DISPLAY))
            .args([verb, "--clients", clients, "--no-wait", "--evidence", "ev", "--game"])
            .arg(game)
            .args(args),
    );
    Active { owner, _fakes: fakes }
}

fn seen(lab: &Lab, mut want: impl FnMut(&Value) -> bool) {
    assert!(
        wait_for(
            || {
                fs::read_to_string(lab.path("ev/events.jsonl"))
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .any(|row| want(&row))
                    .then_some(())
            },
            Duration::from_secs(10)
        )
        .is_some(),
        "no expected event in {:?}",
        fs::read_to_string(lab.path("ev/events.jsonl"))
    );
}

#[test]
fn a_signal_at_startup_does_not_retry_and_reaps_the_unready_game() {
    // A long memory poll must not keep the slot after its only game child has ended.
    let lab = Lab::new("[memory]\npoll_ms = 60000\n", 20.0);
    fs::write(lab.path("world.toml"), "name='never starts'\n").unwrap();
    let mut run = boot(&lab, "scenario", false, "0", &["--attempts", "3", "world.toml"]);
    let pid = owned_pid(&lab, SERVER);
    run.owner.signal("-TERM");
    let out = run.owner.finish(Duration::from_secs(8));
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("interrupted"));
    assert!(all_gone(&[pid]));
    assert!(!lab.status_on(8).contains("game session startup: one in progress"));
    assert!(!lab.path("ev.failed-1").exists(), "a cancelled start was retried");
    assert_eq!(report_of(&lab, "ev")["checks"][0]["status"], "STOPPED");
}

#[test]
fn a_signal_at_display_startup_reaps_the_display_and_the_ready_server() {
    let lab = Lab::quick(20.0);
    fs::create_dir(lab.path("tools")).unwrap();
    executable(&lab.path("tools/Xvfb"), "record_id \"$FAKE_DISPLAY_PROCESS\"\nexec /bin/sleep 20\n");
    executable(&lab.path("tools/xdotool"), "exit 0\n");
    let mut run = boot(&lab, "session", true, "1", &[]);
    let (server, display) = (owned_pid(&lab, SERVER), owned_pid(&lab, DISPLAY));
    run.owner.signal("-INT");
    let out = run.owner.finish(Duration::from_secs(8));
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(lab.path("ev/server-cache/fake-quit").exists(), "a ready server should be asked to quit");
    assert!(all_gone(&[server, display]));
}

fn interrupted_step(wait: &str, ack: bool) {
    let lab = Lab::quick(20.0);
    fs::write(
        lab.path("world.toml"),
        format!(
            "name='interrupt a wait'\n[[step]]\nname='arm'\nconsole='before'\n\
             [[step]]\nname='waiting'\n{wait}\n[[step]]\nname='after'\nconsole='after'\n"
        ),
    )
    .unwrap();
    let mut run = boot(&lab, "scenario", true, "0", &["world.toml"]);
    let pid = owned_pid(&lab, SERVER);
    if ack {
        seen(&lab, |row| row["kind"] == "send" && row["line"] == "ping");
    } else {
        seen(&lab, |row| row["kind"] == "step" && row["step"] == "arm" && row["status"] == "PASSED");
    }
    run.owner.signal("-INT");
    let out = run.owner.finish(Duration::from_secs(8));
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(lab.path("ev/server-cache/fake-quit").exists(), "a ready server should be asked to quit");
    assert!(all_gone(&[pid]));
    assert!(!lab.path("ev/server-cache/fake-after").exists(), "continued after cancellation");
    let report = report_of(&lab, "ev");
    let checks = report["checks"].as_array().unwrap();
    assert!(checks.iter().any(|r| r["name"] == "interrupt a wait / waiting" && r["status"] == "STOPPED"), "{report}");
    assert!(checks.iter().any(|r| r["name"] == "interrupt a wait / after" && r["status"] == "NOT RUN"), "{report}");
}

#[test]
fn a_signal_interrupts_a_scenario_waiting_for_an_ack() {
    interrupted_step("send='server ping'\ntimeout_s=120", true);
}

#[test]
fn a_signal_interrupts_a_scenario_waiting_for_an_event() {
    interrupted_step("event={kind='none'}\ntimeout_s=120", false);
}

#[test]
fn a_signal_interrupts_a_scenario_waiting_for_time() {
    interrupted_step("wait_s=120", false);
}

fn a_late_send_is_refused(lab: &Lab, reason: &str) {
    let mut late = OwnedChild::spawn(lab.cmd().args(["send", "--evidence", "ev", "--timeout", "1", "lab", "status"]));
    let out = late.finish(Duration::from_secs(5));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr).trim(), format!("stagehand: the session has ended: {reason}"));
    let control = fs::read_dir(lab.path("ev/control")).unwrap();
    assert!(
        !control.flatten().any(|entry| entry.path().extension().is_some_and(|ext| ext == "req" || ext == "reqtmp"))
    );
}

#[test]
fn lab_stop_answers_successfully_and_closes_the_session_for_late_senders() {
    let lab = Lab::quick(20.0);
    let mut run = boot(&lab, "session", true, "0", &[]);
    let pid = owned_pid(&lab, SERVER);
    seen(&lab, |row| row["kind"] == "session-ready");
    let mut stop = OwnedChild::spawn(lab.cmd().args(["send", "--evidence", "ev", "--timeout", "5", "lab", "stop"]));
    let ack = stop.finish(Duration::from_secs(8));
    assert_eq!(ack.status.code(), Some(0), "{}", text(&ack.stderr));
    assert_eq!(text(&ack.stdout).trim(), "ok stopping");
    let closed_after_ack = fs::read_to_string(lab.path("ev/control/closed"));
    let out = run.owner.finish(Duration::from_secs(8));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("session ending (stopped on request)"));
    assert!(lab.path("ev/server-cache/fake-quit").exists());
    assert!(all_gone(&[pid]));

    a_late_send_is_refused(&lab, "stopped on request");
    assert_eq!(closed_after_ack.unwrap(), "stopped on request");
}

#[test]
fn stop_does_not_wait_for_an_exited_owner_to_be_reaped() {
    let lab = Lab::quick(20.0);
    let mut run = boot(&lab, "session", true, "0", &[]);
    let server = owned_pid(&lab, SERVER);
    seen(&lab, |row| row["kind"] == "session-ready");
    let owner = run.owner.0.as_ref().unwrap().id();
    let start = guard::start_time(owner).unwrap();
    let mut stop = OwnedChild::spawn(lab.cmd().args(["stop", "--evidence", "ev"]));
    // Read /proc without calling try_wait or wait on the owner: its parent deliberately has not reaped it.
    assert!(wait_for(|| gone(owner).then_some(()), Duration::from_secs(8)).is_some(), "owner never exited");
    assert_eq!(guard::start_time(owner), Some(start), "the exited owner should still be a zombie");

    let out = stop.finish(Duration::from_secs(5));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "stopped");
    assert_eq!(guard::start_time(owner), Some(start), "stop must finish without the parent reaping the owner");
    // An already exited but unreaped owner must not be sent a second request either.
    let mut again = OwnedChild::spawn(lab.cmd().args(["stop", "--evidence", "ev"]));
    let out = again.finish(Duration::from_secs(5));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "stopped 0 recorded processes");
    assert_eq!(guard::start_time(owner), Some(start));
    assert!(lab.path("ev/server-cache/fake-quit").exists());
    assert!(all_gone(&[server]));
    let out = run.owner.finish(Duration::from_secs(5));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

struct OrphanGroup {
    leader: OwnedChild,
    leader_id: (u32, u64),
    worker: OwnedChild,
    worker_id: (u32, u64),
}

fn orphan_group(lab: &Lab, exits_on_term: bool) -> OrphanGroup {
    let leader = OwnedChild::spawn(
        Command::new("/bin/sh")
            .args(["-c", "trap 'exit 0' TERM; echo ready > \"$1\"; IFS= read -r line", "stagehand-leader"])
            .arg(lab.path("leader-ready"))
            .stdin(Stdio::piped())
            .process_group(0),
    );
    let leader_pid = leader.0.as_ref().unwrap().id();
    assert!(wait_for(|| lab.path("leader-ready").is_file().then_some(()), Duration::from_secs(3)).is_some());
    let leader_start = guard::start_time(leader_pid).unwrap();

    // The worker is also our direct Child so the test can always reap it. It joins the same group as a worker forked
    // by the leader would, and ignores TERM, including after exec.
    let worker_action = if exits_on_term {
        "trap 'exit 37' TERM; echo ready > \"$1\"; IFS= read -r line"
    } else {
        "trap '' TERM; echo ready > \"$1\"; exec /bin/sleep 60"
    };
    let worker = OwnedChild::spawn(
        Command::new("/bin/sh")
            .args(["-c", worker_action, "stagehand-worker"])
            .arg(lab.path("worker-ready"))
            .stdin(Stdio::piped())
            .process_group(i32::try_from(leader_pid).unwrap()),
    );
    let worker_pid = worker.0.as_ref().unwrap().id();
    assert!(wait_for(|| lab.path("worker-ready").is_file().then_some(()), Duration::from_secs(3)).is_some());
    let worker_start = guard::start_time(worker_pid).unwrap();

    // An old evidence directory can name a PID that now belongs to somebody else. Use the test process at a different
    // birth time for the stale owner identity, with only the lab's private leader recorded.
    let owner_pid = std::process::id();
    let owner_start = guard::start_time(owner_pid).unwrap() + 1;
    fs::create_dir_all(lab.path("ev")).unwrap();
    fs::write(
        lab.path("ev/session.json"),
        serde_json::json!({
            "owner_pid": owner_pid, "owner_start": owner_start,
            "server_pid": leader_pid, "server_start": leader_start, "others": [],
        })
        .to_string(),
    )
    .unwrap();
    OrphanGroup { leader, leader_id: (leader_pid, leader_start), worker, worker_id: (worker_pid, worker_start) }
}

#[test]
fn stop_tracks_an_orphan_worker_after_the_recorded_group_leader_is_reaped() {
    let lab = Lab::quick(20.0);
    let OrphanGroup {
        mut leader,
        leader_id: (leader_pid, leader_start),
        mut worker,
        worker_id: (worker_pid, worker_start),
    } = orphan_group(&lab, false);
    let mut stop = OwnedChild::spawn(lab.cmd().args(["stop", "--evidence", "ev"]));
    assert!(leader.finish(Duration::from_secs(3)).status.success(), "leader did not handle the group's TERM");
    assert_ne!(guard::start_time(leader_pid), Some(leader_start), "the fixture must actually reap the leader");

    let out = stop.finish(Duration::from_secs(25));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        wait_for(|| (!guard::process_is_live(worker_pid, worker_start)).then_some(()), Duration::from_secs(2))
            .is_some(),
        "{} despite the original worker still running after its leader vanished",
        text(&out.stdout).trim(),
    );
    worker.finish(Duration::from_secs(2));
}

#[test]
fn stop_does_not_signal_an_orphan_group_with_no_verifiable_leader() {
    let lab = Lab::quick(20.0);
    let OrphanGroup {
        mut leader,
        leader_id: (leader_pid, leader_start),
        worker: _worker,
        worker_id: (worker_pid, worker_start),
    } = orphan_group(&lab, true);

    // The group's recorded leader was already gone when recovery began, so a number alone is not proof of ownership.
    leader.0.as_mut().unwrap().kill().unwrap();
    assert!(!leader.finish(Duration::from_secs(3)).status.success());
    assert_ne!(guard::start_time(leader_pid), Some(leader_start));
    let out = OwnedChild::spawn(lab.cmd().args(["stop", "--evidence", "ev"])).finish(Duration::from_secs(5));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(text(&out.stderr).contains("cannot verify shutdown of recorded process group"), "{}", text(&out.stderr),);
    assert!(
        wait_for(|| (!guard::process_is_live(worker_pid, worker_start)).then_some(()), Duration::from_millis(250))
            .is_none(),
        "an unverified group must not be signalled",
    );
}

#[test]
fn a_finished_scenario_also_closes_its_control_directory() {
    let lab = Lab::quick(20.0);
    fs::write(lab.path("world.toml"), "name='finishes cleanly'\n[[step]]\nwait_s=0\n").unwrap();
    let mut run = boot(&lab, "scenario", true, "0", &["world.toml"]);
    let out = run.owner.finish(Duration::from_secs(8));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(report_of(&lab, "ev")["checks"][0]["status"], "PASSED");
    a_late_send_is_refused(&lab, "owner finished");
}

#[test]
fn a_running_session_still_exits_successfully_on_interrupt_and_answers_its_claimed_request() {
    let lab = Lab::quick(20.0);
    let mut run = boot(&lab, "session", true, "0", &[]);
    let pid = owned_pid(&lab, SERVER);
    seen(&lab, |row| row["kind"] == "session-ready");
    let mut sender =
        OwnedChild::spawn(lab.cmd().args(["send", "--evidence", "ev", "--timeout", "120", "server", "ping"]));
    seen(&lab, |row| row["kind"] == "send" && row["line"] == "ping");
    // The in-flight sender must have released admission; hold it across explicit cancellation and a late send.
    let gate = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lab.path("ev/control/admission.lock"))
        .unwrap();
    assert!(
        wait_for(|| gate.try_lock().ok(), Duration::from_secs(5)).is_some(),
        "waiting for an answer held admission"
    );
    run.owner.signal("-TERM");
    let out = run.owner.finish(Duration::from_secs(8));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = sender.finish(Duration::from_secs(3));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "fail interrupted");
    assert!(lab.path("ev/server-cache/fake-quit").exists());
    assert!(all_gone(&[pid]));
    let late = lab.run(&["send", "--evidence", "ev", "--timeout", "1", "server", "ping"]);
    assert!(text(&late.stderr).contains("the session has ended: interrupted"), "{}", text(&late.stderr));
}

fn a_guard_stopped_wait(wait: &str, available: f64, at_once: bool) {
    let lab = Lab::quick(20.0);
    fs::write(
        lab.path("world.toml"),
        format!(
            "name='guard stops a wait'\nkeep_going=true\n[[step]]\nname='arm'\nconsole='before'\n\
             [[step]]\nname='waiting'\n{wait}\n[[step]]\nname='after'\nconsole='after'\n"
        ),
    )
    .unwrap();
    let mut run = boot(&lab, "scenario", true, "0", &["world.toml"]);
    let pid = owned_pid(&lab, SERVER);
    seen(&lab, |row| row["kind"] == "step" && row["step"] == "arm" && row["status"] == "PASSED");
    lab.set_available(available);
    seen(&lab, |row| row["kind"] == "guard-stop" && row["at_once"] == at_once);
    let out = run.owner.finish(Duration::from_secs(6));
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    assert!(all_gone(&[pid]), "the watchdog's stopped game survived the run");
    assert!(!lab.path("ev/server-cache/fake-after").exists(), "ran a step after the guard stopped the game");

    let report = report_of(&lab, "ev");
    let checks = report["checks"].as_array().unwrap();
    let waiting = checks.iter().find(|r| r["name"] == "guard stops a wait / waiting").unwrap();
    assert_eq!(waiting["status"], "STOPPED", "{report}");
    assert!(waiting["detail"].as_str().unwrap().contains("the session was stopped: memory:"), "{report}");
    assert!(checks.iter().any(|r| r["name"] == "guard stops a wait / after" && r["status"] == "NOT RUN"), "{report}");

    lab.set_available(20.0);
    let next = lab.run(&["hold", "--no-wait", "--", "/bin/true"]);
    assert_eq!(next.status.code(), Some(0), "the heavy slot stayed occupied: {}", text(&next.stderr));
}

#[test]
fn the_memory_guard_interrupts_a_scenario_waiting_for_time() {
    a_guard_stopped_wait("wait_s=30", 7.0, false);
}

#[test]
fn the_memory_guard_interrupts_a_scenario_waiting_for_an_event() {
    a_guard_stopped_wait("event={kind='none'}\ntimeout_s=30", 4.0, true);
}

#[test]
fn sessions_take_distinct_boot_turns_but_a_ready_game_and_ordinary_heavy_jobs_can_coexist() {
    let lab = Lab::new(
        "enforce='soft'\n[locks]\nheavy_slots=2\nidle_s=0\n[memory]\nstart_above_gib=8\nstop_below_gib=4\nkill_below_gib=2\npoll_ms=100\n",
        12.0,
    );
    let game = fake_game(&lab.path("game"));
    executable(
        &game.join("jre64/bin/java"),
        r#"
cache=
for arg in "$@"; do case "$arg" in -cachedir=*) cache=${arg#-cachedir=} ;; esac; done
record_id "$cache/fake-process"
if [ "$WAIT_FOR_TEST" = no ]; then printf 'SERVER STARTED\n' > "$cache/server-console.txt"; fi
# Built-ins only. This stand-in exits on quit or EOF when an owner is dropped.
while IFS= read -r line; do if [ "$line" = quit ]; then exit 0; fi; done
"#,
    );
    fs::create_dir_all(lab.path("home/Zomboid")).unwrap();
    fs::write(lab.path("home/Zomboid/options.ini"), "termsOfServiceVersion=synthetic-only\n").unwrap();
    fs::write(lab.path("empty.toml"), "name='startup turn'\n").unwrap();
    let session = |scenario: bool, dir: &str| {
        let mut c = lab.cmd();
        c.env("HOME", lab.path("home")).env("WAIT_FOR_TEST", if scenario { "no" } else { "yes" });
        if scenario {
            c.args(["scenario", "empty.toml", "--attempts", "1"]);
        } else {
            c.arg("session");
        }
        c.args(["--clients", "0", "--server-heap", "6144", "--evidence", dir, "--game"]).arg(&game);
        c
    };
    let mut owner = OwnedChild::spawn(session(false, "ev").arg("--no-wait"));
    let pid = owned_pid(&lab, SERVER);
    for available in [12.0, 18.0] {
        lab.set_available(available);
        let mut refused = OwnedChild::spawn(session(true, "refused").arg("--no-wait"));
        let out = refused.finish(Duration::from_secs(8));
        assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
        assert!(text(&out.stderr).contains("another game session is still starting"));
        assert!(!lab.path("refused").exists(), "a refused start must not launch a game or claim evidence");
    }

    let mut queued = OwnedChild::spawn(session(true, "later").args(["--wait-max", "25"]));
    let waiter = queued.0.as_ref().unwrap().id();
    assert!(lab.in_line(waiter).contains("waiting for a game session startup turn"));
    let note = fs::read_dir(lab.path("run/queue"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap())
        .find(|value| value["pid"] == waiter)
        .unwrap();
    assert_eq!(note["session_boot"], true);
    assert_eq!(note["blocked"], "line", "older readers only accept slots, line, memory or paused");
    let mut interim = note;
    interim["blocked"] = "starting".into();
    let decoded: stagehand::machine::queue::Waiter = serde_json::from_value(interim).unwrap();
    assert_eq!(decoded.pid, waiter);
    assert!(decoded.session_boot);
    // A waiting session must not block an unrelated job from the other slot. Neither the program's name nor
    // a 6-GiB forecast makes an arbitrary hold command a game boot.
    let named = lab.path("session");
    std::os::unix::fs::symlink("/bin/true", &named).unwrap();
    let ordinary = lab.cmd().args(["hold", "--no-wait", "--needs-gib", "6", "--"]).arg(named).output().unwrap();
    assert_eq!(ordinary.status.code(), Some(0), "{}", text(&ordinary.stderr));

    // A different sample now leaves exactly 6 GiB above the 4 GiB stop line. Readiness is not a RAM reservation:
    // the queued job must still wait for a fresh sample strictly above that line.
    lab.set_available(10.0);
    fs::write(lab.path("ev/server-cache/server-console.txt"), "SERVER STARTED\n").unwrap();
    seen(&lab, |row| row["kind"] == "session-ready");
    assert!(lab.in_line(waiter).contains("needs 10.0 GiB"));
    assert!(!lab.path("later").exists());
    lab.set_available(18.0);
    let next = queued.finish(Duration::from_secs(12));
    assert_eq!(next.status.code(), Some(0), "{}", text(&next.stderr));
    assert!(lab.path("later/server-cache/fake-process").is_file());
    assert_eq!(owned_pid(&lab, SERVER), pid, "the first game must retain its slot");
    let stop = lab.run(&["send", "--timeout", "5", "--evidence", "ev", "lab", "stop"]);
    assert_eq!(stop.status.code(), Some(0), "{}", text(&stop.stderr));
    assert_eq!(owner.finish(Duration::from_secs(8)).status.code(), Some(0));
}
