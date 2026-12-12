use super::{Lab, fake_game, report_of, text, wait_for};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const FAKE_JAVA: &str = r#"#!/bin/sh
set -efu
cache=
java_home=
for arg in "$@"; do
    case "$arg" in
        -cachedir=*) cache=${arg#-cachedir=} ;;
        -Duser.home=*) java_home=${arg#-Duser.home=} ;;
    esac
done
[ -n "$cache" ]
for arg in "$@"; do
    case "$arg" in -Xms*|-Xmx*) printf '%s\n' "$arg" ;; esac
done > "$cache/test-child-heap.txt"
printf '%s\n%s\n' "$HOME" "$java_home" > "$cache/test-child-homes.txt"
case "${cache##*/}" in
    server-cache)
        printf 'SERVER STARTED\n' > "$cache/server-console.txt"
        while IFS= read -r line; do
            if [ "$line" = quit ]; then exit 0; fi
        done
        exit 0
        ;;
    client0-cache) status='x=1 fps=3.25' ;;
    client1-cache) status='x=2 fps=-1' ;;
    client2-cache) status='x=3' ;;
    *) exit 2 ;;
esac
printf '[STAGEHAND] READY %s\n' "$status" > "$cache/console.txt"
# A finite process that does not fork, even if the test's owner is killed before cleanup.
exec /bin/sleep 20
"#;

fn executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn capture(command: &mut Command) -> Output {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    if wait_for(|| child.try_wait().unwrap(), Duration::from_secs(12)).is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("the readiness test's own session did not finish");
    }
    child.wait_with_output().unwrap()
}

