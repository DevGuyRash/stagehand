use super::{Lab, fake_game, report_of, text, wait_for};
use serde_json::Value;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const FAKE_JAVA: &str = r#"#!/bin/sh
set -efu
cache=
for arg in "$@"; do
    case "$arg" in -cachedir=*) cache=${arg#-cachedir=} ;; esac
done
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

#[test]
fn readiness_retains_measured_fps_without_inventing_samples_or_changing_server_only_runs() {
    let lab = Lab::new(&format!("enforce = \"soft\"\n{}", super::QUICK), 32.0);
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
        let report = report_of(&lab, dir);
        assert_eq!(report["checks"][0]["detail"], format!("{count} client(s) in the game"));
        let events = fs::read_to_string(lab.path(dir).join("events.jsonl")).unwrap();
        let events: Vec<Value> = events.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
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
