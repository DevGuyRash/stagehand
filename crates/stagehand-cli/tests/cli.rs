#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
//! `stagehand` as a user or another project's script runs it. Memory levels are rehearsed through
//! `STAGEHAND_AVAILABLE_FILE`, so these tests never depend on, or press on, the machine's real memory.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Lab {
    dir: tempfile::TempDir,
}

/// A configuration that answers quickly: memory read ten times a second, two seconds' grace.
const QUICK: &str = "[memory]\npoll_ms = 100\ngrace_s = 2\n";

impl Lab {
    fn new(config: &str, available: f64) -> Lab {
        let lab = Lab { dir: tempfile::tempdir().unwrap() };
        std::fs::write(lab.path("machine.toml"), config).unwrap();
        std::fs::create_dir_all(lab.path("run")).unwrap();
        lab.set_available(available);
        lab
    }

    fn quick(available: f64) -> Lab {
        Lab::new(&format!("{QUICK}\n"), available)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn set_available(&self, gib: f64) {
        let tmp = self.path("available.tmp");
        std::fs::write(&tmp, gib.to_string()).unwrap();
        std::fs::rename(tmp, self.path("available")).unwrap();
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stagehand"));
        c.env("STAGEHAND_MACHINE", self.path("machine.toml"))
            .env("STAGEHAND_RUN_DIR", self.path("run"))
            .env("STAGEHAND_AVAILABLE_FILE", self.path("available"))
            .current_dir(self.dir.path());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    fn spawn(&self, args: &[&str]) -> Child {
        self.cmd().args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }

    /// The pid a run wrote to `name`, once it has.
    fn pid(&self, name: &str) -> u32 {
        let path = self.path(name);
        wait_for(|| std::fs::read_to_string(&path).ok().and_then(|t| t.trim().parse().ok()), Duration::from_secs(10))
            .unwrap_or_else(|| panic!("no pid in {name}"))
    }
}

fn wait_for<T>(mut f: impl FnMut() -> Option<T>, within: Duration) -> Option<T> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Whether `pid` is gone (or only a zombie waiting to be reaped).
fn gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

fn all_gone(pids: &[u32]) -> bool {
    wait_for(|| pids.iter().all(|p| gone(*p)).then_some(()), Duration::from_secs(5)).is_some()
}

fn finish(child: Child, within: Duration) -> (Output, Duration) {
    let started = Instant::now();
    let mut child = child;
    let status = wait_for(|| child.try_wait().unwrap(), within);
    if status.is_none() {
        let _ = child.kill();
        panic!("stagehand did not finish within {within:?}");
    }
    (child.wait_with_output().unwrap(), started.elapsed())
}

#[cfg(target_os = "linux")]
#[test]
fn a_held_command_runs_on_the_lab_cores_at_low_priority_and_its_status_passes_through() {
    let lab = Lab::quick(20.0);
    let out = lab.run(&[
        "hold",
        "--",
        "sh",
        "-c",
        "grep Cpus_allowed_list /proc/self/status; cut -d' ' -f19 /proc/self/stat; exit 3",
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    // The defaults: CPUs 0 and 1, niceness 19.
    assert!(stdout.contains("Cpus_allowed_list:\t0-1"), "{stdout}");
    assert_eq!(stdout.lines().nth(1), Some("19"), "{stdout}");
    assert!(text(&out.stderr).contains("heavy run under soft: the watchdog"), "{}", text(&out.stderr));
}

#[cfg(unix)]
#[test]
fn a_heavy_run_with_too_little_memory_does_not_run() {
    let lab = Lab::quick(10.0);
    let out = lab.run(&["hold", "--no-wait", "--", "touch", "ran"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(
        text(&out.stderr).contains("NOT RUN (memory: 10.0 GiB available, a heavy run starts above 14)"),
        "{}",
        text(&out.stderr)
    );
    assert!(!lab.path("ran").exists());
}

#[cfg(unix)]
#[test]
fn a_heavy_run_waits_for_memory_and_gives_up_at_its_limit() {
    let lab = Lab::quick(10.0);
    let child = lab.spawn(&["hold", "--wait-max", "30", "--", "touch", "ran"]);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!lab.path("ran").exists(), "it must wait while memory is short");
    lab.set_available(20.0);
    let (out, _) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(lab.path("ran").exists());
    assert!(text(&out.stderr).contains("waiting: memory: 10.0 GiB available"), "{}", text(&out.stderr));

    lab.set_available(10.0);
    let out = lab.run(&["hold", "--wait-max", "1", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(text(&out.stderr).contains("(after waiting 1 s)"), "{}", text(&out.stderr));
}

#[cfg(target_os = "linux")]
#[test]
fn low_memory_stops_the_whole_tree_gently() {
    let lab = Lab::new("[memory]\npoll_ms = 100\ngrace_s = 20\n", 20.0);
    let child = lab.spawn(&["hold", "--", "sh", "-c", "echo $$ > fg; sleep 300 & echo $! > bg; wait"]);
    let (fg, bg) = (lab.pid("fg"), lab.pid("bg"));
    lab.set_available(7.0);
    let (out, took) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(75));
    assert!(text(&out.stderr).contains("STOPPED (memory: 7.0 GiB available, below 8)"), "{}", text(&out.stderr));
    // Asked to end, the shell and its sleep end well within the twenty seconds' grace (a kill would wait it out).
    assert!(took < Duration::from_secs(15), "took {took:?}");
    assert!(all_gone(&[fg, bg]), "the run's processes outlived it");
}

#[cfg(target_os = "linux")]
#[test]
fn a_run_that_ignores_the_request_to_end_is_killed_after_the_grace() {
    let lab = Lab::quick(20.0);
    let child = lab.spawn(&["hold", "--", "sh", "-c", "trap '' TERM; echo $$ > fg; while :; do sleep 0.1; done"]);
    let fg = lab.pid("fg");
    lab.set_available(7.0);
    let (out, took) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(75));
    assert!(took >= Duration::from_secs(2), "killed before its two seconds' grace: {took:?}");
    assert!(all_gone(&[fg]));
}

#[cfg(target_os = "linux")]
#[test]
fn critical_memory_kills_at_once() {
    let lab = Lab::new("[memory]\npoll_ms = 100\ngrace_s = 30\n", 20.0);
    let child = lab.spawn(&["hold", "--", "sh", "-c", "trap '' TERM; echo $$ > fg; while :; do sleep 0.1; done"]);
    let fg = lab.pid("fg");
    lab.set_available(4.0);
    let (out, took) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(75));
    assert!(
        text(&out.stderr).contains("STOPPED (memory: 4.0 GiB available, below 5: killed at once)"),
        "{}",
        text(&out.stderr)
    );
    assert!(took < Duration::from_secs(15), "waited for the thirty seconds' grace: {took:?}");
    assert!(all_gone(&[fg]));
}

#[cfg(unix)]
#[test]
fn a_run_over_its_cap_is_stopped() {
    // A cap of 0.05 GiB (51 MiB) against a run that writes 150 MiB.
    let lab = Lab::new("enforce = \"soft\"\n[memory]\npoll_ms = 100\ngrace_s = 2\nrun_max_gib = 0.05\n", 20.0);
    let out = lab
        .cmd()
        .args(["hold", "--", "python3", "-c", "b = b'x' * (150 * 1024 * 1024)\nimport time\ntime.sleep(60)"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(75), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("STOPPED (memory cap: the run used") && stderr.contains("above its 0.05 GiB)"), "{stderr}");
}

#[cfg(target_os = "linux")]
#[test]
fn the_cap_is_held_by_the_kernel_where_systemd_can() {
    let systemd = Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "-p", "MemoryMax=64M", "--", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !systemd {
        eprintln!("skipped: this user's systemd cannot run a capped scope");
        return;
    }
    let lab = Lab::new("[memory]\npoll_ms = 100\nrun_max_gib = 0.25\n", 20.0);
    let out = lab.run(&[
        "hold",
        "--light",
        "--",
        "sh",
        "-c",
        r#"cat "/sys/fs/cgroup$(grep '^0::' /proc/self/cgroup | cut -d: -f3)/memory.max""#,
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    // 0.25 GiB and half a GiB of margin: 0.75 GiB, 805306368 bytes.
    assert_eq!(text(&out.stdout).trim(), "805306368");
    assert!(text(&out.stderr).contains("hard: systemd scope (MemoryMax 0.75 GiB, no swap)"), "{}", text(&out.stderr));
}

#[cfg(unix)]
#[test]
fn one_heavy_run_at_a_time_while_light_runs_go_on() {
    let lab = Lab::quick(20.0);
    let first = lab.spawn(&["hold", "--", "sleep", "3"]);
    let holder = lab.path("run/heavy-0.holder");
    assert!(wait_for(|| holder.exists().then_some(()), Duration::from_secs(10)).is_some());
    let out = lab.run(&["hold", "--no-wait", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    let expected = format!("NOT RUN (every heavy slot is held: pid {} (sleep 3))", first.id());
    assert!(text(&out.stderr).contains(&expected), "{}", text(&out.stderr));
    let status = lab.run(&["status"]);
    assert!(
        text(&status.stdout).contains(&format!("heavy slot 0: held by pid {} (sleep 3)", first.id())),
        "{}",
        text(&status.stdout)
    );
    assert_eq!(lab.run(&["hold", "--light", "--", "true"]).status.code(), Some(0));
    // A second heavy run that waits starts once the first is done.
    let out = lab.run(&["hold", "--wait-max", "30", "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let (first, _) = finish(first, Duration::from_secs(30));
    assert_eq!(first.status.code(), Some(0));
    assert!(!holder.exists(), "the holder's note is removed with its slot");
}

#[cfg(target_os = "linux")]
#[test]
fn another_tools_lock_file_is_honoured() {
    let lab = Lab::quick(20.0);
    let theirs = lab.path("heavy.lock");
    std::fs::write(&theirs, "").unwrap();
    let missing = lab.path("absent.lock");
    std::fs::write(
        lab.path("machine.toml"),
        format!(
            "{QUICK}\n[locks]\nextra = [{:?}, {:?}]\n",
            theirs.display().to_string(),
            missing.display().to_string()
        ),
    )
    .unwrap();
    // As another tool takes its own lock file: with flock(1).
    let mut other = Command::new("flock").arg(&theirs).args(["sleep", "2"]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let out = lab.run(&["hold", "--no-wait", "--", "true"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(
        text(&out.stderr).contains(&format!("{} is held by another tool", theirs.display())),
        "{}",
        text(&out.stderr)
    );
    other.wait().unwrap();
    let out = lab.run(&["hold", "--no-wait", "--", "true"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains(&format!("extra lock {} does not exist; not held", missing.display())),
        "{}",
        text(&out.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn interrupting_the_lab_stops_its_run() {
    let lab = Lab::quick(20.0);
    let child = lab.spawn(&["hold", "--", "sh", "-c", "echo $$ > fg; sleep 300 & echo $! > bg; wait"]);
    let (fg, bg) = (lab.pid("fg"), lab.pid("bg"));
    assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    let (out, _) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("STOPPED (interrupted)"));
    assert!(all_gone(&[fg, bg]));
}

#[cfg(unix)]
#[test]
fn a_deadline_stops_a_run_still_going() {
    let lab = Lab::quick(20.0);
    let out = lab.run(&["hold", "--light", "--deadline", "1", "--", "sleep", "30"]);
    assert_eq!(out.status.code(), Some(75));
    assert!(text(&out.stderr).contains("STOPPED (deadline: still running after 1 s)"), "{}", text(&out.stderr));
}

#[test]
fn status_says_why_a_heavy_run_would_wait() {
    let lab = Lab::quick(10.0);
    let out = lab.run(&["status"]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = text(&out.stdout);
    for line in [
        format!("config: {}", lab.path("machine.toml").display()),
        "memory: 10.0 GiB available; heavy runs start above 14, everything is stopped below 8 and killed below 5; per-run cap none".into(),
        "heavy run now: would wait (10.0 GiB is not above 14)".into(),
        "heavy slot 0: free".into(),
    ] {
        assert!(stdout.contains(&line), "missing `{line}` in\n{stdout}");
    }
}

#[test]
fn a_bad_configuration_is_refused_with_its_reason() {
    let lab = Lab::new("[memory]\nstop_below_gib = 15\n", 20.0);
    let out = lab.run(&["hold", "--", "true"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("kill_below_gib <= stop_below_gib <= start_above_gib"), "{}", text(&out.stderr));
}

fn fake_game(root: &Path) -> PathBuf {
    let dir = root.join("projectzomboid");
    std::fs::create_dir_all(dir.join("jre64/bin")).unwrap();
    std::fs::write(dir.join("projectzomboid.jar"), "").unwrap();
    std::fs::write(dir.join(format!("jre64/bin/{}", if cfg!(windows) { "java.exe" } else { "java" })), "").unwrap();
    dir.canonicalize().unwrap()
}

#[test]
fn the_game_is_found_given_named_or_in_a_steam_library() {
    let lab = Lab::quick(20.0);
    let given = lab.path("given");
    let dir = fake_game(&given);
    let out = lab.cmd().env_remove("PZ_GAME_DIR").args(["game", "--game"]).arg(&given).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&format!("game: {}", dir.display())));
    assert!(text(&out.stdout).contains(&format!("java: {}", dir.join("jre64/bin/java").display())));

    // A second Steam library, listed in the main one's libraryfolders.vdf.
    // Steam's own folder is where each platform keeps it: under HOME on Linux and macOS, under Program Files on Windows.
    let home = lab.path("home");
    let steam = if cfg!(windows) { home.join("Steam/steamapps") } else { home.join(".local/share/Steam/steamapps") };
    std::fs::create_dir_all(&steam).unwrap();
    let library = lab.path("Steam Library");
    let dir = fake_game(&library.join("steamapps/common/ProjectZomboid"));
    // (A .vdf escapes its backslashes, as in a Windows path.)
    let listed = library.display().to_string().replace('\\', "\\\\");
    std::fs::write(
        steam.join("libraryfolders.vdf"),
        format!("\"libraryfolders\" {{ \"1\" {{ \"path\" \"{listed}\" }} }}"),
    )
    .unwrap();
    let mut find = lab.cmd();
    find.env_remove("PZ_GAME_DIR").env("HOME", &home);
    for key in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        find.env(key, &home);
    }
    let out = find.args(["game"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains(&format!("game: {}", dir.display())), "{}", text(&out.stdout));

    let out = lab.cmd().env("PZ_GAME_DIR", lab.path("nowhere")).args(["game"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("no Project Zomboid"), "{}", text(&out.stderr));
}

#[cfg(unix)]
#[test]
fn a_profile_in_the_users_file_carries_its_own_lines() {
    // The machine's lines, and looser ones for one kind of run, as a user might set them for a long run.
    let lab = Lab::new(
        &format!("{QUICK}[profiles.soak]\nstart_above_gib = 6\nstop_below_gib = 3\nkill_below_gib = 3\n"),
        5.0,
    );
    let out = lab.run(&["hold", "--no-wait", "--", "true"]);
    assert_eq!(out.status.code(), Some(75), "5 GiB is under the machine's 14");
    let out = lab.run(&["status", "--profile", "soak"]);
    let stdout = text(&out.stdout);
    assert!(stdout.contains("limits: profile soak"), "{stdout}");
    assert!(stdout.contains("heavy runs start above 6, everything is stopped below 3 and killed below 3"), "{stdout}");
    assert!(stdout.contains("profile soak: start above 6, stop below 3, kill below 3"), "{stdout}");
    assert!(stdout.contains("would wait (5.0 GiB is not above 6)"), "{stdout}");

    // Above the profile's 6, the run starts; under its 3, it is killed at once (its stop and kill lines are one).
    lab.set_available(7.0);
    let child =
        lab.spawn(&["hold", "--profile", "soak", "--", "sh", "-c", "echo $$ > fg; while :; do sleep 0.1; done"]);
    let fg = lab.pid("fg");
    lab.set_available(2.5);
    let (out, _) = finish(child, Duration::from_secs(30));
    assert_eq!(out.status.code(), Some(75));
    assert!(
        text(&out.stderr).contains("STOPPED (memory: 2.5 GiB available, below 3: killed at once)"),
        "{}",
        text(&out.stderr)
    );
    assert!(all_gone(&[fg]) || cfg!(not(target_os = "linux")));

    let out = lab.run(&["hold", "--profile", "nightly", "--", "true"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no profile `nightly` in the machine's configuration (it has soak)"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn send_and_stop_say_so_when_there_is_no_session() {
    let lab = Lab::quick(20.0);
    let out = lab.run(&["send", "--evidence", "nowhere", "server", "ping"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("no session in nowhere"), "{}", text(&out.stderr));
}

#[test]
fn the_log_is_read_by_kind_and_source() {
    let lab = Lab::quick(20.0);
    let dir = lab.path("run");
    std::fs::write(
        dir.join("events.jsonl"),
        concat!(
            r#"{"t_ms":1,"since_ms":1500,"source":"lab","kind":"send","to":"server","seq":7,"line":"ping"}"#,
            "\n",
            r#"{"t_ms":2,"since_ms":1750,"source":"server","kind":"ack","seq":7,"ok":true,"verb":"ping","result":"pong server"}"#,
            "\n",
            r#"{"t_ms":3,"since_ms":6000,"source":"client0","kind":"beat","fps":58.0,"multiplier":1.0}"#,
            "\n",
        ),
    )
    .unwrap();
    let out = lab.cmd().args(["log", "--evidence"]).arg(&dir).args(["--kind", "ack"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.starts_with("    1.750s server   ack"), "{stdout}");
    assert!(stdout.contains(r#""result":"pong server""#), "{stdout}");
    let out = lab.cmd().args(["log", "--evidence"]).arg(&dir).args(["--source", "client0", "--json"]).output().unwrap();
    assert_eq!(
        text(&out.stdout).trim(),
        r#"{"t_ms":3,"since_ms":6000,"source":"client0","kind":"beat","fps":58.0,"multiplier":1.0}"#
    );
}

#[test]
fn a_malformed_scenario_is_refused_before_any_game_starts() {
    let lab = Lab::quick(20.0);
    std::fs::write(lab.path("bad.toml"), "name = \"bad\"\n[[step]]\nsend = \"server ping\"\nwait_s = 1\n").unwrap();
    let out =
        lab.cmd().args(["scenario", "--evidence"]).arg(lab.path("ev")).arg(lab.path("bad.toml")).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("step 1 must be exactly one of send, console, speed, wait_s or event"),
        "{}",
        text(&out.stderr)
    );
    assert!(!lab.path("ev").exists(), "nothing was started");
}

#[cfg(target_os = "linux")]
#[test]
fn a_session_never_reuses_an_evidence_folder() {
    let lab = Lab::quick(20.0);
    let game = fake_game(&lab.path("game"));
    std::fs::create_dir_all(lab.path("ev")).unwrap();
    let out = lab.cmd().env("PZ_GAME_DIR", &game).args(["session", "--evidence"]).arg(lab.path("ev")).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("evidence folder already exists"), "{}", text(&out.stderr));
}

#[cfg(unix)]
#[test]
fn a_package_holds_only_what_is_allowed_and_is_the_same_every_time() {
    let lab = Lab::quick(20.0);
    let make = |name: &str| -> PathBuf {
        let root = lab.path(name);
        let m = root.join("mod/Thing");
        std::fs::create_dir_all(m.join("42")).unwrap();
        std::fs::create_dir_all(m.join("common/media/lua/client")).unwrap();
        std::fs::write(m.join("42/mod.info"), "name=Thing\nid=Thing\nmodversion=1.2.3\n").unwrap();
        std::fs::write(m.join("common/media/lua/client/Thing.lua"), "print('thing')\n").unwrap();
        std::fs::write(root.join("LICENSE"), "MIT\n").unwrap();
        std::fs::write(root.join("stagehand.toml"), "[mod]\nsource = \"mod/Thing\"\n[package]\nallow = [\"*/mod.info\", \"common/media/lua/**/*.lua\"]\nextra = [\"LICENSE\"]\nascii_lua = true\nout = \"dist\"\n").unwrap();
        root
    };
    let (a, b) = (make("a"), make("b"));
    let first = lab.cmd().args(["package", "--root"]).arg(&a).output().unwrap();
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert!(text(&first.stdout).starts_with("package: Thing-1.2.3.zip (3 files) sha256 "), "{}", text(&first.stdout));
    let second = lab.cmd().args(["package", "--root"]).arg(&b).output().unwrap();
    // Built from another folder at another time, the same bytes.
    assert_eq!(text(&first.stdout), text(&second.stdout));
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(a.join("dist/manifest.json")).unwrap()).unwrap();
    let lua = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "Contents/mods/Thing/common/media/lua/client/Thing.lua")
        .unwrap();
    let sum = Command::new("sha256sum").arg(a.join("mod/Thing/common/media/lua/client/Thing.lua")).output().unwrap();
    assert_eq!(lua["sha256"].as_str().unwrap(), text(&sum.stdout).split_whitespace().next().unwrap());
    let listed = Command::new("unzip").arg("-Z1").arg(a.join("dist/Thing-1.2.3.zip")).output().unwrap();
    assert_eq!(
        text(&listed.stdout).lines().collect::<Vec<_>>(),
        [
            "Contents/mods/Thing/42/mod.info",
            "Contents/mods/Thing/LICENSE",
            "Contents/mods/Thing/common/media/lua/client/Thing.lua"
        ]
    );

    std::fs::write(a.join("mod/Thing/notes.md"), "draft\n").unwrap();
    let out = lab.cmd().args(["package", "--root"]).arg(&a).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr)
            .contains("not allowed in the package (1 file(s); widen [package] allow if they belong): notes.md"),
        "{}",
        text(&out.stderr)
    );
    std::fs::remove_file(a.join("mod/Thing/notes.md")).unwrap();
    std::fs::write(a.join("mod/Thing/common/media/lua/client/Thing.lua"), "print('café')\n").unwrap();
    let out = lab.cmd().args(["package", "--root"]).arg(&a).output().unwrap();
    assert!(
        text(&out.stderr).contains("not plain ASCII: Contents/mods/Thing/common/media/lua/client/Thing.lua"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn lint_reads_lua_5_1_only_and_knows_the_projects_own_globals() {
    let lab = Lab::quick(20.0);
    let root = lab.path("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    // `goto` is not Lua 5.1: a syntax error, as in the game.
    std::fs::write(root.join("src/a.lua"), "for i = 1, 3 do\n  goto skip\nend\n").unwrap();
    // A global no library defines, and a local never used.
    std::fs::write(root.join("src/b.lua"), "local unused = 1\nreturn getPlayer()\n").unwrap();
    let out = lab.cmd().args(["lint", "--root"]).arg(&root).arg(root.join("src")).output().unwrap();
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("a.lua:2:") && stdout.contains("error [syntax]"), "{stdout}");
    assert!(stdout.contains("b.lua:2:8: error [undefined_variable]"), "{stdout}");
    assert!(stdout.contains("b.lua:1:7: warning [unused_variable]"), "{stdout}");

    // The project's own library (selene's format, beside selene.toml) defines the game's global.
    std::fs::write(root.join("selene.toml"), "std = \"lua51+pz\"\n").unwrap();
    std::fs::write(root.join("pz.yml"), "base: lua51\nname: pz\nglobals:\n  getPlayer:\n    args: []\n").unwrap();
    let out = lab.cmd().args(["lint", "--root"]).arg(&root).arg(root.join("src/b.lua")).output().unwrap();
    let stdout = text(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{stdout}{}", text(&out.stderr));
    assert!(stdout.contains("lint: 1 file(s), 0 error(s), 1 warning(s)"), "{stdout}");
}

#[test]
fn fmt_checks_then_formats() {
    let lab = Lab::quick(20.0);
    let root = lab.path("proj");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("x.lua");
    std::fs::write(&file, "local x=1\n").unwrap();
    let out = lab.cmd().args(["fmt", "--check", "--root"]).arg(&root).arg(&file).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stdout).contains("not formatted: "), "{}", text(&out.stdout));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "local x=1\n", "--check changes nothing");
    let out = lab.cmd().args(["fmt", "--root"]).arg(&root).arg(&file).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "local x = 1\n");
}

#[test]
fn the_games_library_is_read_from_the_installed_game() {
    let lab = Lab::quick(20.0);
    // Only where the game is installed (CI has none).
    if !lab.cmd().arg("game").output().unwrap().status.success() {
        eprintln!("skipped: no installed game");
        return;
    }
    let root = lab.path("proj");
    std::fs::create_dir_all(root.join("lua")).unwrap();
    std::fs::write(root.join("selene.toml"), "std = \"lua51+pz\"\n").unwrap();
    // Globals that work in the game (the lab's fixture uses them), one the mod itself defines in another file, and
    // `next`, which the game's Kahlua lacks.
    std::fs::write(root.join("lua/a.lua"), "Shared = {}\n").unwrap();
    std::fs::write(
        root.join("lua/b.lua"),
        "Events.OnTick.Add(function() end)\nlocal p = getSpecificPlayer(0)\nShared.p = p\nreturn next({})\n",
    )
    .unwrap();
    let out = lab.cmd().args(["std", "--root"]).arg(&root).arg(root.join("lua")).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("2 of the mod's") || text(&out.stdout).contains("1 of the mod's"),
        "{}",
        text(&out.stdout)
    );
    let out = lab.cmd().args(["lint", "--root"]).arg(&root).arg(root.join("lua")).output().unwrap();
    let stdout = text(&out.stdout);
    assert_eq!(stdout.matches("error [").count(), 1, "{stdout}");
    assert!(stdout.contains("b.lua:4:8: error [undefined_variable] `next` is not defined"), "{stdout}");
}

#[cfg(windows)]
#[test]
fn on_windows_every_run_is_held_in_a_job_object_whose_memory_cap_the_kernel_keeps() {
    // A cap of 0.25 GiB: the job's own limit is half a GiB above it, 0.75 GiB.
    let lab = Lab::new("[memory]\npoll_ms = 100\ngrace_s = 2\nrun_max_gib = 0.25\n", 20.0);
    let out = lab.run(&["hold", "--light", "--", "cmd", "/c", "exit", "3"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("hard: job object (memory 0.75 GiB) and the watchdog"), "{}", text(&out.stderr));
    // 1.5 GiB (a .NET array holds at most just under 2 GiB) is refused inside the job, whose limit is 0.75 GiB, and
    // granted with no cap: the job, not the runner, refused it. Errors end the script, so a refusal is a failure.
    let grab = "$ErrorActionPreference = 'Stop'; $b = New-Object byte[] 1610612736; exit 0";
    let out = lab.run(&["hold", "--light", "--", "powershell", "-NoProfile", "-Command", grab]);
    assert_ne!(out.status.code(), Some(0), "the job let 1.5 GiB through: {}", text(&out.stderr));
    std::fs::write(lab.path("machine.toml"), "[memory]\npoll_ms = 100\n").unwrap();
    let out = lab.run(&["hold", "--light", "--", "powershell", "-NoProfile", "-Command", grab]);
    assert_eq!(out.status.code(), Some(0), "with no cap, 1.5 GiB should be granted: {}", text(&out.stderr));
}

#[cfg(target_os = "linux")]
#[test]
fn a_run_dies_with_its_lab_even_if_it_ignores_the_request_to_end() {
    let lab = Lab::quick(20.0);
    let mut child = lab.spawn(&["hold", "--", "sh", "-c", "trap '' TERM; echo $$ > fg; while :; do sleep 0.1; done"]);
    let fg = lab.pid("fg");
    // The lab killed outright: no stop of its own, no chance to signal anything.
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(all_gone(&[fg]), "the run outlived its lab");
}