fn readiness_stack(lab: &Lab) -> (PathBuf, PathBuf, PathBuf) {
    let home = lab.path("home");
    let tools = lab.path("tools");
    fs::create_dir_all(home.join("Zomboid")).unwrap();
    fs::create_dir(&tools).unwrap();
    // A fake game and display, not the user's game, display or terms acceptance.
    fs::write(home.join("Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    symlink("/bin/sh", tools.join("sh")).unwrap();
    symlink("/bin/true", tools.join("xdotool")).unwrap();
    executable(&tools.join("Xvfb"), "#!/bin/sh\nprintf '93\\n' > \"/proc/self/fd/$2\"\nexec /bin/sleep 20\n");
    let game = fake_game(&lab.path("game"));
    executable(&game.join("jre64/bin/java"), FAKE_JAVA);
    (home, tools, game)
}

#[test]
fn readiness_retains_measured_fps_without_inventing_samples_or_changing_server_only_runs() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{}", super::QUICK), 32.0);
    let (home, tools, game) = readiness_stack(&lab);
    fs::write(lab.path("readiness.toml"), "name='readiness'\n").unwrap();

    for (dir, count) in [("with-clients", 3), ("server-only", 0)] {
        let out = capture(
            lab.cmd()
                .env("HOME", &home)
                .env("PATH", &tools)
                .args(["scenario", "readiness.toml", "--no-wait", "--attempts", "1", "--evidence", dir, "--game"])
                .arg(&game)
                .args(["--clients", &count.to_string()]),
        );
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{stderr}");
        let caches = std::iter::once("server-cache".into()).chain((0..count).map(|i| format!("client{i}-cache")));
        for cache in caches {
            let cache = lab.path(dir).join(cache);
            let actor_home = cache.join("home");
            let homes = fs::read_to_string(cache.join("test-child-homes.txt")).unwrap();
            assert_eq!(homes, format!("{0}\n{0}\n", actor_home.display()));
            assert_ne!(actor_home, home);
            assert!(actor_home.is_dir());
            assert_eq!(actor_home.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        let report = report_of(&lab, dir);
        assert_eq!(report["checks"][0]["detail"], format!("{count} client(s) in the game"));
        let events = fs::read_to_string(lab.path(dir).join("events.jsonl")).unwrap();
        let events: Vec<Value> = events.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let start = events.iter().find(|e| e["kind"] == "session-start").unwrap();
        assert_eq!(start["display"], count > 0);
        assert!(!events.iter().any(|e| e["kind"] == "clock-limit"));
        assert!(!stderr.contains("getTimestampMs"));
        let up: Vec<_> = events.iter().filter(|e| e["kind"] == "up").collect();
        assert_eq!(up.len(), count as usize + 1, "{events:?}");
        assert_eq!(up[0]["what"], "server");
        assert!(up[0].get("fps").is_none());
        let ready = events.iter().find(|e| e["kind"] == "session-ready").unwrap();
        assert_eq!(ready["clients"], count);

        if count == 0 {
            assert!(!stderr.contains(" FPS") && !stderr.contains("FPS unavailable"), "{stderr}");
            continue;
        }
        for (i, (fps, shown)) in
            [(Some(3.25), "3.25 FPS"), (None, "FPS unavailable"), (None, "FPS unavailable")].into_iter().enumerate()
        {
            let who = format!("client{i}");
            let client = up[i + 1];
            assert_eq!(client["what"], who);
            assert_eq!(client.get("fps").and_then(Value::as_f64), fps);
            if fps.is_none() {
                assert!(client.get("fps").is_none(), "{client}");
            }
            let seconds = client["after_ms"].as_u64().unwrap() as f64 / 1000.0;
            let expected = format!("stagehand: {who} ready in {seconds:.3} s ({shown})");
            assert!(stderr.lines().any(|line| line == expected), "{stderr}");
        }
        let raw = events.iter().find(|e| e["kind"] == "ready" && e["source"] == "client1").unwrap();
        assert_eq!(raw["status"], "x=2 fps=-1", "the original event remains intact");
    }
}

#[test]
fn strict_scenario_reports_an_archive_gap_as_failure_not_a_skipped_round() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{}", super::QUICK), 32.0);
    let (home, tools, game) = readiness_stack(&lab);
    fs::write(lab.path("case.toml"), "name='strict'\n[[step]]\nwait_s=0\n").unwrap();
    let client = FAKE_JAVA.replace(
        "exec /bin/sleep 20",
        r#"case " $* " in *" -Dstagehand.requireLockstep=true "*) ;; *) exit 91 ;; esac
printf 'STAGEHAND agent clock=fixed step_ns=16666666 rate=1.0\n'
printf 'STAGEHAND agent lockstep: World Streamer still at work after 5000 ms; waiting for it\n'
cmd="$cache/Lua/stagehand-cmd.txt"
while [ ! -s "$cmd" ]; do /bin/sleep 0.02; done
read -r seq verb < "$cmd"
printf '[STAGEHAND] ACK %s ok tick rate=1 frames=1\n' "$seq" >> "$cache/console.txt"
if [ "$TAIL" = partial ]; then printf 'unfinished' >> "$cache/console.txt"; fi
exec /bin/sleep 20"#,
    );
    executable(&game.join("jre64/bin/java"), &client);
    for (dir, exit) in [("clean", 0), ("partial", 1)] {
        let out = capture(
            lab.cmd()
                .env("HOME", &home)
                .env("PATH", &tools)
                .env("TAIL", dir)
                .args(["scenario", "case.toml", "--single-player", "--tick", "1", "--require-lockstep"])
                .args(["--no-wait", "--attempts", "1", "--evidence", dir, "--game"])
                .arg(&game),
        );
        assert_eq!(out.status.code(), Some(exit), "{dir}: {}", text(&out.stderr));
        let report = report_of(&lab, dir);
        let checks = report["checks"].as_array().unwrap();
        let events = fs::read_to_string(lab.path(dir).join("events.jsonl")).unwrap();
        let warnings: Vec<_> = events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|row| row["source"] == "lab" && row["kind"] == "clock-limit")
            .collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0]["intra_frame_time"], false);
        let detail = warnings[0]["detail"].as_str().unwrap();
        assert!(detail.contains("getTimestampMs") && detail.contains("--tick wall"));
        assert!(text(&out.stderr).contains(detail));
        assert!(checks[0]["detail"].as_str().unwrap().contains(detail));
        if exit == 0 {
            assert!(checks.iter().all(|row| row["status"] == "PASSED"), "{report}");
        } else {
            assert!(
                checks.iter().any(|row| row["name"] == "raw event archive" && row["status"] == "FAILED"),
                "{report}"
            );
        }
    }
}

#[test]
fn dedicated_no_display_does_not_require_the_client_agent_or_its_java() {
    let lab = Lab::quick(32.0);
    let (home, tools, game) = (lab.path("home"), lab.path("empty-path"), fake_game(&lab.path("game")));
    fs::create_dir_all(home.join("Zomboid")).unwrap();
    fs::create_dir(&tools).unwrap();
    fs::write(home.join("Zomboid/options.ini"), "termsOfServiceVersion=synthetic-fixture-only\n").unwrap();
    fs::write(game.join("jre64/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    executable(&game.join("jre64/bin/java"), FAKE_JAVA);
    fs::write(lab.path("dedicated.toml"), "name='dedicated no display'\n").unwrap();
    let out = capture(
        lab.cmd()
            .env("HOME", &home)
            .env("PATH", &tools)
            .args(["scenario", "dedicated.toml", "--no-wait", "--attempts", "1", "--evidence", "ev", "--game"])
            .arg(&game)
            .args(["--clients", "0", "--no-display"]),
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(lab.path("ev/server-cache/test-child-heap.txt").is_file());
    assert!(!lab.path("ev/stagehand-agent.jar").exists());
    let events = fs::read_to_string(lab.path("ev/events.jsonl")).unwrap();
    let events: Vec<Value> = events.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let start = events.iter().find(|e| e["kind"] == "session-start").unwrap();
    assert_eq!(start["display"], false);
    assert_eq!(start.get("dice"), Some(&Value::Null));
    let spawned: Vec<_> = events.iter().filter(|e| e["kind"] == "spawn").map(|e| &e["what"]).collect();
    assert_eq!(spawned, [&Value::from("server")]);
}

#[test]
fn requested_heap_caps_apply_to_initial_heap_without_changing_normal_defaults() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{}", super::QUICK), 32.0);
    let (home, tools, game) = readiness_stack(&lab);
    fs::write(lab.path("heap.toml"), "name='heap argv'\n[[step]]\nwait_s=0\n").unwrap();
    for (dir, args, server, client) in [
        ("default", &[][..], Some("-Xms512m\n-Xmx3072m\n"), Some("-Xms1024m\n-Xmx4096m\n")),
        (
            "small",
            &["--server-heap", "256", "--client-heap", "768"][..],
            Some("-Xms256m\n-Xmx256m\n"),
            Some("-Xms768m\n-Xmx768m\n"),
        ),
        ("server-only", &["--clients", "0", "--client-heap", "0"][..], Some("-Xms512m\n-Xmx3072m\n"), None),
        ("solo", &["--single-player", "--server-heap", "0"][..], None, Some("-Xms1024m\n-Xmx4096m\n")),
    ] {
        let out = capture(
            lab.cmd()
                .env("HOME", &home)
                .env("PATH", &tools)
                .args(["scenario", "heap.toml", "--no-wait", "--attempts", "1", "--evidence", dir, "--game"])
                .arg(&game)
                .args(args),
        );
        assert_eq!(out.status.code(), Some(0), "{dir}: {}", text(&out.stderr));
        let [server_args, client_args] = ["server-cache", "client0-cache"].map(|cache| {
            let actor = lab.path(dir).join(cache);
            actor.exists().then(|| fs::read_to_string(actor.join("test-child-heap.txt")).unwrap())
        });
        assert_eq!((server_args.as_deref(), client_args.as_deref()), (server, client), "{dir} (server, client)");
    }
}

#[test]
fn a_zero_heap_for_an_active_role_is_refused_before_any_evidence_or_game_lookup() {
    let lab = Lab::quick(32.0);
    fs::write(lab.path("heap.toml"), "name='heap argv'\n[[step]]\nwait_s=0\n").unwrap();
    for (flag, clients) in [("--server-heap", "0"), ("--client-heap", "1")] {
        let out = capture(
            lab.cmd()
                .args(["scenario", "heap.toml", "--fresh-rounds", "2", "--evidence", "ev", "--clients", clients])
                .args([flag, "0", "--game"])
                .arg(lab.path("never-open-game")),
        );
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{flag}: {stderr}");
        assert!(stderr.contains(flag) && stderr.contains("greater than zero"), "{stderr}");
        assert!(!lab.path("ev").exists());
    }
}

#[test]
fn the_soft_session_cap_adds_processes_but_not_their_threads() {
    // Each fake client owns 32 MiB plus its interpreter. This is a process/cap test, not a game benchmark.
    // The child's isolated PATH cannot resolve an interpreter through a toolchain shim.
    let portable_python = Command::new("python3").args(["-c", "import sys; print(sys.executable)"]).output().unwrap();
    let python = PathBuf::from(text(&portable_python.stdout).trim());
    assert!(portable_python.status.success() && python.is_absolute(), "the CLI tests need Python 3");
    for (clients, threads, cap, expected_exit) in [(1, 0, 0.06, 0), (2, 0, 0.06, 75), (2, 0, 0.14, 0), (1, 3, 0.06, 0)]
    {
        let lab = Lab::new(&format!("enforce = \"soft\"\n{0}run_max_gib = {cap}\n", super::QUICK), 32.0);
        let (home, tools, game) = readiness_stack(&lab);
        symlink(&python, tools.join("python3")).unwrap();
        let fake = FAKE_JAVA.replace(
            r#"printf '[STAGEHAND] READY %s\n' "$status" > "$cache/console.txt""#,
            r#"exec python3 -c '
import pathlib
import sys
import threading
import time
buffer = b"x" * (32 * 1024 * 1024)
for _ in range(int(sys.argv[3])):
    threading.Thread(target=time.sleep, args=(12,), daemon=True).start()
pathlib.Path(sys.argv[1], "console.txt").write_text("[STAGEHAND] READY " + sys.argv[2] + "\n")
time.sleep(12)
' "$cache" "$status" "$STAGEHAND_TEST_THREADS""#,
        );
        assert_ne!(fake, FAKE_JAVA);
        executable(&game.join("jre64/bin/java"), &fake);
        fs::write(lab.path("cap.toml"), "name='session memory cap'\n[[step]]\nwait_s=1\n").unwrap();
        let out = capture(
            lab.cmd()
                .env("HOME", &home)
                .env("PATH", &tools)
                .env("STAGEHAND_TEST_THREADS", threads.to_string())
                .args(["scenario", "cap.toml", "--no-wait", "--attempts", "1", "--evidence", "cap", "--game"])
                .arg(&game)
                .args(["--clients", &clients.to_string()]),
        );
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "clients={clients} threads={threads} cap={cap}: {}",
            text(&out.stderr)
        );
        let rows = fs::read_to_string(lab.path("cap/events.jsonl"))
            .or_else(|_| fs::read_to_string(lab.path("cap.failed-1/events.jsonl")))
            .unwrap_or_else(|error| panic!("{error}: {}", text(&out.stderr)));
        if expected_exit == 0 {
            let events: Vec<Value> = rows.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
            for index in 0..clients {
                let client = format!("client{index}");
                let spawn = events.iter().find(|e| e["kind"] == "spawn" && e["what"] == client).unwrap();
                let samples: Vec<_> =
                    events.iter().filter(|e| e["kind"] == "process-sample" && e["pid"] == spawn["pid"]).collect();
                let first = samples.first().expect("client resource observations");
                assert!(first["start"].is_u64() && first["interval_s"].is_null() && first["cpu_s"].is_null());
                assert!(
                    samples.iter().skip(1).any(|sample| {
                        let rss = sample["rss_kib"].as_u64().unwrap();
                        sample["start"] == first["start"]
                            && rss >= 32 * 1024
                            && sample["peak_rss_kib"].as_u64().unwrap() >= rss
                            && sample["interval_s"].as_f64().unwrap() > 0.0
                            && sample["cpu_s"].as_f64().unwrap() >= 0.0
                    }),
                    "{client}: {samples:?}"
                );
            }
        }
        assert_eq!(
            rows.lines().any(|line| {
                let row: Value = serde_json::from_str(line).unwrap();
                row["kind"] == "guard-stop" && row["reason"].as_str().unwrap().starts_with("memory cap:")
            }),
            expected_exit == 75,
            "{rows}"
        );
    }
}

// Only inert bytes and the existing synthetic client. No renderer, game, Steam, or Java is loaded.
// A test double can exercise launch ordering; it cannot establish trust in the real machine's libraries.
const INERT_PIN: &str = "5c529814617fda2dedf027e0d7ca5ec185d76a8b452a6c499808108dfe8516f3";

fn witness_fixture(lab: &Lab, pin: &str, tries: &str) -> (Command, PathBuf, PathBuf) {
    let (home, tools, game) = readiness_stack(lab);
    fs::write(lab.path("witness.toml"), "name='private witness'\n").unwrap();
    let libs = home.join(
        ".local/share/Steam/steamapps/common/SteamLinuxRuntime_4/synthetic_platform_4.0.1/files/lib/x86_64-linux-gnu",
    );
    fs::create_dir_all(&libs).unwrap();
    fs::write(libs.join("libOSMesa.so.8.0.0"), b"NOT AN ELF: inert renderer fixture").unwrap();
    let selected = libs.join("libOSMesa.so.8");
    symlink("libOSMesa.so.8.0.0", &selected).unwrap();
    let mut c = lab.cmd();
    c.env("HOME", home).env("PATH", tools);
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"LD_") || key == "GLIBC_TUNABLES" {
            c.env_remove(key);
        }
    }
    c.args([
        "scenario",
        "witness.toml",
        "--no-wait",
        "--attempts",
        tries,
        "--single-player",
        "--no-display",
        "--osmesa-witness",
        pin,
        "--evidence",
        "proof",
        "--game",
    ])
    .arg(&game);
    (c, selected, game)
}

fn sha256_at(path: &Path) -> String {
    let out = Command::new("sha256sum").arg(path).output().unwrap();
    assert!(out.status.success());
    text(&out.stdout).split_whitespace().next().unwrap().to_owned()
}

#[test]
fn a_witnessed_renderer_cannot_fall_back_retry_or_start_before_admission() {
    for (mode, why) in [
        ("wrong-pin", "SHA-256 does not match"),
        ("malformed", "lowercase SHA-256"),
        ("retry", "--attempts 1"),
        ("clock", "--tick wall"),
        ("rounds", "no resets or rounds"),
        ("absent", "exactly one staged"),
        ("tunable", "clean loader environment"),
        ("low-memory", ""),
    ] {
        let lab =
            Lab::new(&format!("enforce = \"soft\"\n{}", super::QUICK), if mode == "low-memory" { 1.0 } else { 32.0 });
        let wrong = "a".repeat(64);
        let pin = match mode {
            "wrong-pin" => &wrong,
            "malformed" => "A",
            _ => INERT_PIN,
        };
        let (mut cmd, selected, _) = witness_fixture(&lab, pin, if mode == "retry" { "2" } else { "1" });
        match mode {
            "absent" | "low-memory" => fs::remove_file(selected.canonicalize().unwrap()).unwrap(),
            "clock" => {
                cmd.args(["--tick", "max"]);
            }
            "rounds" => {
                cmd.args(["--fresh-rounds", "2"]);
            }
            "tunable" => {
                cmd.env("GLIBC_TUNABLES", "");
            }
            _ => (),
        }
        let out = capture(&mut cmd);
        let message = format!("{} {}", text(&out.stderr), text(&out.stdout));
        assert!(!out.status.success() && message.contains(why), "{mode}: {message}");
        if mode == "low-memory" {
            assert_eq!(out.status.code(), Some(75), "{message}");
        }
        assert!(!lab.path("proof/renderer-request.json").exists());
        assert!(!lab.path("proof/client0-cache/test-child-homes.txt").exists());
    }
}

fn witness_round(mode: &str) {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{}", super::QUICK), 32.0);
    let (mut cmd, selected, game) = witness_fixture(&lab, INERT_PIN, "1");
    let proof = lab.path("proof");
    let request = proof.join("renderer-request.json");
    let receipt = proof.join("renderer-receipt.json");
    let marker = proof.join("client0-cache/test-child-homes.txt");
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let bytes = wait_for(|| fs::read(&request).ok(), Duration::from_secs(3));
    if let Some(bytes) = bytes {
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!marker.exists(), "the synthetic JVM started before the controller could inspect");
        assert_eq!(doc["pid"], child.id());
        assert_eq!(doc["image_sha256"], INERT_PIN);
        let dir = proof.join("client0-gl");
        for name in ["libOSMesa.so.8", "libOSMesa.so"] {
            assert_eq!(fs::read_link(dir.join(name)).unwrap(), selected);
        }
        let search = format!("{0}:{1}:{1}/natives:{1}/jre64/lib", dir.display(), game.display());
        for (key, value) in [("selected_sha256", selected.display().to_string()), ("search_sha256", search)] {
            fs::write(lab.path("expected"), value).unwrap();
            assert_eq!(doc[key], sha256_at(&lab.path("expected")));
        }
        let digest = if mode == "stale" { "0".repeat(64) } else { sha256_at(&request) };
        let evidence = if mode == "empty" { "0".repeat(64) } else { "ab".repeat(32) };
        let staged = proof.join("staging");
        let mut answer = tempfile::NamedTempFile::new_in(&proof).unwrap();
        answer
            .write_all(
                &serde_json::to_vec(&serde_json::json!({
                    "v": 1, "request_sha256":digest,"evidence_sha256":evidence,
                }))
                .unwrap(),
            )
            .unwrap();
        answer.persist_noclobber(&staged).unwrap();
        match mode {
            "alias-drift" => {
                fs::create_dir(dir.join("glibc-hwcaps")).unwrap();
            }
            "image-drift" => fs::write(&selected, "replaced").unwrap(),
            "edit" => fs::write(&request, "changed").unwrap(),
            "oversized" => fs::write(&staged, [b'a'; 1025]).unwrap(),
            "link" => symlink(&staged, &receipt).unwrap(),
            _ => (),
        }
        if !matches!(mode, "link" | "timeout") {
            fs::rename(&staged, &receipt).unwrap();
        }
    }
    if wait_for(|| child.try_wait().unwrap(), Duration::from_secs(10)).is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("synthetic witness session did not finish");
    }
    let out = child.wait_with_output().unwrap();
    let msg = format!("{} {}", text(&out.stderr), text(&out.stdout));
    assert!(request.exists(), "{mode}: {msg}");
    assert_eq!(out.status.success(), mode == "ok", "{mode}: {msg}");
    assert_eq!(marker.exists(), mode == "ok", "{mode}: {msg}");
    let events = fs::read_to_string(proof.join("events.jsonl")).unwrap();
    assert_eq!(events.contains("renderer-witness"), mode == "ok", "{mode}: {events}");
    if mode == "timeout" {
        assert!(msg.contains("timed out before client launch"), "{msg}");
    }
    if mode == "ok" {
        assert!(events.contains(&sha256_at(&request)) && events.contains(&"ab".repeat(32)));
        assert!(events.find("renderer-witness").unwrap() < events.find("session-ready").unwrap());
    }
}

#[test]
fn a_witness_can_observe_the_real_aliases_before_synthetic_client_launch() {
    witness_round("ok");
}

#[test]
fn a_missing_renderer_witness_does_not_start_the_client() {
    witness_round("timeout");
}

#[test]
fn stale_malformed_or_changed_renderer_evidence_cannot_start_the_client() {
    for mode in ["stale", "empty", "alias-drift", "image-drift", "edit", "oversized", "link"] {
        witness_round(mode);
    }
}
